//! The koeyo server: who's who, and who says what. `main` runs it; the tests do too.

mod auth;
mod db;
pub mod music;
mod session;
mod stream;
mod voice;

pub use db::Db;

use anyhow::Result;
use auth::Auth;
use bytes::Bytes;
use koeyo_common::{proto::*, wire};
use music::{Library, Music};
use quinn::{Endpoint, VarInt};
use std::{sync::Arc, time::Duration};
use tokio::{sync::broadcast, time::timeout};
use tracing::{debug, error};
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
    /// The server's own picture.
    pub icon: Option<Vec<u8>>,
    /// A bot that plays music.
    pub bot: Option<Bot>,
}

pub struct Bot {
    pub name: String,
    pub library: Arc<dyn Library>,
}

/// What all sessions have in common.
struct Shared {
    db: Db,
    auth: Auth,
    voice: Voice,
    icon: Option<Vec<u8>>,
    music: Option<Music>,
    /// What goes to everyone who's logged in, encoded once for all of them.
    live: broadcast::Sender<Bytes>,
}

impl Shared {
    fn tell_everyone(&self, message: &ToClient) {
        // It's fine if nobody's there.
        let _ = self.live.send(wire::encode(message));
    }

    /// Keeps a message, and tells everyone.
    async fn post(&self, author: &User, channel: ChannelId, body: &str) -> Result<Message, Refusal> {
        let body = clean_body(body)?;
        let posted = self.db.post(author, channel, &body).await;
        let message = posted
            .map_err(|e| {
                error!("a message wasn't kept: {e:#}");
                Refusal::ServerError
            })?
            .ok_or(Refusal::NoSuchChannel)?;
        self.tell_everyone(&ToClient::Posted(message.clone()));
        Ok(message)
    }

    /// Has the bot do what a message says, if it's for it.
    fn obey(&self, from: SessionId, message: &Message) {
        if let Some(music) = &self.music {
            music.obey(from, message);
        }
    }

    /// What messages may tell the server to do.
    fn commands(&self) -> Vec<Command> {
        self.music.as_ref().map(Music::commands).unwrap_or_default()
    }
}

impl Server {
    pub async fn new(endpoint: Endpoint, db: Db, options: Options) -> Result<Self> {
        let bot = match &options.bot {
            Some(bot) => Some(db.bot(&bot.name).await?),
            None => None,
        };
        let shared = Arc::new_cyclic(|shared| Shared {
            db,
            auth: Auth::new(options.sign_up_password),
            voice: Voice::default(),
            icon: options.icon,
            music: bot.zip(options.bot).map(|(me, bot)| Music::start(shared.clone(), me, bot.library)),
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
        self.endpoint
            .close(VarInt::from_u32(0), b"the server is shutting down");
        let _ = timeout(QUIT_TIMEOUT, self.endpoint.wait_idle()).await;
    }
}
