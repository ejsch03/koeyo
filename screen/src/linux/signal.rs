//! Waking a thread that waits for a file, such as a socket.

use anyhow::Result;
use rustix::{
    event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll},
    io,
};
use std::{
    os::fd::{BorrowedFd, OwnedFd},
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct Signal(Arc<OwnedFd>);

impl Signal {
    pub fn new() -> Result<Self> {
        let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
        Ok(Self(Arc::new(eventfd(0, flags)?)))
    }

    pub fn wake(&self) {
        // (It only fails if it was woken countless times already.)
        let _ = io::write(&*self.0, &1u64.to_ne_bytes());
    }

    /// Waits until this is woken, or for so long.
    pub fn wait(&self, at_most: Option<Duration>) -> bool {
        self.wait_for(&mut [PollFd::new(&*self.0, PollFlags::IN)], at_most)
    }

    /// Waits until there's something to read from a file, or this is woken, or for so long.
    /// Returns whether there's something.
    pub fn wait_with(&self, file: BorrowedFd<'_>, at_most: Option<Duration>) -> bool {
        let file = PollFd::from_borrowed_fd(file, PollFlags::IN);
        let mut from = [file, PollFd::new(&*self.0, PollFlags::IN)];
        self.wait_for(&mut from, at_most)
    }

    fn wait_for(&self, from: &mut [PollFd<'_>], at_most: Option<Duration>) -> bool {
        let time = at_most.and_then(|time| Timespec::try_from(time).ok());
        // (Something may interrupt it: then it's as if there was nothing.)
        let any = poll(from, time.as_ref()).is_ok() && !from[0].revents().is_empty();
        let _ = io::read(&*self.0, &mut [0; 8]);
        any
    }
}
