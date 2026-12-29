//! The window itself, as the system has it: how it comes up, and what's heard of it that Slint
//! doesn't tell.

#[cfg(not(windows))]
use super::drops;
use super::{mind_who_looks, with_app, zoom_to};
use crate::{AppWindow, Lending, Prefs, Talk, net::Command, theme, tray, zoom::Zoom};
use koeyo_common::time::Duration;
#[cfg(target_os = "linux")]
use koeyo_screen::surface::Parent;
#[cfg(target_os = "linux")]
use slint::winit_030::winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use slint::{
    ComponentHandle, Timer,
    winit_030::{
        EventResult, WinitWindowAccessor,
        winit::{
            event::{ElementState, Ime, MouseButton, WindowEvent},
            platform::scancode::PhysicalKeyExtScancode,
        },
    },
};
#[cfg(target_os = "linux")]
use std::cell::Cell;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{error, warn};

/// By then, a window that lost the keyboard because it's being minimized is.
#[cfg(target_os = "linux")]
const MINIMIZED: Duration = Duration::from_millis(300);

/// Shows the window for the first time, the way it's to be from the start. Or makes it ready for
/// that, if it's `hidden` at first.
pub async fn show(window: AppWindow, zoom: Rc<Zoom>, look: theme::Look, hidden: bool) {
    // (Before, Windows has nothing to have a size, nor a bar that takes colors.)
    #[cfg(windows)]
    {
        if let Err(e) = window.window().winit_window().await {
            warn!("the window is shown as it comes: {e}");
        }
        zoom.open();
        theme::title_bar(&window, &look);
    }
    if !hidden && let Err(e) = window.show() {
        error!("can't show the window: {e}");
        let _ = slint::quit_event_loop();
    }
    // Wayland has no window until it's shown: it comes in the size that it prefers, which is the
    // usual one, and then goes by its screen and what the user wants.
    #[cfg(not(windows))]
    match window.window().winit_window().await {
        Ok(_) => {
            zoom.apply();
            #[cfg(target_os = "linux")]
            {
                crate::wayland::start(&window);
                let is_told = matches!(crate::stage::parent(&window), Ok(Parent::X11(..)));
                window.global::<Prefs>().set_can_tell_minimized(is_told);
            }
            theme::title_bar(&window, &look);
        }
        Err(e) => warn!("the window is shown as it comes: {e}"),
    }
}

/// Hears what happens to the window before it does.
pub fn listen(window: &AppWindow, zoom: &Rc<Zoom>, commands: &UnboundedSender<Command>) {
    let (weak, hears, keys) = (window.as_weak(), zoom.clone(), commands.clone());
    #[cfg(target_os = "linux")]
    let held = Cell::default();
    window.window().on_winit_window_event(move |_, event| {
        if let Some(window) = weak.upgrade()
            && is_for_sharer(&window, event, &keys)
        {
            return EventResult::PreventDefault;
        }
        #[cfg(target_os = "linux")]
        if takes_back(event, &held) {
            Timer::single_shot(Duration::ZERO, || {
                with_app(|app| {
                    if app.stage.is_lent() {
                        app.stage.lend(None);
                        app.toast("You took control back.");
                    }
                });
            });
        }
        if hears.hear(event, zoom_to) {
            return EventResult::PreventDefault;
        }
        #[cfg(not(windows))]
        drops::hear(event);
        match event {
            // What's beside the window's own content goes along with that.
            WindowEvent::Resized(_) => {
                let weak = weak.clone();
                Timer::single_shot(Duration::ZERO, move || {
                    with_app(|app| app.stage.place());
                    if let Some(window) = weak.upgrade() {
                        hide_minimized(&window);
                    }
                });
                mind_who_looks();
            }
            WindowEvent::Focused(true) => mind_who_looks(),
            // On X11, that's all that's heard of it, and it comes before the window is minimized.
            #[cfg(target_os = "linux")]
            WindowEvent::Focused(false) => {
                let weak = weak.clone();
                Timer::single_shot(MINIMIZED, move || {
                    if let Some(window) = weak.upgrade() {
                        hide_minimized(&window);
                    }
                });
            }
            WindowEvent::RedrawRequested => tray::drawing(),
            // Text takes these and tells nobody. (Once the window itself knows where that was.)
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Right,
                ..
            } => {
                let weak = weak.clone();
                Timer::single_shot(Duration::ZERO, move || {
                    if let Some(window) = weak.upgrade() {
                        let talk = window.global::<Talk>();
                        talk.set_right_clicks(talk.get_right_clicks().wrapping_add(1));
                    }
                });
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

/// Whether that's Ctrl+Alt+Shift+Z, which takes control back from who has it. The desktop tells of
/// it whatever app is in front, if it does that at all: this is for the others, while it's koeyo.
/// (On Windows, `koeyo_screen` hears it by itself.)
#[cfg(target_os = "linux")]
fn takes_back(event: &WindowEvent, held: &Cell<ModifiersState>) -> bool {
    match event {
        WindowEvent::ModifiersChanged(now) => {
            held.set(now.state());
            false
        }
        WindowEvent::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } => {
            let all = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
            event.state == ElementState::Pressed
                && !event.repeat
                && event.physical_key == PhysicalKey::Code(KeyCode::KeyZ)
                && held.get().contains(all)
        }
        _ => false,
    }
}

/// What's done with the mouse or typed while the user controls what someone shares is for them,
/// and nothing here. (The window doesn't hear of it then, or shouldn't: see `koeyo_screen`'s
/// `control/take.rs`. On Wayland, it does all the same.) Whether that's what it is.
fn is_for_sharer(
    window: &AppWindow,
    event: &WindowEvent,
    commands: &UnboundedSender<Command>,
) -> bool {
    let lending = window.global::<Lending>();
    let (lent, holds) = (lending.get_lent(), lending.get_holds());
    match event {
        // (Those that winit makes up as the window comes to the front weren't pressed for this.)
        WindowEvent::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } if lent => {
            let is_pressed = event.state == ElementState::Pressed;
            if !event.repeat
                && let Some(scan) = event.physical_key.to_scancode()
            {
                let _ = commands.send(Command::Typed(scan, !is_pressed));
            }
            // (What's released may have been pressed before.)
            holds && is_pressed
        }
        WindowEvent::Ime(Ime::Preedit(..) | Ime::Commit(_)) => holds,
        #[cfg(target_os = "linux")]
        WindowEvent::MouseInput {
            state: ElementState::Pressed,
            ..
        }
        | WindowEvent::MouseWheel { .. }
        | WindowEvent::CursorMoved { .. } => holds,
        _ => false,
    }
}

/// Hides the window beside the clock once it's minimized, if that's what the user wants.
fn hide_minimized(window: &AppWindow) {
    let prefs = window.global::<Prefs>();
    let shown = window.window();
    // (Slint only looks when the window's size changes, which it doesn't on Linux.)
    let asked = shown.with_winit_window(|window| window.is_minimized());
    let is_minimized = asked.flatten().unwrap_or(false);
    if prefs.get_minimizes() && shown.is_visible() && is_minimized {
        prefs.invoke_hide();
    }
}
