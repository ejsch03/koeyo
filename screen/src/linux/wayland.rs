//! What koeyo has to say to Wayland itself, as what draws its window doesn't: over the same
//! connection, but with queues of its own, so neither takes what's for the other.

use super::signal::Signal;
use anyhow::Result;
use std::{
    ffi::c_void,
    io::ErrorKind,
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use wayland_backend::client::{Backend, ObjectId, WaylandError};
use wayland_client::{Connection, EventQueue, Proxy, protocol::wl_surface::WlSurface};

/// The app's own connection.
///
/// # Safety
/// It must be a `wl_display`, which must last as long as this is used.
pub unsafe fn connection(display: NonNull<c_void>) -> Connection {
    // SAFETY: that's up to the caller.
    let backend = unsafe { Backend::from_foreign_display(display.as_ptr().cast()) };
    Connection::from_backend(backend)
}

/// One of the app's windows.
///
/// # Safety
/// It must be a `wl_surface` of that connection.
pub unsafe fn window(connection: &Connection, window: NonNull<c_void>) -> Result<WlSurface> {
    // SAFETY: that's up to the caller.
    let surface = unsafe { ObjectId::from_ptr(WlSurface::interface(), window.as_ptr().cast()) };
    Ok(WlSurface::from_id(connection, surface?)?)
}

/// Passes on what the desktop says, on a thread of its own, until this is dropped.
pub struct Listening {
    signal: Signal,
    over: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Listening {
    /// Whatever comes for `queue` is passed on to `state`. `then` is called after that, and when
    /// `signal` wakes it, and says how long there's nothing else to do.
    pub fn start<S: Send + 'static>(
        name: &str,
        signal: Signal,
        connection: Connection,
        mut queue: EventQueue<S>,
        mut state: S,
        mut then: impl FnMut(&mut S) -> Option<Duration> + Send + 'static,
    ) -> Result<Self> {
        let over = Arc::new(AtomicBool::new(false));
        let (wakes, is_over) = (signal.clone(), over.clone());
        let run = move || {
            while !is_over.load(Ordering::Relaxed) {
                if let Err(e) = queue.dispatch_pending(&mut state) {
                    return tracing::warn!("the desktop tells nothing anymore: {e}");
                }
                let wait = then(&mut state);
                let _ = connection.flush();
                if let Err(e) = wait_for(&queue, &wakes, wait) {
                    return tracing::warn!("the desktop tells nothing anymore: {e}");
                }
            }
            // (Whatever it still has to say to the desktop.)
            drop(state);
            let _ = connection.flush();
        };
        let thread = thread::Builder::new().name(name.into()).spawn(run)?;
        Ok(Self {
            signal,
            over,
            thread: Some(thread),
        })
    }
}

impl Drop for Listening {
    /// It's over once this returns.
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
        self.signal.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Waits until there's something in the queue, or it's woken, or it's time.
fn wait_for<S>(
    queue: &EventQueue<S>,
    signal: &Signal,
    at_most: Option<Duration>,
) -> Result<(), WaylandError> {
    // (If there's something already, there's nothing to wait for.)
    let Some(reading) = queue.prepare_read() else {
        return Ok(());
    };
    if !signal.wait_with(reading.connection_fd(), at_most) {
        return Ok(());
    }
    // Each thread that waits reads, or says that it won't: whoever is first reads for all.
    match reading.read() {
        Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        other => other.map(drop),
    }
}
