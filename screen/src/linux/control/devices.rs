//! A mouse and a keyboard that aren't there: what's done with them goes to the desktop, which takes
//! it as if they were (by libei's protocol, which GNOME and KDE speak).

use super::keys;
use anyhow::{Result, anyhow, bail};
use koeyo_common::input::Button;
use reis::{
    PendingRequestResult, ei,
    event::{Connection, Device, DeviceCapability, EiEvent, EiEventConverter, Region},
    handshake::{HandshakeResp, ei_handshake_blocking},
};
use rustix::time::{ClockId, clock_gettime};
use std::{io::ErrorKind, os::fd::OwnedFd, os::unix::net::UnixStream};

/// The way to the desktop, once it answered.
pub struct Way {
    pub context: ei::Context,
    answer: HandshakeResp,
}

impl Way {
    /// `fd` is what the desktop gave for it. This waits for its answer.
    pub fn new(fd: OwnedFd) -> Result<Self> {
        let context = ei::Context::new(UnixStream::from(fd))?;
        let as_who = ei::handshake::ContextType::Sender;
        let answer = ei_handshake_blocking(&context, "koeyo", as_who)
            .map_err(|e| anyhow!("the desktop doesn't answer: {e}"))?;
        Ok(Self { context, answer })
    }

    /// What it's heard with, on the thread that does, and what's done goes through.
    pub fn open(self, screen: Screen) -> (Ear, Devices) {
        let converter = EiEventConverter::new(&self.context, self.answer);
        let devices = Devices {
            connection: converter.connection().clone(),
            all: Vec::new(),
            times: 0,
            screen,
        };
        let ear = Ear {
            context: self.context,
            converter,
        };
        (ear, devices)
    }
}

/// Hears which devices there are.
pub struct Ear {
    pub context: ei::Context,
    converter: EiEventConverter,
}

impl Ear {
    /// Takes what the desktop had to say. It's over if that fails.
    pub fn hear(&mut self, devices: &mut Devices) -> Result<()> {
        match self.context.read() {
            Err(e) if e.kind() != ErrorKind::WouldBlock => bail!("the desktop ended it ({e})"),
            _ => {}
        }
        while let Some(heard) = self.context.pending_event() {
            match heard {
                PendingRequestResult::Request(event) => {
                    let taken = self.converter.handle_event(event);
                    taken.map_err(|e| anyhow!("the desktop makes no sense: {e}"))?;
                }
                PendingRequestResult::ParseError(e) => bail!("the desktop makes no sense: {e}"),
                // (Something that was gone already.)
                PendingRequestResult::InvalidObject(_) => {}
            }
        }
        while let Some(event) = self.converter.next_event() {
            match event {
                EiEvent::SeatAdded(it) => it.seat.bind_capabilities(
                    DeviceCapability::Pointer
                        | DeviceCapability::PointerAbsolute
                        | DeviceCapability::Button
                        | DeviceCapability::Scroll
                        | DeviceCapability::Keyboard,
                ),
                EiEvent::DeviceResumed(it) => devices.add(it.device),
                EiEvent::DevicePaused(it) => devices.remove(&it.device),
                EiEvent::DeviceRemoved(it) => devices.remove(&it.device),
                EiEvent::Disconnected(_) => bail!("the desktop ended it"),
                _ => {}
            }
        }
        let _ = self.context.flush();
        Ok(())
    }
}

/// Which screen it's all for, as far as the desktop tells.
#[derive(Clone, Debug, Default)]
pub struct Screen {
    pub position: Option<(i32, i32)>,
    pub size: Option<(i32, i32)>,
    pub name: Option<String>,
}

/// The devices that there are now.
pub struct Devices {
    connection: Connection,
    all: Vec<Device>,
    /// How many times one was taken up.
    times: u32,
    screen: Screen,
}

impl Devices {
    fn add(&mut self, device: Device) {
        self.remove(&device);
        self.times = self.times.wrapping_add(1);
        let serial = self.connection.serial();
        device.device().start_emulating(serial, self.times);
        self.all.push(device);
    }

    fn remove(&mut self, device: &Device) {
        self.all.retain(|it| it != device);
    }

    /// Does something with one, which is done as one.
    fn with<T: ei::Interface>(&self, device: &Device, act: impl FnOnce(&T)) {
        let Some(part) = device.interface::<T>() else {
            return;
        };
        act(&part);
        let now = clock_gettime(ClockId::Monotonic);
        let now = now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1000;
        device.device().frame(self.connection.serial(), now);
        if let Err(e) = self.connection.flush() {
            tracing::debug!("the desktop didn't take some input: {e}");
        }
    }

    fn first(&self, can: DeviceCapability) -> Option<&Device> {
        self.all.iter().find(|device| device.has_capability(can))
    }

    /// Puts the pointer somewhere on the screen, from 0 to 65535 across it.
    pub fn point(&self, at: (u16, u16)) {
        let can = |it: &&Device| it.has_capability(DeviceCapability::PointerAbsolute);
        let there = self.all.iter().filter(can);
        let all: Vec<_> = there
            .flat_map(|device| {
                device
                    .regions()
                    .iter()
                    .map(move |it| (device, Part::of(it)))
            })
            .collect();
        let parts: Vec<_> = all.iter().map(|(_, part)| part.clone()).collect();
        let Some((which, (x, y))) = place(&self.screen, &parts, at) else {
            return tracing::debug!("nobody knows where the screen is among {parts:?}");
        };
        self.with::<ei::PointerAbsolute>(all[which].0, |it| it.motion_absolute(x, y));
    }

    /// Moves the mouse, right and down.
    pub fn nudge(&self, right: i32, down: i32) {
        if let Some(device) = self.first(DeviceCapability::Pointer) {
            let (right, down) = (right as f32, down as f32);
            self.with::<ei::Pointer>(device, |it| it.motion_relative(right, down));
        }
    }

    /// Turns the wheels, in 120ths of a notch: away from the user, and right.
    pub fn turn(&self, vertical: i32, horizontal: i32) {
        if let Some(device) = self.first(DeviceCapability::Scroll) {
            // (There, down is positive.)
            let down = vertical.saturating_neg();
            self.with::<ei::Scroll>(device, |it| it.scroll_discrete(horizontal, down));
        }
    }

    pub fn button(&self, button: Button, down: bool) {
        let state = match down {
            true => ei::button::ButtonState::Press,
            false => ei::button::ButtonState::Released,
        };
        if let Some(device) = self.first(DeviceCapability::Button) {
            self.with::<ei::Button>(device, |it| it.button(name(button), state));
        }
    }

    pub fn key(&self, key: u8, down: bool) {
        let state = match down {
            true => ei::keyboard::KeyState::Press,
            false => ei::keyboard::KeyState::Released,
        };
        let device = self.first(DeviceCapability::Keyboard);
        if let Some((device, code)) = device.zip(keys::code(key)) {
            self.with::<ei::Keyboard>(device, |it| it.key(code, state));
        }
    }
}

/// What Linux calls a mouse's buttons, as in `linux/input-event-codes.h`.
const BUTTONS: [(Button, u32); 5] = [
    (Button::Left, 0x110),
    (Button::Right, 0x111),
    (Button::Middle, 0x112),
    (Button::Back, 0x113),
    (Button::Forward, 0x114),
];

fn name(button: Button) -> u32 {
    let found = BUTTONS.iter().find(|(it, _)| *it == button);
    found.map_or(0x110, |(_, name)| *name)
}

/// Which button it is.
pub fn button(name: u32) -> Option<Button> {
    let found = BUTTONS.iter().find(|(_, it)| *it == name);
    found.map(|(button, _)| *button)
}

/// A part of the desktop that a device can point at, which is a screen, as a rule.
#[derive(Clone, Debug, PartialEq)]
struct Part {
    at: (f32, f32),
    size: (f32, f32),
    /// How many pixels there are for each unit.
    scale: f32,
    name: Option<String>,
}

impl Part {
    fn of(region: &Region) -> Self {
        Self {
            at: (region.x as f32, region.y as f32),
            size: (region.width as f32, region.height as f32),
            scale: region.scale,
            name: region.mapping_id.clone(),
        }
    }

    fn has(&self, (x, y): (f32, f32)) -> bool {
        let (right, bottom) = (self.at.0 + self.size.0, self.at.1 + self.size.1);
        (self.at.0..right).contains(&x) && (self.at.1..bottom).contains(&y)
    }

    /// Where something is that's so far across it: the middle of that pixel.
    fn spot(&self, at: (u16, u16)) -> (f32, f32) {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        let along = |share: u16, from: f32, length: f32| {
            let last = (length * scale - 1.0).max(0.0);
            let pixel = (f32::from(share) / f32::from(u16::MAX) * last).round();
            from + (pixel + 0.5) / scale
        };
        (
            along(at.0, self.at.0, self.size.0),
            along(at.1, self.at.1, self.size.1),
        )
    }
}

/// Where that is that's so far across the screen, and in which of the parts.
fn place(screen: &Screen, parts: &[Part], at: (u16, u16)) -> Option<(usize, (f32, f32))> {
    let pair = |(a, b): (i32, i32)| (a as f32, b as f32);
    let named = |it: &Part| it.name.is_some() && it.name == screen.name;
    let there = |it: &Part| {
        screen
            .position
            .is_some_and(|position| pair(position) == it.at)
    };
    let known = (parts.iter().position(named)).or_else(|| parts.iter().position(there));
    if let Some(which) = known {
        return Some((which, parts[which].spot(at)));
    }
    // It may be some of a screen, or several: then it's as large as it says.
    if let Some((position, size)) = screen.position.zip(screen.size) {
        let spot = Part {
            at: pair(position),
            size: pair(size),
            scale: 1.0,
            name: None,
        }
        .spot(at);
        return parts
            .iter()
            .position(|it| it.has(spot))
            .map(|it| (it, spot));
    }
    match parts {
        [only] => Some((0, only.spot(at))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(x: f32, width: f32, scale: f32, name: &str) -> Part {
        Part {
            at: (x, 0.0),
            size: (width, 1000.0),
            scale,
            name: Some(name.into()),
        }
    }

    #[test]
    fn what_is_pointed_at_is_on_the_screen_that_is_shared() {
        let parts = [
            part(0.0, 1920.0, 1.0, "one"),
            part(1920.0, 1280.0, 1.5, "two"),
        ];
        let screen = |position, size, name: Option<&str>| Screen {
            position,
            size,
            name: name.map(Into::into),
        };
        let (first, last) = ((0, 0), (65535, 65535));
        let two = screen(None, None, Some("two"));
        let (which, (x, y)) = place(&two, &parts, last).unwrap();
        assert_eq!(which, 1);
        assert!((x - 3199.67).abs() < 0.01 && (y - 999.67).abs() < 0.01);
        // By where it is, whatever it says of its size.
        let two = screen(Some((1920, 0)), Some((1920, 1500)), None);
        let (which, (x, _)) = place(&two, &parts, last).unwrap();
        assert!(which == 1 && x < 3200.0);
        // All screens at once.
        let all = screen(Some((0, 0)), Some((3200, 1000)), None);
        let elsewhere = [part(10.0, 1910.0, 1.0, "a"), parts[1].clone()];
        assert_eq!(place(&all, &elsewhere, last).unwrap().0, 1);
        assert_eq!(place(&all, &elsewhere, first), None);
        // Nobody knows.
        let none = Screen::default();
        assert_eq!(place(&none, &parts, first), None);
        assert_eq!(place(&none, &parts[..1], first), Some((0, (0.5, 0.5))));
    }
}
