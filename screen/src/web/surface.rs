//! Where a shared picture shows: a canvas of its own that lies on the page, over the one that koeyo
//! draws itself on. The worker that has the connection draws on it, so the page has nothing to do
//! with it but to say where it is.

use super::{awake::Awake, said};
pub use crate::kinds::surface::Area;
use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    fmt::Write as _,
};
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlCanvasElement, OffscreenCanvas};

/// How much of a corner the handles of a curve span that's to look like a circle's.
const ROUND: f32 = 0.5523;

/// Where a shared picture shows, on the page.
pub struct Surface {
    canvas: HtmlCanvasElement,
    number: Canvas,
    place: Cell<Option<Place>>,
    /// How it's placed, as the page was told last.
    style: RefCell<String>,
    awake: Awake,
}

/// Where it is, while it shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Place {
    seen: Area,
    picture: Area,
    /// What isn't to be seen of that, and how round its corners are.
    hole: Option<(Area, i32)>,
}

/// The same, for the worker that draws: what it was handed is known by this number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Canvas(u32);

impl Surface {
    /// Puts one on that part of the page. What draws on it goes to the worker, which `hand` sees
    /// to (see [`super::watch::keep`]).
    pub fn new(on: &Element, hand: impl FnOnce(Canvas, OffscreenCanvas)) -> Result<Self> {
        thread_local! {
            static NEXT: Cell<u32> = const { Cell::new(0) };
        }
        let number = Canvas(NEXT.replace(NEXT.get() + 1));
        let document = on.owner_document().context("there's no page")?;
        let canvas = document.create_element("canvas").map_err(|e| said(&e))?;
        let canvas: HtmlCanvasElement = canvas.dyn_into().map_err(|_| anyhow!("no canvas"))?;
        let drawn = canvas
            .transfer_control_to_offscreen()
            .map_err(|e| said(&e))?;
        let surface = Self {
            canvas,
            number,
            place: Cell::new(None),
            style: RefCell::default(),
            awake: Awake::default(),
        };
        surface.show();
        on.append_child(&surface.canvas).map_err(|e| said(&e))?;
        hand(number, drawn);
        Ok(surface)
    }

    /// Shows a picture there, of which only `seen` is to be seen. (The browser draws it again by
    /// itself when that changes.)
    pub fn place(&self, seen: Area, picture: Area, _scale: f32) -> bool {
        let hole = self.place.get().and_then(|place| place.hole);
        self.place.set(Some(Place {
            seen,
            picture,
            hole,
        }));
        self.awake.keep(true);
        self.show();
        false
    }

    /// Leaves out a part of it, with round corners, where something else is to be seen.
    pub fn cut_out(&self, _seen: Area, hole: Option<Area>, corner: i32) -> bool {
        let place = self.place.get().map(|place| Place {
            hole: hole.map(|hole| (hole, corner)),
            ..place
        });
        self.place.set(place);
        self.show();
        false
    }

    pub fn hide(&self) {
        self.place.set(None);
        self.awake.keep(false);
        self.show();
    }

    /// Tells the page where it is now.
    fn show(&self) {
        // (The page counts in its own pixels, which may be larger than the screen's.)
        let dots = web_sys::window().map_or(1.0, |window| window.device_pixel_ratio());
        let style = match self.place.get() {
            Some(place) => place.style(dots as f32),
            None => "display: none;".into(),
        };
        if *self.style.borrow() != style {
            self.canvas.style().set_css_text(&style);
            *self.style.borrow_mut() = style;
        }
    }

    /// Whether it can be seen, as far as the browser tells: not while another tab is, say.
    pub fn is_seen(&self) -> bool {
        let document = self.canvas.owner_document();
        self.place.get().is_some() && document.is_some_and(|document| !document.hidden())
    }

    pub const fn canvas(&self) -> Canvas {
        self.number
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.canvas.remove();
    }
}

impl Place {
    /// That, as pages are told, with so many of the screen's pixels in each of the page's.
    fn style(&self, dots: f32) -> String {
        let page = |length: i32| length as f32 / dots;
        let Self {
            seen,
            picture,
            hole,
        } = *self;
        let mut style = format!(
            "left: {}px; top: {}px; width: {}px; height: {}px;",
            page(picture.x),
            page(picture.y),
            page(picture.width),
            page(picture.height)
        );
        if seen == picture && hole.is_none() {
            return style;
        }
        // From here on, it's from the picture's own corner.
        let sides = |area: Area| {
            let (x, y) = (page(area.x - picture.x), page(area.y - picture.y));
            (x, y, x + page(area.width), y + page(area.height))
        };
        let (left, top, right, bottom) = sides(seen);
        let mut path = format!("M{left} {top}H{right}V{bottom}H{left}Z");
        if let Some((hole, corner)) = hole {
            let (left, top, right, bottom) = sides(hole);
            let round = page(corner)
                .min((right - left) / 2.0)
                .min((bottom - top) / 2.0);
            // From where a corner begins to where its curve is held.
            let held = round * ROUND;
            let (flat, rest) = (round, round - held);
            let _ = write!(
                path,
                "M{} {top}H{}c{held} 0 {flat} {rest} {flat} {flat}\
                 V{}c0 {held} -{rest} {flat} -{flat} {flat}\
                 H{}c-{held} 0 -{flat} -{rest} -{flat} -{flat}\
                 V{}c0 -{held} {rest} -{flat} {flat} -{flat}Z",
                left + round,
                right - round,
                bottom - round,
                left + round,
                top + round,
            );
        }
        let _ = write!(style, " clip-path: path(evenodd, \"{path}\");");
        style
    }
}
