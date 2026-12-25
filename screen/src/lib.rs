//! What sharing a screen takes from the computer: capturing windows and screens, encoding them
//! on the GPU, decoding what others share, and showing it. And the sound that goes with it.
//!
//! Windows and Linux each have their own way to do that. What's the same is what's sent when, and
//! to whom ([`share`]), and what's made of it at the other end ([`watch`]): they find the rest
//! under the same names, whatever the system. Linux' is in `linux`. Elsewhere there's what the
//! app uses of it all the same, which says that it can't be done there (`elsewhere.rs`), and
//! [`SUPPORTED`] says so first.

mod kinds;

#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
mod clocks;
#[cfg(windows)]
pub mod control;
#[cfg(windows)]
pub mod decoder;
#[cfg(any(windows, target_os = "linux"))]
pub mod encoder;
#[cfg(windows)]
pub mod gpu;
#[cfg(any(windows, target_os = "linux"))]
mod hevc;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
pub mod scale;
#[cfg(windows)]
mod shader;
#[cfg(any(windows, target_os = "linux"))]
pub mod share;
#[cfg(windows)]
pub mod sound;
#[cfg(windows)]
pub mod sources;
#[cfg(windows)]
pub mod surface;
#[cfg(windows)]
pub mod timer;
#[cfg(any(windows, target_os = "linux"))]
pub mod watch;

#[cfg(target_os = "linux")]
pub use linux::{capture, portal, signal, sound, sources, surface, wayland};
#[cfg(target_os = "linux")]
use linux::{clocks, control, decoder, gpu, timer};

#[cfg(all(test, any(windows, target_os = "linux")))]
mod testing;

#[cfg(not(any(windows, target_os = "linux")))]
mod elsewhere;
#[cfg(not(any(windows, target_os = "linux")))]
pub use elsewhere::{capture, share, sound, sources, surface, watch};

#[cfg(windows)]
use anyhow::{Context as _, Result};
use bytes::Bytes;
#[cfg(windows)]
use std::sync::OnceLock;
use std::time::Duration;
#[cfg(any(windows, target_os = "linux"))]
use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
};
#[cfg(windows)]
use windows::Win32::System::Com::CoIncrementMTAUsage;

/// Whether screens can be shared and watched here.
pub const SUPPORTED: bool = cfg!(any(windows, target_os = "linux"));

/// Whether a viewer can be handed control of what's shared here, or be handed someone else's.
pub const CONTROLLED: bool = cfg!(any(windows, target_os = "linux"));

/// The way to the server.
pub trait Network: Send + Sync + 'static {
    fn send(&self, datagram: Bytes);

    /// How long it takes there and back.
    fn rtt(&self) -> Duration;

    /// How long datagrams may be.
    fn room(&self) -> usize;
}

/// Locks what's only ever left in order. So when a thread crashes, those it shares something
/// with, like the one for the network, don't.
#[cfg(any(windows, target_os = "linux"))]
fn lock<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does something if the thread crashes: without a word, one would wait for it forever.
#[cfg(any(windows, target_os = "linux"))]
struct IfCrashed<F: Fn()>(F);

#[cfg(any(windows, target_os = "linux"))]
impl<F: Fn()> Drop for IfCrashed<F> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0();
        }
    }
}

/// What's told then.
#[cfg(any(windows, target_os = "linux"))]
const CRASHED: &str = "something unexpected went wrong";

/// Lets any thread use Windows' components (COM).
#[cfg(windows)]
fn start_com() -> Result<()> {
    static STARTED: OnceLock<windows::core::Result<()>> = OnceLock::new();
    let started = STARTED.get_or_init(|| unsafe { CoIncrementMTAUsage().map(drop) });
    started.clone().context("starting COM")
}

#[cfg(all(test, any(windows, target_os = "linux")))]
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
