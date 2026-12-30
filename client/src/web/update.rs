//! A page is as new as the website had it when it was opened, so there's nothing for the user to
//! update. It may stay open for days, though: every now and then this looks whether the website has
//! a newer one, and loads that once it takes nothing from the user.

use super::web::page;
use koeyo_common::time::{Duration, sleep};
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use tokio::sync::Notify;
use tracing::info;
use web_sys::{Event, Storage};

/// What the website says of the koeyo that it has: beside the page.
const MANIFEST: &str = "build.json";

/// How long after starting it looks first, and then how often.
const FIRST: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(15 * 60);

/// How often it's tried again to load a newer one, while the user would lose something by that.
const AGAIN: Duration = Duration::from_secs(60);

/// Someone who only looks at another tab for a moment comes back to the same page.
const AWAY: Duration = Duration::from_secs(10);

/// What the browser keeps for this tab, until it's closed: where the user was, for the page that
/// comes next, and which build was loaded last because it was newer.
const PLACE: &str = "koeyo/place";
const LOADED: &str = "koeyo/loaded";

thread_local! {
    /// It's to be looked now.
    static NOW: Rc<Notify> = Rc::default();
}

/// This build, as they're numbered: when it was published.
fn build() -> Option<u64> {
    option_env!("KOEYO_BUILD").and_then(|build| build.parse().ok())
}

/// This koeyo, as it's shown: its version, and when it was published, for the version may well be
/// the same.
pub fn version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let published =
        build().and_then(|build| jiff::Timestamp::from_second(i64::try_from(build).ok()?).ok());
    let Some(published) = published else {
        return version.into();
    };
    let here = published.to_zoned_datetime(jiff::tz::TimeZone::system());
    format!("{version}, {}", here.strftime("%B %-d, %-I:%M %p"))
}

/// What the website says of itself.
#[derive(Deserialize)]
struct Manifest {
    build: u64,
}

/// Where the user was, as far as they'd notice if they weren't anymore.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// The text channel that showed.
    pub channel: Option<i64>,
    pub muted: bool,
    pub deafened: bool,
}

/// What the browser keeps for this tab, if it does.
fn kept() -> Option<Storage> {
    page::window().session_storage().ok()?
}

/// Where the user was before this page took the place of an older one. (Only once: when they load it
/// again themselves, it starts as always.)
pub fn place() -> Option<Place> {
    let kept = kept()?;
    let place = kept.get_item(PLACE).ok()??;
    let _ = kept.remove_item(PLACE);
    serde_json::from_str(&place).ok()
}

/// Looks whether there's a newer one, before it's time to.
pub fn look() {
    NOW.with(|now| now.notify_one());
}

/// Sees to it that the page is the newest one. `may_go` says where the user is, if they'd lose
/// nothing just now by the page being loaded anew.
pub fn keep_new(may_go: impl Fn() -> Option<Place> + 'static) {
    // (One that isn't from a website that says so stays what it is.)
    let Some(ours) = build() else { return };
    page::hear(&page::document(), "visibilitychange", |_: Event| {
        if page::document().hidden() {
            look();
        }
    });
    let asked = NOW.with(Rc::clone);
    wasm_bindgen_futures::spawn_local(async move {
        let mut wait = FIRST;
        let mut newer = None;
        loop {
            tokio::select! {
                () = asked.notified() => if page::document().hidden() { sleep(AWAY).await },
                () = sleep(wait) => {}
            }
            if newer.is_none() {
                newer = published().await.filter(|build| *build > ours);
            }
            wait = if newer.is_some() { AGAIN } else { EVERY };
            if let Some(build) = newer
                && let Some(place) = may_go()
                && !load(build, place)
            {
                // It doesn't work with this one, but may with the next.
                (newer, wait) = (None, EVERY);
            }
        }
    });
}

/// The build that the website has.
async fn published() -> Option<u64> {
    let manifest = page::read(MANIFEST).await?;
    let manifest: Manifest = serde_json::from_str(&manifest).ok()?;
    Some(manifest.build)
}

/// Loads what the website has now, which is that build, in place of this page. Returns whether it
/// does: if that was tried before, and this is what came of it, it would go on forever.
fn load(build: u64, place: Place) -> bool {
    let Some(kept) = kept() else { return false };
    let build = build.to_string();
    if kept.get_item(LOADED).ok().flatten().as_ref() == Some(&build) {
        return false;
    }
    let place = serde_json::to_string(&place).expect("that's plain data");
    // (Without a note of it, it isn't tried at all.)
    if kept.set_item(LOADED, &build).is_err() || kept.set_item(PLACE, &place).is_err() {
        return false;
    }
    info!("the website has a newer koeyo: {build}");
    page::window().location().reload().is_ok()
}
