//! Updates. The newest release says which build of koeyo it is, which is signed; that build is
//! fetched and checked against it, and once the user says so, it's installed, and koeyo starts
//! again. It's looked for every now and then, and whenever the user asks. Builds that weren't made
//! to be released (as when trying something out) aren't updated.
//!
//! On Windows, what's fetched is the installer, which closes koeyo and starts the new one. On
//! Linux, it's the AppImage, which takes the place of this one, and starts once this one has
//! closed. A Flatpak can't change itself: its user is shown where the new one is, to install it
//! as they did this one.

use anyhow::{Context, Result, ensure};
use aws_lc_rs::{
    digest::{SHA256, digest},
    signature::{ED25519, UnparsedPublicKey},
};
use serde::Deserialize;
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::sync::Notify;
use tracing::{debug, info};

/// Where updates come from, unless `KOEYO_UPDATES` says otherwise: the newest release's files.
/// (Koeyos from before there were releases look on the website, which sends them there.)
#[cfg(windows)]
const SITE: &str = "https://github.com/ejsch03/koeyo/releases/latest/download/";

/// Linux' come from the newest release that has them, which needn't be the newest of all (that
/// may be Windows' alone, as a Linux release may be Linux' alone): GitHub lists them, newest
/// first.
#[cfg(not(windows))]
const RELEASES: &str = "https://api.github.com/repos/ejsch03/koeyo/releases?per_page=10";
#[cfg(not(windows))]
const DOWNLOADS: &str = "https://github.com/ejsch03/koeyo/releases/download/";

/// Where a Flatpak's user gets a newer one.
#[cfg(not(windows))]
const PAGE: &str = "https://koeyo.rustychads.com/#linux";

/// What of a release is for this system: what it says of its build, signed, and what installs
/// that build.
#[cfg(windows)]
mod names {
    pub const MANIFEST: &str = "update.json";
    pub const SIGNATURE: &str = "update.sig";
    pub const FILE: &str = "koeyo-setup.exe";
}
#[cfg(not(windows))]
mod names {
    pub const MANIFEST: &str = "update-linux.json";
    pub const SIGNATURE: &str = "update-linux.sig";
    pub const FILE: &str = "koeyo-x86_64.AppImage";
}
use names::{FILE, MANIFEST, SIGNATURE};

/// What the release's key signs with. (Its private half never leaves whoever publishes.)
const KEY: [u8; 32] = [
    0xda, 0x48, 0xba, 0x65, 0xa6, 0xbd, 0xd4, 0x93, 0x8c, 0x5a, 0xc3, 0x79, 0x0d, 0x12, 0x24, 0xe3,
    0x51, 0x81, 0x37, 0x63, 0x3b, 0xb0, 0x6e, 0x0a, 0x9b, 0xf6, 0xd9, 0x2e, 0xef, 0xf2, 0x61, 0x6d,
];

/// How long after starting it looks first (at once), and then how often: those who have koeyo
/// open hear of a new one soon.
const FIRST: Duration = Duration::ZERO;
const EVERY: Duration = Duration::from_secs(15 * 60);

/// How long it takes at least once the user asked for it, so that they see that it's done.
const SEEN: Duration = Duration::from_millis(600);

/// How large what's fetched is at most.
const MOST_MANIFEST: usize = 16 << 10;
const MOST_SIGNATURE: usize = 1 << 10;
const MOST_INSTALLER: usize = 256 << 20;
#[cfg(not(windows))]
const MOST_LISTING: usize = 1 << 20;

/// This build, as releases number them: when it was published.
pub fn build() -> Option<u64> {
    option_env!("KOEYO_BUILD").and_then(|build| build.parse().ok())
}

/// This koeyo, as it's shown.
pub fn version() -> String {
    named(env!("CARGO_PKG_VERSION"), build())
}

/// A koeyo as it's shown: its version, and when it was published, for the version may well be
/// the same.
pub fn named(version: &str, build: Option<u64>) -> String {
    let published =
        build.and_then(|build| jiff::Timestamp::from_second(i64::try_from(build).ok()?).ok());
    let Some(published) = published else {
        return version.into();
    };
    let here = published.to_zoned_datetime(jiff::tz::TimeZone::system());
    format!("{version}, {}", here.strftime("%B %-d, %-I:%M %p"))
}

/// What the newest release says of itself.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub build: u64,
    pub version: String,
    /// What installs it: its name there, how large it is, and its SHA-256.
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

/// What the release says, if its key signed it.
fn read(manifest: &[u8], signature: &[u8], key: &[u8]) -> Result<Manifest> {
    let signed = UnparsedPublicKey::new(&ED25519, key).verify(manifest, signature);
    signed
        .ok()
        .context("what the release says of itself isn't signed by its key")?;
    let manifest: Manifest =
        serde_json::from_slice(manifest).context("what the release says of itself")?;
    // Only what's there, by name.
    let name = manifest.file.split('?').next().unwrap_or_default();
    ensure!(
        name == FILE && !manifest.file.contains(['/', '\\', '#']),
        "the update isn't koeyo's {FILE}"
    );
    Ok(manifest)
}

/// Whether that's what the manifest names.
fn is_it(manifest: &Manifest, content: &[u8]) -> bool {
    let hash: String = digest(&SHA256, content)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    content.len() as u64 == manifest.size && hash.eq_ignore_ascii_case(&manifest.sha256)
}

/// How this koeyo takes an update.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Way {
    /// The installer is fetched, and installs it.
    #[cfg(windows)]
    Installer,
    /// The AppImage that this one is, at this path: it's fetched, and put in its place.
    #[cfg(not(windows))]
    AppImage(PathBuf),
    /// The user gets it where they got this one, as with a Flatpak.
    #[cfg(not(windows))]
    ByHand,
}

impl Way {
    /// Whether what installs it is fetched first.
    fn fetches(&self) -> bool {
        match self {
            #[cfg(not(windows))]
            Self::ByHand => false,
            _ => true,
        }
    }
}

/// How this koeyo takes an update, if it does.
#[cfg(windows)]
fn way() -> Option<Way> {
    Some(Way::Installer)
}

/// How this koeyo takes an update, if it does: not if it was installed otherwise, as by a
/// distribution.
#[cfg(not(windows))]
fn way() -> Option<Way> {
    // (The AppImage's runtime says where it is.)
    if let Some(path) = std::env::var_os("APPIMAGE") {
        return Some(Way::AppImage(path.into()));
    }
    std::env::var_os("FLATPAK_ID").map(|_| Way::ByHand)
}

/// A newer build, fetched and checked (unless it's installed by hand).
#[derive(Debug)]
pub struct Ready {
    pub manifest: Manifest,
    way: Way,
    /// Where it was fetched to.
    path: Option<PathBuf>,
}

impl Ready {
    /// Whether the user installs it themselves, which they're shown where.
    pub fn by_hand(&self) -> bool {
        self.path.is_none()
    }

    /// Installs it, without asking anything. Returns whether koeyo is to close for that, after
    /// which the new one starts.
    pub fn install(&self) -> Result<bool> {
        let Some(path) = &self.path else {
            #[cfg(not(windows))]
            std::process::Command::new("xdg-open")
                .arg(PAGE)
                .spawn()
                .context("the browser doesn't start")?;
            return Ok(false);
        };
        // (As it was checked: nothing changed it meanwhile.)
        let content = fs::read(path).context("the update is gone")?;
        ensure!(
            is_it(&self.manifest, &content),
            "the update changed since it was checked"
        );
        match &self.way {
            // The installer closes this koeyo, and starts the new one.
            #[cfg(windows)]
            Way::Installer => {
                std::process::Command::new(path)
                    .args(["/S", "/relaunch"])
                    .spawn()
                    .context("the installer doesn't start")?;
            }
            #[cfg(not(windows))]
            Way::AppImage(appimage) => replace(appimage, &content)?,
            #[cfg(not(windows))]
            Way::ByHand => return Ok(false),
        }
        Ok(true)
    }
}

/// The AppImage that took the place of this one, which starts once this one has closed.
#[cfg(not(windows))]
static INSTALLED: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Puts the new AppImage in the place of this one: beside it, and then over it, so that it's
/// either the one or the other. (This one goes on running as it is.)
#[cfg(not(windows))]
fn replace(appimage: &std::path::Path, content: &[u8]) -> Result<()> {
    use std::{
        io::Write,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
    };
    let name = appimage.file_name().context("the AppImage has no name")?;
    let new = appimage.with_file_name(format!(".{}.new", name.to_string_lossy()));
    let written = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o755)
            .open(&new)?;
        // (Also if it was there, made otherwise.)
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&new, appimage)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&new);
        let folder = appimage.parent().unwrap_or(appimage);
        return Err(e).with_context(|| format!("koeyo can't write to {}", folder.display()));
    }
    let _ = INSTALLED.set(appimage.to_owned());
    Ok(())
}

/// Starts the AppImage that took the place of this one, if one did. (Windows' installer starts
/// the new koeyo itself.)
pub fn start_installed() {
    #[cfg(not(windows))]
    if let Some(appimage) = INSTALLED.get()
        && let Err(e) = std::process::Command::new(appimage).spawn()
    {
        tracing::warn!("the new koeyo doesn't start: {e}");
    }
}

/// What looking for a newer build is at, or what came of it.
#[derive(Debug)]
pub enum State {
    Looking,
    /// There's a newer one, of this version, which is being fetched.
    Fetching(String),
    /// There's none newer than this one.
    Newest,
    Ready(Ready),
    /// Why it isn't known, for the user.
    Failed(String),
}

/// Has a newer build looked for before it's time to.
pub struct Looks(Arc<Notify>);

impl Looks {
    pub fn now(&self) {
        self.0.notify_one();
    }
}

/// Looks for newer builds in the background, and says how that goes. If this koeyo isn't updated,
/// returns why, for the user.
pub fn watch(said: impl Fn(State) + Send + 'static) -> Result<Looks, &'static str> {
    let ours = build().ok_or("This koeyo wasn't made to be released, so it isn't updated.")?;
    let way = way().ok_or("This koeyo is updated the way that it was installed.")?;
    let asked = Arc::new(Notify::new());
    let looks = Looks(asked.clone());
    let site = std::env::var("KOEYO_UPDATES").ok();
    let spawned = std::thread::Builder::new()
        .name("updates".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let Ok(runtime) = runtime else { return };
            runtime.block_on(async {
                let Ok(client) = client() else { return };
                let fetching = |newer: &Manifest| said(State::Fetching(newer.version.clone()));
                let look = async || {
                    let site = match &site {
                        Some(site) => site.clone(),
                        None => newest(&client).await?,
                    };
                    look(&client, &site, ours, &KEY, &way, &fetching).await
                };
                tokio::time::sleep(FIRST).await;
                keep_looking(look, &asked, &said).await;
            });
        });
    match spawned {
        Ok(_) => Ok(looks),
        Err(e) => {
            debug!("no updates: {e}");
            Err("koeyo can't look for updates now.")
        }
    }
}

/// Looks again and again, and whenever it's asked for. Once a newer build is ready, only when
/// it's asked for.
async fn keep_looking(
    look: impl AsyncFn() -> Result<Option<Ready>>,
    asked: &Notify,
    said: &impl Fn(State),
) {
    let mut by_user = false;
    loop {
        said(State::Looking);
        let seen = tokio::time::sleep(if by_user { SEEN } else { Duration::ZERO });
        let (found, ()) = tokio::join!(look(), seen);
        let is_ready = matches!(found, Ok(Some(_)));
        said(match found {
            Ok(Some(ready)) => {
                info!("koeyo {} is ready to install", ready.manifest.version);
                State::Ready(ready)
            }
            Ok(None) => {
                debug!("koeyo is up to date");
                State::Newest
            }
            Err(e) => {
                debug!("no update: {e:#}");
                State::Failed(why(&e))
            }
        });
        by_user = tokio::select! {
            () = asked.notified() => true,
            () = tokio::time::sleep(EVERY), if !is_ready => false,
        };
    }
}

/// Why it couldn't be looked for, for the user.
fn why(e: &anyhow::Error) -> String {
    let network = e.chain().filter_map(|e| e.downcast_ref::<reqwest::Error>());
    match network
        .into_iter()
        .any(|e| e.is_connect() || e.is_timeout())
    {
        true => "koeyo's releases can't be reached. Are you online?".into(),
        false => format!("That didn't work: {e:#}."),
    }
}

/// Where the newest build for this system is.
#[cfg(windows)]
async fn newest(_client: &reqwest::Client) -> Result<String> {
    Ok(SITE.into())
}

/// Where the newest build for this system is: in the newest release that has one.
#[cfg(not(windows))]
async fn newest(client: &reqwest::Client) -> Result<String> {
    let listing = get(client, RELEASES, MOST_LISTING).await?;
    let tag = newest_with(&listing, MANIFEST)?.context("no release has koeyo for Linux")?;
    Ok(format!("{DOWNLOADS}{tag}/"))
}

/// Of the releases that GitHub lists, the newest that has a file of this name. (Of a name that
/// can be part of a link, as GitHub's are.)
#[cfg(not(windows))]
fn newest_with(listing: &[u8], file: &str) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
    }
    let releases: Vec<Release> =
        serde_json::from_slice(listing).context("what GitHub says of the releases")?;
    let found = releases.into_iter().find(|release| {
        !release.draft && !release.prerelease && release.assets.iter().any(|a| a.name == file)
    });
    let Some(found) = found else { return Ok(None) };
    let fits = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    ensure!(
        found.tag_name.chars().all(fits) && !found.tag_name.starts_with('.'),
        "a release is called {:?}",
        found.tag_name
    );
    Ok(Some(found.tag_name))
}

/// HTTPS, with the same cryptography as the rest of koeyo, and the usual authorities.
fn client() -> Result<reqwest::Client> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .user_agent("koeyo")
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(10 * 60))
        .build()?;
    Ok(client)
}

/// Looks once: a newer build, if there is one at `site`, fetched (unless it was already, or it's
/// installed by hand) and checked. Tells `fetching` of it before that takes a while.
async fn look(
    client: &reqwest::Client,
    site: &str,
    ours: u64,
    key: &[u8],
    way: &Way,
    fetching: &impl Fn(&Manifest),
) -> Result<Option<Ready>> {
    // (Past any cache.)
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let manifest = get(client, &format!("{site}{MANIFEST}?t={now}"), MOST_MANIFEST).await?;
    let signature = get(
        client,
        &format!("{site}{SIGNATURE}?t={now}"),
        MOST_SIGNATURE,
    )
    .await?;
    let manifest = read(&manifest, &signature, key)?;
    if manifest.build <= ours {
        return Ok(None);
    }
    if !way.fetches() {
        return Ok(Some(Ready {
            manifest,
            way: way.clone(),
            path: None,
        }));
    }
    let folder = std::env::temp_dir().join("koeyo-update");
    let (stem, extension) = FILE.rsplit_once('.').unwrap_or((FILE, ""));
    let path = folder.join(format!("{stem}-{}.{extension}", manifest.build));
    let fetched = fs::read(&path).is_ok_and(|content| is_it(&manifest, &content));
    if !fetched {
        fetching(&manifest);
        let content = get(client, &format!("{site}{}", manifest.file), MOST_INSTALLER).await?;
        ensure!(
            is_it(&manifest, &content),
            "the update isn't the one that was signed"
        );
        // (Older ones are of no more use.)
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder)?;
        fs::write(&path, &content)?;
    }
    Ok(Some(Ready {
        manifest,
        way: way.clone(),
        path: Some(path),
    }))
}

async fn get(client: &reqwest::Client, url: &str, most: usize) -> Result<Vec<u8>> {
    let mut response = client.get(url).send().await?.error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        ensure!(body.len() <= most, "{url} is too large");
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::{
        rand::SystemRandom,
        signature::{Ed25519KeyPair, KeyPair},
    };

    fn keys() -> Ed25519KeyPair {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }

    fn manifest(file: &str, content: &[u8]) -> Vec<u8> {
        let sha256: String = digest(&SHA256, content)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let size = content.len();
        format!(r#"{{"build": 1766100000, "version": "0.2.0", "file": "{file}", "size": {size}, "sha256": "{sha256}"}}"#)
            .into_bytes()
    }

    /// A way of installing it that fetches it first.
    #[cfg(windows)]
    fn fetching() -> Way {
        Way::Installer
    }
    #[cfg(not(windows))]
    fn fetching() -> Way {
        Way::AppImage(std::env::temp_dir().join("koeyo-test.AppImage"))
    }

    #[test]
    fn only_what_the_key_signed_is_believed() {
        let (keys, other) = (keys(), keys());
        let key = keys.public_key().as_ref();
        let said = manifest(&format!("{FILE}?v=abc"), b"installer");
        let read = read(&said, keys.sign(&said).as_ref(), key).unwrap();
        assert_eq!((read.build, read.version.as_str()), (1766100000, "0.2.0"));
        assert!(
            is_it(&read, b"installer")
                && !is_it(&read, b"installer!")
                && !is_it(&read, b"Installer")
        );
        // Another key, or a word changed.
        assert!(super::read(&said, other.sign(&said).as_ref(), key).is_err());
        let mut changed = said.clone();
        changed[12] ^= 1;
        assert!(super::read(&changed, keys.sign(&said).as_ref(), key).is_err());
        // Nothing but koeyo's, even signed: not another system's either.
        let others = [
            "evil.exe".into(),
            format!("../{FILE}"),
            format!("https://elsewhere/{FILE}"),
            format!("x/{FILE}"),
            match FILE {
                "koeyo-setup.exe" => "koeyo-x86_64.AppImage".into(),
                _ => "koeyo-setup.exe".into(),
            },
        ];
        for file in &others {
            let said = manifest(file, b"installer");
            assert!(
                super::read(&said, keys.sign(&said).as_ref(), key).is_err(),
                "{file}"
            );
        }
    }

    /// A website of three files, over plain HTTP, for as long as the test runs.
    async fn website(files: Vec<(&'static str, Vec<u8>)>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = vec![0; 4096];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let path = request
                    .split(' ')
                    .nth(1)
                    .unwrap_or("")
                    .trim_start_matches('/');
                let path = path.split('?').next().unwrap_or("");
                let found = files.iter().find(|(name, _)| *name == path);
                let (status, body) = found.map_or(("404 Not Found", &[][..]), |(_, body)| {
                    ("200 OK", &body[..])
                });
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body).await;
            }
        });
        format!("http://{address}/")
    }

    #[tokio::test]
    async fn a_newer_build_is_fetched_and_checked() {
        let keys = keys();
        let key = keys.public_key().as_ref().to_vec();
        let installer = b"a newer koeyo".to_vec();
        let said = manifest(&format!("{FILE}?v=abc"), &installer).to_vec();
        let signature = keys.sign(&said).as_ref().to_vec();
        let client = client().unwrap();
        let site = website(vec![
            (MANIFEST, said.clone()),
            (SIGNATURE, signature.clone()),
            (FILE, installer.clone()),
        ])
        .await;
        // Newer than this one: fetched, where it stays, as it was signed.
        let way = fetching();
        let told = std::cell::Cell::new(0);
        let tell = |newer: &Manifest| {
            assert_eq!(newer.version, "0.2.0");
            told.set(told.get() + 1);
        };
        let ready = look(&client, &site, 1, &key, &way, &tell).await;
        let ready = ready.unwrap().unwrap();
        let path = ready.path.clone().unwrap();
        assert_eq!(fs::read(&path).unwrap(), installer);
        assert!(!ready.by_hand());
        // Looked for again, it's still there: it isn't fetched twice.
        let again = look(&client, &site, 1, &key, &way, &tell).await;
        assert_eq!(again.unwrap().unwrap().path.as_ref(), Some(&path));
        assert_eq!(told.get(), 1);
        // Not newer: nothing to do.
        let none = look(&client, &site, 1766100000, &key, &way, &tell).await;
        assert!(none.unwrap().is_none());
        assert_eq!(told.get(), 1);
        fs::remove_file(&path).unwrap();
        // Another installer than the one that was signed isn't taken.
        let site = website(vec![
            (MANIFEST, said),
            (SIGNATURE, signature),
            (FILE, b"something else".to_vec()),
        ])
        .await;
        assert!(look(&client, &site, 1, &key, &way, &tell).await.is_err());
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn the_user_asks_for_newer_builds() {
        let newer = || Ready {
            manifest: read_unsigned(&manifest(FILE, b"a newer koeyo")),
            way: fetching(),
            path: None,
        };
        // What's found, one after the other.
        let found = std::cell::RefCell::new(vec![
            Ok(Some(newer())),
            Ok(Some(newer())),
            Err(anyhow::anyhow!("the moon is in the way")),
            Ok(None),
        ]);
        let look = async || found.borrow_mut().pop().expect("nobody asked");
        let (states, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let said = |state: State| {
            let _ = states.send(match state {
                State::Looking => "looking".to_owned(),
                State::Fetching(_) => "fetching".into(),
                State::Newest => "newest".into(),
                State::Ready(ready) => ready.manifest.version,
                State::Failed(why) => why,
            });
        };
        let looks = Looks(Arc::new(Notify::new()));
        let asks = async {
            let expected = [
                "newest",
                "That didn't work: the moon is in the way.",
                "0.2.0",
                // Also once there is one: there may be a newer one yet.
                "0.2.0",
            ];
            for (i, expected) in expected.into_iter().enumerate() {
                let since = std::time::Instant::now();
                assert_eq!(heard.recv().await.unwrap(), "looking");
                assert_eq!(heard.recv().await.unwrap(), expected);
                // By itself, it takes no longer than it does.
                assert_eq!(since.elapsed() > SEEN / 2, i > 0);
                // Nothing more until it's asked for.
                let more = tokio::time::timeout(Duration::from_millis(50), heard.recv());
                assert!(more.await.is_err());
                if i < 3 {
                    looks.now();
                }
            }
        };
        tokio::select! {
            () = keep_looking(look, &looks.0, &said) => unreachable!(),
            () = asks => {}
        }
    }

    fn read_unsigned(manifest: &[u8]) -> Manifest {
        serde_json::from_slice(manifest).unwrap()
    }

    #[tokio::test]
    async fn the_user_is_told_when_they_are_not_online() {
        // (Nobody listens there anymore.)
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://{}/", listener.local_addr().unwrap());
        drop(listener);
        let client = client().unwrap();
        let e = look(&client, &site, 1, &KEY, &fetching(), &|_| ()).await;
        assert!(why(&e.unwrap_err()).contains("Are you online?"));
        // There, but without a release.
        let site = website(vec![]).await;
        let e = look(&client, &site, 1, &KEY, &fetching(), &|_| ()).await;
        let why = why(&e.unwrap_err());
        assert!(why.contains("404") && !why.contains("online"), "{why}");
    }

    /// A Flatpak's user is only told: nothing is fetched.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_flatpak_is_updated_by_hand() {
        let keys = keys();
        let key = keys.public_key().as_ref().to_vec();
        let said = manifest(FILE, b"a newer koeyo").to_vec();
        let signature = keys.sign(&said).as_ref().to_vec();
        // (Without the AppImage itself.)
        let site = website(vec![(MANIFEST, said), (SIGNATURE, signature)]).await;
        let client = client().unwrap();
        let ready = look(&client, &site, 1, &key, &Way::ByHand, &|_| ());
        let ready = ready.await.unwrap().unwrap();
        assert!(ready.by_hand());
        assert_eq!(ready.manifest.build, 1766100000);
    }

    /// The new AppImage takes the place of the old one, which goes on as it is.
    #[cfg(not(windows))]
    #[test]
    fn an_appimage_is_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("koeyo-replaced-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let appimage = folder.join("koeyo.AppImage");
        fs::write(&appimage, b"the old one").unwrap();
        let old = fs::File::open(&appimage).unwrap();
        replace(&appimage, b"the new one").unwrap();
        assert_eq!(fs::read(&appimage).unwrap(), b"the new one");
        let mode = fs::metadata(&appimage).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        // What runs still reads what it was.
        let mut was = String::new();
        std::io::Read::read_to_string(&mut &old, &mut was).unwrap();
        assert_eq!(was, "the old one");
        assert_eq!(INSTALLED.get(), Some(&appimage));
        // Nothing's left beside it.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }

    /// Where it can't be written, it's said so, and nothing's changed.
    #[cfg(not(windows))]
    #[test]
    fn an_appimage_where_nobody_writes_stays() {
        let appimage = std::path::Path::new("/proc/koeyo.AppImage");
        let e = replace(appimage, b"the new one").unwrap_err();
        assert!(format!("{e:#}").contains("can't write to /proc"), "{e:#}");
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_takes_the_newest_release_that_has_its_build() {
        let listing = br#"[
            {"tag_name": "v0.3.0", "draft": true, "prerelease": false, "assets": [{"name": "update-linux.json"}]},
            {"tag_name": "v0.2.9", "draft": false, "prerelease": false, "assets": [{"name": "update.json"}]},
            {"tag_name": "v0.2.8", "draft": false, "prerelease": true, "assets": [{"name": "update-linux.json"}]},
            {"tag_name": "v0.2.7", "draft": false, "prerelease": false, "assets": [{"name": "update.json"}, {"name": "update-linux.json"}]},
            {"tag_name": "v0.2.6", "draft": false, "prerelease": false, "assets": [{"name": "update-linux.json"}]}
        ]"#;
        let newest = newest_with(listing, MANIFEST).unwrap();
        assert_eq!(newest.as_deref(), Some("v0.2.7"));
        assert_eq!(newest_with(b"[]", MANIFEST).unwrap(), None);
        // Nothing that would lead elsewhere.
        for tag in ["../x", "v1/../../y", "v1?z", ".."] {
            let listing = format!(
                r#"[{{"tag_name": "{tag}", "assets": [{{"name": "update-linux.json"}}]}}]"#
            );
            assert!(newest_with(listing.as_bytes(), MANIFEST).is_err(), "{tag}");
        }
        assert!(newest_with(b"{\"message\": \"rate limited\"}", MANIFEST).is_err());
    }

    /// What `website/publish.sh --dry-run` (or `publish-linux.sh`'s) left: signed so that clients
    /// believe it.
    #[test]
    #[ignore = "after website/publish.sh --dry-run, or website/publish-linux.sh --dry-run"]
    fn what_was_published_is_believed() {
        let out = if cfg!(windows) {
            "website"
        } else {
            "website-linux"
        };
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .join(out);
        let said = fs::read(out.join(MANIFEST)).unwrap();
        let read = read(&said, &fs::read(out.join(SIGNATURE)).unwrap(), &KEY).unwrap();
        assert!(is_it(&read, &fs::read(out.join(FILE)).unwrap()));
        println!("{read:?}");
    }

    #[test]
    fn builds_are_named_by_when_they_were_published() {
        assert_eq!(named("0.1.0", None), "0.1.0");
        // (When, depends on where.)
        let named = named("0.1.0", Some(1797639584));
        assert!(
            named.starts_with("0.1.0, December 1") && named.ends_with('M'),
            "{named}"
        );
    }

    #[test]
    fn the_website_key_is_a_key() {
        assert!(
            UnparsedPublicKey::new(&ED25519, &KEY)
                .verify(b"x", &[0; 64])
                .is_err()
        );
        assert_eq!(
            build(),
            option_env!("KOEYO_BUILD").and_then(|b| b.parse().ok())
        );
    }
}
