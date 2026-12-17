// Without a terminal window beside it, unless it's being worked on.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("koeyo-screen only has what Windows takes so far");

mod app;
mod log;
mod net;
mod pictures;
mod rooms;
mod screens;
mod settings;
mod stage;
mod tray;
mod voice;

slint::include_modules!();

use anyhow::Result;
use slint::ComponentHandle;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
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
    window.run()?;
    network.stop();
    Ok(())
}
