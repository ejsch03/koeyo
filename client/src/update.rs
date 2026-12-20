//! Updates. The newest release says which build of koeyo it is, which is signed; that build's
//! installer is fetched and checked against it, and once the user says so, it installs, and koeyo
//! starts again. Builds that weren't made to be released (as when trying something out) aren't
//! updated.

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
use tracing::{debug, info};

/// Where updates come from, unless `KOEYO_UPDATES` says otherwise: the newest release's files.
/// (Koeyos from before there were releases look on the website, which sends them there.)
const SITE: &str = "https://github.com/ejsch03/koeyo/releases/latest/download/";

/// What the release's key signs with. (Its private half never leaves whoever publishes.)
const KEY: [u8; 32] = [
    0xda, 0x48, 0xba, 0x65, 0xa6, 0xbd, 0xd4, 0x93, 0x8c, 0x5a, 0xc3, 0x79, 0x0d, 0x12, 0x24, 0xe3,
    0x51, 0x81, 0x37, 0x63, 0x3b, 0xb0, 0x6e, 0x0a, 0x9b, 0xf6, 0xd9, 0x2e, 0xef, 0xf2, 0x61, 0x6d,
];

/// How long after starting it looks first, and then how often.
const FIRST: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// How large what's fetched is at most.
const MOST_MANIFEST: usize = 16 << 10;
const MOST_SIGNATURE: usize = 1 << 10;
const MOST_INSTALLER: usize = 256 << 20;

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
    /// The installer: its name there, how large it is, and its SHA-256.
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
    // Only an installer that's there, by name.
    let name = manifest.file.split('?').next().unwrap_or_default();
    ensure!(
        name == "koeyo-setup.exe" && !manifest.file.contains(['/', '\\', '#']),
        "the update isn't koeyo's installer"
    );
    Ok(manifest)
}

/// Whether that's the installer the manifest names.
fn is_it(manifest: &Manifest, content: &[u8]) -> bool {
    let hash: String = digest(&SHA256, content)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    content.len() as u64 == manifest.size && hash.eq_ignore_ascii_case(&manifest.sha256)
}

/// A newer build's installer, fetched and checked.
#[derive(Debug)]
pub struct Ready {
    pub manifest: Manifest,
    path: PathBuf,
}

impl Ready {
    /// Installs it, without asking anything; the installer closes this koeyo, and starts the
    /// new one.
    pub fn install(&self) -> Result<()> {
        // (As it was checked: nothing changed it meanwhile.)
        let content = fs::read(&self.path).context("the installer is gone")?;
        ensure!(
            is_it(&self.manifest, &content),
            "the installer changed since it was checked"
        );
        std::process::Command::new(&self.path)
            .args(["/S", "/relaunch"])
            .spawn()
            .context("the installer doesn't start")?;
        Ok(())
    }
}

/// Looks for a newer build in the background, and says once its installer is ready.
pub fn watch(ready: impl Fn(Ready) + Send + 'static) {
    let Some(ours) = build() else {
        return debug!("this build isn't updated");
    };
    let site = std::env::var("KOEYO_UPDATES").unwrap_or_else(|_| SITE.into());
    let spawned = std::thread::Builder::new()
        .name("updates".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let Ok(runtime) = runtime else { return };
            runtime.block_on(async {
                let Ok(client) = client() else { return };
                tokio::time::sleep(FIRST).await;
                loop {
                    match look(&client, &site, ours, &KEY).await {
                        Ok(Some(found)) => {
                            info!("koeyo {} is ready to install", found.manifest.version);
                            return ready(found);
                        }
                        Ok(None) => debug!("koeyo is up to date"),
                        Err(e) => debug!("no update: {e:#}"),
                    }
                    tokio::time::sleep(EVERY).await;
                }
            });
        });
    if let Err(e) = spawned {
        debug!("no updates: {e}");
    }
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
        .timeout(Duration::from_secs(10 * 60))
        .build()?;
    Ok(client)
}

/// Looks once: a newer build's installer, if there is one, fetched (unless it was already) and
/// checked.
async fn look(
    client: &reqwest::Client,
    site: &str,
    ours: u64,
    key: &[u8],
) -> Result<Option<Ready>> {
    // (Past any cache.)
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let manifest = get(client, &format!("{site}update.json?t={now}"), MOST_MANIFEST).await?;
    let signature = get(client, &format!("{site}update.sig?t={now}"), MOST_SIGNATURE).await?;
    let manifest = read(&manifest, &signature, key)?;
    if manifest.build <= ours {
        return Ok(None);
    }
    let folder = std::env::temp_dir().join("koeyo-update");
    let path = folder.join(format!("koeyo-setup-{}.exe", manifest.build));
    let fetched = fs::read(&path).is_ok_and(|content| is_it(&manifest, &content));
    if !fetched {
        let content = get(client, &format!("{site}{}", manifest.file), MOST_INSTALLER).await?;
        ensure!(
            is_it(&manifest, &content),
            "the installer isn't the one that was signed"
        );
        // (Older ones are of no more use.)
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder)?;
        fs::write(&path, &content)?;
    }
    Ok(Some(Ready { manifest, path }))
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

    #[test]
    fn only_what_the_key_signed_is_believed() {
        let (keys, other) = (keys(), keys());
        let key = keys.public_key().as_ref();
        let said = manifest("koeyo-setup.exe?v=abc", b"installer");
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
        // Nothing but koeyo's installer, even signed.
        for file in [
            "evil.exe",
            "../koeyo-setup.exe",
            "https://elsewhere/koeyo-setup.exe",
            "x/koeyo-setup.exe",
        ] {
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
    async fn a_newer_installer_is_fetched_and_checked() {
        let keys = keys();
        let key = keys.public_key().as_ref().to_vec();
        let installer = b"a newer koeyo".to_vec();
        let said = manifest("koeyo-setup.exe?v=abc", &installer).to_vec();
        let signature = keys.sign(&said).as_ref().to_vec();
        let client = client().unwrap();
        let site = website(vec![
            ("update.json", said.clone()),
            ("update.sig", signature.clone()),
            ("koeyo-setup.exe", installer.clone()),
        ])
        .await;
        // Newer than this one: fetched, where it stays, as it was signed.
        let ready = look(&client, &site, 1, &key).await.unwrap().unwrap();
        assert_eq!(fs::read(&ready.path).unwrap(), installer);
        // Not newer: nothing to do.
        assert!(
            look(&client, &site, 1766100000, &key)
                .await
                .unwrap()
                .is_none()
        );
        fs::remove_file(&ready.path).unwrap();
        // Another installer than the one that was signed isn't taken.
        let site = website(vec![
            ("update.json", said),
            ("update.sig", signature),
            ("koeyo-setup.exe", b"something else".to_vec()),
        ])
        .await;
        assert!(look(&client, &site, 1, &key).await.is_err());
        assert!(!ready.path.exists());
    }

    /// What `website/publish.sh --dry-run` left: signed so that clients believe it.
    #[test]
    #[ignore = "after website/publish.sh --dry-run"]
    fn what_was_published_is_believed() {
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/website");
        let said = fs::read(out.join("update.json")).unwrap();
        let read = read(&said, &fs::read(out.join("update.sig")).unwrap(), &KEY).unwrap();
        assert!(is_it(
            &read,
            &fs::read(out.join("koeyo-setup.exe")).unwrap()
        ));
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
