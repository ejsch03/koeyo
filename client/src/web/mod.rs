//! koeyo in a browser: what everywhere else is up to the system, the browser does here. The rest
//! of koeyo is the same, and doesn't know.
//!
//! The same program runs three times. On the page, it's the window, and all that the user does. In
//! a worker of its own, it's the connection to the server, with the sound of others and what they
//! share: that has to go on in time, whatever the window does (see [`net::start`]). And in another
//! one, it makes pictures as large as they show, and gives code its colors, which may take a while
//! (see [`helper`]).
//!
//! What's not in Rust is only what a browser starts with: `index.html`, and next to it a few lines
//! for what can't be anything else, as the part that hands samples to the speakers.

pub mod back;
mod console;
pub mod fonts;
pub mod helper;
pub mod hold;
pub mod insets;
pub mod kept;
pub mod links;
pub mod page;
pub mod platform;
mod pointer;
pub mod sound;
pub mod title;
mod typing;
pub mod workers;

pub use typing::copy;

use crate::{AppWindow, Emoji, app, net, settings, tray};
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use tracing::error;
use wasm_bindgen::JsCast;
use web_sys::DedicatedWorkerGlobalScope;

pub fn main() {
    console::start();
    match js_sys::global().dyn_into::<DedicatedWorkerGlobalScope>() {
        Ok(worker) => match worker.name().as_str() {
            net::start::NAME => net::start::work(),
            helper::NAME => helper::work(),
            name => error!("nobody knows what {name} is to do"),
        },
        Err(_) => {
            if let Err(e) = open() {
                error!("koeyo can't start: {e:#}");
                page::fail(&format!("{e:#}"));
            }
        }
    }
}

/// Has the emoji ready that there are to choose from: a few at a time, so that nothing waits.
fn ready_emoji(window: &AppWindow) {
    /// How long that may take at once, and how long all else goes on in between, in milliseconds.
    const AT_ONCE: f64 = 6.0;
    const BETWEEN: i32 = 24;
    let emoji = window.global::<Emoji>();
    let texts = |model: ModelRc<SharedString>| model.iter().map(String::from).collect::<String>();
    fonts::see(&texts(emoji.get_favorites()));
    fn go_on(all: String, from: usize) {
        let left = fonts::prepare(&all[from..], AT_ONCE).len();
        let from = all.len() - left;
        match left {
            0 => fonts::see(&all),
            _ => drop(page::after(BETWEEN, move || go_on(all, from))),
        }
    }
    let all = texts(emoji.get_all());
    page::after(1000, move || go_on(all, 0));
}

/// What the window's own texts have in them that koeyo's own font doesn't.
const WRITTEN: &str = "♪";

/// Shows the window, which is there for as long as the page is.
fn open() -> anyhow::Result<()> {
    platform::start()?;
    let window = AppWindow::new()?;
    fonts::see(WRITTEN);
    let mut network = net::start()?;
    let hidden = app::start(
        &window,
        network.commands(),
        network.events(),
        settings::path(),
        false,
    );
    tray::start(&window, hidden)?;
    sound::listen();
    ready_emoji(&window);
    page::is_ready();
    // (Nothing ends this but closing the page.)
    std::mem::forget((window, network));
    platform::page().turn();
    Ok(())
}
