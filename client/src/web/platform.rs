//! What Slint stands on in the browser: one window, which is all of the page, drawn on a canvas
//! by the graphics card (WebGL).
//!
//! Slint has a way of its own to do that, through winit. This is here instead of it for what a
//! phone needs: its keyboard, which takes a real text field to type into (see [`super::typing`]),
//! fingers that press long for what the right mouse button does ([`super::pointer`]), and the
//! room that the keyboard and the screen's round corners take.
//!
//! Nothing runs all the time. Whatever happens ends with [`Page::turn`], which has the page drawn
//! with the screen's next picture if there's something new, and wakes up for Slint's next timer.

use super::{page, pointer, typing::Typing};
use i_slint_core::{
    InternalToken,
    animations::Instant,
    cursor::{MouseCursorHandling, MouseCursorInner},
    items::BuiltInMouseCursor,
    lengths::PhysicalEdges,
    window::{InputMethodRequest, WindowAdapterInternal, WindowInner},
};
use js_sys::{Function, Object, Promise, Reflect};
use slint::{
    EventLoopError, LogicalPosition, PhysicalSize, PlatformError, Window,
    platform::{
        self, Clipboard, EventLoopProxy, Platform, Renderer, WindowAdapter, WindowEvent,
        WindowEventDispatchResult, WindowProperties, femtovg_renderer::FemtoVGRenderer,
    },
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
use tracing::error;
use wasm_bindgen::{JsCast, closure::Closure, prelude::wasm_bindgen};
use web_sys::{Event, HtmlCanvasElement, VisualViewport};

thread_local! {
    static PAGE: OnceCell<Rc<Page>> = const { OnceCell::new() };
}

/// The mouse rests once it didn't move for so long, in milliseconds.
const STILL: f64 = 200.0;

/// The page as Slint's window.
pub struct Page {
    window: Window,
    renderer: FemtoVGRenderer,
    canvas: HtmlCanvasElement,
    typing: Typing,
    /// How large everything is, times what the screen has: koeyo's own zoom.
    zoom: Cell<f32>,
    /// What was last drawn on.
    size: Cell<PhysicalSize>,
    scale: Cell<f32>,
    is_shown: Cell<bool>,
    /// Something changed since it was last drawn.
    is_old: Cell<bool>,
    /// The browser was asked to say when to draw.
    asked: Cell<bool>,
    draw: OnceCell<Closure<dyn FnMut()>>,
    /// When to wake up for a timer, and what the browser knows that by.
    alarm: RefCell<Option<(f64, i32)>>,
    wake: OnceCell<Closure<dyn FnMut()>>,
    /// Hears what happens to the page, for the app.
    told: RefCell<Option<Hears>>,
    /// Whether it takes the whole screen, as far as the app knows.
    is_full: Cell<bool>,
    /// Whether it was last used with fingers, and whether one ever pressed anything.
    is_touched: Cell<bool>,
    was_pressed: Cell<bool>,
    /// Where the mouse was last, and when that was told, in milliseconds.
    mouse: Cell<Option<(LogicalPosition, f64)>>,
}

/// Who hears of it.
type Hears = Rc<dyn Fn(Told)>;

/// What happens to the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Told {
    /// Its size changed.
    Resized,
    /// The user is back on it, or left it for something else.
    Used(bool),
    /// The right mouse button was let go of, or a finger pressed long.
    RightClicked,
    /// The user had the browser show it in its place again, after it took the whole screen.
    NotFull,
    /// The user has fingers on it now, or a mouse.
    Touched(bool),
    /// The finger that's down goes to a side, or doesn't, as far as anyone knows.
    Across(bool),
    /// The user pressed the button that phones have to go back.
    Back,
    /// Everything is to be larger, or smaller, by so many steps.
    Zoom(i32),
    /// Everything is to be as large as it comes.
    AsItComes,
}

/// Makes the page Slint's window. It has to be done first of all.
pub fn start() -> Result<(), PlatformError> {
    let canvas: HtmlCanvasElement = page::part("koeyo");
    fill(&canvas);
    let page = Rc::new_cyclic(|page: &Weak<Page>| {
        let window = Window::new(page.clone());
        Page {
            window,
            renderer: FemtoVGRenderer::new(canvas.clone()).expect("the browser has WebGL"),
            canvas,
            typing: Typing::new(page.clone()),
            zoom: Cell::new(1.0),
            size: Cell::default(),
            scale: Cell::new(1.0),
            is_shown: Cell::default(),
            is_old: Cell::default(),
            asked: Cell::default(),
            draw: OnceCell::new(),
            alarm: RefCell::default(),
            wake: OnceCell::new(),
            told: RefCell::default(),
            is_full: Cell::default(),
            is_touched: Cell::new(page::is_touched()),
            was_pressed: Cell::default(),
            mouse: Cell::default(),
        }
    });
    PAGE.with(|kept| {
        let _ = kept.set(page.clone());
    });
    platform::set_platform(Box::new(Browser)).map_err(|e| PlatformError::Other(e.to_string()))?;
    page.listen();
    Ok(())
}

/// Has the browser know that nothing behind the canvas is ever seen. Otherwise it puts both together
/// for each of the screen's pictures, which is much to do for a phone. (Slint's renderer gets what's
/// made here when it asks for its own, which has all else that it asks for.)
fn fill(canvas: &HtmlCanvasElement) {
    let how = Object::new();
    for (name, is_so) in [("alpha", false), ("antialias", false), ("stencil", true)] {
        let _ = Reflect::set(&how, &name.into(), &is_so.into());
    }
    let _ = canvas.get_context_with_context_options("webgl2", &how);
}

/// The page, once it's Slint's window.
pub fn page() -> Rc<Page> {
    PAGE.with(|page| page.get().cloned())
        .expect("it's made first of all")
}

#[wasm_bindgen]
extern "C" {
    /// How long the page is there, in milliseconds. Its events have their times by the same clock.
    #[wasm_bindgen(js_namespace = performance)]
    pub(super) fn now() -> f64;
}

/// When that was, to Slint.
pub(super) fn moment(ms: f64) -> Instant {
    since_start(ms).into()
}

fn since_start(ms: f64) -> Duration {
    Duration::from_secs_f64(ms.max(0.0) / 1000.0)
}

struct Browser;

impl Platform for Browser {
    fn duration_since_start(&self) -> Duration {
        since_start(now())
    }

    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(page())
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Later))
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            super::typing::copy(text);
        }
    }

    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        match clipboard {
            Clipboard::DefaultClipboard => super::typing::pasted(),
            _ => None,
        }
    }

    fn open_url(&self, url: &str) -> Result<(), PlatformError> {
        super::links::open(url);
        Ok(())
    }
}

/// Does things after what's done now.
struct Later;

impl EventLoopProxy for Later {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        // (A page goes when the user closes it.)
        Ok(())
    }

    fn invoke_from_event_loop(
        &self,
        event: Box<dyn FnOnce() + Send>,
    ) -> Result<(), EventLoopError> {
        // (Only the page's own thread uses Slint: others are other programs, here.)
        wasm_bindgen_futures::spawn_local(async move {
            event();
            page().turn();
        });
        Ok(())
    }
}

impl Page {
    /// Hears what happens to the page.
    fn listen(self: &Rc<Self>) {
        let on = self.clone();
        let _ = self.draw.set(Closure::new(move || on.draw()));
        let on = self.clone();
        let _ = self.wake.set(Closure::new(move || {
            on.alarm.take();
            on.turn();
        }));
        pointer::listen(self, &self.canvas);
        super::back::listen(self);
        self.typing.listen();
        super::hold::listen();

        let window = page::window();
        let on = self.clone();
        let resized = move |_: Event| {
            on.is_old.set(true);
            on.turn();
        };
        page::hear(&window, "resize", resized.clone());
        page::hear(&window, "orientationchange", resized.clone());
        // (The keyboard of a phone may only change this one's.)
        if let Some(seen) = window.visual_viewport() {
            page::hear(&seen, "resize", resized.clone());
            page::hear(&seen, "scroll", resized);
        }
        for (name, is_used) in [("focus", true), ("blur", false)] {
            let on = self.clone();
            page::hear(&window, name, move |_: Event| {
                on.dispatch(WindowEvent::WindowActiveChanged(is_used));
                on.tell(Told::Used(is_used));
            });
        }
        let on = self.clone();
        page::hear(&page::document(), "visibilitychange", move |_: Event| {
            let is_seen = !page::document().hidden();
            on.is_old.set(true);
            on.tell(Told::Used(is_seen));
            on.turn();
        });
        let on = self.clone();
        page::hear(&page::document(), "fullscreenchange", move |_: Event| {
            if page::document().fullscreen_element().is_none() && on.is_full.get() {
                on.tell(Told::NotFull);
                on.turn();
            }
        });
        // The graphics card may be taken from the page, as on phones while another app is used.
        // Everything that was drawn with is gone then: it starts over.
        let is_lost = Rc::new(Cell::new(false));
        let lost = is_lost.clone();
        let start_over = move || {
            if lost.get() && !page::document().hidden() {
                let _ = page::window().location().reload();
            }
        };
        let back = start_over.clone();
        page::hear(&page::document(), "visibilitychange", move |_: Event| {
            back()
        });
        page::hear(&self.canvas, "webglcontextlost", move |_: Event| {
            error!("the browser took the graphics card away");
            is_lost.set(true);
            start_over();
        });
    }

    pub fn canvas(&self) -> &HtmlCanvasElement {
        &self.canvas
    }

    pub(super) fn typing(&self) -> &Typing {
        &self.typing
    }

    /// Has the app hear what happens to the page from now on.
    pub fn listen_to(&self, hears: impl Fn(Told) + 'static) {
        self.told.replace(Some(Rc::new(hears)));
    }

    /// Whether the user has fingers on it, rather than a mouse.
    pub fn is_touched(&self) -> bool {
        self.is_touched.get()
    }

    pub(super) fn was_pressed(&self) -> bool {
        self.was_pressed.get()
    }

    pub(super) fn set_pressed(&self) {
        self.was_pressed.set(true);
    }

    pub(super) fn used_with(&self, fingers: bool) {
        if self.is_touched.replace(fingers) != fingers {
            self.tell(Told::Touched(fingers));
        }
    }

    pub(super) fn tell(&self, told: Told) {
        let tell = self.told.borrow().clone();
        if let Some(tell) = tell {
            tell(told);
        }
    }

    /// Takes the whole screen, or gives it back. (iPhones only have that for videos. All but the
    /// picture goes from the page all the same.)
    fn set_full(&self, full: bool) {
        if self.is_full.replace(full) == full {
            return;
        }
        let document = page::document();
        if !full {
            if document.fullscreen_element().is_some() {
                document.exit_fullscreen();
            }
        } else if let Some(all) = document.document_element()
            && let Ok(ask) = Reflect::get(&all, &"requestFullscreen".into())
            && let Some(ask) = ask.dyn_ref::<Function>()
            && let Ok(asked) = ask.call0(&all)
        {
            // (If it's refused, koeyo has as much of the page as there is.)
            page::whatever_comes_of(Promise::resolve(&asked));
        }
    }

    /// Everything on the page is this large from now on, times what the screen has.
    pub fn set_zoom(&self, zoom: f32) {
        self.zoom.set(zoom);
        self.fit();
        // (Not more than that: it's Slint that calls this.)
        self.request_redraw();
    }

    /// Something for Slint, and what follows from it.
    pub(super) fn dispatch(&self, event: WindowEvent) -> bool {
        let taken = self.window.dispatch_event_with_result(event);
        self.turn();
        match taken {
            Ok(taken) => taken == WindowEventDispatchResult::Accepted,
            Err(e) => {
                error!("{e}");
                false
            }
        }
    }

    /// Closes the menu, or the like, that's open in front. Returns whether there was one.
    pub fn close_menu(&self) -> bool {
        let window = WindowInner::from_pub(&self.window);
        let is_open = !window.active_popups().is_empty();
        if is_open {
            window.close_top_popup();
            self.turn();
        }
        is_open
    }

    /// Something may have happened: has the page drawn if it did, and wakes up for what's next.
    pub fn turn(&self) {
        platform::update_timers_and_animations();
        if self.is_shown.get()
            && (self.is_old.get() || self.window.has_active_animations())
            && !self.asked.replace(true)
            && let Some(draw) = self.draw.get()
        {
            let _ = page::window().request_animation_frame(draw.as_ref().unchecked_ref());
        }
        self.set_alarm();
    }

    /// Wakes up for Slint's next timer.
    fn set_alarm(&self) {
        let Some(wait) = platform::duration_until_next_timer_update() else {
            return;
        };
        let wait = wait.as_secs_f64() * 1000.0;
        let then = js_sys::Date::now() + wait;
        let mut alarm = self.alarm.borrow_mut();
        // (Earlier than it has to be, by a little, does no harm: it's set again.)
        if alarm.is_some_and(|(set, _)| set <= then + 1.0) {
            return;
        }
        if let Some((_, old)) = alarm.take() {
            page::window().clear_timeout_with_handle(old);
        }
        if let Some(wake) = self.wake.get() {
            let ms = wait.ceil().clamp(0.0, f64::from(i32::MAX)) as i32;
            let id = page::window().set_timeout_with_callback_and_timeout_and_arguments_0(
                wake.as_ref().unchecked_ref(),
                ms,
            );
            *alarm = id.ok().map(|id| (then, id));
        }
    }

    /// Where the mouse is without a button held, or nowhere.
    pub(super) fn mouse_rests(&self, at: Option<LogicalPosition>) {
        self.mouse.set(at.map(|at| (at, js_sys::Date::now())));
    }

    /// There may be something else below the mouse than when it last moved, which nothing else
    /// tells. It's as if it moved to where it is, then, so that it looks like it should.
    fn look_below_mouse(&self) {
        let now = js_sys::Date::now();
        if let Some((position, told)) = self.mouse.get()
            && now - told > STILL
            && !self.window.has_active_animations()
        {
            self.mouse.set(Some((position, now)));
            self.dispatch(WindowEvent::PointerMoved { position });
        }
    }

    /// It's time for the screen's next picture.
    fn draw(&self) {
        self.asked.set(false);
        platform::update_timers_and_animations();
        self.fit();
        if self.is_old.replace(false) || self.window.has_active_animations() {
            if let Err(e) = self.renderer.render() {
                error!("the page can't be drawn: {e}");
            }
            self.typing.follow();
            self.look_below_mouse();
        }
        self.turn();
    }

    /// Has the canvas be as large as what's seen of the page, above a phone's keyboard.
    fn fit(&self) {
        let window = page::window();
        let seen = window.visual_viewport();
        let whole = |v: Result<wasm_bindgen::JsValue, _>| v.ok().and_then(|v| v.as_f64());
        let (width, height, top) = match &seen {
            // (Zoomed in by the browser itself, it's as large as before, and seen in part.)
            Some(seen) if seen.scale() <= 1.01 => (
                seen.width(),
                seen.height(),
                VisualViewport::offset_top(seen),
            ),
            _ => (
                whole(window.inner_width()).unwrap_or(0.0),
                whole(window.inner_height()).unwrap_or(0.0),
                0.0,
            ),
        };
        let dots = window.device_pixel_ratio();
        let size = PhysicalSize::new(
            (width * dots).round().max(1.0) as u32,
            (height * dots).round().max(1.0) as u32,
        );
        let scale = dots as f32 * self.zoom.get();
        page::style(&self.canvas, "top", &format!("{top}px"));
        if size == self.size.get() && scale == self.scale.get() {
            return;
        }
        if size != self.size.replace(size) {
            page::style(&self.canvas, "width", &format!("{width}px"));
            page::style(&self.canvas, "height", &format!("{height}px"));
            self.canvas.set_width(size.width);
            self.canvas.set_height(size.height);
        }
        self.scale.set(scale);
        let size = size.to_logical(scale);
        // (Heard of after this: it's asked for while the page is drawn.)
        page::after(0, || page().typing().reveal());
        for event in [
            WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            },
            WindowEvent::Resized { size },
        ] {
            if let Err(e) = self.window.dispatch_event_with_result(event) {
                error!("{e}");
            }
        }
        self.is_old.set(true);
        self.tell(Told::Resized);
    }

    /// How many of the browser's own pixels there are to each logical one of Slint's.
    pub fn zoom(&self) -> f32 {
        self.zoom.get()
    }

    /// How many of the screen's there are.
    pub fn dots(&self) -> f32 {
        self.scale.get()
    }
}

impl WindowAdapter for Page {
    fn window(&self) -> &Window {
        &self.window
    }

    fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
        self.is_shown.set(visible);
        if visible {
            self.fit();
            self.is_old.set(true);
            self.turn();
        }
        Ok(())
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn request_redraw(&self) {
        self.is_old.set(true);
        if self.is_shown.get()
            && !self.asked.replace(true)
            && let Some(draw) = self.draw.get()
        {
            let _ = page::window().request_animation_frame(draw.as_ref().unchecked_ref());
        }
    }

    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }

    fn update_window_properties(&self, properties: WindowProperties<'_>) {
        super::title::set_name(&properties.title());
        self.set_full(properties.is_fullscreen());
    }

    fn internal(&self, _: InternalToken) -> Option<&dyn WindowAdapterInternal> {
        Some(self)
    }
}

impl WindowAdapterInternal for Page {
    fn set_mouse_cursor(&self, cursor: MouseCursorInner) -> MouseCursorHandling {
        let name = match cursor {
            MouseCursorInner::BuiltIn(cursor) => name(cursor),
            _ => "default",
        };
        page::style(&self.canvas, "cursor", name);
        MouseCursorHandling::Platform
    }

    fn input_method_request(&self, request: InputMethodRequest) {
        self.typing.asked(request);
    }

    fn safe_area_inset(&self) -> PhysicalEdges {
        let taken = super::insets::now();
        let dots = page::window().device_pixel_ratio();
        let edge = |v: f64| (v * dots).round() as i32;
        PhysicalEdges::new(
            edge(taken.top),
            edge(taken.bottom),
            edge(taken.left),
            edge(taken.right),
        )
    }
}

/// What browsers call a cursor.
fn name(cursor: BuiltInMouseCursor) -> &'static str {
    use BuiltInMouseCursor as Cursor;
    match cursor {
        Cursor::None => "none",
        Cursor::Help => "help",
        Cursor::Pointer => "pointer",
        Cursor::Progress => "progress",
        Cursor::Wait => "wait",
        Cursor::Crosshair => "crosshair",
        Cursor::Text => "text",
        Cursor::Alias => "alias",
        Cursor::Copy => "copy",
        Cursor::Move => "move",
        Cursor::NoDrop => "no-drop",
        Cursor::NotAllowed => "not-allowed",
        Cursor::Grab => "grab",
        Cursor::Grabbing => "grabbing",
        Cursor::ColResize => "col-resize",
        Cursor::RowResize => "row-resize",
        Cursor::NResize => "n-resize",
        Cursor::EResize => "e-resize",
        Cursor::SResize => "s-resize",
        Cursor::WResize => "w-resize",
        Cursor::NeResize => "ne-resize",
        Cursor::NwResize => "nw-resize",
        Cursor::SeResize => "se-resize",
        Cursor::SwResize => "sw-resize",
        Cursor::EwResize => "ew-resize",
        Cursor::NsResize => "ns-resize",
        Cursor::NeswResize => "nesw-resize",
        Cursor::NwseResize => "nwse-resize",
        _ => "default",
    }
}
