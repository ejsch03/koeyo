//! What a song sounds like, as far as it's loaded: whatever loads it writes, and the deck reads.

use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::Notify;

/// Samples per second, as songs come.
pub const RATE: usize = 44_100;

/// Left and right.
pub type Sample = [f32; 2];

/// How much is loaded ahead at most. Longer than a download may stall before it's tried again,
/// so that nobody hears that.
pub const AHEAD: Duration = Duration::from_secs(10);

const ROOM: usize = RATE * AHEAD.as_secs() as usize;

/// Both ends of it.
#[derive(Clone, Default)]
pub struct Tape(Arc<Shared>);

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// For the writer, when there's room again or nobody reads anymore.
    room: Condvar,
    closed: Notify,
}

#[derive(Default)]
struct State {
    samples: VecDeque<Sample>,
    /// The writer is done.
    over: bool,
    /// The reader is.
    closed: bool,
    /// Something was written.
    begun: bool,
    /// The reader gave up waiting for it.
    given_up: bool,
}

impl Tape {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap()
    }

    /// Writes samples, waiting for room. `false` if nobody reads anymore.
    pub fn write(&self, mut samples: &[Sample]) -> bool {
        let mut state = self.state();
        while !samples.is_empty() {
            if state.closed {
                return false;
            }
            let room = ROOM.saturating_sub(state.samples.len());
            if room == 0 {
                state = self.0.room.wait(state).unwrap();
                continue;
            }
            let (now, later) = samples.split_at(room.min(samples.len()));
            state.samples.extend(now);
            state.begun = true;
            samples = later;
        }
        !state.closed
    }

    /// Nothing more is written.
    pub fn end(&self) {
        self.state().over = true;
    }

    /// Waits until nobody reads anymore.
    pub async fn closed(&self) {
        loop {
            let closed = self.0.closed.notified();
            if self.state().closed {
                return;
            }
            closed.await;
        }
    }

    /// Whether it was given up on because nothing came. (A song that was skipped wasn't.)
    pub fn was_given_up(&self) -> bool {
        self.state().given_up
    }

    /// Whether nobody reads anymore.
    pub fn is_closed(&self) -> bool {
        self.state().closed
    }

    pub fn has_begun(&self) -> bool {
        self.state().begun
    }

    /// Reads into `out`. Returns how much.
    pub fn read(&self, out: &mut [Sample]) -> usize {
        let mut state = self.state();
        let count = out.len().min(state.samples.len());
        for (out, sample) in out.iter_mut().zip(state.samples.drain(..count)) {
            *out = sample;
        }
        if count > 0 {
            self.0.room.notify_one();
        }
        count
    }

    /// How much there is to read.
    pub fn ready(&self) -> usize {
        self.state().samples.len()
    }

    /// Whether all of it is written.
    pub fn is_over(&self) -> bool {
        self.state().over
    }

    /// Whether all of it is read.
    pub fn is_done(&self) -> bool {
        let state = self.state();
        state.over && state.samples.is_empty()
    }

    /// Nothing more is read.
    pub fn close(&self) {
        self.state().closed = true;
        self.0.room.notify_all();
        self.0.closed.notify_one();
    }

    /// Nothing more is read, as nothing came.
    pub fn give_up(&self) {
        self.state().given_up = true;
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn what_is_written_is_read_in_order() {
        let tape = Tape::new();
        let writer = tape.clone();
        let wrote = thread::spawn(move || {
            let samples: Vec<Sample> = (0..ROOM * 2).map(|i| [i as f32, -(i as f32)]).collect();
            let wrote = writer.write(&samples);
            writer.end();
            wrote
        });
        let mut read = Vec::new();
        let mut out = [[0.0; 2]; 1000];
        while !tape.is_done() {
            let count = tape.read(&mut out);
            read.extend_from_slice(&out[..count]);
            thread::yield_now();
        }
        assert!(wrote.join().unwrap());
        assert_eq!(read.len(), ROOM * 2);
        assert!(read.iter().enumerate().all(|(i, s)| s[0] == i as f32));
        assert!(tape.has_begun() && !tape.was_given_up());
    }

    #[tokio::test]
    async fn a_writer_that_waits_for_room_stops_once_nobody_reads() {
        let tape = Tape::new();
        let writer = tape.clone();
        let wrote = thread::spawn(move || writer.write(&vec![[0.0; 2]; ROOM + 1]));
        while tape.ready() < ROOM {
            thread::yield_now();
        }
        tape.give_up();
        assert!(!wrote.join().unwrap());
        tape.closed().await;
        assert!(tape.was_given_up());
    }
}
