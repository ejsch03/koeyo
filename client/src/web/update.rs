//! A page is as new as the website had it when it was opened. It may stay open for days, so every
//! now and then this looks whether the website has a newer one, which only takes a reload.

use super::web::page;
use anyhow::Result;
use koeyo_common::time::{Duration, sleep};
use serde::Deserialize;
use std::rc::Rc;
use tokio::sync::Notify;

/// What the website says of the koeyo that it has: beside the page.
const MANIFEST: &str = "build.json";

/// How long after starting it looks first, and then how often.
const FIRST: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(15 * 60);

/// This build, as they're numbered: when it was published.
fn build() -> Option<u64> {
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

/// What the website says of itself.
#[derive(Clone, Debug, Deserialize)]
pub struct Manifest {
    pub build: u64,
    pub version: String,
}

/// A newer one.
#[derive(Debug)]
pub struct Ready {
    pub manifest: Manifest,
}

impl Ready {
    /// It's never up to the user.
    pub const fn by_hand(&self) -> bool {
        false
    }

    /// Opens it, in place of this one. Returns whether that's all there's to do.
    pub fn install(&self) -> Result<bool> {
        let _ = page::window().location().reload();
        Ok(false)
    }
}

/// What looking for a newer one is at, or what came of it.
#[derive(Debug)]
pub enum State {
    Looking,
    /// (That takes no time here.)
    #[expect(dead_code)]
    Fetching(String),
    Newest,
    Ready(Ready),
    /// Why it isn't known, for the user.
    Failed(String),
}

/// Has a newer one looked for before it's time to.
pub struct Looks(Rc<Notify>);

impl Looks {
    pub fn now(&self) {
        self.0.notify_one();
    }
}

/// Looks for newer ones, and says how that goes. If this one isn't from a website that says so,
/// returns why, for the user.
pub fn watch(said: impl Fn(State) + 'static) -> Result<Looks, &'static str> {
    let ours = build().ok_or("This koeyo wasn't made to be released, so it isn't updated.")?;
    let asked = Rc::new(Notify::new());
    let looks = Looks(asked.clone());
    wasm_bindgen_futures::spawn_local(async move {
        let mut wait = FIRST;
        loop {
            let is_asked = tokio::select! {
                () = asked.notified() => true,
                () = sleep(wait) => false,
            };
            wait = EVERY;
            if is_asked {
                said(State::Looking);
            }
            let manifest = page::read(MANIFEST).await;
            let manifest = manifest.and_then(|text| serde_json::from_str::<Manifest>(&text).ok());
            match manifest {
                Some(manifest) if manifest.build > ours => said(State::Ready(Ready { manifest })),
                Some(_) if is_asked => said(State::Newest),
                None if is_asked => said(State::Failed("The website doesn't answer.".into())),
                _ => {}
            }
        }
    });
    Ok(looks)
}
