//! Giving the bot what it plays music with: a Spotify account, which someone logs in to on
//! Spotify's own page (koeyo never sees the password), and an app from Spotify's developer
//! dashboard, to search with. Both are kept in the server's data folder, and nowhere else.

use super::{
    spotify::{CONNECT_FOR, Spotify},
    web::{App, Web, json},
};
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use koeyo_common::proto::{MusicSetup, SPOTIFY_PAGES, SPOTIFY_RETURNS};
use librespot_core::{
    Session, SessionConfig, authentication::Credentials, cache::Cache, error::ErrorKind,
};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::{sleep, timeout},
};

/// What has the server try an account and quit, instead of serving anyone.
pub const TRY: &str = "--try-spotify";

/// How that ends, if the account works. (librespot itself quits with 1 when it's not Premium.)
const WORKS: i32 = 0;
const NOT_PREMIUM: i32 = 1;
const UNKNOWN: i32 = 2;
const NOT_LET_IN: i32 = 3;

/// How long trying may take, with connecting.
const TRY_FOR: Duration = Duration::from_secs(45);

/// How long Spotify has to tell what kind of account it is.
const KIND_FOR: Duration = Duration::from_secs(8);

/// What may be done with the account: play music.
const SCOPE: &str = "streaming";

const CREDENTIALS: &str = "credentials.json";
const APP: &str = "app.json";

/// The longest id or secret that an app may have. (They have 32.)
const MAX_KEY: usize = 128;

/// What's known of the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Account {
    Missing,
    /// There's one, which wasn't used yet since the server started.
    Untried,
    Works,
    /// Spotify doesn't take it (anymore), or it isn't Premium (anymore).
    Refused,
}

/// Why an account didn't work.
pub enum Failed {
    Refused(String),
    /// It may work another time.
    Unknown(String),
}

impl Failed {
    fn why(self) -> String {
        match self {
            Self::Refused(why) | Self::Unknown(why) => why,
        }
    }
}

/// Someone who is logging in to Spotify for the bot.
pub struct LogIn {
    /// What shows that whoever asks for the account is who sent them to the page.
    verifier: String,
}

impl LogIn {
    /// Returns the page where they do that, too.
    pub fn begin() -> (Self, String) {
        let random = || URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let (verifier, state) = (random(), random());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let client = SessionConfig::default().client_id;
        let asked = [
            ("client_id", client.as_str()),
            ("response_type", "code"),
            ("redirect_uri", SPOTIFY_RETURNS),
            ("scope", SCOPE),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge),
            ("state", &state),
        ];
        let asked = asked.map(|(name, value)| format!("{name}={}", super::web::url_encode(value)));
        (
            Self { verifier },
            format!("{SPOTIFY_PAGES}{}", asked.join("&")),
        )
    }

    /// What librespot logs in with, for the code that the page gave.
    async fn token(self, code: &str) -> Result<String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        let client = SessionConfig::default().client_id;
        let asked = [
            ("grant_type", "authorization_code"),
            ("client_id", &client),
            ("redirect_uri", SPOTIFY_RETURNS),
            ("code", code),
            ("code_verifier", &self.verifier),
        ];
        let answer = http
            .post("https://accounts.spotify.com/api/token")
            .form(&asked)
            .send()
            .await?;
        let answer = json(answer.error_for_status()?).await?;
        Ok(answer["access_token"]
            .as_str()
            .context("there's no token")?
            .to_owned())
    }
}

impl Spotify {
    /// What there is to play music with.
    pub fn has(&self) -> MusicSetup {
        MusicSetup {
            account: matches!(
                *self.0.account.read().unwrap(),
                Account::Untried | Account::Works
            ),
            app: self.0.web.read().unwrap().is_some(),
        }
    }

    /// Tells those who want to know if that changed.
    pub(super) fn look(&self) {
        let has = self.has();
        self.0
            .has
            .send_if_modified(|told| std::mem::replace(told, has) != has);
    }

    pub(super) fn set_account(&self, account: Account) {
        *self.0.account.write().unwrap() = account;
        self.look();
    }

    /// Uses the account that someone logged in to from now on, if it works. What's wrong, if not.
    pub async fn log_in(&self, login: LogIn, code: &str) -> Result<(), String> {
        let _turn = self.0.changing.lock().await;
        let token = login.token(code).await.map_err(|e| {
            tracing::warn!("can't log the bot in to Spotify: {e:#}");
            "Spotify didn't confirm that you logged in. Try again."
        })?;
        // What worked so far goes on until this does.
        let new = self.0.folder.join("new");
        let failed = |e: io::Error| {
            tracing::error!("can't keep the bot's Spotify account: {e}");
            String::from(
                "The server can't keep the account: there's something wrong with its data folder.",
            )
        };
        let _ = fs::remove_dir_all(&new);
        fs::create_dir(&new)
            .and_then(|()| keep_private(&new, 0o700))
            .map_err(failed)?;
        let tried = self
            .try_account(&new, Some(&token))
            .await
            .map_err(Failed::why);
        let kept = match tried {
            Ok(()) => {
                let mut session = self.0.session.lock().await;
                let (from, to) = (new.join(CREDENTIALS), self.0.folder.join(CREDENTIALS));
                let kept = keep_private(&from, 0o600)
                    .and_then(|()| fs::rename(from, to))
                    .map_err(failed);
                if kept.is_ok() {
                    if let Some(old) = session.take() {
                        old.shutdown();
                    }
                    self.0.dry.store(0, Ordering::Relaxed);
                    self.set_account(Account::Works);
                }
                kept
            }
            Err(why) => Err(why),
        };
        let _ = fs::remove_dir_all(&new);
        kept
    }

    /// Searches with another app from now on, if Spotify knows it. What's wrong, if not.
    pub async fn set_app(&self, id: &str, secret: &str) -> Result<(), String> {
        let _turn = self.0.changing.lock().await;
        let (id, secret) = (id.trim(), secret.trim());
        let fine = |key: &str| {
            (1..=MAX_KEY).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric())
        };
        if !fine(id) || !fine(secret) {
            return Err("That isn't an app's ID and secret: they're letters and digits.".into());
        }
        let app = App {
            client_id: id.into(),
            client_secret: secret.into(),
        };
        let web = Web::new(app).map_err(|e| e.to_string())?;
        web.check().await.map_err(|sorry| sorry.0)?;
        let path = self.0.folder.join(APP);
        let kept = serde_json::to_vec(web.app())
            .map_err(io::Error::from)
            .and_then(|app| {
                let new = path.with_extension("new");
                fs::write(&new, "")?;
                keep_private(&new, 0o600)?;
                fs::write(&new, app)?;
                fs::rename(new, &path)
            });
        kept.map_err(|e| {
            tracing::error!("can't keep the bot's Spotify app: {e}");
            "The server can't keep the app: there's something wrong with its data folder."
        })?;
        *self.0.web.write().unwrap() = Some(Arc::new(web));
        self.look();
        Ok(())
    }

    /// Forgets the account and the app.
    pub async fn forget(&self) -> Result<(), String> {
        let _turn = self.0.changing.lock().await;
        if let Some(session) = self.0.session.lock().await.take() {
            session.shutdown();
        }
        for name in [CREDENTIALS, APP] {
            match fs::remove_file(self.0.folder.join(name)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    tracing::error!("can't forget {name}: {e}");
                    return Err("The server can't remove it from its data folder.".into());
                }
                _ => {}
            }
        }
        *self.0.web.write().unwrap() = None;
        self.set_account(Account::Missing);
        Ok(())
    }

    /// Whether the account in a folder works, or the one that a token is for, which is kept there
    /// then. That's found out by another process: librespot ends its own if the account isn't
    /// Premium, and everyone would be thrown out.
    pub(super) async fn try_account(
        &self,
        folder: &Path,
        token: Option<&str>,
    ) -> Result<(), Failed> {
        let Some(program) = &self.0.program else {
            return match try_here(folder, token).await {
                WORKS => Ok(()),
                code => Err(failure(Some(code))),
            };
        };
        let unknown =
            |e: io::Error| Failed::Unknown(format!("The server can't try the account: {e}."));
        let mut trying = Command::new(program)
            .arg(TRY)
            .arg(folder)
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(unknown)?;
        let mut stdin = trying.stdin.take().expect("it's piped");
        stdin
            .write_all(token.unwrap_or_default().as_bytes())
            .await
            .map_err(unknown)?;
        drop(stdin);
        match timeout(TRY_FOR, trying.wait()).await {
            Ok(ended) => match ended.map_err(unknown)?.code() {
                Some(WORKS) => Ok(()),
                code => Err(failure(code)),
            },
            Err(_) => Err(failure(None)),
        }
    }
}

fn failure(code: Option<i32>) -> Failed {
    match code {
        Some(NOT_PREMIUM) => {
            Failed::Refused("That account has no Spotify Premium, which the bot needs.".into())
        }
        Some(NOT_LET_IN) => {
            Failed::Refused("Spotify didn't let the bot in with that account.".into())
        }
        _ => Failed::Unknown("Spotify doesn't answer. Try again in a minute.".into()),
    }
}

/// What the server does instead of serving, if it's called with [`TRY`] and a folder: tries the
/// account that the token it reads is for and keeps it there, or the one that's kept there. Returns
/// what to quit with.
pub async fn try_spotify(folder: PathBuf) -> i32 {
    let mut token = String::new();
    if tokio::io::stdin().read_to_string(&mut token).await.is_err() {
        return UNKNOWN;
    }
    super::spotify::choose_cryptography();
    try_here(
        &folder,
        Some(token.trim()).filter(|token| !token.is_empty()),
    )
    .await
}

async fn try_here(folder: &Path, token: Option<&str>) -> i32 {
    let Ok(cache) = Cache::new(Some(folder), None, None, None) else {
        return UNKNOWN;
    };
    let credentials = match token {
        Some(token) => Some(Credentials::with_access_token(token)),
        None => cache.credentials(),
    };
    let Some(credentials) = credentials else {
        return NOT_LET_IN;
    };
    let session = Session::new(SessionConfig::default(), Some(cache));
    let ended = match timeout(CONNECT_FOR, session.connect(credentials, true)).await {
        Ok(Ok(())) => {
            // It tells soon after. (If it doesn't, the account is taken for one that works.)
            let told = async {
                while session.get_user_attribute("type").is_none() {
                    sleep(Duration::from_millis(50)).await;
                }
            };
            let _ = timeout(KIND_FOR, told).await;
            WORKS
        }
        Ok(Err(e)) if e.kind == ErrorKind::PermissionDenied => {
            match e.to_string().contains("Premium") {
                true => NOT_PREMIUM,
                false => NOT_LET_IN,
            }
        }
        Ok(Err(e)) => {
            tracing::warn!("can't try the Spotify account: {e}");
            UNKNOWN
        }
        Err(_) => UNKNOWN,
    };
    session.shutdown();
    ended
}

/// Lets nobody else read it. (On Windows, it's as private as the folder it's in.)
fn keep_private(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode))?;
    let _ = (path, mode);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_spotifys_and_differ() {
        let (login, page) = LogIn::begin();
        assert!(page.starts_with("https://accounts.spotify.com/authorize?client_id="));
        assert!(page.contains("&redirect_uri=http%3A%2F%2F127.0.0.1%3A8898%2Flogin&"));
        assert!(
            !page.contains(&login.verifier),
            "only what it's checked with goes there"
        );
        assert!((43..=128).contains(&login.verifier.len()));
        assert_ne!(page, LogIn::begin().1);
    }

    #[tokio::test]
    async fn it_starts_without_anything_and_forgets_all() {
        let folder = std::env::temp_dir().join(format!("koeyo-setup-{}", rand::random::<u64>()));
        let spotify = Spotify::new(&folder, None, None).unwrap();
        assert_eq!(spotify.has(), MusicSetup::default());
        assert!(spotify.session().await.is_err());
        // (Nothing is asked of Spotify for these.)
        assert!(spotify.set_app("", "x").await.is_err());
        assert!(spotify.set_app("an id", "../secret").await.is_err());
        fs::write(
            folder.join(APP),
            r#"{"client_id": "a", "client_secret": "b"}"#,
        )
        .unwrap();
        fs::write(
            folder.join(CREDENTIALS),
            r#"{"username": "u", "auth_type": 1, "auth_data": "cw=="}"#,
        )
        .unwrap();
        let spotify = Spotify::new(&folder, None, None).unwrap();
        assert_eq!(
            spotify.has(),
            MusicSetup {
                account: true,
                app: true
            }
        );
        let mut told = spotify.0.has.subscribe();
        spotify.forget().await.unwrap();
        assert!(told.has_changed().unwrap());
        assert_eq!(*told.borrow_and_update(), MusicSetup::default());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        fs::remove_dir(&folder).unwrap();
    }
}
