//! Sharing a window or a screen: captured while someone watches, encoded on the GPU, and sent
//! to the server, which passes it on.

mod audience;
mod broadcast;
mod detail;
#[cfg(windows)]
mod head_start;
mod pace;
#[cfg(windows)]
mod picture;
mod quality;
mod renditions;

pub use crate::kinds::share::{Event, Settings, Stats};
#[cfg(target_os = "linux")]
use crate::linux::{head_start, picture};
use crate::{
    CRASHED, IfCrashed, Network,
    capture::{Capture, Waker, can_hide_pointer},
    clocks::{Clocks, Work},
    control::act::{self, Controlled, Terms},
    encoder::EncoderConfig,
    gpu::Gpu,
    kinds::share::Tell,
    lock,
    timer::{Awake, FineTimer},
};
use anyhow::{Context as _, Result};
use audience::Audience;
use broadcast::Wire;
use bytes::Bytes;
use head_start::HeadStart;
use koeyo_common::{
    datagram::{self, Kind},
    proto::{Loan, SessionId, Wishes},
    video::{Clock, Missing, Report},
};
use picture::Picture;
use renditions::Renditions;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// How often viewers are told how late pictures are, and this client how it goes.
const CLOCK: Duration = Duration::from_millis(500);

/// While nobody watches, it's checked this often whether the window is still there.
const IDLE: Duration = Duration::from_secs(1);

/// Less than any screen shows a picture for. All of them are captured, and it's up to
/// [`pace`] which are sent: Windows would leave out those that an app showed too early.
const EVERY: Duration = Duration::from_millis(1);

/// In game mode, every picture that the screen shows is sent, up to this many a second.
const GAME_FPS: u32 = 240;

/// The GPU is open for so long before someone watches, or after: opening it takes longer than all
/// else that there is to do until they see something. (But it takes much memory.)
const OPEN: Duration = Duration::from_secs(30);

/// What fails is tried again, unless it just was: the GPU may have been reset.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// Something that's shared. It ends when this is dropped.
pub struct Share {
    audience: Arc<Audience>,
    wire: Arc<Wire>,
    orders: Arc<Orders>,
    tell: Tell,
    /// The viewer who controls it.
    lent: Mutex<Option<(SessionId, Controlled)>>,
}

struct Orders {
    settings: Mutex<Settings>,
    /// Whether the pointer is to be in the pictures.
    pictured: AtomicBool,
    over: AtomicBool,
}

impl Share {
    /// Shares something as `me`.
    pub fn start(
        me: SessionId,
        settings: Settings,
        network: Arc<dyn Network>,
        tell: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self> {
        let tell: Tell = Arc::new(tell);
        let audience = Arc::new(Audience::new(Waker::new()?));
        let wire = Arc::new(Wire::new(me, network, tell.clone()));
        let orders = Arc::new(Orders {
            settings: Mutex::new(settings),
            pictured: AtomicBool::new(true),
            over: AtomicBool::new(false),
        });
        let sharer = Sharer {
            audience: audience.clone(),
            wire: wire.clone(),
            orders: orders.clone(),
            tell: tell.clone(),
        };
        thread::Builder::new()
            .name("share".into())
            .spawn(move || sharer.run())?;
        Ok(Self {
            audience,
            wire,
            orders,
            tell,
            lent: Mutex::default(),
        })
    }

    /// Shares something else from now on, or another way. Nobody controls that yet.
    pub fn set(&self, settings: Settings) {
        self.take_back();
        let last = std::mem::replace(&mut *lock(&self.orders.settings), settings);
        if last.target != settings.target {
            last.target.end();
        }
        self.audience.waker().wake();
    }

    /// Someone watches, or wants something else now.
    pub fn watch(&self, viewer: SessionId, wishes: Wishes) {
        self.audience.watch(viewer, wishes);
    }

    /// Someone doesn't watch anymore.
    pub fn unwatch(&self, viewer: SessionId) {
        lock(&self.lent).take_if(|(lent, _)| *lent == viewer);
        self.audience.unwatch(viewer);
    }

    /// Lets someone who watches control it, instead of whom it let before. Returns whether they
    /// watch.
    pub fn lend(&self, viewer: SessionId, loan: Loan) -> Result<bool> {
        let mut lent = lock(&self.lent);
        *lent = None;
        if !self.audience.has(viewer) {
            return Ok(false);
        }
        let settings = *lock(&self.orders.settings);
        let terms = Terms {
            me: self.wire.me,
            loan,
            target: settings.target,
        };
        let audience = self.audience.clone();
        let alone = move || audience.len() == 1 && can_hide_pointer();
        let (tell, orders) = (self.tell.clone(), self.orders.clone());
        let waker = self.audience.waker().clone();
        let heard = move |event| match event {
            act::Event::Held(held) => tell(Event::Held(held)),
            act::Event::TakenBack => tell(Event::TakenBack),
            #[cfg(windows)]
            act::Event::Blocked => tell(Event::Blocked),
            #[cfg(target_os = "linux")]
            act::Event::Refused(why) => tell(Event::Refused(why)),
            act::Event::Pictured(pictured) => {
                orders.pictured.store(pictured, Ordering::Relaxed);
                waker.wake();
            }
        };
        let controlled = Controlled::start(terms, self.wire.network.clone(), alone, heard)?;
        *lent = Some((viewer, controlled));
        Ok(true)
    }

    /// Nobody controls it once this returns.
    pub fn take_back(&self) {
        *lock(&self.lent) = None;
    }

    /// What a viewer's mouse and keyboard do, if they control it.
    pub fn input(&self, viewer: SessionId, content: Bytes) {
        if let Some((lent, controlled)) = &*lock(&self.lent)
            && *lent == viewer
        {
            controlled.input(content);
        }
    }

    /// They watch.
    pub fn viewers(&self) -> Vec<SessionId> {
        self.audience.all()
    }

    /// Whether anyone wants to hear something.
    pub fn is_heard(&self) -> bool {
        self.audience.is_heard()
    }

    /// The largest share of packets that gets lost on the way to one who does.
    pub fn sound_loss(&self) -> f32 {
        self.audience.sound_loss()
    }

    /// A viewer tells how it goes.
    pub fn report(&self, viewer: SessionId, report: &Report) {
        self.audience.report(viewer, report);
    }

    /// Packets may be so long to get from the server to everyone who watches (see
    /// [`koeyo_common::proto::ToClient::Room`]).
    pub fn set_room(&self, room: usize) {
        self.wire.set_room(room);
    }

    /// The server misses something.
    pub fn send_again(&self, missing: &Missing) {
        self.wire.send_again(missing);
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.take_back();
        lock(&self.orders.settings).target.end();
        self.orders.over.store(true, Ordering::Relaxed);
        self.audience.waker().wake();
    }
}

/// The thread that does it.
struct Sharer {
    audience: Arc<Audience>,
    wire: Arc<Wire>,
    orders: Arc<Orders>,
    tell: Tell,
}

/// Why capturing stopped.
enum Stop {
    /// Nobody watches, or there are other settings.
    ForNow,
    /// The window closed.
    Closed,
}

impl Sharer {
    fn is_over(&self) -> bool {
        self.orders.over.load(Ordering::Relaxed)
    }

    fn settings(&self) -> Settings {
        *lock(&self.orders.settings)
    }

    fn run(self) {
        let tell = self.tell.clone();
        let _guard = IfCrashed(move || tell(Event::Ended(Some(CRASHED.into()))));
        let mut failed: Option<Instant> = None;
        let (mut gpu, mut used) = (self.settings().target.gpu(None).ok(), Instant::now());
        while !self.is_over() {
            let settings = self.settings();
            if !settings.target.exists() {
                return (self.tell)(Event::Ended(None));
            }
            if self.audience.len() == 0 {
                gpu.take_if(|_| used.elapsed() > OPEN);
                self.audience.waker().wait(IDLE);
                continue;
            }
            match self.stream(settings, &mut gpu) {
                Ok(Stop::ForNow) => {}
                Ok(Stop::Closed) => return (self.tell)(Event::Ended(None)),
                Err(e) if failed.is_none_or(|last| last.elapsed() > RETRY_AFTER) => {
                    tracing::warn!("sharing failed, and is tried again: {e:#}");
                    failed = Some(Instant::now());
                    gpu = None;
                }
                Err(e) => {
                    tracing::error!("sharing failed: {e:#}");
                    return (self.tell)(Event::Ended(Some(format!("{e:#}"))));
                }
            }
            used = Instant::now();
        }
    }

    /// Captures and sends, as long as someone watches. `open` is the GPU that's used, or was last.
    fn stream(&self, settings: Settings, open: &mut Option<Gpu>) -> Result<Stop> {
        let _timer = FineTimer::start();
        let _awake = Awake::start();
        let gpu = settings.target.gpu(open.take());
        let gpu = open.insert(gpu.context("can't use the GPU")?).clone();
        let refresh = settings.target.refresh_rate();
        let fps = match settings.game {
            true => rhythm(refresh.unwrap_or(GAME_FPS).min(GAME_FPS), refresh),
            false => rhythm(settings.fps, refresh),
        };
        let _head_start = settings.game.then(HeadStart::take);
        let waker = self.audience.waker();
        let mut capture = Capture::new(settings.target, &gpu, EVERY, waker)?;
        let cfg = EncoderConfig {
            bitrate: settings.bitrate,
            fps: fps.round().max(1.0) as u32,
        };
        let mut picture = Picture::new(&gpu);
        // (Dropped before the picture, which its encoders read.)
        let mut renditions = Renditions::new(
            cfg,
            Duration::from_secs_f64(1.0 / fps),
            self.audience.clone(),
            self.wire.clone(),
        );
        let mut clocks = Clocks::new(&gpu);
        tracing::info!(gpu = gpu.name, fps, game = settings.game, "sharing");
        let mut told = Instant::now();
        loop {
            if self.is_over() || self.audience.len() == 0 || self.settings() != settings {
                return Ok(Stop::ForNow);
            }
            capture.show_pointer(self.orders.pictured.load(Ordering::Relaxed));
            if let Some(frame) = capture.take()? {
                // (Windows being resized may be as small as that.)
                if frame.size.0 >= 2 && frame.size.1 >= 2 {
                    if !picture.fits(frame.size) {
                        renditions.release()?;
                    }
                    let now = Instant::now();
                    renditions.captured(now.checked_sub(frame.age).unwrap_or(now));
                    picture.take(frame)?;
                }
            } else if capture.has_ended() {
                return Ok(Stop::Closed);
            }
            renditions.sync(picture.size())?;
            let due = match picture.size() {
                Some(_) => {
                    renditions.send_due(&mut picture)?;
                    renditions.due()
                }
                None => None,
            };
            if told.elapsed() >= CLOCK {
                let size = picture.size().unwrap_or_default();
                let since = told.elapsed();
                let work = self.tell_how_it_goes(&mut renditions, size, since);
                clocks.follow(work, since);
                told = Instant::now();
            }
            let next = due.map_or(told + CLOCK, |due| due.min(told + CLOCK));
            waker.wait(next.saturating_duration_since(Instant::now()));
        }
    }

    /// Tells viewers how late pictures are, and this client how it goes. Returns what was encoded.
    fn tell_how_it_goes(
        &self,
        renditions: &mut Renditions,
        size: (u32, u32),
        since: Duration,
    ) -> Work {
        let (best, all) = renditions.take_tally();
        let took = all.took.checked_div(all.new).unwrap_or_default();
        let us = |time: Duration| u32::try_from(time.as_micros()).unwrap_or(u32::MAX);
        if all.new > 0 {
            let clock = Clock {
                took_us: us(took),
                trip_us: us(self.wire.network.rtt() / 2),
            };
            let datagram = datagram::encode(Kind::Clock, self.wire.me, &clock);
            self.wire.network.send(datagram);
        }
        let secs = since.as_secs_f64();
        (self.tell)(Event::Goes(Stats {
            size,
            fps: (f64::from(best.pictures) / secs) as f32,
            bitrate: (all.bytes as f64 * 8.0 / secs) as u32,
            took,
        }));
        all.work
    }
}

/// How many pictures per second to share for about so many, of a screen that shows so many:
/// every second one of those, say. If it were 60 of 144, some would be shown twice as long as
/// others.
fn rhythm(wanted: u32, refresh: Option<u32>) -> f64 {
    let wanted = f64::from(wanted.max(1));
    let refresh = refresh.map_or(wanted, f64::from);
    refresh / (refresh / wanted).round().max(1.0)
}

#[cfg(test)]
mod tests;
