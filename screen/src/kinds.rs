//! What the app and the rest of this crate say of sharing and watching: the same whatever system
//! koeyo runs on, while what does it isn't (see the crate's own documentation).

pub mod capture {
    /// What to capture. (Windows' numbers for them.)
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Target {
        Window(isize),
        Screen(isize),
    }
}

/// Not everything is said of every system.
#[cfg(any(windows, target_os = "linux"))]
pub mod work {
    use std::{ops::AddAssign, time::Duration};

    /// Pictures that a GPU encoded or decoded.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Work {
        pub pixels: u64,
        pub took: Duration,
    }

    impl Work {
        /// Decoding so many pixels, and drawing them. The GPU doesn't say how long that takes, so
        /// it's what it takes an RTX 3070 with nothing else to do: 5 ms for a picture of
        /// 2560x1440, and 10 to 17 for one of 3840x2160.
        pub fn decoding(pixels: u64) -> Self {
            const EACH: f64 = 1.6e-9;
            Self {
                pixels,
                took: Duration::from_secs_f64(pixels as f64 * EACH),
            }
        }
    }

    impl AddAssign for Work {
        fn add_assign(&mut self, other: Self) {
            self.pixels += other.pixels;
            self.took += other.took;
        }
    }
}

pub mod sources {
    use super::capture::Target;

    /// Something to share.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Source {
        pub target: Target,
        /// A window's title, or which screen it is.
        pub name: String,
        /// The window's app, or the screen's size.
        pub detail: String,
    }

    /// A small picture: red, green, blue and alpha for each pixel.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Thumbnail {
        pub pixels: Vec<u8>,
        pub size: (u32, u32),
    }
}

pub mod surface {
    /// A part of a window, in pixels from its top left.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Area {
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
    }

    /// A picture is shown in its own size, pixel by pixel, if it's at most this much larger or
    /// smaller than what there's room for.
    const SNAP: i32 = 2;

    impl Area {
        /// The largest one within this that has a picture's proportions, in the middle.
        pub fn fit(self, (width, height): (u32, u32)) -> Self {
            if width == 0 || height == 0 {
                return self;
            }
            let (room_x, room_y) = (i64::from(self.width), i64::from(self.height));
            let (x, y) = (i64::from(width), i64::from(height));
            let (fit_x, fit_y) = match room_x * y <= room_y * x {
                true => (room_x, (room_x * y + x / 2) / x),
                false => ((room_y * x + y / 2) / y, room_y),
            };
            let near = |fit: i64, own: i64| (fit - own).abs() <= SNAP.into();
            let (fit_x, fit_y) = match near(fit_x, x) && near(fit_y, y) {
                true => (x, y),
                false => (fit_x, fit_y),
            };
            Self {
                x: self.x + ((room_x - fit_x) / 2) as i32,
                y: self.y + ((room_y - fit_y) / 2) as i32,
                width: fit_x as i32,
                height: fit_y as i32,
            }
        }
    }
}

pub mod share {
    use super::capture::Target;
    use koeyo_common::proto::SessionId;
    use std::time::Duration;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Settings {
        pub target: Target,
        /// Pictures per second, at most (more or less, to go with what the screen shows).
        pub fps: u32,
        /// Bits per second, at most.
        pub bitrate: u32,
        /// For games: every picture that the screen shows, whatever `fps` says, and the GPU's
        /// time before the game's (see `share/head_start.rs`).
        pub game: bool,
    }

    #[derive(Clone, Debug, PartialEq)]
    pub enum Event {
        /// The server has to give this viewer this rendition from now on.
        Give(SessionId, u8),
        /// How it goes, twice per second while someone watches.
        Goes(Stats),
        /// It ended by itself: the window closed, or this went wrong.
        Ended(Option<String>),
        /// Whether the mouse and keyboard of the viewer who controls it do something here now.
        Held(bool),
        /// The user took control back, with the keys that do so.
        TakenBack,
        /// Nobody can control it, for that reason if the user doesn't know it: some desktops ask
        /// them.
        Refused(Option<String>),
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct Stats {
        pub size: (u32, u32),
        pub fps: f32,
        /// What's sent in all, in bits per second.
        pub bitrate: u32,
        /// How long new pictures take from being on the screen to being sent.
        pub took: Duration,
    }
}

pub mod watch {
    use super::sources::Thumbnail;
    use std::time::Duration;

    #[derive(Clone, Debug, PartialEq)]
    pub enum Event {
        /// Pictures have this size now. The first one comes with it.
        Size((u32, u32)),
        /// How it goes, twice per second.
        Goes(Stats),
        /// This went wrong, and it's over.
        Failed(String),
        /// Whether the user's mouse and keyboard are the sharer's now.
        Holds(bool),
        /// What shows, as a small picture that the app asked for.
        Looks(Thumbnail),
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct Stats {
        pub fps: f32,
        /// What comes, in bits per second.
        pub bitrate: u32,
        /// How long it takes from the sharer's screen to this one, if that's known.
        pub latency: Option<Duration>,
        /// The share of packets that get lost.
        pub loss: f32,
    }
}
