//! What sharing a screen takes from the computer: capturing windows and screens, encoding them
//! on the GPU, decoding what others share, and showing it. And the sound that goes with it.
//!
//! All of it is Windows' for now.
#![cfg(windows)]

pub mod capture;
pub mod control;
pub mod decoder;
pub mod encoder;
pub mod gpu;
mod hevc;
pub mod scale;
mod shader;
pub mod share;
pub mod sound;
pub mod sources;
pub mod surface;
pub mod timer;
pub mod watch;

#[cfg(test)]
mod testing;

use anyhow::{Context as _, Result};
use bytes::Bytes;
use std::{
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::Duration,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;

/// The way to the server.
pub trait Network: Send + Sync + 'static {
    fn send(&self, datagram: Bytes);

    /// How long it takes there and back.
    fn rtt(&self) -> Duration;
}

/// Locks what's only ever left in order. So when a thread crashes, those it shares something
/// with, like the one for the network, don't.
fn lock<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does something if the thread crashes: without a word, one would wait for it forever.
struct IfCrashed<F: Fn()>(F);

impl<F: Fn()> Drop for IfCrashed<F> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0();
        }
    }
}

/// What's told then.
const CRASHED: &str = "something unexpected went wrong";

/// Lets any thread use Windows' components (COM).
fn start_com() -> Result<()> {
    static STARTED: OnceLock<windows::core::Result<()>> = OnceLock::new();
    let started = STARTED.get_or_init(|| unsafe { CoIncrementMTAUsage().map(drop) });
    started.clone().context("starting COM")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_crash_is_told_and_does_not_spread() {
        let (number, told) = (Arc::new(Mutex::new(1)), Arc::new(Mutex::new(false)));
        let shared = (number.clone(), told.clone());
        let crash = thread::spawn(move || {
            let (number, told) = shared;
            let _guard = IfCrashed(|| *lock(&told) = true);
            *lock(&number) = 2;
            let _held = lock(&number);
            panic!("this is meant to happen");
        });
        assert!(crash.join().is_err());
        assert!(*lock(&told));
        assert_eq!(*lock(&number), 2);
    }
}
