//! One client's connection, from logging in to leaving.

use crate::{
    Shared,
    voice::{Ears, Seat},
};
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use koeyo_common::{
    proto::*,
    wire::{self, MAX_TO_SERVER, Reader},
};
use quinn::{Connection, Incoming, SendStream, VarInt};
use std::time::Duration;
use tokio::{
    sync::broadcast::error::RecvError,
    time::{Instant, timeout, timeout_at},
};
use tracing::{error, info};

/// How long a client has to log in. (Its user may be comparing fingerprints.)
const LOGIN_TIMEOUT: Duration = Duration::from_secs(3 * 60);

/// How long a client may leave what it's sent unread.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// What the client sends makes no sense.
const CONFUSED: VarInt = VarInt::from_u32(1);

/// The client doesn't keep up, or takes too long to log in.
const TOO_SLOW: VarInt = VarInt::from_u32(2);

/// The server can't go on with the client.
const BROKEN: VarInt = VarInt::from_u32(3);

pub async fn serve(incoming: Incoming, shared: &Shared) -> Result<()> {
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    let connection = incoming.await?;
    let Ok(begun) = timeout_at(deadline, log_in(&connection, shared)).await else {
        connection.close(TOO_SLOW, b"logging in took too long");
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
}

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
        let asked = match read(connection, &mut inbox).await? {
            Some(ToServer::Register(new)) => shared.auth.register(&shared.db, from, new).await,
            Some(ToServer::LogIn(old)) => shared.auth.log_in(&shared.db, from, old).await,
            Some(_) => {
                connection.close(CONFUSED, b"log in first");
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
        let Some((seat, ears, in_voice)) = Seat::take(shared, connection, user) else {
            connection.close(BROKEN, Refusal::Full.to_string().as_bytes());
            bail!("there are too many clients");
        };
        let welcome = ToClient::Welcome {
            you: seat.user(),
            session: seat.id,
            channels: shared.db.channels().await?,
            in_voice,
            icon: shared.icon.as_ref().map(|icon| PictureId::of(icon)),
            commands: shared.commands(),
        };
        outbox.tell(&welcome).await?;
        let session = Session {
            connection,
            outbox,
            inbox,
            ears,
        };
        return Ok(Some((seat, session)));
    }
}

/// The client's next message, or `None` if it left. One that makes no sense ends the
/// connection.
async fn read(connection: &Connection, inbox: &mut Reader<ToServer>) -> Result<Option<ToServer>> {
    match inbox.next().await {
        Ok(message) => Ok(message),
        Err(wire::WireError::Read(e)) => match connection.close_reason() {
            // That's how clients leave.
            Some(quinn::ConnectionError::ApplicationClosed(_)) => Ok(None),
            _ => Err(e.into()),
        },
        Err(e) => {
            connection.close(CONFUSED, e.to_string().as_bytes());
            Err(e.into())
        }
    }
}

impl Session<'_> {
    /// Serves the client until it leaves.
    async fn run(&mut self, seat: &Seat<'_>, shared: &Shared) -> Result<()> {
        loop {
            tokio::select! {
                message = read(self.connection, &mut self.inbox) => match message? {
                    Some(message) => self.answer(message, seat, shared).await?,
                    None => return Ok(()),
                },
                Some(message) = self.ears.mail.recv() => self.outbox.tell(&message).await?,
                live = self.ears.live.recv() => match live {
                    Ok(encoded) => self.outbox.pass(encoded).await?,
                    Err(RecvError::Closed) => return Ok(()),
                    Err(RecvError::Lagged(missed)) => {
                        self.connection.close(TOO_SLOW, b"the connection is too slow");
                        bail!("missed {missed} messages");
                    }
                },
            }
        }
    }

    async fn answer(&mut self, message: ToServer, seat: &Seat<'_>, shared: &Shared) -> Result<()> {
        match message {
            ToServer::Post { channel, body } => {
                match shared.post(&seat.user(), channel, &body).await {
                    Ok(posted) => shared.obey(seat.id, &posted),
                    Err(why) => {
                        let sorry = ToClient::NotPosted { channel, body, why };
                        self.outbox.tell(&sorry).await?;
                    }
                }
            }
            ToServer::History { channel, before } => {
                let page = shared.db.history(channel, before).await;
                let (messages, more) = page.inspect_err(|e| {
                    error!("can't read messages: {e:#}");
                    let why = Refusal::ServerError.to_string();
                    self.connection.close(BROKEN, why.as_bytes());
                })?;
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
            ToServer::Leave => seat.leave(),
            ToServer::Share(sharing) => seat.share(&sharing),
            ToServer::StopSharing => seat.stop_sharing(),
            ToServer::Watch { sharer, wishes } => seat.watch(sharer, wishes),
            ToServer::Unwatch => seat.unwatch(),
            ToServer::Give { viewer, rendition } => seat.give(viewer, rendition),
            ToServer::SetPicture(picture) => {
                if let Err(why) = set_picture(seat, picture, shared).await {
                    self.outbox.tell(&ToClient::PictureRefused(why)).await?;
                }
            }
            ToServer::GetPicture(id) => {
                let content = match shared.icon.as_ref().filter(|i| PictureId::of(i) == id) {
                    Some(icon) => Some(icon.clone()),
                    None => shared.db.picture(id).await.unwrap_or_else(|e| {
                        error!("can't read a picture: {e:#}");
                        None
                    }),
                };
                self.outbox.tell(&ToClient::Picture { id, content }).await?;
            }
            ToServer::Register(_) | ToServer::LogIn(_) => {
                self.connection.close(CONFUSED, b"already logged in");
                bail!("logged in twice");
            }
        }
        Ok(())
    }
}

async fn set_picture(
    seat: &Seat<'_>,
    picture: Option<Vec<u8>>,
    shared: &Shared,
) -> Result<(), Refusal> {
    let picture = picture.as_deref();
    picture.map_or(Ok(()), check_picture)?;
    let who = seat.user().id;
    let id = shared.db.set_picture(who, picture).await.map_err(|e| {
        error!("a picture wasn't kept: {e:#}");
        Refusal::ServerError
    })?;
    shared.voice.set_picture(shared, who, id);
    Ok(())
}
