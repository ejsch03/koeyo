//! Windows' clock.

use std::{
    marker::PhantomData,
    sync::{Mutex, PoisonError},
};
use windows::Win32::{
    Media::{timeBeginPeriod, timeEndPeriod},
    System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    },
    System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    },
};

/// How many there are.
static TIMERS: Mutex<usize> = Mutex::new(0);

/// While there's one, waiting takes as long as it's meant to: to the millisecond, instead of
/// up to 16 longer. (That takes a little power.)
///
/// That's also while nobody sees this program's windows, as when a game is shared that fills
/// the screen. Windows takes that for a reason to slow a program down, and its clock with it.
pub struct FineTimer(());

impl FineTimer {
    pub fn start() -> Self {
        unsafe { timeBeginPeriod(1) };
        let mut timers = TIMERS.lock().unwrap_or_else(PoisonError::into_inner);
        if *timers == 0 {
            never_slow_down(true);
        }
        *timers += 1;
        Self(())
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        let mut timers = TIMERS.lock().unwrap_or_else(PoisonError::into_inner);
        *timers -= 1;
        if *timers == 0 {
            never_slow_down(false);
        }
        unsafe { timeEndPeriod(1) };
    }
}

/// While there's one, the screens stay on, though nobody may touch anything: whoever watches
/// doesn't, and neither may the one whose screen is watched.
///
/// It's to be dropped by the thread that started it.
pub struct Awake(PhantomData<*const ()>);

impl Awake {
    pub fn start() -> Self {
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
        };
        Self(PhantomData)
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// Has Windows run this program at full speed whether it's seen or not, or as Windows sees fit.
fn never_slow_down(never: bool) {
    let what =
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION | PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        // What's decided here, and for which of that it's yes.
        ControlMask: if never { what } else { 0 },
        StateMask: 0,
    };
    let set = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of_val(&state) as u32,
        )
    };
    if let Err(e) = set {
        // Windows 10 doesn't know of the clock, and doesn't slow it down.
        tracing::debug!("can't keep Windows from slowing this down: {e}");
    }
}
