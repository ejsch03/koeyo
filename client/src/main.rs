// Without a terminal window beside it, unless it's being worked on.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod autostart;
mod backdrop;
mod badge;
mod chime;
mod crowd;
mod ink;
mod jukebox;
mod links;
mod log;
mod logo;
mod marks;
mod media;
mod net;
mod pictures;
mod places;
mod popup;
mod rooms;
mod screens;
mod secret;
mod settings;
mod stage;
mod theme;
#[cfg(target_os = "linux")]
mod title;
mod tray;
mod update;
mod voice;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;
mod zoom;

slint::include_modules!();

use anyhow::Result;
use slint::ComponentHandle;
use tracing_subscriber::EnvFilter;

/// What Linux knows koeyo by: its window, its icon and its menu entry, and its Flatpak.
pub const APP_ID: &str = "com.rustychads.koeyo";

fn main() -> Result<()> {
    // Menus are drawn like the rest of the window, in its theme, rather than by Windows.
    // SAFETY: nothing runs yet that could read the environment meanwhile.
    unsafe { std::env::set_var("SLINT_NO_MUDA", "1") };
    // (zbus warns when a connection that's over is let go of, which is how giving control ends.)
    let usual = "info,zbus::message_stream=error";
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| usual.into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

    if tray::show_hidden() {
        return Ok(());
    }

    let window = AppWindow::new()?;
    // (Before the window is there. Windows goes by the program instead.)
    slint::set_xdg_app_id(APP_ID)?;
    let mut network = net::start()?;
    let hidden = app::start(
        &window,
        network.commands(),
        network.events(),
        settings::path(),
        autostart::is_now(),
    );
    let _tray = tray::start(&window, hidden)?;
    // (The app shows the window, unless it's hidden at first.)
    slint::run_event_loop()?;
    app::calls::end();
    #[cfg(target_os = "linux")]
    wayland::end();
    window.hide()?;
    #[cfg(target_os = "linux")]
    title::end();
    network.stop();
    // An update that replaced koeyo starts, now that this one is done.
    update::start_installed();
    Ok(())
}
