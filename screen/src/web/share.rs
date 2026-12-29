//! Sharing what the user chose, in the worker that has the connection: captured and encoded by the
//! browser while someone watches, and sent to the server, which passes it on.
//!
//! Who gets what, and when, is as everywhere else (`../share`). But it's all done by one thread: it
//! only ever waits for the browser, which does the work.

// (Not all that the others use of those is of use here.)
#![allow(dead_code)]

#[path = "../share/audience.rs"]
mod audience;
#[path = "../share/broadcast.rs"]
mod broadcast;
#[path = "../share/detail.rs"]
mod detail;
#[path = "../share/pace.rs"]
mod pace;
#[path = "../share/quality.rs"]
mod quality;

use super::{
    capture::{Capture, Picture, Target, Waker},
    encoder::{self, Encoder, EncoderConfig, Out},
};
pub use crate::kinds::share::{Event, Settings, Stats};
use crate::{Network, kinds::share::Tell};
use anyhow::{Result, bail};
use audience::Audience;
use broadcast::{Broadcast, Taker, Tally, Wire};
use bytes::Bytes;
use detail::{Budget, Detail};
use koeyo_common::{
    datagram::{self, Kind},
    proto::{Loan, Quality, SessionId, Wishes},
    time::{Duration, Instant, sleep},
    video::{Clock, Missing, Report},
};
use pace::{Pace, Why};
use quality::{Link, ORIGINAL, bitrate, closest, cost, every, scaled, settle, within};
use std::{
    cell::Cell,
    cmp::Reverse,
    collections::{HashMap, VecDeque},
    mem,
    rc::Rc,
    sync::Arc,
};
use wasm_bindgen_futures::spawn_local;

/// How often viewers are told how late pictures are, and the page how it goes.
const CLOCK: Duration = Duration::from_millis(500);

/// While nobody watches, there's nothing to do for so long.
const IDLE: Duration = Duration::from_secs(1);

/// What fails is tried again, unless it just was.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// What the page says is known here by then.
const NEWS_TAKES: Duration = Duration::from_millis(500);

/// The most renditions at once: each takes time on the GPU, some of the sharer's connection, and
/// one of the encoders that the GPU's driver allows.
const MOST: usize = 3;

/// In game mode, every picture that the browser gives is sent.
const GAME_FPS: u32 = 240;

/// Why nothing is shared, if that's it.
const NO_ENCODER: &str = "this browser can't encode HEVC here, which is what screens are sent in \
                          (Chrome can, on most computers)";

/// Browsers may only encode smaller pictures than there are: these are tried, by their lines.
const TRIED: [u16; 5] = [0, 1440, 1080, 900, 720];

/// How many pictures a second are to be captured.
pub const fn rate(fps: u32, game: bool) -> u32 {
    if game { GAME_FPS } else { fps }
}

/// Something that's shared. It ends when this is dropped.
pub struct Share {
    audience: Arc<Audience>,
    wire: Arc<Wire>,
    orders: Rc<Orders>,
}

struct Orders {
    settings: Cell<Settings>,
    over: Cell<bool>,
}

impl Share {
    /// Shares something as `me`.
    pub fn start(
        me: SessionId,
        settings: Settings,
        network: Arc<dyn Network>,
        tell: impl Fn(Event) + 'static,
    ) -> Result<Self> {
        let tell: Tell = Arc::new(tell);
        let audience = Arc::new(Audience::new(Waker::default()));
        let wire = Arc::new(Wire::new(me, network, tell.clone()));
        let orders = Rc::new(Orders {
            settings: Cell::new(settings),
            over: Cell::new(false),
        });
        let sharer = Sharer {
            audience: audience.clone(),
            wire: wire.clone(),
            orders: orders.clone(),
            tell,
            capture: None,
            picture: None,
        };
        spawn_local(sharer.run());
        Ok(Self {
            audience,
            wire,
            orders,
        })
    }

    /// Shares something else from now on, or another way.
    pub fn set(&self, settings: Settings) {
        let last = self.orders.settings.replace(settings);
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
        self.audience.unwatch(viewer);
    }

    /// Nobody can control what's shared from a browser.
    pub fn lend(&self, _viewer: SessionId, _loan: Loan) -> Result<bool> {
        bail!("no page may move the mouse, or type")
    }

    pub const fn take_back(&self) {}

    pub fn input(&self, _viewer: SessionId, _content: Bytes) {}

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
        self.orders.over.set(true);
        self.audience.waker().wake();
    }
}

/// What does it.
struct Sharer {
    audience: Arc<Audience>,
    wire: Arc<Wire>,
    orders: Rc<Orders>,
    tell: Tell,
    /// What's captured, and the newest picture of it. (What the browser gave can only be read
    /// once, so it stays for as long as that's shared.)
    capture: Option<(Target, Capture)>,
    picture: Option<Rc<Picture>>,
}

/// Why capturing stopped.
enum Stop {
    /// Nobody watches, or there are other settings.
    ForNow,
    /// The user had the browser end it, or the window closed.
    Closed,
}

impl Sharer {
    async fn run(mut self) {
        let mut failed: Option<Instant> = None;
        while !self.orders.over.get() {
            if self.audience.len() == 0 {
                self.audience.waker().wait(IDLE).await;
                continue;
            }
            let settings = self.orders.settings.get();
            match self.stream(settings).await {
                Ok(Stop::ForNow) => {}
                Ok(Stop::Closed) => {
                    // (If the user chose something else, the end of what was shared until then may
                    // be known here before that is.)
                    sleep(NEWS_TAKES).await;
                    let orders = &self.orders;
                    if !orders.over.get() && orders.settings.get().target == settings.target {
                        return (self.tell)(Event::Ended(None));
                    }
                }
                Err(e) if failed.is_none_or(|last| last.elapsed() > RETRY_AFTER) => {
                    tracing::warn!("sharing failed, and is tried again: {e:#}");
                    failed = Some(Instant::now());
                }
                Err(e) => {
                    tracing::error!("sharing failed: {e:#}");
                    return (self.tell)(Event::Ended(Some(format!("{e:#}"))));
                }
            }
            if let Some((_, capture)) = &self.capture {
                capture.rest(true);
            }
        }
    }

    /// Whether there's something else to do than to share it like that.
    fn is_done(&self, settings: Settings) -> bool {
        let orders = &self.orders;
        orders.over.get() || self.audience.len() == 0 || orders.settings.get() != settings
    }

    /// Captures and sends, as long as someone watches.
    async fn stream(&mut self, settings: Settings) -> Result<Stop> {
        let waker = self.audience.waker().clone();
        let target = settings.target;
        if (self.capture.as_ref()).is_none_or(|(captured, _)| *captured != target) {
            (self.capture, self.picture) = (None, None);
            self.capture = Some((target, Capture::new(target, &waker)?));
        }
        if let Some((_, capture)) = &self.capture {
            capture.rest(false);
        }
        let fps = rate(settings.fps, settings.game);
        let cfg = EncoderConfig {
            bitrate: settings.bitrate,
            fps,
        };
        let mut renditions = Renditions::new(cfg, self.audience.clone(), self.wire.clone());
        if let Some(picture) = &self.picture {
            renditions.most = most_encoded(picture.size(), &cfg).await?;
        }
        let mut told = Instant::now();
        loop {
            if self.is_done(settings) {
                return Ok(Stop::ForNow);
            }
            if let Some((_, capture)) = &self.capture {
                if let Some(picture) = capture.take() {
                    // (Windows being resized may be as small as that.)
                    let (width, height) = picture.size();
                    if width >= 2 && height >= 2 {
                        let before = self.picture.as_ref().map(|picture| picture.size());
                        if before != Some(picture.size()) {
                            renditions.most = most_encoded(picture.size(), &cfg).await?;
                        }
                        self.picture = Some(Rc::new(picture));
                        renditions.captured(Instant::now());
                    }
                } else if capture.has_ended() {
                    return Ok(Stop::Closed);
                }
            }
            let size = self.picture.as_ref().map(|picture| picture.size());
            renditions.collect()?;
            renditions.sync(size);
            let due = match &self.picture {
                Some(picture) => {
                    renditions.send_due(picture)?;
                    renditions.due()
                }
                None => None,
            };
            if told.elapsed() >= CLOCK {
                self.tell_how_it_goes(&mut renditions, size, told.elapsed());
                told = Instant::now();
            }
            let next = due.map_or(told + CLOCK, |due| due.min(told + CLOCK));
            waker
                .wait(next.saturating_duration_since(Instant::now()))
                .await;
        }
    }

    /// Tells viewers how late pictures are, and the page how it goes.
    fn tell_how_it_goes(
        &self,
        renditions: &mut Renditions,
        size: Option<(u32, u32)>,
        since: Duration,
    ) {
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
            size: size.unwrap_or_default(),
            fps: (f64::from(best.pictures) / secs) as f32,
            bitrate: (all.bytes as f64 * 8.0 / secs) as u32,
            took,
        }));
    }
}

/// The most lines that the browser encodes of pictures of that size. 0 is for all of them.
async fn most_encoded(size: (u32, u32), cfg: &EncoderConfig) -> Result<u16> {
    for lines in TRIED {
        if encoder::is_supported(scaled(size, lines), cfg).await {
            tracing::debug!(?size, lines, "that much can be encoded");
            return Ok(lines);
        }
    }
    bail!(NO_ENCODER)
}

/// One encoding of what's captured.
struct Rendition {
    quality: Quality,
    encoder: Option<(Encoder, (u32, u32))>,
    broadcast: Broadcast,
    pace: Pace,
    /// The newest picture wasn't sent yet. When it came, if that's known.
    dirty: bool,
    seen: Option<Instant>,
    /// Bits for each pixel, since the picture changed.
    spent: f64,
    detail: Detail,
    /// What the browser is at work on: when each picture that's new came, and why it's sent.
    at_work: VecDeque<(Option<Instant>, Why)>,
}

impl Rendition {
    fn new(quality: Quality, interval: Duration, broadcast: Broadcast) -> Self {
        Self {
            quality,
            encoder: None,
            broadcast,
            pace: Pace::new(interval),
            dirty: true,
            seen: None,
            spent: 0.0,
            detail: Detail::new(),
            at_work: VecDeque::new(),
        }
    }

    /// The most lines that its pictures are to have, of the `most` that can be. 0 is for no limit.
    fn lines(&self, most: u16) -> u16 {
        let limits = [self.detail.lines(), most].map(|lines| Quality { lines, ..ORIGINAL });
        limits.into_iter().fold(self.quality, within).lines
    }

    /// When its next picture is due, if no new one comes; not while the browser has its hands
    /// full.
    fn due(&self) -> Option<Instant> {
        let encoder = self.encoder.as_ref().map(|(encoder, _)| encoder);
        if encoder.is_some_and(|encoder| !encoder.is_free()) {
            return None;
        }
        // (A keyframe that's being made repairs all there is to repair.)
        let is_repaired = encoder.is_some_and(Encoder::makes_keyframe);
        let repair = self.broadcast.repair_due().filter(|_| !is_repaired);
        let frame = encoder.map_or(Duration::ZERO, Encoder::frame_time);
        let now = Instant::now();
        let waiting = self.dirty.then(|| self.seen.unwrap_or(now));
        Some(self.pace.due(now, waiting, repair, frame))
    }

    fn is_due(&self) -> bool {
        self.due().is_some_and(|due| due <= Instant::now())
    }

    /// Has the newest picture encoded.
    fn encode(
        &mut self,
        picture: &Picture,
        most: u16,
        cfg: &EncoderConfig,
        waker: &Waker,
    ) -> Result<()> {
        let size = scaled(picture.size(), self.lines(most));
        if self.encoder.as_ref().is_none_or(|(_, of)| *of != size) {
            let bitrate = bitrate(self.quality, cfg, Some(picture.size()));
            self.broadcast.set_bitrate(bitrate);
            let cfg = EncoderConfig {
                bitrate: self.broadcast.target(),
                fps: match self.quality.fps {
                    0 => cfg.fps,
                    fps => cfg.fps.min(fps.into()),
                },
            };
            let waker = waker.clone();
            // (What the one before was at work on is lost, but this one starts from nothing.)
            self.at_work.clear();
            self.encoder = Some((Encoder::new(size, &cfg, move || waker.wake())?, size));
        }
        let Some((encoder, _)) = &mut self.encoder else {
            return Ok(());
        };
        let repaired = match encoder.makes_keyframe() {
            true => false,
            false => self.broadcast.prepare(encoder)?,
        };
        encoder.encode(picture)?;
        let seen = self.dirty.then(|| self.seen.take()).flatten();
        let why = match (mem::take(&mut self.dirty), repaired) {
            (true, _) => Why::Changed,
            (false, true) => Why::Repaired,
            (false, false) => Why::Repeated,
        };
        self.at_work.push_back((seen, why));
        let is_good = self.spent >= GOOD;
        self.pace
            .sent(Instant::now(), why, is_good && why == Why::Repeated);
        Ok(())
    }

    /// Sends what the browser is done with.
    fn collect(&mut self, original: Option<(u32, u32)>, most: u16) -> Result<()> {
        while let Some((encoder, size)) = &mut self.encoder
            && let Some(encoded) = encoder.collect()?
        {
            let size = *size;
            let frame_time = encoder.frame_time();
            let (seen, why) = self.at_work.pop_front().unwrap_or((None, Why::Repeated));
            self.broadcast.clear();
            self.broadcast.frame().extend_from_slice(&encoded.data);
            let bytes = self.broadcast.send(encoded.depth, seen)?;
            let bits = bytes as f64 * 8.0 / (f64::from(size.0) * f64::from(size.1));
            self.spent = match why {
                Why::Repeated => self.spent + bits,
                _ => bits,
            };
            let budget = Budget {
                size: scaled(scaled(original.unwrap_or(size), most), self.quality.lines),
                fps: (1.0 / frame_time.as_secs_f64()).round() as u32,
                bitrate: self.broadcast.target(),
            };
            // (If that says so, the next one gets an encoder for another size.)
            if self.detail.sent(Instant::now(), bytes, budget) {
                tracing::debug!(lines = self.lines(most), "another size");
                self.dirty = true;
            }
        }
        Ok(())
    }
}

/// Once there were so many bits for each pixel of a picture that doesn't change, encoding it again
/// would add nothing visible. (As with the encoder that Windows has: it's the same one here.)
const GOOD: f64 = 2.0;

/// All that viewers get of what's captured.
struct Renditions {
    list: Vec<Rendition>,
    /// For the original.
    cfg: EncoderConfig,
    size: Option<(u32, u32)>,
    /// The most lines that the browser encodes. 0 is for all there are.
    most: u16,
    /// Viewers' connections.
    links: HashMap<SessionId, Link>,
    audience: Arc<Audience>,
    wire: Arc<Wire>,
}

impl Renditions {
    fn new(cfg: EncoderConfig, audience: Arc<Audience>, wire: Arc<Wire>) -> Self {
        Self {
            list: Vec::new(),
            cfg,
            size: None,
            most: 0,
            links: HashMap::new(),
            audience,
            wire,
        }
    }

    /// There's a new picture, which came at `seen`.
    fn captured(&mut self, seen: Instant) {
        for rendition in &mut self.list {
            rendition.dirty = true;
            rendition.seen = Some(seen);
            rendition.pace.came(seen);
        }
    }

    /// Sends what the browser is done with.
    fn collect(&mut self) -> Result<()> {
        for rendition in &mut self.list {
            rendition.collect(self.size, self.most)?;
        }
        Ok(())
    }

    /// Follows viewers as they come, go and change their minds, and how their connections do. The
    /// picture has this size, if there's one.
    fn sync(&mut self, size: Option<(u32, u32)>) {
        self.size = size;
        let now = Instant::now();
        for rendition in &mut self.list {
            rendition.broadcast.follow();
            let all = rendition.broadcast.bitrate();
            let takers = rendition.broadcast.takers();
            for taker in takers {
                let others = takers.iter().filter(|other| other.id != taker.id);
                let others = others.map(Taker::bitrate).min();
                let link = self.links.entry(taker.id).or_default();
                link.follow(now, taker.bitrate(), all, others);
            }
        }
        self.assign();
    }

    /// Which rendition a viewer has, if any, and which one it's to have.
    fn change(&self, id: SessionId, wish: Quality) -> (Option<usize>, Quality) {
        let wish = match self.links.get(&id) {
            Some(link) => within(wish, link.most),
            None => wish,
        };
        let wish = settle(wish, &self.cfg, self.size);
        let current = self.list.iter().position(|it| it.broadcast.has(id));
        let has_room = self.list.len() < MOST
            // It makes room itself.
            || current.is_some_and(|i| self.list[i].broadcast.takers().len() == 1);
        let qualities = self.list.iter().map(|rendition| rendition.quality);
        let quality = match has_room || qualities.clone().any(|quality| quality == wish) {
            true => wish,
            false => closest(wish, qualities).unwrap_or(wish),
        };
        (current, quality)
    }

    /// Gives viewers the renditions they want.
    fn assign(&mut self) {
        let watching = self.audience.watching();
        let is_there = |id| watching.iter().any(|(watching, _)| *watching == id);
        for rendition in &mut self.list {
            rendition.broadcast.retain(is_there);
        }
        self.links.retain(|id, _| is_there(*id));
        for (id, wish) in watching {
            let (current, quality) = self.change(id, wish);
            if current.is_some_and(|i| self.list[i].quality == quality) {
                continue;
            }
            tracing::debug!(viewer = id.0, ?quality, "gives a rendition");
            let taker = current.and_then(|i| self.list[i].broadcast.remove(id));
            let taker = taker.unwrap_or_else(|| Taker::new(id, self.cfg.bitrate));
            self.rendition(quality).broadcast.add(taker);
        }
        self.list
            .retain(|rendition| !rendition.broadcast.takers().is_empty());
    }

    /// The rendition of this quality, which there may not be yet.
    fn rendition(&mut self, quality: Quality) -> &mut Rendition {
        let at = self.list.iter().position(|it| it.quality == quality);
        let at = at.unwrap_or_else(|| {
            let interval = Duration::from_secs(1) / self.cfg.fps.max(1);
            let bitrate = bitrate(quality, &self.cfg, self.size);
            let broadcast = Broadcast::new(bitrate, self.audience.clone(), self.wire.clone());
            self.list.push(Rendition::new(
                quality,
                interval * every(quality.fps, self.cfg.fps),
                broadcast,
            ));
            self.list.len() - 1
        });
        &mut self.list[at]
    }

    /// When the next picture is due, if no new one comes.
    fn due(&self) -> Option<Instant> {
        self.list.iter().filter_map(Rendition::due).min()
    }

    /// Has what's due encoded.
    fn send_due(&mut self, picture: &Picture) -> Result<()> {
        for rendition in &mut self.list {
            if rendition.is_due() {
                rendition.encode(picture, self.most, &self.cfg, self.audience.waker())?;
            }
        }
        Ok(())
    }

    /// What went out since the last call: of the best rendition, and in all.
    fn take_tally(&mut self) -> (Tally, Tally) {
        let (mut best, mut all) = (Tally::default(), Tally::default());
        self.list
            .sort_by_key(|rendition| Reverse(cost(rendition.quality)));
        for (i, rendition) in self.list.iter_mut().enumerate() {
            let tally = mem::take(&mut rendition.broadcast.tally);
            all += tally;
            if i == 0 {
                best = tally;
            }
        }
        (best, all)
    }
}
