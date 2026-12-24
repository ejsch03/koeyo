//! Full speed for the GPU, while video takes that.
//!
//! A GPU chooses its speed by what it draws; what it encodes and decodes doesn't count. With
//! nothing else to do, an RTX 3070 runs at less than half of its speed, and takes up to 13 ms
//! instead of 4 to encode a picture of 2560x1440. If there are 60 of those a second, they come
//! late and at odd times. NVIDIA's driver has the GPU run at full speed if it's asked to, which
//! games do for less delay ("Reflex Boost").
//!
//! That takes 15 to 25 W more. So it's only asked for while the GPU would be busy with video most
//! of the time otherwise, and never on battery. (Next to a game that keeps the GPU busy, it runs
//! at full speed anyway.)

use crate::gpu::Gpu;
use std::{ffi::c_void, mem, ops::AddAssign, sync::OnceLock, time::Duration};
use windows::{
    Win32::System::{
        LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
    },
    core::{Interface, s, w},
};

/// How much of the time the GPU may be busy with video before it's asked for full speed.
const MOST: f64 = 0.6;

/// It isn't asked anymore if it would be busy for less than this without, for so long.
const LITTLE: f64 = 0.4;
const PATIENCE: Duration = Duration::from_secs(5);

/// Without, everything takes at most this many times as long. (An RTX 3070 takes 3.5 times as
/// long to encode.)
const SLOWEST: f64 = 4.0;

/// Pictures that a GPU encoded or decoded.
#[derive(Clone, Copy, Debug, Default)]
pub struct Work {
    pub pixels: u64,
    pub took: Duration,
}

impl Work {
    /// Decoding so many pixels, and drawing them. The GPU doesn't say how long that takes, so
    /// it's what it takes an RTX 3070 with nothing else to do: 5 ms for a picture of 2560x1440,
    /// and 10 to 17 for one of 3840x2160.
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

/// Has a GPU run at full speed for as long as that's needed (see above).
pub struct Clocks {
    gpu: Gpu,
    /// `None` if it can't be asked.
    ask: Option<SetSleepMode>,
    need: Need,
    full: bool,
}

impl Clocks {
    pub fn new(gpu: &Gpu) -> Self {
        Self {
            gpu: gpu.clone(),
            ask: gpu.is_nvidia.then(set_sleep_mode).flatten(),
            need: Need::default(),
            full: false,
        }
    }

    /// The GPU did this within the last `time`. To be called about twice a second.
    pub fn follow(&mut self, work: Work, time: Duration) {
        if self.ask.is_none() {
            return;
        }
        let full = self.need.follow(work, time) && !is_on_battery();
        if full != self.full {
            self.set(full);
        }
    }

    fn set(&mut self, full: bool) {
        let Some(ask) = self.ask else {
            return;
        };
        let mut mode = SleepMode {
            version: mem::size_of::<SleepMode>() as u32 | 1 << 16,
            low_latency: 0,
            boost: full.into(),
            min_interval_us: 0,
            markers: 0,
            reserved: [0; 31],
        };
        // SAFETY: the device is there, and the driver says that it knows this.
        let status = unsafe { ask(self.gpu.device.as_raw(), &mut mode) };
        tracing::debug!(gpu = self.gpu.name, full, status, "the GPU's speed");
        self.full = full && status == 0;
        if status != 0 {
            self.ask = None;
        }
    }
}

impl Drop for Clocks {
    fn drop(&mut self) {
        if self.full {
            self.set(false);
        }
    }
}

/// Whether full speed is needed.
#[derive(Debug, Default)]
struct Need {
    full: bool,
    /// How many seconds each pixel takes without it.
    cost: f64,
    /// For how long there has been little to do.
    calm: Duration,
}

impl Need {
    /// This was done within the last `time`.
    fn follow(&mut self, work: Work, time: Duration) -> bool {
        let cost = work.took.as_secs_f64() / work.pixels.max(1) as f64;
        // How much of the time that makes of these pixels.
        let busy = |cost: f64| cost * work.pixels as f64 / time.as_secs_f64().max(f64::EPSILON);
        if !self.full {
            self.cost = cost;
            self.full = busy(cost) > MOST;
            self.calm = Duration::ZERO;
            return self.full;
        }
        if work.pixels > 0 {
            // It may have taken long because of a game, which is gone.
            self.cost = self.cost.min(cost * SLOWEST);
        }
        self.calm = match busy(self.cost) < LITTLE {
            true => self.calm + time,
            false => Duration::ZERO,
        };
        self.full = self.calm < PATIENCE;
        self.full
    }
}

/// (Where there's no battery, that isn't known, or it's on mains.)
fn is_on_battery() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    let asked = unsafe { GetSystemPowerStatus(&mut status) };
    asked.is_ok() && status.ACLineStatus == 0
}

/// `NV_SET_SLEEP_MODE_PARAMS_V1`, as NVIDIA's `nvapi.h` has it.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    /// Full speed, whatever there is to do. (It needs nothing of the rest.)
    boost: u8,
    min_interval_us: u32,
    markers: u8,
    reserved: [u8; 31],
}

/// `NvAPI_D3D_SetSleepMode`, which returns 0 if it's done.
type SetSleepMode = unsafe extern "C" fn(device: *mut c_void, mode: *mut SleepMode) -> i32;

/// Loads the driver's library, once. `None` if it's not there or doesn't know this.
fn set_sleep_mode() -> Option<SetSleepMode> {
    type Query = unsafe extern "C" fn(id: u32) -> *const c_void;
    type Initialize = unsafe extern "C" fn() -> i32;
    // Functions go by numbers, which are in NVIDIA's `nvapi_interface.h`.
    const INITIALIZE: u32 = 0x0150_e828;
    const SET_SLEEP_MODE: u32 = 0xac1c_a9e0;
    static LOADED: OnceLock<Option<SetSleepMode>> = OnceLock::new();
    // SAFETY: the library stays loaded, and what it returns is as declared there.
    *LOADED.get_or_init(|| unsafe {
        let library = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let query = GetProcAddress(library, s!("nvapi_QueryInterface"))?;
        let query = mem::transmute::<unsafe extern "system" fn() -> isize, Query>(query);
        let initialize = query(INITIALIZE);
        let set = query(SET_SLEEP_MODE);
        if initialize.is_null() || set.is_null() {
            return None;
        }
        let initialize = mem::transmute::<*const c_void, Initialize>(initialize);
        (initialize() == 0).then(|| mem::transmute::<*const c_void, SetSleepMode>(set))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    /// So many pictures in half a second, which take so many milliseconds each.
    fn follow(need: &mut Need, pictures: u32, millis: f64) -> bool {
        let work = Work {
            pixels: u64::from(pictures) * 2560 * 1440,
            took: Duration::from_secs_f64(f64::from(pictures) * millis / 1e3),
        };
        need.follow(work, Duration::from_millis(500))
    }

    #[test]
    fn full_speed_is_for_when_there_is_much_to_do() {
        let mut need = Need::default();
        assert!(!follow(&mut need, 0, 0.0));
        assert!(!follow(&mut need, 30, 8.0), "it gets by");
        assert!(follow(&mut need, 30, 13.0));
        // It takes less now, but only since it's at full speed.
        for _ in 0..50 {
            assert!(follow(&mut need, 30, 4.0));
        }
        // A pause isn't the end of it.
        for _ in 0..9 {
            assert!(follow(&mut need, 0, 0.0));
        }
        assert!(follow(&mut need, 30, 4.0));
        for _ in 0..9 {
            assert!(follow(&mut need, 10, 4.0));
        }
        assert!(!follow(&mut need, 10, 4.0));
        assert!(!follow(&mut need, 10, 13.0));
        assert!(follow(&mut need, 30, 13.0), "and it may begin again");
    }

    #[test]
    fn games_do_not_count_once_they_are_gone() {
        let mut need = Need::default();
        // Each picture waits for the game's.
        assert!(follow(&mut need, 20, 23.0) && follow(&mut need, 20, 23.0));
        // At rest, it would take no more than 12 ms.
        for _ in 0..9 {
            assert!(follow(&mut need, 15, 3.0));
        }
        assert!(!follow(&mut need, 15, 3.0));
    }

    #[test]
    fn only_large_pictures_are_much_to_decode() {
        let is_much = |width: u64, height: u64, fps: u64| {
            let work = Work::decoding(width * height * fps);
            Need::default().follow(work, Duration::from_secs(1))
        };
        assert!(!is_much(1920, 1080, 60) && !is_much(2560, 1440, 60));
        assert!(!is_much(3840, 2160, 30));
        assert!(is_much(3840, 2160, 60) && is_much(2560, 1440, 144));
    }

    #[test]
    fn drivers_can_be_asked() {
        for gpu in testing::gpus() {
            let mut clocks = Clocks::new(&gpu);
            if clocks.ask.is_some() {
                clocks.set(true);
                assert!(clocks.full, "{}", gpu.name);
                clocks.set(false);
                assert!(clocks.ask.is_some() && !clocks.full, "{}", gpu.name);
            }
        }
    }
}
