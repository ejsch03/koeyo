//! On X11, one app may "grab" the mouse and the keyboard: nobody else hears of them then.

use super::{Catch, Hands, usage};
use crate::linux::{
    signal::Signal,
    surface::{Shown, x11::Child},
};
use anyhow::{Context as _, Result, ensure};
use koeyo_common::input::{Button, Look, Shape};
use std::{
    os::fd::AsFd,
    thread::{self, JoinHandle},
};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection as _,
    cursor::Handle as Cursors,
    protocol::{
        Event,
        xinput::{self, ConnectionExt as _, XIEventMask},
        xkb::{self, ConnectionExt as _},
        xproto::{ConnectionExt as _, CreateGCAux, EventMask, GrabMode, GrabStatus},
    },
    resource_manager::new_from_default,
    rust_connection::RustConnection,
};

/// X11's numbers for keys start there.
const FIRST_KEY: u8 = 8;

pub fn start(child: &Child, hands: Hands, signal: Signal) -> Result<JoinHandle<()>> {
    let desk = Desk::new(child.parent, child.window)?;
    let run = move || {
        let mut hands = hands;
        let mut desk = desk;
        if let Err(e) = work(&mut hands, &mut desk, &signal) {
            tracing::error!("can't control what's shared: {e:#}");
            hands.hold(false);
            hands.end(&mut desk);
        }
    };
    Ok(thread::Builder::new().name("hands".into()).spawn(run)?)
}

fn work(hands: &mut Hands, desk: &mut Desk, signal: &Signal) -> Result<()> {
    loop {
        while let Some(event) = desk.connection.poll_for_event()? {
            hear(hands, desk, event);
        }
        let Some(wait) = hands.keep_up(desk) else {
            return Ok(());
        };
        desk.connection.flush()?;
        // (What came along with answers is there already.)
        match desk.connection.poll_for_event()? {
            Some(event) => hear(hands, desk, event),
            None => _ = signal.wait_with(desk.connection.stream().as_fd(), Some(wait)),
        }
    }
}

fn hear(hands: &mut Hands, desk: &mut Desk, event: Event) {
    let place = |x: i16, y: i16| (f64::from(x), f64::from(y));
    match event {
        Event::KeyPress(it) => key(hands, it.detail, true),
        Event::KeyRelease(it) => key(hands, it.detail, false),
        Event::MotionNotify(it) => hands.point(place(it.event_x, it.event_y)),
        Event::ButtonPress(it) => {
            hands.point(place(it.event_x, it.event_y));
            match it.detail {
                // The wheels are buttons, too.
                4 => hands.turn(120.0, 0.0),
                5 => hands.turn(-120.0, 0.0),
                6 => hands.turn(0.0, -120.0),
                7 => hands.turn(0.0, 120.0),
                other => click(hands, other, true),
            }
        }
        Event::ButtonRelease(it) => click(hands, it.detail, false),
        Event::XinputRawMotion(it) if desk.grabbed == Some(Look::Hidden) => {
            let mut told = it.axisvalues_raw.iter();
            let mut along = |axis: u32| {
                let has = it
                    .valuator_mask
                    .first()
                    .is_some_and(|all| all & 1 << axis != 0);
                let told = if has { told.next() } else { None };
                told.map_or(0.0, |it| {
                    f64::from(it.integral) + f64::from(it.frac) / 2f64.powi(32)
                })
            };
            let (right, down) = (along(0), along(1));
            hands.nudge(right, down);
        }
        _ => {}
    }
}

fn key(hands: &mut Hands, number: u8, down: bool) {
    if let Some(key) = number
        .checked_sub(FIRST_KEY)
        .and_then(|it| usage(it.into()))
    {
        hands.press(key, down);
    }
}

fn click(hands: &mut Hands, number: u8, down: bool) {
    let button = match number {
        1 => Button::Left,
        2 => Button::Middle,
        3 => Button::Right,
        8 => Button::Back,
        9 => Button::Forward,
        _ => return,
    };
    hands.click(button, down);
}

/// What there is to say to X11.
struct Desk {
    connection: RustConnection,
    /// The app's window, and the picture's in it.
    window: u32,
    picture: u32,
    cursors: Cursors,
    /// The pointers that were needed yet, and the one that can't be seen.
    known: Vec<(Shape, u32)>,
    nothing: u32,
    /// The mouse and the keyboard are ours, with a pointer that looks like that.
    grabbed: Option<Look>,
}

impl Desk {
    fn new(window: u32, picture: u32) -> Result<Self> {
        let (connection, screen) = x11rb::connect(None)?;
        let root = connection.setup().roots[screen].root;
        let resources = new_from_default(&connection)?;
        let cursors = Cursors::new(&connection, screen, &resources)?.reply()?;
        // Keys that are held are only pressed again and again, and not released in between.
        connection.xkb_use_extension(1, 0)?.reply()?;
        let (held, none) = (
            xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
            Default::default(),
        );
        connection
            .xkb_per_client_flags(xkb::ID::USE_CORE_KBD.into(), held, held, none, none, none)?
            .reply()?;
        // How the mouse itself moves, wherever the pointer is.
        connection.xinput_xi_query_version(2, 2)?.reply()?;
        let motion = xinput::EventMask {
            deviceid: xinput::Device::ALL_MASTER.into(),
            mask: vec![XIEventMask::RAW_MOTION],
        };
        connection.xinput_xi_select_events(root, &[motion])?;
        let (pixel, nothing) = (connection.generate_id()?, connection.generate_id()?);
        connection.create_pixmap(1, pixel, root, 1, 1)?;
        // (It's empty once it's drawn over: nobody promises that it is before.)
        let pen = connection.generate_id()?;
        connection.create_gc(pen, pixel, &CreateGCAux::new().foreground(0))?;
        let all = x11rb::protocol::xproto::Rectangle {
            width: 1,
            height: 1,
            ..Default::default()
        };
        connection.poly_fill_rectangle(pixel, pen, &[all])?;
        connection.create_cursor(nothing, pixel, pixel, 0, 0, 0, 0, 0, 0, 0, 0)?;
        connection.free_gc(pen)?;
        connection.free_pixmap(pixel)?;
        connection.flush()?;
        Ok(Self {
            connection,
            window,
            picture,
            cursors,
            known: Vec::new(),
            nothing,
            grabbed: None,
        })
    }

    fn cursor(&mut self, look: Look) -> Result<u32> {
        let Look::Own(shape) = look else {
            return Ok(self.nothing);
        };
        if let Some((_, known)) = self.known.iter().find(|(known, _)| *known == shape) {
            return Ok(*known);
        }
        let cursor = self.cursors.load_cursor(&self.connection, name(shape))?;
        self.known.push((shape, cursor));
        Ok(cursor)
    }
}

/// What themes call it.
const fn name(shape: Shape) -> &'static str {
    match shape {
        Shape::Arrow => "left_ptr",
        Shape::Text => "xterm",
        Shape::Hand => "hand2",
        Shape::Wait => "watch",
        Shape::Busy => "left_ptr_watch",
        Shape::Cross => "crosshair",
        Shape::Help => "question_arrow",
        Shape::No => "crossed_circle",
        Shape::Move => "fleur",
        Shape::Vertical => "sb_v_double_arrow",
        Shape::Horizontal => "sb_h_double_arrow",
        Shape::Falling => "bd_double_arrow",
        Shape::Rising => "fd_double_arrow",
        Shape::Up => "sb_up_arrow",
    }
}

impl Catch for Desk {
    fn is_in_front(&mut self) -> bool {
        let asked = self.connection.get_input_focus();
        let answer = asked.ok().and_then(|asked| asked.reply().ok());
        answer.is_some_and(|it| it.focus == self.window)
    }

    fn catch(&mut self, _shown: &Shown, look: Look, back: (f64, f64)) -> Result<()> {
        if self.grabbed == Some(look) {
            return Ok(());
        }
        let cursor = self.cursor(look)?;
        let (connection, window) = (&self.connection, self.window);
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        match self.grabbed {
            None => {
                let (mode, now) = (GrabMode::ASYNC, CURRENT_TIME);
                let keys = connection.grab_keyboard(false, window, now, mode, mode)?;
                let status = keys.reply()?.status;
                ensure!(
                    status == GrabStatus::SUCCESS,
                    "something has the keyboard ({status:?})"
                );
                // (It stays in the picture's window, wherever that goes.)
                let within = self.picture;
                let mouse = connection
                    .grab_pointer(false, window, mask, mode, mode, within, cursor, now)?;
                let status = mouse.reply()?.status;
                if status != GrabStatus::SUCCESS {
                    connection.ungrab_keyboard(now)?;
                    ensure!(false, "something has the mouse ({status:?})");
                }
            }
            Some(before) => {
                connection.change_active_pointer_grab(cursor, CURRENT_TIME, mask)?;
                if before == Look::Hidden {
                    // It comes back where the sharer's is, so that doesn't jump.
                    let (x, y) = (back.0 as i16, back.1 as i16);
                    connection.warp_pointer(NONE, window, 0, 0, 0, 0, x, y)?;
                }
            }
        }
        connection.flush().context("telling X11")?;
        self.grabbed = Some(look);
        Ok(())
    }

    fn let_go(&mut self, _over: bool) {
        if self.grabbed.take().is_some() {
            let _ = self.connection.ungrab_pointer(CURRENT_TIME);
            let _ = self.connection.ungrab_keyboard(CURRENT_TIME);
            let _ = self.connection.flush();
        }
    }
}
