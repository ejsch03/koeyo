//! On X11, it's a window in the app's window.

use super::{Area, Place};
use anyhow::{Context as _, Result};
use x11rb::{
    connection::Connection as _,
    protocol::{
        shape::{ConnectionExt as _, SK, SO},
        xproto::{
            AtomEnum, ClipOrdering, ColormapAlloc, ConfigureWindowAux, ConnectionExt as _,
            CreateWindowAux, MapState, Rectangle, WindowClass,
        },
    },
    rust_connection::RustConnection,
};

/// A window in the app's.
pub struct Child {
    connection: RustConnection,
    root: u32,
    /// The app's window.
    pub parent: u32,
    pub window: u32,
    /// How its pixels are.
    pub visual: u32,
    /// What the desktop says of windows, and that they're minimized.
    states: u32,
    hidden: u32,
}

impl Child {
    /// Its pixels are as one of `visuals` has them, which is what EGL can draw to. (The app's window
    /// may have others.)
    pub fn new(parent: u32, visuals: &[u32]) -> Result<Self> {
        let (connection, _) = x11rb::connect(None)?;
        let root = connection.get_geometry(parent)?.reply()?.root;
        let mut screens = connection.setup().roots.iter();
        let screen = screens.find(|screen| screen.root == root);
        let depths = screen.context("the window is on no screen")?;
        let depths = depths.allowed_depths.iter();
        let ways = depths.flat_map(|depth| {
            let visuals = depth.visuals.iter().map(|visual| visual.visual_id);
            visuals.map(|visual| (depth.depth, visual))
        });
        // (With 32 bits, the desktop would see what's behind it through it.)
        let ways = ways.filter(|(depth, id)| *depth <= 24 && visuals.contains(id));
        let (depth, visual) = (ways.max_by_key(|(depth, _)| *depth))
            .context("the GPU can't draw to X11's windows")?;
        let (window, colors) = (connection.generate_id()?, connection.generate_id()?);
        connection.create_colormap(ColormapAlloc::NONE, colors, root, visual)?;
        let look = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(colors);
        (connection.create_window(
            depth,
            window,
            parent,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &look,
        )?)
        .check()?;
        // The mouse goes to the app's window.
        let none = &[];
        let order = ClipOrdering::UNSORTED;
        connection.shape_rectangles(SO::SET, SK::INPUT, order, window, 0, 0, none)?;
        let atom = |name: &str| anyhow::Ok(connection.intern_atom(false, name.as_bytes())?);
        let (states, hidden) = (atom("_NET_WM_STATE")?, atom("_NET_WM_STATE_HIDDEN")?);
        let (states, hidden) = (states.reply()?.atom, hidden.reply()?.atom);
        Ok(Self {
            root,
            connection,
            parent,
            window,
            visual,
            states,
            hidden,
        })
    }

    pub fn place(&self, seen: Area, picture: Area, hole: Option<(Area, i32)>) -> Place {
        let inside = |area: Area| Area {
            x: area.x - seen.x,
            y: area.y - seen.y,
            ..area
        };
        let size = (seen.width.max(1), seen.height.max(1));
        let place = Place {
            size: (size.0 as u32, size.1 as u32),
            logical: size,
            at: (seen.x, seen.y),
            seen: Area { x: 0, y: 0, ..seen },
            picture: inside(picture),
            // (It's the window that has it.)
            hole: None,
            is_shown: true,
        };
        let hole = hole.map(|(hole, corner)| (inside(hole), corner));
        if let Err(e) = self.show(seen, &place, hole) {
            tracing::warn!("can't place the picture: {e:#}");
        }
        place
    }

    fn show(&self, seen: Area, place: &Place, hole: Option<(Area, i32)>) -> Result<()> {
        let (connection, window) = (&self.connection, self.window);
        let shape = around(place.size, hole);
        let order = ClipOrdering::UNSORTED;
        connection.shape_rectangles(SO::SET, SK::BOUNDING, order, window, 0, 0, &shape)?;
        let there = ConfigureWindowAux::new()
            .x(seen.x)
            .y(seen.y)
            .width(place.size.0)
            .height(place.size.1);
        connection.configure_window(window, &there)?;
        connection.map_window(window)?;
        // It's done when this is answered, and who draws then finds it so.
        connection.get_input_focus()?.reply()?;
        Ok(())
    }

    pub fn hide(&self) {
        let _ = self.connection.unmap_window(self.window);
        let _ = self.connection.flush();
    }

    /// Whether the app's window shows. (If nobody knows, it does.)
    pub fn is_seen(&self) -> bool {
        self.look().unwrap_or(true)
    }

    fn look(&self) -> Result<bool> {
        let about = self
            .connection
            .get_window_attributes(self.window)?
            .reply()?;
        if about.map_state != MapState::VIEWABLE {
            return Ok(false);
        }
        // The app's window may itself be in others.
        let mut window = self.parent;
        while window != self.root && window != 0 {
            let (kind, states) = (AtomEnum::ATOM, self.states);
            let states = self
                .connection
                .get_property(false, window, states, kind, 0, 64)?;
            let states = states.reply()?;
            if states
                .value32()
                .is_some_and(|mut all| all.any(|state| state == self.hidden))
            {
                return Ok(false);
            }
            window = self.connection.query_tree(window)?.reply()?.parent;
        }
        Ok(true)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.connection.destroy_window(self.window);
        let _ = self.connection.flush();
    }
}

/// All of it but for a hole with round corners.
fn around((width, height): (u32, u32), hole: Option<(Area, i32)>) -> Vec<Rectangle> {
    let (width, height) = (width as i32, height as i32);
    let rectangle = |left: i32, top: i32, right: i32, bottom: i32| {
        let (left, right) = (left.clamp(0, width), right.clamp(0, width));
        let (top, bottom) = (top.clamp(0, height), bottom.clamp(0, height));
        (left < right && top < bottom).then_some(Rectangle {
            x: left as i16,
            y: top as i16,
            width: (right - left) as u16,
            height: (bottom - top) as u16,
        })
    };
    let Some((hole, corner)) = hole else {
        return rectangle(0, 0, width, height).into_iter().collect();
    };
    let (right, bottom) = (hole.x + hole.width, hole.y + hole.height);
    let mut all = vec![
        rectangle(0, 0, width, hole.y),
        rectangle(0, bottom, width, height),
    ];
    let corner = corner.clamp(0, hole.width.min(hole.height) / 2);
    let mut beside = |top: i32, bottom: i32, inset: i32| {
        all.push(rectangle(0, top, hole.x + inset, bottom));
        all.push(rectangle(right - inset, top, width, bottom));
    };
    for row in 0..corner {
        let up = f64::from(corner - row) - 0.5;
        let across = (f64::from(corner).powi(2) - up.powi(2)).sqrt();
        let inset = corner - across.round() as i32;
        beside(hole.y + row, hole.y + row + 1, inset);
        beside(bottom - row - 1, bottom - row, inset);
    }
    beside(hole.y + corner, bottom - corner, 0);
    all.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hole_is_round_and_nothing_else_is_missing() {
        let hole = Area {
            x: 20,
            y: 10,
            width: 30,
            height: 24,
        };
        let shape = around((100, 60), Some((hole, 8)));
        let covered = |x: i32, y: i32| {
            let has = |r: &&Rectangle| {
                let (left, top) = (i32::from(r.x), i32::from(r.y));
                (left..left + i32::from(r.width)).contains(&x)
                    && (top..top + i32::from(r.height)).contains(&y)
            };
            shape.iter().filter(has).count()
        };
        for (x, y) in (0..60).flat_map(|y| (0..100).map(move |x| (x, y))) {
            let (dx, dy) = ((x - 20).min(49 - x), (y - 10).min(33 - y));
            let expected = match (dx, dy) {
                _ if dx < 0 || dy < 0 => 1,
                (0, 0) => 1,
                (8.., _) | (_, 8..) => 0,
                _ => {
                    assert!(covered(x, y) <= 1);
                    continue;
                }
            };
            assert_eq!(covered(x, y), expected, "{x}, {y}");
        }
        assert_eq!(around((5, 5), None).len(), 1);
    }
}
