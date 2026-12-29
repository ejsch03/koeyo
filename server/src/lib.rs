//! The koeyo server: who's who, and who says what. `main` runs it; the tests do too.

mod auth;
mod db;
mod gifs;
pub mod music;
mod session;
mod stream;
mod voice;

pub use db::Db;
use db::{Extra, Status};

use anyhow::Result;
use auth::Auth;
use bytes::Bytes;
use gifs::Gifs;
use koeyo_common::{proto::*, wire};
use music::{Covers, Library, Music, Said};
use quinn::{Endpoint, VarInt};
use std::{sync::Arc, time::Duration};
use tokio::{sync::broadcast, time::timeout};
use tracing::{debug, error, info, warn};
use voice::Voice;

/// Messages kept for clients that don't keep up, before they're cut off. (They can connect
/// again and read what they missed.)
const BACKLOG: usize = 1024;

/// How long clients have to hear that the server quits.
const QUIT_TIMEOUT: Duration = Duration::from_secs(2);

pub struct Server {
    endpoint: Endpoint,
    shared: Arc<Shared>,
}

/// How the server is to be.
#[derive(Default)]
pub struct Options {
    /// Accounts can only be made with this, and not at all if there's none.
    pub sign_up_password: Option<String>,
    /// The name of the user who owns the server, whose account may not be made yet. Nobody
    /// else does.
    pub owner: Option<String>,
    /// A bot that plays music.
    pub bot: Option<Bot>,
    /// A key for KLIPY's GIFs, if anyone may send them.
    pub gif_key: Option<String>,
}

pub struct Bot {
    pub name: String,
    pub library: Arc<dyn Library>,
    /// What admins set up for it, if that's where its library gets songs.
    pub spotify: Option<music::Spotify>,
    /// What `w` shows.
    pub pictures: Option<music::Pictures>,
}

/// What all sessions have in common.
struct Shared {
    db: Db,
    auth: Auth,
    voice: Voice,
    music: Option<Music>,
    covers: Arc<Covers>,
    gifs: Option<Gifs>,
    /// What goes to everyone who's logged in.
    live: broadcast::Sender<News>,
}

/// What goes to everyone, encoded once for all of them.
#[derive(Clone)]
struct News {
    encoded: Bytes,
    /// Only those who said [`ToServer::CanControl`] understand it.
    newer: bool,
}

impl Shared {
    fn tell_everyone(&self, message: &ToClient) {
        // It's fine if nobody's there.
        let _ = self.live.send(News {
            encoded: wire::encode(message),
            newer: false,
        });
    }

    /// Tells everyone who understands it: what the protocol has from [`ToClient::Lent`] on.
    fn tell_newer(&self, message: &ToClient) {
        let _ = self.live.send(News {
            encoded: wire::encode(message),
            newer: true,
        });
    }

    /// Keeps a message, with files that were sent for it, and tells everyone.
    async fn post(
        &self,
        author: &User,
        channel: ChannelId,
        body: &str,
        reply: Option<MessageId>,
        files: &[FileId],
    ) -> Result<Message, Refusal> {
        let body = match files.is_empty() {
            true => clean_body(body)?,
            false => Some(clean_body_or_none(body))
                .filter(|body| body.chars().count() <= MAX_BODY)
                .ok_or(Refusal::BadBody)?,
        };
        if files.len() > MAX_FILES {
            return Err(Refusal::NotSent);
        }
        let posted = self
            .db
            .post(author, channel, &body, reply, files, Extra::default())
            .await;
        let message = posted.map_err(|e| {
            error!("a message wasn't kept: {e:#}");
            Refusal::ServerError
        })??;
        self.tell_everyone(&ToClient::Posted(message.clone()));
        // (Who writes has seen what's before that. Older koeyos don't say what they've seen.)
        if let Err(e) = self.db.see(author.id, channel, message.id).await {
            error!("can't keep what someone has seen: {e:#}");
        }
        Ok(message)
    }

    /// Posts what the bot says.
    async fn post_as_bot(
        &self,
        me: &User,
        channel: ChannelId,
        said: Said,
    ) -> Result<Message, Refusal> {
        let body = match said.files.is_empty() {
            true => clean_body(&said.text)?,
            false => clean_body_or_none(&said.text),
        };
        let mut files = Vec::new();
        for (name, content) in &said.files {
            files.push(self.keep_file(me, name, content).await?.id);
        }
        let extra = Extra {
            card: said.card,
            asked: said.asked,
        };
        let posted = self.db.post(me, channel, &body, None, &files, extra).await;
        let message = posted.map_err(failed)??;
        self.tell_everyone(&ToClient::Posted(message.clone()));
        Ok(message)
    }

    /// Someone changes what their message says.
    async fn edit(&self, by: &User, message: MessageId, body: &str) -> Result<(), Refusal> {
        let body = clean_body_or_none(body);
        if body.chars().count() > MAX_BODY {
            return Err(Refusal::BadBody);
        }
        let (channel, shows) = self
            .db
            .edit(message, by.id, &body)
            .await
            .map_err(failed)??;
        self.tell_newer(&ToClient::Edited {
            channel,
            message,
            body,
            shows,
        });
        Ok(())
    }

    /// Removes a message, if `by` may.
    async fn delete(&self, by: &User, message: MessageId) -> Result<(), Refusal> {
        let channel = self.db.delete(message, by).await.map_err(failed)??;
        self.tell_everyone(&ToClient::Deleted { channel, message });
        Ok(())
    }

    async fn react(
        &self,
        by: &User,
        message: MessageId,
        emoji: &str,
        on: bool,
    ) -> Result<(), Refusal> {
        if !check_emoji(emoji) {
            return Err(Refusal::NotAllowed);
        }
        let reacted = self
            .db
            .react(message, by.id, emoji, on)
            .await
            .map_err(failed)??;
        let (channel, reactions) = reacted;
        self.tell_everyone(&ToClient::Reacted {
            channel,
            message,
            reactions,
        });
        Ok(())
    }

    /// Keeps a file that was sent, to post.
    async fn keep_file(&self, by: &User, name: &str, content: &[u8]) -> Result<File, Refusal> {
        let image = imagesize::blob_size(content)
            .ok()
            .filter(|_| is_image(content));
        let image = image.map(|size| (size.width as u32, size.height as u32));
        let name = clean_file_name(name);
        self.db
            .keep_file(by.id, &name, content, image)
            .await
            .map_err(failed)
    }

    /// Posts a GIF that was found.
    async fn post_gif(
        &self,
        by: &User,
        channel: ChannelId,
        gif: &str,
        reply: Option<MessageId>,
    ) -> Result<Message, Refusal> {
        let gifs = self.gifs.as_ref().ok_or(Refusal::NoGifs)?;
        let got = gifs.get(gif).await.ok_or(Refusal::NotSent)?;
        let file = self.keep_file(by, &got.name, &got.content).await?;
        self.post(by, channel, "", reply, &[file.id]).await
    }

    /// What messages may tell the server to do.
    fn commands(&self) -> Vec<Command> {
        self.music.as_ref().map(Music::commands).unwrap_or_default()
    }

    /// Someone is as they are now from now on: everyone hears of it.
    fn changed(&self, user: &User) {
        if let Some(music) = &self.music {
            music.changed(user);
        }
        self.voice.changed(self, user);
    }

    /// The categories and channels, as an admin made them.
    async fn layout(&self) -> anyhow::Result<(Vec<Category>, Vec<Channel>)> {
        self.db.layout(self.music.is_some()).await
    }

    /// A picture that someone has, or the server, or what Spotify has.
    async fn picture(&self, id: PictureId) -> Option<Vec<u8>> {
        if let Some(cover) = self.covers.get(id) {
            return Some(cover);
        }
        self.db.picture(id).await.unwrap_or_else(|e| {
            error!("can't read a picture: {e:#}");
            None
        })
    }

    /// An admin changes the channels. Everyone hears how they are then.
    async fn arrange(&self, by: &User, change: Arrange) -> Result<(), Refusal> {
        allow(by, Role::Admin)?;
        let db = &self.db;
        let done = match change {
            Arrange::AddCategory(name) => db
                .add_category(&clean_channel_name(&name)?)
                .await
                .map(|()| true),
            Arrange::AddChannel {
                name,
                voice,
                category,
            } => {
                db.add_channel(&clean_channel_name(&name)?, voice, category)
                    .await
            }
            Arrange::RenameCategory(id, name) => {
                db.rename_category(id, &clean_channel_name(&name)?).await
            }
            Arrange::RenameChannel(id, name) => {
                db.rename_channel(id, &clean_channel_name(&name)?).await
            }
            Arrange::RemoveCategory(id) => db.remove_category(id).await,
            Arrange::RemoveChannel(id) => match db.remove_channel(id).await {
                Ok(Some(voice)) => {
                    if voice {
                        self.voice.close(self, id);
                    }
                    Ok(true)
                }
                Ok(None) => Ok(false),
                Err(e) => Err(e),
            },
            Arrange::Categories(order) => db.arrange_categories(&order).await,
            Arrange::Channels(order) => db.arrange_channels(&order).await,
        };
        if !done.map_err(failed)? {
            return Err(Refusal::NoSuchChannel);
        }
        let (categories, channels) = self.layout().await.map_err(failed)?;
        self.tell_everyone(&ToClient::Channels {
            categories,
            channels,
        });
        Ok(())
    }

    /// The owner names the server.
    async fn rename_server(&self, by: &User, typed: &str) -> Result<(), Refusal> {
        allow(by, Role::Owner)?;
        let name = clean_server_name(typed);
        let server = self.db.set_server_name(name.as_deref()).await;
        self.tell_everyone(&ToClient::Server(server.map_err(failed)?));
        Ok(())
    }

    /// The owner gives the server another picture, or none.
    async fn set_server_icon(&self, by: &User, icon: Option<Vec<u8>>) -> Result<(), Refusal> {
        allow(by, Role::Owner)?;
        icon.as_deref().map_or(Ok(()), check_picture)?;
        let server = self.db.set_server_icon(icon.as_deref()).await;
        self.tell_everyone(&ToClient::Server(server.map_err(failed)?));
        Ok(())
    }

    /// Someone gives themselves another picture, or the owner gives the bot one.
    async fn set_picture(&self, of: UserId, picture: Option<Vec<u8>>) -> Result<(), Refusal> {
        picture.as_deref().map_or(Ok(()), check_picture)?;
        let user = self.db.set_picture(of, picture.as_deref()).await;
        self.changed(&user.map_err(failed)?);
        Ok(())
    }

    async fn set_bot_picture(&self, by: &User, picture: Option<Vec<u8>>) -> Result<(), Refusal> {
        allow(by, Role::Owner)?;
        let bot = self.music.as_ref().ok_or(Refusal::NotAllowed)?.me();
        self.set_picture(bot.id, picture).await
    }

    /// The owner renames a bot.
    async fn rename_bot(&self, by: &User, bot: UserId, typed: &str) -> Result<(), Refusal> {
        allow(by, Role::Owner)?;
        self.set_name(bot, true, typed).await
    }

    /// Someone gives themselves another name.
    async fn rename(&self, by: &User, typed: &str) -> Result<(), Refusal> {
        // Or they'd be the owner from the next start on.
        if by.role != Role::Owner && self.auth.is_for_owner(typed.trim()) {
            return Err(Refusal::NameTaken);
        }
        self.set_name(by.id, false, typed).await
    }

    async fn set_name(&self, user: UserId, bot: bool, typed: &str) -> Result<(), Refusal> {
        let name = typed.trim();
        check_name(name)?;
        let renamed = self.db.rename(user, bot, name).await.map_err(failed)?;
        let renamed = renamed.map_err(|_| Refusal::NameTaken)?;
        self.changed(&renamed.ok_or(Refusal::NotAllowed)?);
        Ok(())
    }

    /// The owner lets someone who's banned sign up again.
    async fn unban(&self, by: &User, user: UserId) -> Result<(), Refusal> {
        allow(by, Role::Owner)?;
        match self.db.unban(user).await.map_err(failed)? {
            true => Ok(()),
            false => Err(Refusal::NotAllowed),
        }
    }

    /// The owner takes someone off the server.
    async fn remove_user(&self, by: &User, user: UserId, status: Status) -> Result<(), Refusal> {
        allow(by, Role::Owner)?;
        let was_member = self.db.is_member(user).await.map_err(failed)?;
        if !self.db.remove_user(user, status).await.map_err(failed)? {
            return Err(Refusal::NotAllowed);
        }
        if was_member {
            self.voice.remove(
                self,
                user,
                match status {
                    Status::Banned => "You were banned from this server.",
                    _ => "You were removed from this server.",
                },
            );
            self.tell_newer(&ToClient::Gone(user));
        }
        Ok(())
    }

    /// The owner makes someone an admin, or not anymore.
    async fn set_admin(&self, by: &User, user: UserId, admin: bool) -> Result<(), Refusal> {
        allow(by, Role::Owner)?;
        let changed = self.db.set_admin(user, admin).await.map_err(failed)?;
        // (Not the owner, nor the bot.)
        self.changed(&changed.ok_or(Refusal::NotAllowed)?);
        Ok(())
    }
}

/// Whether it's a picture that the app shows: JPEG, PNG, GIF or WebP.
fn is_image(content: &[u8]) -> bool {
    content.starts_with(b"\xff\xd8\xff")
        || content.starts_with(b"\x89PNG\r\n\x1a\n")
        || content.starts_with(b"GIF8")
        || content.starts_with(b"RIFF") && content.get(8..12) == Some(b"WEBP")
}

/// What an admin does to the channels.
enum Arrange {
    AddCategory(String),
    AddChannel {
        name: String,
        voice: bool,
        category: Option<CategoryId>,
    },
    RenameCategory(CategoryId, String),
    RenameChannel(ChannelId, String),
    RemoveCategory(CategoryId),
    RemoveChannel(ChannelId),
    Categories(Vec<CategoryId>),
    Channels(Vec<(ChannelId, Option<CategoryId>)>),
}

fn allow(user: &User, role: Role) -> Result<(), Refusal> {
    match user.role >= role {
        true => Ok(()),
        false => Err(Refusal::NotAllowed),
    }
}

fn failed(e: anyhow::Error) -> Refusal {
    error!("the database failed: {e:#}");
    Refusal::ServerError
}

impl Server {
    pub async fn new(endpoint: Endpoint, db: Db, options: Options) -> Result<Self> {
        match (
            &options.owner,
            db.set_owner(options.owner.as_deref()).await?,
        ) {
            (None, _) => warn!("nobody owns the server: nobody can change it, nor make admins"),
            (Some(name), None) => info!("the server's owner is {name}, once they have an account"),
            (Some(name), Some(_)) => info!("the server's owner is {name}"),
        }
        let bot = match &options.bot {
            Some(bot) => Some(db.bot(&bot.name).await?),
            None => None,
        };
        let music_channel = db.music_channel().await?;
        let gifs = options.gif_key.map(Gifs::new).transpose()?;
        if gifs.is_none() {
            info!("there's no KLIPY key: GIFs can't be searched for");
        }
        let forgetting = db.clone();
        tokio::spawn(async move {
            loop {
                match forgetting.forget_unposted().await {
                    Ok(0) => {}
                    Ok(forgotten) => info!("forgot {forgotten} files that were never posted"),
                    Err(e) => warn!("can't forget files that were never posted: {e:#}"),
                }
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        });
        let covers = Arc::new(Covers::default());
        let shared = Arc::new_cyclic(|shared| Shared {
            db,
            auth: Auth::new(options.sign_up_password, options.owner),
            voice: Voice::default(),
            music: bot.zip(options.bot).map(|(me, bot)| {
                Music::start(shared.clone(), me, bot, covers.clone(), music_channel)
            }),
            covers,
            gifs,
            live: broadcast::Sender::new(BACKLOG),
        });
        Ok(Self { endpoint, shared })
    }

    /// Whether accounts can be made.
    pub fn takes_sign_ups(&self) -> bool {
        self.shared.auth.takes_sign_ups()
    }

    /// Serves clients until the endpoint closes.
    pub async fn run(&self) {
        while let Some(incoming) = self.endpoint.accept().await {
            let shared = self.shared.clone();
            tokio::spawn(async move {
                let addr = incoming.remote_address();
                if let Err(e) = session::serve(incoming, &shared).await {
                    debug!("{addr}: {e:#}");
                }
            });
        }
    }

    /// Tells clients that the server quits.
    pub async fn close(&self) {
        let why = "the server is shutting down";
        self.shared.voice.end(why);
        // (Whoever hasn't logged in yet.)
        let leaving = async {
            tokio::time::sleep(QUIT_TIMEOUT / 4).await;
            self.endpoint.close(VarInt::from_u32(0), why.as_bytes());
            self.endpoint.wait_idle().await;
        };
        let _ = timeout(QUIT_TIMEOUT, leaving).await;
    }
}
