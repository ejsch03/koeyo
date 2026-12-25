//! How large the screens are, and how often they show something new.

use anyhow::Result;
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_output, wl_registry},
};
use x11rb::protocol::randr::ConnectionExt as _;

/// A screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Output {
    position: (i32, i32),
    /// In pixels, which there may be more of than what `position` goes by.
    size: (i32, i32),
    /// It stands on its side, which `size` doesn't know of.
    is_turned: bool,
    /// How many pictures it shows in 1000 seconds.
    rate: i32,
}

/// How many pictures per second a screen shows: the one at `position`, or else the fastest one of
/// that size, or of all.
pub fn refresh_rate(position: Option<(i32, i32)>, size: Option<(i32, i32)>) -> Option<u32> {
    let outputs = wayland().or_else(|_| x11());
    let outputs = outputs.inspect_err(|e| tracing::debug!("nobody tells of the screens: {e:#}"));
    fastest(&outputs.ok()?, position, size)
}

fn fastest(
    outputs: &[Output],
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
) -> Option<u32> {
    let most = |fits: &dyn Fn(&Output) -> bool| {
        let rates = outputs.iter().filter(|it| fits(it)).map(|it| it.rate);
        rates.max().filter(|rate| *rate > 1000)
    };
    let there = |it: &Output| Some(it.position) == position;
    let as_large = |it: &Output| Some(it.size) == size;
    let rate = most(&there)
        .or_else(|| most(&as_large))
        .or_else(|| most(&|_| true))?;
    // (59.94 is as good as 60.)
    Some((rate as u32 + 500) / 1000)
}

/// How many pixels the screen at `position` has. (The desktop only says how large it is in its own
/// units, which there are fewer of when it's scaled.)
pub fn size(position: (i32, i32)) -> Option<(i32, i32)> {
    let outputs = wayland().or_else(|_| x11()).ok()?;
    size_at(&outputs, position)
}

fn size_at(outputs: &[Output], position: (i32, i32)) -> Option<(i32, i32)> {
    let output = outputs.iter().find(|it| it.position == position)?;
    let (width, height) = output.size;
    Some(match output.is_turned {
        true => (height, width),
        false => (width, height),
    })
}

/// Asks Wayland.
fn wayland() -> Result<Vec<Output>> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Outputs>(&connection)?;
    let handle = queue.handle();
    let mut outputs = Outputs::default();
    let all: Vec<_> = globals.contents().with_list(|all| {
        let screens = all
            .iter()
            .filter(|it| it.interface == wl_output::WlOutput::interface().name);
        screens.map(|it| (it.name, it.version.min(2))).collect()
    });
    for (i, (name, version)) in all.into_iter().enumerate() {
        outputs.0.push(Output::default());
        globals
            .registry()
            .bind::<wl_output::WlOutput, _, _>(name, version, &handle, i);
    }
    queue.roundtrip(&mut outputs)?;
    Ok(outputs.0)
}

#[derive(Default)]
struct Outputs(Vec<Output>);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Outputs {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, usize> for Outputs {
    fn event(
        this: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = &mut this.0[*i];
        match event {
            wl_output::Event::Geometry {
                x, y, transform, ..
            } => {
                use wl_output::Transform::{self as Turned, Flipped90, Flipped270};
                output.position = (x, y);
                output.is_turned = matches!(
                    transform,
                    WEnum::Value(Turned::_90 | Turned::_270 | Flipped90 | Flipped270)
                );
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                refresh,
            } if flags.contains(wl_output::Mode::Current) => {
                (output.size, output.rate) = ((width, height), refresh);
            }
            _ => {}
        }
    }
}

/// Asks X11.
fn x11() -> Result<Vec<Output>> {
    use x11rb::connection::Connection as _;
    let (connection, screen) = x11rb::connect(None)?;
    let root = connection.setup().roots[screen].root;
    let about = connection
        .randr_get_screen_resources_current(root)?
        .reply()?;
    let mut outputs = Vec::new();
    for crtc in about.crtcs {
        let shown = connection
            .randr_get_crtc_info(crtc, about.config_timestamp)?
            .reply()?;
        let Some(mode) = about.modes.iter().find(|mode| mode.id == shown.mode) else {
            continue;
        };
        let all = u64::from(mode.htotal) * u64::from(mode.vtotal);
        outputs.push(Output {
            position: (shown.x.into(), shown.y.into()),
            size: (shown.width.into(), shown.height.into()),
            // (Its size does know.)
            is_turned: false,
            rate: (u64::from(mode.dot_clock) * 1000)
                .checked_div(all)
                .unwrap_or(0) as i32,
        });
    }
    Ok(outputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_that_is_shared_counts() {
        let output = |x, width, rate| Output {
            position: (x, 0),
            size: (width, 1080),
            is_turned: false,
            rate,
        };
        let all = [output(0, 1920, 59_940), output(1920, 2560, 143_998)];
        assert_eq!(fastest(&all, Some((0, 0)), None), Some(60));
        assert_eq!(fastest(&all, Some((1920, 0)), Some((1, 1))), Some(144));
        assert_eq!(fastest(&all, None, Some((1920, 1080))), Some(60));
        assert_eq!(fastest(&all, None, None), Some(144));
        assert_eq!(fastest(&[], None, None), None);
        assert_eq!(fastest(&[output(0, 1920, 0)], None, None), None);
    }

    #[test]
    fn the_size_of_a_screen_is_in_pixels_the_way_it_stands() {
        let output = |x, is_turned| Output {
            position: (x, 0),
            size: (2880, 1800),
            is_turned,
            rate: 60_000,
        };
        let all = [output(0, false), output(1920, true)];
        assert_eq!(size_at(&all, (0, 0)), Some((2880, 1800)));
        assert_eq!(size_at(&all, (1920, 0)), Some((1800, 2880)));
        assert_eq!(size_at(&all, (5, 0)), None);
    }
}
