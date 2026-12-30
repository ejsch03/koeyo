//! What the app and the rest of this crate say of sharing and watching: the same whatever system
//! koeyo runs on, while what does it isn't (see the crate's own documentation).

pub mod capture {
    /// What to capture. (Windows' numbers for them.)
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
    pub enum Target {
        Window(isize),
        Screen(isize),
    }
}

pub mod encoder {
    /// What an encoder starts with.
    #[derive(Clone, Copy, Debug)]
    pub struct EncoderConfig {
        /// In bits per second; [`Encoder::set_bitrate`] changes it later.
        pub bitrate: u32,
        /// How many frames there are per second, at most: each gets such a share of the bitrate.
        pub fps: u32,
    }

    /// Where an encoder puts the frame it encodes.
    // (Browsers only hand it over whole.)
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub trait Out {
        /// The frame, empty to begin with; the encoder adds to it.
        fn frame(&mut self) -> &mut Vec<u8>;

        /// What [`Out::frame`] has is the start of the frame as it will be, which is predicted
        /// from `depth` frames before: it may go out while the rest is encoded. Called again as
        /// more is there.
        fn early(&mut self, depth: u8) {
            let _ = depth;
        }

        /// What [`Out::early`] offered isn't the start of the frame after all (or it's
        /// predicted otherwise): the frame mustn't reach anyone who got some of that.
        fn spoiled(&mut self) {}
    }

    /// The smallest picture encoded: NVENC takes none much narrower, and NVIDIA's decoders none that's
    /// lower (129 and 144 on an RTX 3070).
    pub const LEAST_SIZE: (u32, u32) = (192, 144);

    /// The size of the picture a `width`x`height` frame is encoded in. 4:2:0 video needs even
    /// dimensions, so an odd edge row or column is cropped; small windows get a black border.
    pub fn picture_size(width: u32, height: u32) -> (u32, u32) {
        (
            (width & !1).max(LEAST_SIZE.0),
            (height & !1).max(LEAST_SIZE.1),
        )
    }
}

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
        #[cfg(any(windows, target_os = "linux"))]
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
    #[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
    pub struct Thumbnail {
        pub pixels: Vec<u8>,
        pub size: (u32, u32),
    }
}

pub mod film {
    use std::time::Duration;

    /// How it goes with a video that's played.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct State {
        /// How large its pictures are, once there's one to show. (0 if there are none in it.)
        pub size: Option<(u32, u32)>,
        /// How long it is, if that's known.
        pub length: Option<Duration>,
        /// How far it is.
        pub at: Duration,
        /// It isn't paused, nor over.
        pub plays: bool,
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
            let near = |fit: i64, own: i64| (fit - own).abs() <= i64::from(SNAP);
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
    use std::{sync::Arc, time::Duration};

    /// Whoever hears what happens. (In a browser, it's all one thread.)
    #[cfg(not(target_arch = "wasm32"))]
    pub type Tell = Arc<dyn Fn(Event) + Send + Sync>;
    #[cfg(target_arch = "wasm32")]
    pub type Tell = Arc<dyn Fn(Event)>;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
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
    #[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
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
        /// Windows doesn't let whoever controls it move the pointer.
        Blocked,
        /// Nobody can control it, for that reason if the user doesn't know it: some desktops ask
        /// them.
        Refused(Option<String>),
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    #[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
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
    #[cfg(target_arch = "wasm32")]
    use koeyo_common::input::Look;
    use std::time::Duration;

    #[derive(Clone, Debug, PartialEq)]
    #[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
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
        /// How the sharer's pointer looks, for whom it's lent to: that's up to the page.
        #[cfg(target_arch = "wasm32")]
        Pointer(Look),
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    #[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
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
