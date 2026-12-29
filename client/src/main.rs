// Without a terminal window beside it, unless it's being worked on.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// (In a browser, nothing can go to other threads.)
#![cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]

mod app;
// (What the system does elsewhere, a browser does in other ways: `web` has those.)
#[cfg_attr(target_arch = "wasm32", path = "web/autostart.rs")]
mod autostart;
mod backdrop;
#[cfg_attr(target_arch = "wasm32", path = "web/badge.rs")]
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
#[cfg_attr(target_arch = "wasm32", path = "web/popup.rs")]
mod popup;
mod rooms;
mod screens;
mod secret;
mod settings;
mod stage;
mod theme;
#[cfg(target_os = "linux")]
mod title;
#[cfg_attr(target_arch = "wasm32", path = "web/tray.rs")]
mod tray;
#[cfg_attr(target_arch = "wasm32", path = "web/update.rs")]
mod update;
mod voice;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_os = "linux")]
mod x11;
#[cfg_attr(target_arch = "wasm32", path = "web/zoom.rs")]
mod zoom;

slint::include_modules!();

#[cfg(not(target_arch = "wasm32"))]
use slint::ComponentHandle;

/// What Linux knows koeyo by: its window, its icon and its menu entry, and its Flatpak.
#[cfg(not(target_arch = "wasm32"))]
pub const APP_ID: &str = "com.rustychads.koeyo";

#[cfg(target_arch = "wasm32")]
fn main() {
    web::main();
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> anyhow::Result<()> {
    // Menus are drawn like the rest of the window, in its theme, rather than by Windows.
    // SAFETY: nothing runs yet that could read the environment meanwhile.
    unsafe { std::env::set_var("SLINT_NO_MUDA", "1") };
    // (zbus warns when a connection that's over is let go of, which is how giving control ends.)
    let usual = "info,zbus::message_stream=error";
    let filter = tracing_subscriber::EnvFilter::try_from_default_env();
    let filter = filter.unwrap_or_else(|_| usual.into());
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
