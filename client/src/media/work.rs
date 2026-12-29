//! Who makes pictures as large as they show, beside what the window does: a few threads.

use super::{Decoded, Movie, Players, Still};
use std::{
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;

/// How many still pictures are decoded at once: each takes as much memory as it's large, until
/// it's made as small as it shows.
const AT_ONCE: usize = 3;

pub struct Workers {
    stills: Arc<Stills>,
    movies: mpsc::Sender<Movie>,
}

impl Workers {
    /// `decoded` takes what comes of it.
    pub fn start(decoded: UnboundedSender<Decoded>) -> Self {
        let stills = Arc::new(Stills::default());
        for _ in 0..AT_ONCE.min(thread::available_parallelism().map_or(1, usize::from)) {
            let (stills, decoded) = (stills.clone(), decoded.clone());
            start("pictures", move || stills.work(&decoded));
        }
        let (movies, orders) = mpsc::channel();
        start("GIFs", move || play(&orders, &decoded));
        Self { stills, movies }
    }

    pub fn decode(&self, still: Still) {
        self.stills.add(still);
    }

    pub fn follow(&self, order: Movie) {
        // (Without the thread, nothing moves.)
        let _ = self.movies.send(order);
    }
}

fn start(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(e) = thread::Builder::new().name(name.into()).spawn(work) {
        warn!("pictures won't show: {e}");
    }
}

/// Those that wait for it. The last goes first: it's the newest message's, which is looked at.
#[derive(Default)]
struct Stills {
    waiting: Mutex<Vec<Still>>,
    more: Condvar,
}

impl Stills {
    fn add(&self, still: Still) {
        self.waiting.lock().unwrap().push(still);
        self.more.notify_one();
    }

    fn next(&self) -> Still {
        let mut waiting = self.waiting.lock().unwrap();
        loop {
            match waiting.pop() {
                Some(next) => return next,
                None => waiting = self.more.wait(waiting).unwrap(),
            }
        }
    }

    fn work(&self, decoded: &UnboundedSender<Decoded>) {
        loop {
            if let Some(done) = self.next().decode()
                && decoded.send(done).is_err()
            {
                return;
            }
        }
    }
}

fn play(orders: &mpsc::Receiver<Movie>, decoded: &UnboundedSender<Decoded>) {
    let mut players = Players::default();
    while let Ok(order) = orders.recv() {
        if let Some(done) = players.follow(order)
            && decoded.send(done).is_err()
        {
            return;
        }
    }
}
