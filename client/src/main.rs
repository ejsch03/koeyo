// Without a terminal window beside it, unless it's being worked on.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("koeyo-screen only has what Windows takes so far");

mod app;
mod chime;
mod crowd;
mod jukebox;
mod log;
mod logo;
mod media;
mod net;
mod pictures;
mod places;
mod rooms;
mod screens;
mod secret;
mod settings;
mod stage;
mod theme;
mod tray;
mod update;
mod voice;
mod zoom;

slint::include_modules!();

use anyhow::Result;
use slint::ComponentHandle;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    // Menus are drawn like the rest of the window, in its theme, rather than by Windows.
    // SAFETY: nothing runs yet that could read the environment meanwhile.
    unsafe { std::env::set_var("SLINT_NO_MUDA", "1") };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

    if tray::show_hidden() {
        return Ok(());
    }

    let window = AppWindow::new()?;
    let mut network = net::start()?;
    app::start(
        &window,
        network.commands(),
        network.events(),
        settings::path(),
    );
    let _tray = tray::start(&window)?;
    // (The app shows the window.)
    slint::run_event_loop()?;
    window.hide()?;
    network.stop();
    Ok(())
}
