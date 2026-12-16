//! The koeyo server: who's who, and who says what. `main` runs it; the tests do too.

mod auth;
mod db;
mod session;
mod stream;
mod voice;

pub use db::Db;

use auth::Auth;
use bytes::Bytes;
use koeyo_common::{proto::ToClient, wire};
use quinn::{Endpoint, VarInt};
use std::{sync::Arc, time::Duration};
use tokio::{sync::broadcast, time::timeout};
use tracing::debug;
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

/// What all sessions have in common.
struct Shared {
    db: Db,
    auth: Auth,
    voice: Voice,
    /// What goes to everyone who's logged in, encoded once for all of them.
    live: broadcast::Sender<Bytes>,
}

impl Shared {
    fn tell_everyone(&self, message: &ToClient) {
        // It's fine if nobody's there.
        let _ = self.live.send(wire::encode(message));
    }
}

impl Server {
    /// Accounts can only be made with `sign_up_password`, and not at all if there's none.
    pub fn new(endpoint: Endpoint, db: Db, sign_up_password: Option<String>) -> Self {
        let shared = Arc::new(Shared {
            db,
            auth: Auth::new(sign_up_password),
            voice: Voice::default(),
            live: broadcast::Sender::new(BACKLOG),
        });
        Self { endpoint, shared }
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
