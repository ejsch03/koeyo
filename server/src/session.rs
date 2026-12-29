//! One client's connection, from logging in to leaving.

use crate::{
    Arrange, Shared,
    db::{Page, Status},
    music::{Music, setup::LogIn},
    voice::{Ears, Seat},
};
use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use futures_util::{StreamExt, stream::FuturesUnordered};
use koeyo_common::{
    net::{self, Connection, Ended, RecvStream, SendStream},
    proto::*,
    wire::{self, MAX_TO_SERVER, Reader},
};
use quinn::Incoming;
use std::{future::Future, pin::Pin, time::Duration};
use tokio::{
    sync::broadcast::error::RecvError,
    time::{Instant, timeout, timeout_at},
};
use tracing::{error, info};

/// How long a client has to log in. (Its user may be comparing fingerprints.)
const LOGIN_TIMEOUT: Duration = Duration::from_secs(3 * 60);

/// How long a client may leave what it's sent unread.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long sending or fetching a file may take.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// What the client sends makes no sense.
const CONFUSED: u32 = 1;

/// The client doesn't keep up, or takes too long to log in.
const TOO_SLOW: u32 = 2;

/// The server can't go on with the client.
const BROKEN: u32 = 3;

pub async fn serve(incoming: Incoming, shared: &Shared) -> Result<()> {
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    let accepted = timeout_at(deadline, net::accept(incoming)).await?;
    let connection = accepted.map_err(|e| anyhow!("it can't be let in: {e}"))?;
    let Ok(begun) = timeout_at(deadline, log_in(&connection, shared)).await else {
        connection.close(TOO_SLOW, "logging in took too long");
        bail!("didn't log in in time");
    };
    let Some((seat, mut session)) = begun? else {
        return Ok(()); // it left
    };
    let name = seat.user().name;
    info!("{name} joined from {}", connection.remote_address());
    // Side by side, so what's said doesn't wait for anything else.
    let ended = tokio::select! {
        ended = session.run(&seat, shared) => ended,
        never = seat.relay() => match never {},
    };
    match &ended {
        Ok(()) => info!("{name} left"),
        Err(e) => info!("{name} left: {e:#}"),
    }
    Ok(())
}

struct Session<'a> {
    connection: &'a Connection,
    outbox: Outbox,
    inbox: Reader<ToServer>,
    ears: Ears,
    /// What logs in as this client's user, which it may forget.
    token: [u8; 32],
    /// Whether it understands all that the protocol has (see [`ToServer::CanControl`]).
    newer: bool,
    /// Its user logs the bot in to Spotify.
    login: Option<LogIn>,
}

/// A file that's sent or fetched, and what the client hears of it then.
type Transfer<'a> = Pin<Box<dyn Future<Output = Option<ToClient>> + Send + 'a>>;

/// Where the client reads.
struct Outbox(SendStream);

impl Outbox {
    async fn tell(&mut self, message: &ToClient) -> Result<()> {
        self.pass(wire::encode(message)).await
    }

    /// Sends a message that's encoded already.
    async fn pass(&mut self, encoded: Bytes) -> Result<()> {
        timeout(WRITE_TIMEOUT, self.0.write_chunk(encoded))
            .await
            .context("it doesn't read")??;
        Ok(())
    }
}

/// Waits until the client has logged in; `None` if it leaves instead.
async fn log_in<'a>(
    connection: &'a Connection,
    shared: &'a Shared,
) -> Result<Option<(Seat<'a>, Session<'a>)>> {
    let from = connection.remote_address().ip();
    let (stream, inbox) = match connection.accept_bi().await {
        Ok(streams) => streams,
        Err(_) => return Ok(None),
    };
    let mut outbox = Outbox(stream);
    let mut inbox = Reader::new(inbox, MAX_TO_SERVER);
    loop {
        let mut resumed = None;
        let asked = match read(connection, &mut inbox).await? {
            Some(ToServer::Register(new)) => {
                let made = shared.auth.register(&shared.db, from, new).await;
                // Everyone else knows of them from now on.
                if let Ok(Ok(user)) = &made {
                    shared.tell_everyone(&ToClient::Changed(user.clone()));
                }
                made
            }
            Some(ToServer::LogIn(old)) => shared.auth.log_in(&shared.db, from, old).await,
            Some(ToServer::Resume(token)) => {
                let user = shared.auth.resume(&shared.db, from, &token).await;
                user.map(|user| user.inspect(|_| resumed = Some(token)))
            }
            Some(_) => {
                connection.close(CONFUSED, "log in first");
                bail!("asked for something before it logged in");
            }
            None => return Ok(None),
        };
        let user = match asked {
            Ok(Ok(user)) => user,
            Ok(Err(why)) => {
                outbox.tell(&ToClient::Refused(why)).await?;
                continue;
            }
            Err(e) => {
                error!("logging in failed: {e:#}");
                outbox
                    .tell(&ToClient::Refused(Refusal::ServerError))
                    .await?;
                continue;
            }
        };
        // Before anything is read from the database: what's posted from here on comes live.
        let Some((seat, ears, now)) = Seat::take(shared, connection, user) else {
            connection.close(BROKEN, &Refusal::Full.to_string());
            bail!("there are too many clients");
        };
        // They may have been taken off the server just before this client could be told.
        if !shared.db.is_member(seat.user().id).await? {
            connection.close(BROKEN, &Refusal::NotAllowed.to_string());
            bail!("they aren't a member anymore");
        }
        let person = |user: User| Person {
            online: user.bot || now.online.contains(&user.id),
            user,
        };
        // Logging in with a token keeps it; with a password, gives a new one.
        let token = match resumed {
            Some(token) => token,
            None => {
                let token = Token(hex(&rand::random::<[u8; 32]>()));
                shared.db.keep_token(seat.user().id, &token.hash()).await?;
                token
            }
        };
        let (categories, channels) = shared.layout().await?;
        let welcome = ToClient::Welcome {
            you: seat.user(),
            session: seat.id,
            categories,
            channels,
            in_voice: now.in_voice,
            server: shared.db.server().await?,
            commands: shared.commands(),
            people: shared.db.users().await?.into_iter().map(person).collect(),
            active: now.active,
            queue: shared.music.as_ref().map(Music::queue),
            token: token.clone(),
        };
        outbox.tell(&welcome).await?;
        if net::minor(connection) >= MISSED {
            // (What came since is in it as well. It's the same message, so nobody counts it twice.)
            match shared.db.missed(&seat.user()).await {
                Ok(missed) => outbox.tell(&ToClient::Missed(missed)).await?,
                Err(e) => error!("can't tell what someone missed: {e:#}"),
            }
        }
        let session = Session {
            connection,
            outbox,
            inbox,
            ears,
            token: token.hash(),
            newer: false,
            login: None,
        };
        return Ok(Some((seat, session)));
    }
}

/// The client's next message, or `None` if it left. One that makes no sense ends the
/// connection.
async fn read(connection: &Connection, inbox: &mut Reader<ToServer>) -> Result<Option<ToServer>> {
    match inbox.next().await {
        // (Browsers may go on for a moment, until they hear why it's over.)
        Ok(_) if connection.ended() == Some(Ended::Left) => Ok(None),
        Ok(message) => Ok(message),
        Err(wire::WireError::Read(e)) => match connection.ended() {
            // That's how clients leave.
            Some(Ended::Closed { .. }) => Ok(None),
            _ => Err(e.into()),
        },
        Err(e) => {
            connection.close(CONFUSED, &e.to_string());
            Err(e.into())
        }
    }
}

impl Session<'_> {
    /// Serves the client until it leaves.
    async fn run(&mut self, seat: &Seat<'_>, shared: &Shared) -> Result<()> {
        let mut transfers: FuturesUnordered<Transfer> = FuturesUnordered::new();
        loop {
            tokio::select! {
                Some(told) = transfers.next() => if let Some(told) = told {
                    self.outbox.tell(&told).await?;
                },
                sent = self.connection.accept_uni() => match sent {
                    Ok(stream) => transfers.push(Box::pin(receive(stream, seat.user(), shared))),
                    Err(_) => return Ok(()),
                },
                asked = self.connection.accept_bi() => match asked {
                    Ok((send, asked)) => transfers.push(Box::pin(fetch(send, asked, seat.user(), shared))),
                    Err(_) => return Ok(()),
                },
                message = read(self.connection, &mut self.inbox) => match message? {
                    Some(message) => self.answer(message, seat, shared).await?,
                    None => return Ok(()),
                },
                Some(message) = self.ears.mail.recv() => self.outbox.tell(&message).await?,
                live = self.ears.live.recv() => match live {
                    Ok(news) if news.newer && !self.newer => {}
                    Ok(news) => self.outbox.pass(news.encoded).await?,
                    Err(RecvError::Closed) => return Ok(()),
                    Err(RecvError::Lagged(missed)) => {
                        self.connection.close(TOO_SLOW, "the connection is too slow");
                        bail!("missed {missed} messages");
                    }
                },
            }
        }
    }

    async fn answer(&mut self, message: ToServer, seat: &Seat<'_>, shared: &Shared) -> Result<()> {
        match message {
            ToServer::Post {
                channel,
                body,
                reply,
                files,
            } => {
                // Commands aren't posted: the bot answers them.
                let user = seat.user();
                if files.is_empty()
                    && shared
                        .music
                        .as_ref()
                        .is_some_and(|m| m.command(seat.id, &user, channel, &body))
                {
                    return Ok(());
                }
                if let Err(why) = shared.post(&user, channel, &body, reply, &files).await {
                    let sorry = ToClient::NotPosted { channel, body, why };
                    self.outbox.tell(&sorry).await?;
                }
            }
            ToServer::PostGif {
                channel,
                gif,
                reply,
            } => {
                if let Err(why) = shared.post_gif(&seat.user(), channel, &gif, reply).await {
                    let sorry = ToClient::NotPosted {
                        channel,
                        body: String::new(),
                        why,
                    };
                    self.outbox.tell(&sorry).await?;
                }
            }
            ToServer::React { message, emoji, on } => {
                self.settle(shared.react(&seat.user(), message, &emoji, on).await)
                    .await?;
            }
            ToServer::Delete(message) => {
                self.settle(shared.delete(&seat.user(), message).await)
                    .await?
            }
            ToServer::Edit { message, body } => {
                self.settle(shared.edit(&seat.user(), message, &body).await)
                    .await?;
            }
            ToServer::FindGifs(words) => {
                let Some(gifs) = &shared.gifs else {
                    let found = Err(Refusal::NoGifs.to_string());
                    return self.outbox.tell(&ToClient::Gifs { words, found }).await;
                };
                let words = one_line(&words, MAX_SEARCH);
                let found = gifs.find(&words, seat.user().id).await;
                self.outbox.tell(&ToClient::Gifs { words, found }).await?;
            }
            ToServer::LogOut => {
                if let Err(e) = shared.db.forget_token(&self.token).await {
                    error!("can't forget a token: {e:#}");
                }
            }
            ToServer::History { channel, before } => {
                let page = shared.db.history(channel, before).await;
                let Page {
                    messages,
                    more,
                    edited,
                } = page.inspect_err(|e| {
                    error!("can't read messages: {e:#}");
                    let why = Refusal::ServerError.to_string();
                    self.connection.close(BROKEN, &why);
                })?;
                if self.newer && !edited.is_empty() {
                    self.outbox.tell(&ToClient::WereEdited(edited)).await?;
                }
                let history = ToClient::History {
                    channel,
                    messages,
                    more,
                };
                self.outbox.tell(&history).await?;
            }
            ToServer::Join { channel, state } => match shared.db.is_voice_channel(channel).await {
                Ok(true) => seat.join(channel, state),
                Ok(false) => {
                    let sorry = ToClient::NotJoined(Refusal::NoSuchChannel);
                    self.outbox.tell(&sorry).await?;
                }
                Err(e) => {
                    error!("can't look for a channel: {e:#}");
                    let sorry = ToClient::NotJoined(Refusal::ServerError);
                    self.outbox.tell(&sorry).await?;
                }
            },
            ToServer::SetVoiceState(state) => seat.set_state(state),
            ToServer::Seen { channel, message } => {
                match shared.db.see(seat.user().id, channel, message).await {
                    Ok(()) => seat.tell_own(&ToClient::Seen { channel, message }),
                    Err(e) => error!("can't keep what someone has seen: {e:#}"),
                }
            }
            ToServer::Leave => seat.leave(),
            ToServer::Share(sharing) => seat.share(&sharing),
            ToServer::StopSharing => seat.stop_sharing(),
            ToServer::Watch { sharer, wishes } => seat.watch(sharer, wishes),
            ToServer::Unwatch => seat.unwatch(),
            ToServer::Give { viewer, rendition } => seat.give(viewer, rendition),
            ToServer::CanControl => {
                self.newer = true;
                seat.can_control();
                if let Some(spotify) = shared.music.as_ref().and_then(Music::spotify) {
                    let setup = ToClient::MusicSetup {
                        has: spotify.has(),
                        wanted: false,
                    };
                    self.outbox.tell(&setup).await?;
                }
            }
            ToServer::Lend(to) => self.settle(seat.lend(to)).await?,
            ToServer::SetPicture(picture) => {
                if let Err(why) = shared.set_picture(seat.user().id, picture).await {
                    self.outbox.tell(&ToClient::PictureRefused(why)).await?;
                }
            }
            ToServer::GetPicture(id) => {
                let content = shared.picture(id).await;
                self.outbox.tell(&ToClient::Picture { id, content }).await?;
            }
            ToServer::RenameServer(name) => {
                let done = shared.rename_server(&seat.user(), &name).await;
                self.settle(done).await?;
            }
            ToServer::SetServerIcon(icon) => {
                let done = shared.set_server_icon(&seat.user(), icon).await;
                self.settle(done).await?;
            }
            ToServer::SetBotPicture(picture) => {
                let done = shared.set_bot_picture(&seat.user(), picture).await;
                self.settle(done).await?;
            }
            ToServer::RenameBot { bot, name } => {
                let done = shared.rename_bot(&seat.user(), bot, &name).await;
                self.settle(done).await?;
            }
            ToServer::Rename(name) => {
                let done = shared.rename(&seat.user(), &name).await;
                self.settle(done).await?;
            }
            ToServer::ChangePassword(password) => {
                let done = self.change_password(password, seat, shared).await;
                self.outbox.tell(&ToClient::PasswordChanged(done)).await?;
            }
            ToServer::Kick(user) => {
                let done = shared.remove_user(&seat.user(), user, Status::Kicked).await;
                self.settle(done).await?;
            }
            ToServer::Ban { user, banned } => {
                let done = match banned {
                    true => shared.remove_user(&seat.user(), user, Status::Banned).await,
                    false => shared.unban(&seat.user(), user).await,
                };
                self.settle(done).await?;
                self.tell_bans(seat, shared).await?;
            }
            ToServer::GetBans => self.tell_bans(seat, shared).await?,
            ToServer::SetAdmin { user, admin } => {
                let done = shared.set_admin(&seat.user(), user, admin).await;
                self.settle(done).await?;
            }
            ToServer::Disconnect(who) => self.settle(seat.disconnect(who)).await?,
            ToServer::AddCategory(name) => {
                self.arrange(seat, shared, Arrange::AddCategory(name))
                    .await?
            }
            ToServer::AddChannel {
                name,
                kind,
                category,
            } => {
                let voice = match kind {
                    ChannelKind::Text => false,
                    ChannelKind::Voice => true,
                    // There's only one.
                    ChannelKind::Music => return self.settle(Err(Refusal::NotAllowed)).await,
                };
                let add = Arrange::AddChannel {
                    name,
                    voice,
                    category,
                };
                self.arrange(seat, shared, add).await?;
            }
            ToServer::RenameCategory(id, name) => {
                self.arrange(seat, shared, Arrange::RenameCategory(id, name))
                    .await?;
            }
            ToServer::RenameChannel(id, name) => {
                self.arrange(seat, shared, Arrange::RenameChannel(id, name))
                    .await?;
            }
            ToServer::RemoveCategory(id) => {
                self.arrange(seat, shared, Arrange::RemoveCategory(id))
                    .await?
            }
            ToServer::RemoveChannel(id) => {
                self.arrange(seat, shared, Arrange::RemoveChannel(id))
                    .await?
            }
            ToServer::ArrangeCategories(order) => {
                self.arrange(seat, shared, Arrange::Categories(order))
                    .await?;
            }
            ToServer::ArrangeChannels(order) => {
                self.arrange(seat, shared, Arrange::Channels(order)).await?
            }
            ToServer::Search(words) => {
                let (Some(music), Some(words)) = (&shared.music, clean_search(&words)) else {
                    return Ok(());
                };
                let (searching, mailbox) = (music.search(words.clone()), seat.mailbox());
                tokio::spawn(async move {
                    let found = searching.await;
                    let _ = mailbox.send(ToClient::Found { words, found });
                });
            }
            ToServer::Browse(uri) => {
                let Some(music) = &shared.music else {
                    return Ok(());
                };
                let (browsing, mailbox) = (music.browse(uri.clone()), seat.mailbox());
                tokio::spawn(async move {
                    let found = browsing.await;
                    let _ = mailbox.send(ToClient::Browsed { uri, found });
                });
            }
            ToServer::Enqueue { uri, next } => {
                if let Some(music) = &shared.music {
                    music.enqueue(seat.id, seat.user(), &uri, next);
                }
            }
            ToServer::SetUpMusic(step) => self.set_up_music(step, seat, shared).await?,
            ToServer::Control(control) => {
                if let Some(music) = &shared.music {
                    music.control(seat.id, seat.user(), control);
                }
            }
            ToServer::Register(_) | ToServer::LogIn(_) | ToServer::Resume(_) => {
                self.connection.close(CONFUSED, "already logged in");
                bail!("logged in twice");
            }
        }
        Ok(())
    }

    /// The user gets another password, which their other clients have to log in with.
    async fn change_password(
        &self,
        password: NewPassword,
        seat: &Seat<'_>,
        shared: &Shared,
    ) -> Result<(), Refusal> {
        let (user, from) = (seat.user(), self.connection.remote_address().ip());
        let changed = shared
            .auth
            .change_password(&shared.db, from, user.id, password, &self.token);
        changed.await.map_err(|e| {
            error!("can't change a password: {e:#}");
            Refusal::ServerError
        })??;
        info!("{} changed their password", user.name);
        let why = "Your password was changed: log in with the new one.";
        shared.voice.remove_but(shared, user.id, Some(seat.id), why);
        Ok(())
    }

    /// An admin changes the channels.
    async fn arrange(&mut self, seat: &Seat<'_>, shared: &Shared, change: Arrange) -> Result<()> {
        let done = shared.arrange(&seat.user(), change).await;
        self.settle(done).await
    }

    /// An admin sets up what the bot plays music with.
    async fn set_up_music(
        &mut self,
        step: SetUpMusic,
        seat: &Seat<'_>,
        shared: &Shared,
    ) -> Result<()> {
        let by = seat.user();
        let spotify = shared.music.as_ref().and_then(Music::spotify);
        let Some(spotify) = spotify.filter(|_| by.role >= Role::Admin).cloned() else {
            return self.settle(Err(Refusal::NotAllowed)).await;
        };
        let login = match &step {
            SetUpMusic::Begin => {
                let (login, page) = LogIn::begin();
                self.login = Some(login);
                return self.outbox.tell(&ToClient::SpotifyPage(page)).await;
            }
            SetUpMusic::Finish { .. } => self.login.take(),
            _ => None,
        };
        // It may take a while.
        let mailbox = seat.mailbox();
        tokio::spawn(async move {
            let done = match (&step, login) {
                (SetUpMusic::Finish { code }, Some(login)) => spotify.log_in(login, code).await,
                (SetUpMusic::App { id, secret }, _) => spotify.set_app(id, secret).await,
                (SetUpMusic::Forget, _) => spotify.forget().await,
                _ => Err("Begin again, please.".into()),
            };
            if done.is_ok() {
                info!(
                    "{} changed what the bot plays music with: {step:?}",
                    by.name
                );
            }
            let _ = mailbox.send(ToClient::MusicSetUp(done));
        });
        Ok(())
    }

    /// Tells the owner who's banned.
    async fn tell_bans(&mut self, seat: &Seat<'_>, shared: &Shared) -> Result<()> {
        if seat.user().role < Role::Owner {
            return self.settle(Err(Refusal::NotAllowed)).await;
        }
        match shared.db.banned().await {
            Ok(bans) => self.outbox.tell(&ToClient::Bans(bans)).await,
            Err(e) => {
                error!("can't read who's banned: {e:#}");
                self.settle(Err(Refusal::ServerError)).await
            }
        }
    }

    /// Tells the client if what it asked for wasn't done.
    async fn settle(&mut self, done: Result<(), Refusal>) -> Result<()> {
        match done {
            Ok(()) => Ok(()),
            Err(why) => self.outbox.tell(&ToClient::NotDone(why)).await,
        }
    }
}

/// Keeps a file that the client sends on a stream of its own.
async fn receive(stream: RecvStream, by: User, shared: &Shared) -> Option<ToClient> {
    let mut stream = Reader::<Upload>::new(stream, 1024);
    let upload = timeout(TRANSFER_TIMEOUT, stream.next())
        .await
        .ok()?
        .ok()??;
    let file = async {
        if upload.size > MAX_FILE {
            return Err(Refusal::TooBig);
        }
        let content = timeout(TRANSFER_TIMEOUT, stream.rest(upload.size as usize)).await;
        let content = content
            .map_err(|_| Refusal::NotSent)?
            .map_err(|_| Refusal::NotSent)?;
        let content = content
            .filter(|content| content.len() as u64 == upload.size)
            .ok_or(Refusal::NotSent)?;
        shared.keep_file(&by, &upload.name, &content).await
    };
    let file = file.await;
    Some(ToClient::Uploaded {
        tag: upload.tag,
        file,
    })
}

/// Sends what the client asks for on a stream of its own: a file, or a GIF's preview.
async fn fetch(
    mut send: SendStream,
    asked: RecvStream,
    by: User,
    shared: &Shared,
) -> Option<ToClient> {
    let mut asked = Reader::<Fetch>::new(asked, 1024);
    let what = timeout(WRITE_TIMEOUT, asked.next()).await.ok()?.ok()??;
    let content = match what {
        Fetch::File(id) => shared.db.file(id, by.id).await.unwrap_or_else(|e| {
            error!("can't read a file: {e:#}");
            None
        }),
        Fetch::GifPreview(id) => match &shared.gifs {
            Some(gifs) => gifs.preview(&id).await,
            None => None,
        },
    };
    if let Some(content) = content {
        let _ = timeout(TRANSFER_TIMEOUT, send.write_all(&content)).await;
    }
    let _ = send.finish();
    // Until it's all there, or it's given up.
    let _ = timeout(TRANSFER_TIMEOUT, send.stopped()).await;
    None
}

/// Bytes, as hexadecimal.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
