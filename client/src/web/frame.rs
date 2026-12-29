//! The page itself, as the app's window: how it comes up, and what's heard of it.

use super::{mind_who_looks, outside, with_app, zoom_to};
use crate::{
    AppWindow, Shape, Talk, Viewer,
    net::Command,
    theme,
    web::{
        back, insets, page,
        platform::{self, Told},
    },
    zoom::Zoom,
};
use koeyo_common::time::Duration;
use slint::{ComponentHandle, Timer};
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;
use tracing::error;

/// Shows the window the way it's to be from the start.
pub async fn show(window: AppWindow, zoom: Rc<Zoom>, _look: theme::Look, _hidden: bool) {
    zoom.apply();
    shape(&window);
    if let Err(e) = window.show() {
        error!("can't show the window: {e}");
    }
}

/// Tells the window what it's like: a phone's or not.
fn shape(window: &AppWindow) {
    /// Narrower than that, what's beside the messages has no room. (In a program's own window
    /// there always is: see `tightest-width`.)
    const SLIM: f32 = 620.0;
    /// Phones aren't wider than that, when they're held upright.
    const PHONE: i32 = 540;
    let (shape, on) = (window.global::<Shape>(), platform::page());
    let dots = on.dots();
    let size = window.window().size().to_logical(dots);
    let screen = page::window().screen().ok();
    let side = screen.and_then(|screen| screen.width().ok().zip(screen.height().ok()));
    let is_phone = on.is_touched() && side.is_some_and(|(w, h)| w.min(h) < PHONE);
    shape.set_page(true);
    shape.set_touch(on.is_touched());
    shape.set_slim(is_phone || size.width < SLIM);
    let taken = insets::now();
    shape.set_top(taken.top as f32 / on.zoom());
    shape.set_bottom(taken.bottom as f32 / on.zoom());
    shape.set_left(taken.left as f32 / on.zoom());
    shape.set_right(taken.right as f32 / on.zoom());
}

/// Hears what happens to the page.
pub fn listen(window: &AppWindow, zoom: &Rc<Zoom>, _commands: &UnboundedSender<Command>) {
    let (weak, zoom) = (window.as_weak(), zoom.clone());
    let hears = move |told| match told {
        Told::Resized => {
            if let Some(window) = weak.upgrade() {
                shape(&window);
            }
            // What's beside the window's own content goes along with that.
            Timer::single_shot(Duration::ZERO, || with_app(|app| app.stage.place()));
            mind_who_looks();
        }
        Told::Used(_) => mind_who_looks(),
        // Text takes these and tells nobody. (Once the window itself knows where that was.)
        Told::RightClicked => {
            let weak = weak.clone();
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(window) = weak.upgrade() {
                    let talk = window.global::<Talk>();
                    talk.set_right_clicks(talk.get_right_clicks().wrapping_add(1));
                }
            });
        }
        Told::Touched(_) => {
            if let Some(window) = weak.upgrade() {
                shape(&window);
            }
        }
        Told::Across(across) => {
            if let Some(window) = weak.upgrade() {
                window.global::<Shape>().set_across(across);
            }
        }
        Told::Back => match platform::page().close_menu()
            || weak.upgrade().is_some_and(|window| window.invoke_go_back())
        {
            true => back::again(),
            false => back::leave(),
        },
        Told::NotFull => with_app(|app| {
            let window = app.window();
            if window.global::<Viewer>().get_whole() {
                app.toggle_film_whole();
            }
            if window.get_full() {
                app.stage.toggle_full();
            }
        }),
        Told::Zoom(steps) => zoom_to(zoom.stepped(steps)),
        Told::AsItComes => zoom_to(100),
    };
    platform::page().listen_to(hears);
    outside::listen();
}
