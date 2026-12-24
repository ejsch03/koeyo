//! Viewers may want less than what's captured: a smaller picture, fewer of them, a lower
//! bitrate. Or their connections take no more. Those who want the same get the same rendition
//! of it, which has an encoder of its own.
//!
//! Opening an encoder takes as long as ten pictures or more, and so does closing one. That
//! happens on a thread of its own, so the other renditions' viewers don't go without. For the
//! same reason, all but the best are encoded on threads of their own (see [`Helper`]).

use super::{
    audience::Audience,
    broadcast::{Broadcast, Taker, Tally, Wire},
    detail::{Budget, Detail},
    pace::{Pace, Why},
    picture::Picture,
};
use crate::{
    CRASHED, IfCrashed,
    capture::{Frame, Waker},
    clocks::Work,
    encoder::{Encoder, EncoderConfig, Source, picture_size},
    scale::Scaled,
};
use anyhow::{Context as _, Error, Result, anyhow, bail};
use koeyo_common::{
    proto::{Quality, SessionId},
    rate::MIN_BITRATE,
};
use std::{
    cmp::Reverse,
    collections::HashMap,
    mem,
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// The most renditions at once (and encoders, with those left over). Each takes time on the
/// GPU, some of the sharer's connection, and one of the encoders the driver allows.
const MOST: usize = 4;

/// With this share of the pixels per second, a rendition gets this power of it of the
/// bitrate: there's more to each pixel when there are fewer.
const DETAIL: f64 = 0.75;

// Limits are rounded down to these, so that viewers who want much the same get the same.
pub const LINES: &[u16] = &[2160, 1440, 1080, 900, 720, 540, 480, 360];
const RATES: &[u16] = &[240, 165, 144, 120, 90, 60, 45, 30, 20, 15, 10];
const KBPS: &[u32] = &[
    400_000, 200_000, 100_000, 50_000, 30_000, 20_000, 15_000, 10_000, 7_000, 5_000, 3_000, 2_000,
    1_000,
];

/// The original: no limits.
const ORIGINAL: Quality = Quality {
    lines: 0,
    fps: 0,
    kbps: 0,
};

/// A viewer who takes less than this share of the bitrate that the others with the same
/// rendition take...
const SLOW: f64 = 0.6;

/// ...for so long gets a lower one, for the others not to suffer from that.
const SLOW_FOR: Duration = Duration::from_secs(2);

/// Once it takes all that the lower one has for so long, it may have more again. If that's too
/// much, it's twice as long the next time.
const FINE_FOR: Duration = Duration::from_secs(15);

/// The longest of that.
const MOST_PATIENCE: Duration = Duration::from_secs(5 * 60);

enum Job {
    Open {
        ticket: u64,
        source: Source,
        cfg: EncoderConfig,
    },
    /// It reads nothing anymore (see [`Encoder::rest`]).
    Close(Encoder),
}

/// Opens encoders and closes them, on a thread of its own.
struct Opener {
    jobs: mpsc::Sender<Job>,
    /// Those opened, by ticket.
    opened: Receiver<(u64, Result<Encoder>)>,
    thread: thread::JoinHandle<()>,
}

impl Opener {
    /// Starts the thread, which wakes the other one when an encoder is open.
    fn start(waker: Waker) -> Result<Self> {
        let (jobs, inbox) = mpsc::channel();
        let (outbox, opened) = mpsc::channel();
        let work = move || {
            for job in inbox {
                match job {
                    Job::Open {
                        ticket,
                        source,
                        cfg,
                    } => {
                        let encoder = Encoder::new(&source, &cfg);
                        // (Until it's stopped, there's someone to take it.)
                        let _ = outbox.send((ticket, encoder));
                        waker.wake();
                    }
                    Job::Close(encoder) => drop(encoder),
                }
            }
        };
        let thread = thread::Builder::new().name("encoders".into()).spawn(work)?;
        Ok(Self {
            jobs,
            opened,
            thread,
        })
    }

    /// Closes an encoder that reads nothing anymore.
    fn close(&self, encoder: Encoder) {
        if let Err(mpsc::SendError(job)) = self.jobs.send(Job::Close(encoder)) {
            drop(job); // here, then
        }
    }

    /// Waits until it's done; returns what it opened meanwhile.
    fn stop(self) -> Vec<(u64, Result<Encoder>)> {
        drop(self.jobs);
        let _ = self.thread.join();
        self.opened.try_iter().collect()
    }
}

/// What's to be encoded.
struct Shot {
    /// The newest picture, or a smaller copy of it.
    texture: ID3D11Texture2D,
    /// Its size, and that of the picture it's a copy of.
    size: (u32, u32),
    original: (u32, u32),
    /// What Windows captured, if that's what is read: it stays as it is until this is gone.
    frame: Option<Arc<Frame>>,
}

impl Shot {
    /// Whether it stays as it is when there's a newer picture.
    fn stays(&self) -> bool {
        self.size != self.original || self.frame.is_some()
    }
}

// SAFETY: any thread may use textures.
unsafe impl Send for Shot {}

/// Encodes a rendition on a thread of its own, so that nobody waits for that but its viewers.
///
/// While a game keeps the GPU busy, each encoder waits until the game's frame is done, and what's
/// drawn for a smaller rendition does before that. When one thread did it all, they waited one
/// after the other: next to a game at 90 fps, whoever watched the original got 48 pictures a
/// second as soon as someone else's connection was slower, and 33 if they wanted 720p. Now it's
/// 90 and 70. (That's at worst, with a game that hands the GPU each frame in one piece. If it's
/// four, everyone gets all of them either way.)
struct Helper {
    jobs: mpsc::Sender<(Box<Rendition>, Shot)>,
    /// They come back, with what [`Rendition::encode`] returned.
    done: Receiver<(Box<Rendition>, Result<bool>)>,
}

impl Helper {
    /// Starts the thread, which wakes the other one when it's done with a picture. It ends once
    /// this is dropped.
    fn start(waker: Waker) -> Result<Self> {
        let (jobs, inbox) = mpsc::channel::<(Box<Rendition>, Shot)>();
        let (outbox, done) = mpsc::channel();
        let work = move || {
            let crashed = waker.clone();
            let _guard = IfCrashed(move || crashed.wake());
            for (mut rendition, shot) in inbox {
                let encoded = rendition.encode(&shot);
                drop(shot);
                // (Until all are back, there's someone to take it.)
                let _ = outbox.send((rendition, encoded));
                waker.wake();
            }
        };
        thread::Builder::new()
            .name("rendition".into())
            .spawn(work)?;
        Ok(Self { jobs, done })
    }
}

/// An encoder being opened.
struct Opening {
    ticket: u64,
    source: Source,
    cfg: EncoderConfig,
    /// What it reads, unless that's the picture itself: it's there until the encoder is.
    copy: Option<Scaled>,
    /// It failed once, with spares open.
    retried: bool,
}

/// `wish`, as one of `steps` (the highest comes first). 0, for no limit, if it's none, or no
/// less than what there is.
fn limit<T: Copy + Ord + Default>(wish: T, steps: &[T], original: T) -> T {
    let none = T::default();
    if wish == none {
        return none;
    }
    let least = steps.last().copied().unwrap_or_default();
    let step = (steps.iter().copied()).find(|step| *step <= wish);
    match step.unwrap_or(least) {
        step if step < original => step,
        _ => none,
    }
}

/// `size`, with as many lines as this at most.
pub fn scaled(size: (u32, u32), lines: u16) -> (u32, u32) {
    let (shorter, lines) = (size.0.min(size.1), u32::from(lines));
    if lines == 0 || shorter <= lines {
        return size;
    }
    let scale = |side: u32| (side * lines + shorter / 2) / shorter;
    picture_size(scale(size.0), scale(size.1))
}

/// Whether `a` takes more than `b` of anything.
fn exceeds(a: Quality, b: Quality) -> bool {
    let more = |a: u32, b: u32| b > 0 && (a == 0 || a > b);
    more(a.lines.into(), b.lines.into()) || more(a.fps.into(), b.fps.into()) || more(a.kbps, b.kbps)
}

/// What a quality takes, to compare: the bitrate says most.
fn cost(quality: Quality) -> (u32, u32, u32) {
    // (No limit is the most.)
    let least = |limit: u32| limit.wrapping_sub(1);
    (
        least(quality.kbps),
        least(quality.lines.into()),
        least(quality.fps.into()),
    )
}

/// What comes closest to `wish`, of these: the best that doesn't exceed it, or else the least.
fn closest(wish: Quality, all: impl Iterator<Item = Quality> + Clone) -> Option<Quality> {
    let within = all.clone().filter(|quality| !exceeds(*quality, wish));
    let best = within.max_by_key(|quality| cost(*quality));
    best.or_else(|| all.min_by_key(|quality| cost(*quality)))
}

/// `wish`, but no more than `most` of anything.
fn within(wish: Quality, most: Quality) -> Quality {
    fn lower<T: Copy + Ord + Default>(a: T, b: T) -> T {
        let limits = [a, b].into_iter().filter(|limit| *limit != T::default());
        limits.min().unwrap_or_default()
    }
    Quality {
        lines: lower(wish.lines, most.lines),
        fps: lower(wish.fps, most.fps),
        kbps: lower(wish.kbps, most.kbps),
    }
}

/// How a viewer's connection does.
struct Link {
    /// The most that it's given, since it took no more.
    most: Quality,
    /// Since when it's been too slow for what it gets, or fine with it.
    slow: Option<Instant>,
    fine: Option<Instant>,
    patience: Duration,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            most: ORIGINAL,
            slow: None,
            fine: None,
            patience: FINE_FOR,
        }
    }
}

impl Link {
    /// Takes the bitrate that it gets on with, the most that its rendition has, and what the
    /// others who get that take.
    fn follow(&mut self, now: Instant, takes: u32, all: u32, others: Option<u32>) {
        let takes_of = |share: f64, of: u32| f64::from(takes) < share * f64::from(of);
        if !others.is_some_and(|others| takes_of(SLOW, others)) {
            self.slow = None;
        } else if now - *self.slow.get_or_insert(now) >= SLOW_FOR {
            let kbps = limit((takes / 1000).max(1), KBPS, u32::MAX);
            // With so little, a smaller picture looks better.
            let lines = match kbps {
                0..=2_000 => 540,
                2_001..=5_000 => 720,
                5_001..=10_000 => 1080,
                _ => 0,
            };
            if self.most != ORIGINAL {
                self.patience = (self.patience * 2).min(MOST_PATIENCE);
            }
            self.most = Quality {
                kbps,
                lines,
                fps: 0,
            };
            (self.slow, self.fine) = (None, None);
        }
        if self.most == ORIGINAL || takes < all {
            self.fine = None;
        } else if now - *self.fine.get_or_insert(now) >= self.patience {
            // Back to what it wants. If that's too much still, it'll be longer.
            self.patience = (self.patience * 2).min(MOST_PATIENCE);
            self.most = ORIGINAL;
            self.fine = None;
        }
    }
}

/// One encoding of what's captured.
struct Rendition {
    quality: Quality,
    /// The encoder, and what it reads unless that's the picture itself. (Dropped in order.)
    encoder: Option<(Encoder, Option<Scaled>)>,
    /// The ticket of the encoder being opened for it, if one is.
    opening: Option<u64>,
    broadcast: Broadcast,
    pace: Pace,
    /// The newest picture wasn't sent yet. When it was on the screen, if that's known.
    dirty: bool,
    seen: Option<Instant>,
    /// Bits for each pixel, since the picture changed.
    spent: f64,
    detail: Detail,
}

impl Rendition {
    /// There's a new picture, which was on the screen at `seen`.
    fn came(&mut self, seen: Instant) {
        self.dirty = true;
        self.seen = Some(seen);
        self.pace.came(seen);
    }

    /// Whether it needs a smaller copy of the picture.
    fn is_small(&self) -> bool {
        (self.encoder.as_ref()).is_some_and(|(_, copy)| copy.is_some())
    }

    /// Takes its encoder, which is of use for others.
    fn free(&mut self) -> Option<Encoder> {
        let (mut encoder, _copy) = self.encoder.take()?;
        match encoder.rest() {
            Ok(()) => Some(encoder),
            Err(e) => {
                tracing::warn!("{e:#}");
                drop(encoder); // before the copy
                None
            }
        }
    }

    /// Whether a picture is due at the moment.
    fn is_due(&self) -> bool {
        self.due().is_some_and(|due| due <= Instant::now())
    }

    /// When its next picture is due, if no new one comes; not while its encoder opens.
    fn due(&self) -> Option<Instant> {
        if self.opening.is_some() {
            return None;
        }
        let repair = self.broadcast.repair_due();
        let frame = match &self.encoder {
            Some((encoder, _)) => encoder.frame_time(),
            None => Duration::ZERO,
        };
        let now = Instant::now();
        let waiting = self.dirty.then(|| self.seen.unwrap_or(now));
        Some(self.pace.due(now, waiting, repair, frame))
    }

    /// The most lines that its pictures are to have. 0 is for no limit.
    fn lines(&self) -> u16 {
        let detail = Quality {
            lines: self.detail.lines(),
            ..ORIGINAL
        };
        within(self.quality, detail).lines
    }

    /// What it encodes next. If that's a smaller copy, the GPU is told to draw it, which it does
    /// when it gets to that.
    fn shot(&self, picture: &mut Picture) -> Result<Shot> {
        let copy = self.encoder.as_ref().and_then(|(_, copy)| copy.as_ref());
        if let Some(copy) = copy
            && self.dirty
        {
            picture.refresh(copy)?;
        }
        let original = picture.size().unwrap_or_default();
        Ok(Shot {
            texture: picture.texture(copy)?.clone(),
            size: copy.map_or(original, |copy| copy.size),
            original,
            frame: picture.frame().filter(|_| copy.is_none()),
        })
    }

    /// Encodes the newest picture, which is `shot`, and sends it. Returns whether the next one
    /// is to have another size.
    fn encode(&mut self, shot: &Shot) -> Result<bool> {
        let (encoder, _copy) = self.encoder.as_mut().context(NO_ENCODER)?;
        self.broadcast.clear();
        let started = Instant::now();
        let repaired = self.broadcast.prepare(encoder)?;
        let id = self.broadcast.next();
        let bytes = match encoder.encode(&shot.texture, &mut self.broadcast, id) {
            Ok(Some(depth)) => {
                let seen = self.dirty.then(|| self.seen.take()).flatten();
                self.broadcast.send(depth, seen)?
            }
            Ok(None) => {
                self.broadcast.abandon();
                0
            }
            Err(e) => {
                self.broadcast.abandon();
                return Err(e);
            }
        };
        let pixels = shot.size.0 * shot.size.1;
        self.broadcast.tally.work += Work {
            pixels: pixels.into(),
            took: started.elapsed(),
        };
        // Only after sending: it takes a while (as long as a game's picture, while one keeps
        // the GPU busy), and nothing that's sent needs it.
        encoder.release()?;
        let why = match (mem::take(&mut self.dirty), repaired) {
            (true, _) => Why::Changed,
            (false, true) => Why::Repaired,
            (false, false) => Why::Repeated,
        };
        let bits = bytes as f64 * 8.0 / f64::from(pixels);
        self.spent = match why {
            Why::Repeated => self.spent + bits,
            _ => bits,
        };
        self.pace.sent(started, why, encoder.is_good(self.spent));
        let budget = Budget {
            size: scaled(shot.original, self.quality.lines),
            fps: (1.0 / encoder.frame_time().as_secs_f64()).round() as u32,
            bitrate: self.broadcast.target(),
        };
        Ok(self.detail.sent(started, bytes, budget))
    }
}

/// A rendition, and what's known of it while its thread has it.
struct Listed {
    quality: Quality,
    /// `None` while its thread has it.
    here: Option<Box<Rendition>>,
    /// That thread, once there was a need.
    helper: Option<Helper>,
    /// Who got it when it went there, and when pictures came since.
    viewers: Vec<SessionId>,
    missed: Vec<Instant>,
    /// What went out since that was asked for.
    tally: Tally,
}

/// It was waited for.
const HERE: &str = "the rendition is here";

/// It's opened before it's used.
const NO_ENCODER: &str = "there's no encoder";

impl Listed {
    fn new(rendition: Rendition) -> Self {
        Self {
            quality: rendition.quality,
            here: Some(Box::new(rendition)),
            helper: None,
            viewers: Vec::new(),
            missed: Vec::new(),
            tally: Tally::default(),
        }
    }

    /// Who gets it.
    fn viewers(&self) -> Vec<SessionId> {
        match &self.here {
            Some(rendition) => {
                let takers = rendition.broadcast.takers();
                takers.iter().map(|taker| taker.id).collect()
            }
            None => self.viewers.clone(),
        }
    }

    fn has(&self, id: SessionId) -> bool {
        match &self.here {
            Some(rendition) => rendition.broadcast.has(id),
            None => self.viewers.contains(&id),
        }
    }

    /// Whether it has an encoder.
    fn is_open(&self) -> bool {
        (self.here.as_ref()).is_none_or(|rendition| rendition.encoder.is_some())
    }

    /// Hands it to its thread, to encode this.
    fn send_away(&mut self, shot: Shot, waker: &Waker) -> Result<()> {
        self.viewers = self.viewers();
        let helper = match &self.helper {
            Some(helper) => helper,
            None => self.helper.insert(Helper::start(waker.clone())?),
        };
        let rendition = self.here.take().expect(HERE);
        let sent = helper.jobs.send((rendition, shot));
        sent.map_err(|_| anyhow!(CRASHED))
    }

    /// Takes it back from its thread, if it's done or `wait`. Returns whether the next picture is
    /// to have another size.
    fn take_back(&mut self, wait: bool) -> Result<bool> {
        let Some(helper) = self.helper.as_ref().filter(|_| self.here.is_none()) else {
            return Ok(false);
        };
        let back = match wait {
            true => helper.done.recv().map_err(|_| TryRecvError::Disconnected),
            false => helper.done.try_recv(),
        };
        let (mut rendition, encoded) = match back {
            Ok(back) => back,
            Err(TryRecvError::Empty) => return Ok(false),
            Err(TryRecvError::Disconnected) => bail!(CRASHED),
        };
        for seen in self.missed.drain(..) {
            rendition.came(seen);
        }
        self.here = Some(rendition);
        self.count();
        encoded
    }

    /// Counts what went out, if it's here.
    fn count(&mut self) {
        if let Some(rendition) = &mut self.here {
            self.tally += mem::take(&mut rendition.broadcast.tally);
        }
    }
}

/// All that viewers get of what's captured.
pub struct Renditions {
    list: Vec<Listed>,
    /// Encoders left over, for as long as there are viewers: they're quick to reuse, while
    /// opening another one takes long. They read nothing.
    spares: Vec<Encoder>,
    /// Opens and closes encoders, once there's a need.
    opener: Option<Opener>,
    opening: Vec<Opening>,
    tickets: u64,
    /// For the original.
    cfg: EncoderConfig,
    /// The time between two new pictures, if there are as many as wanted.
    interval: Duration,
    /// Those there's no encoder for.
    refused: Vec<Quality>,
    /// Viewers' connections.
    links: HashMap<SessionId, Link>,
    audience: Arc<Audience>,
    wire: Arc<Wire>,
}

impl Renditions {
    pub fn new(
        cfg: EncoderConfig,
        interval: Duration,
        audience: Arc<Audience>,
        wire: Arc<Wire>,
    ) -> Self {
        Self {
            list: Vec::new(),
            spares: Vec::new(),
            opener: None,
            opening: Vec::new(),
            tickets: 0,
            cfg,
            interval,
            refused: Vec::new(),
            links: HashMap::new(),
            audience,
            wire,
        }
    }

    /// Lets go of the picture: its size is about to change.
    pub fn release(&mut self) -> Result<()> {
        // Those being opened read it too.
        self.wait_for_encoders();
        self.take_back(true)?;
        for listed in &mut self.list {
            self.spares
                .extend(listed.here.as_mut().and_then(|r| r.free()));
        }
        self.refused.clear();
        Ok(())
    }

    /// Takes renditions back from their threads: those they're done with, or all if `wait`.
    fn take_back(&mut self, wait: bool) -> Result<()> {
        let mut result = Ok(());
        for i in 0..self.list.len() {
            match self.list[i].take_back(wait) {
                Ok(true) => self.resize(i),
                Ok(false) => {}
                // The others are waited for all the same.
                Err(e) => result = Err(e),
            }
        }
        result
    }

    /// The pictures of the rendition at `i` are to have another size: it's opened again in that.
    fn resize(&mut self, i: usize) {
        if let Some(rendition) = &mut self.list[i].here {
            tracing::debug!(lines = rendition.lines(), "another size");
            rendition.dirty = true;
            self.spares.extend(rendition.free());
        }
    }

    /// Those that no thread has at the moment.
    fn here(&mut self) -> impl Iterator<Item = &mut Rendition> {
        self.list.iter_mut().filter_map(|l| l.here.as_deref_mut())
    }

    /// Waits until every encoder being opened is, and keeps it as a spare.
    fn wait_for_encoders(&mut self) {
        while !self.opening.is_empty() {
            let Some(opened) = self.opener.as_ref().and_then(|o| o.opened.recv().ok()) else {
                self.opening.clear();
                break;
            };
            let (ticket, encoder) = opened;
            let Some(opening) = self.take_opening(ticket) else {
                continue;
            };
            if let Ok(encoder) = encoder {
                self.spare(encoder);
            }
            drop(opening); // after its encoder lets go of it
        }
    }

    /// The encoder being opened with this ticket, which nothing waits for anymore.
    fn take_opening(&mut self, ticket: u64) -> Option<Opening> {
        let at = self.opening.iter().position(|o| o.ticket == ticket)?;
        for rendition in self.here() {
            if rendition.opening == Some(ticket) {
                rendition.opening = None;
            }
        }
        Some(self.opening.swap_remove(at))
    }

    /// Keeps an encoder for later, reading nothing.
    fn spare(&mut self, mut encoder: Encoder) {
        match encoder.rest() {
            Ok(()) => self.spares.push(encoder),
            Err(e) => tracing::warn!("{e:#}"),
        }
    }

    /// Closes an encoder that reads nothing.
    fn close(&self, encoder: Encoder) {
        match &self.opener {
            Some(opener) => opener.close(encoder),
            None => drop(encoder),
        }
    }

    /// Closes the encoders left over.
    fn close_spares(&mut self) {
        for spare in mem::take(&mut self.spares) {
            self.close(spare);
        }
    }

    /// Takes the encoders opened meanwhile.
    fn collect(&mut self, size: Option<(u32, u32)>) -> Result<()> {
        while let Some((ticket, encoder)) =
            (self.opener.as_ref()).and_then(|o| o.opened.try_recv().ok())
        {
            // (Those without an encoder are here.)
            let waits = |listed: &Listed| {
                (listed.here.as_ref()).is_some_and(|rendition| rendition.opening == Some(ticket))
            };
            let at = self.list.iter().position(waits);
            let Some(mut opening) = self.take_opening(ticket) else {
                continue;
            };
            match (encoder, at) {
                (Ok(encoder), Some(i)) => {
                    if let Some(rendition) = &mut self.list[i].here {
                        rendition.encoder = Some((encoder, opening.copy.take()));
                        // It starts from nothing.
                        rendition.dirty = true;
                    }
                }
                // Nobody wants it anymore.
                (Ok(encoder), None) => self.spare(encoder),
                (Err(e), Some(i)) if !opening.retried && !self.spares.is_empty() => {
                    // Maybe there are too many.
                    tracing::info!("{e:#}; trying again without spare encoders");
                    self.close_spares();
                    opening.retried = true;
                    self.request(i, opening);
                }
                (Err(e), Some(i)) => self.refuse(i, e, size)?,
                (Err(_), None) => {}
            }
        }
        Ok(())
    }

    /// There's no encoder for a rendition: its viewers get another one. Fails if it's the
    /// original, which leaves nothing.
    fn refuse(&mut self, i: usize, e: Error, size: Option<(u32, u32)>) -> Result<()> {
        let quality = self.list[i].quality;
        if quality == ORIGINAL {
            return Err(e).context("can't encode it");
        }
        tracing::warn!(?quality, "can't encode this: {e:#}");
        self.refused.push(quality);
        self.assign(size).map(drop)
    }

    /// There's a new picture, which was on the screen at `seen`.
    pub fn captured(&mut self, seen: Instant) {
        for listed in &mut self.list {
            match &mut listed.here {
                Some(rendition) => rendition.came(seen),
                None => listed.missed.push(seen),
            }
        }
    }

    /// The highest bitrate for this quality, in bits per second.
    fn bitrate(&self, quality: Quality, size: Option<(u32, u32)>) -> u32 {
        let all = f64::from(self.cfg.bitrate);
        let pixels = size.map_or(1.0, |size| {
            let area = |(width, height): (u32, u32)| f64::from(width) * f64::from(height);
            area(scaled(size, quality.lines)) / area(size)
        });
        let frames = match quality.fps {
            0 => 1.0,
            fps => (f64::from(fps) / f64::from(self.cfg.fps)).min(1.0),
        };
        let least = f64::from(MIN_BITRATE).min(all);
        let bitrate = (all * (pixels * frames).powf(DETAIL)).max(least) as u32;
        match quality.kbps {
            0 => bitrate,
            kbps => bitrate.min(kbps * 1000),
        }
    }

    /// What a viewer gets that wants this, if it can be had.
    fn settle(&self, wish: Quality, size: Option<(u32, u32)>) -> Quality {
        let small = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
        let lines = size.map_or(u16::MAX, |(width, height)| small(width.min(height)));
        let mut settled = Quality {
            lines: limit(wish.lines, LINES, lines),
            fps: limit(wish.fps, RATES, small(self.cfg.fps)),
            kbps: 0,
        };
        settled.kbps = limit(wish.kbps, KBPS, self.bitrate(settled, size) / 1000);
        match self.refused.contains(&settled) {
            true => ORIGINAL,
            false => settled,
        }
    }

    /// Which rendition to give a viewer that wants this and has the `current` one so far.
    fn choose(&self, wish: Quality, current: Option<usize>) -> Quality {
        let has_room = self.list.len() < MOST
            // It makes room itself.
            || current.is_some_and(|i| self.list[i].viewers().len() == 1);
        let qualities = self.list.iter().map(|rendition| rendition.quality);
        match has_room || qualities.clone().any(|quality| quality == wish) {
            true => wish,
            false => closest(wish, qualities).unwrap_or(wish),
        }
    }

    /// Follows viewers as they come, go and change their minds, how their connections do, and
    /// takes the encoders opened meanwhile. The picture has this size, if there's one. Fails
    /// if there's no encoder for the original.
    pub fn sync(&mut self, size: Option<(u32, u32)>) -> Result<()> {
        self.take_back(false)?;
        self.collect(size)?;
        self.follow(Instant::now());
        if self.assign(size)? {
            // What one encoder needed is free for another.
            self.refused.clear();
        }
        Ok(())
    }

    /// Follows how viewers' connections do.
    fn follow(&mut self, now: Instant) {
        // (The others will be soon.)
        for rendition in self.list.iter_mut().filter_map(|l| l.here.as_mut()) {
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
    }

    /// Which rendition a viewer has, if any, and which one it's to have.
    fn change(
        &self,
        id: SessionId,
        wish: Quality,
        size: Option<(u32, u32)>,
    ) -> (Option<usize>, Quality) {
        let wish = match self.links.get(&id) {
            Some(link) => within(wish, link.most),
            None => wish,
        };
        let current = self.list.iter().position(|listed| listed.has(id));
        (current, self.choose(self.settle(wish, size), current))
    }

    /// Whether everyone who's `watching` has what they want already, and nobody else has anything.
    fn is_settled(&self, watching: &[(SessionId, Quality)], size: Option<(u32, u32)>) -> bool {
        let given: usize = self.list.iter().map(|listed| listed.viewers().len()).sum();
        given == watching.len()
            && watching.iter().all(|&(id, wish)| {
                let (current, quality) = self.change(id, wish, size);
                current.is_some_and(|i| self.list[i].quality == quality)
            })
    }

    /// Gives viewers the renditions they want; returns whether one isn't wanted anymore.
    fn assign(&mut self, size: Option<(u32, u32)>) -> Result<bool> {
        let watching = self.audience.watching();
        if self.is_settled(&watching, size) {
            return Ok(false);
        }
        self.take_back(true)?;
        let is_there = |id| watching.iter().any(|(watching, _)| *watching == id);
        for rendition in self.here() {
            rendition.broadcast.retain(is_there);
        }
        self.links.retain(|id, _| is_there(*id));
        for (id, wish) in watching {
            let (current, quality) = self.change(id, wish, size);
            if current.is_some_and(|i| self.list[i].quality == quality) {
                continue;
            }
            tracing::debug!(viewer = id.0, ?quality, "gives a rendition");
            let current = current.and_then(|i| self.list[i].here.as_mut());
            let taker = current.and_then(|rendition| rendition.broadcast.remove(id));
            let taker = taker.unwrap_or_else(|| Taker::new(id, self.cfg.bitrate));
            self.rendition(quality, size).broadcast.add(taker);
        }
        let before = self.list.len();
        let unwatched = |listed: &mut Listed| listed.viewers().is_empty();
        let unwatched: Vec<_> = self.list.extract_if(.., unwatched).collect();
        for rendition in unwatched.into_iter().filter_map(|listed| listed.here) {
            self.spares.extend({ rendition }.free());
        }
        if self.list.is_empty() {
            self.close_spares();
        }
        Ok(self.list.len() < before)
    }

    /// The rendition of this quality, which there may not be yet. (All are here.)
    fn rendition(&mut self, quality: Quality, size: Option<(u32, u32)>) -> &mut Rendition {
        if let Some(i) = self.list.iter().position(|l| l.quality == quality) {
            return self.list[i].here.as_mut().expect(HERE);
        }
        let interval = match quality.fps {
            0 => self.interval,
            fps => self.interval.max(Duration::from_secs(1) / u32::from(fps)),
        };
        let bitrate = self.bitrate(quality, size);
        self.list.push(Listed::new(Rendition {
            quality,
            encoder: None,
            opening: None,
            broadcast: Broadcast::new(bitrate, self.audience.clone(), self.wire.clone()),
            pace: Pace::new(interval),
            dirty: false,
            seen: None,
            spent: 0.0,
            detail: Detail::new(),
        }));
        let last = self.list.last_mut().and_then(|listed| listed.here.as_mut());
        last.expect("it was just added")
    }

    /// When the next picture is due, if no new one comes; `None` if that's up to viewers
    /// (or encoders being opened, or other threads).
    pub fn due(&self) -> Option<Instant> {
        let here = self.list.iter().filter_map(|listed| listed.here.as_ref());
        here.filter_map(|rendition| rendition.due()).min()
    }

    /// Which of those that are here is encoded on this thread, as it has no other: the best that's
    /// as large as the picture, or the only one there is.
    fn own(&self) -> Option<usize> {
        let is_alone = self.list.len() == 1;
        (0..self.list.len())
            .filter(|&i| is_alone || self.list[i].here.as_ref().is_some_and(|r| !r.is_small()))
            .max_by_key(|&i| cost(self.list[i].quality))
    }

    /// Encodes and sends what's due, or has that done.
    pub fn send_due(&mut self, picture: &mut Picture) -> Result<()> {
        self.open_due(picture)?;
        let own = self.own();
        let mut due = Vec::new();
        for (i, listed) in self.list.iter().enumerate() {
            let ready = listed.here.as_ref().filter(|r| r.encoder.is_some());
            if let Some(rendition) = ready.filter(|r| r.is_due()) {
                due.push((rendition.is_small(), own == Some(i), i));
            }
        }
        // This thread's own comes after what others can begin with. But smaller ones are last:
        // what's drawn for them holds up the others' encoders, even if it only comes while they're
        // at work.
        due.sort_unstable();
        for (_, is_own, i) in due {
            let rendition = self.list[i].here.as_mut().expect(HERE);
            let shot = rendition.shot(picture)?;
            if !is_own && shot.stays() {
                self.list[i].send_away(shot, self.audience.waker())?;
            } else if rendition.encode(&shot)? {
                self.resize(i);
            }
        }
        Ok(())
    }

    /// Gets encoders for what's due.
    fn open_due(&mut self, picture: &mut Picture) -> Result<()> {
        let mut i = 0;
        while i < self.list.len() {
            let here = self.list[i].here.as_ref();
            let needs = here.is_some_and(|r| r.encoder.is_none() && r.is_due());
            if needs && let Err(e) = self.open(i, picture) {
                // Its viewers get something else, then.
                self.refuse(i, e, picture.size())?;
                i = 0;
                continue;
            }
            i += 1;
        }
        Ok(())
    }

    /// Gets a rendition an encoder: reuses one that's left over, or starts opening another.
    fn open(&mut self, i: usize, picture: &mut Picture) -> Result<()> {
        let quality = self.list[i].quality;
        let size = picture.size().context("there's no picture yet")?;
        let cfg = EncoderConfig {
            bitrate: self.bitrate(quality, Some(size)),
            fps: match quality.fps {
                0 => self.cfg.fps,
                fps => self.cfg.fps.min(fps.into()),
            },
        };
        let rendition = self.list[i].here.as_mut().expect(HERE);
        rendition.broadcast.set_bitrate(cfg.bitrate);
        let scaled = scaled(size, rendition.lines());
        let copy = match scaled == size {
            true => None,
            false => Some(picture.copy(scaled)?),
        };
        if let Some(copy) = &copy {
            // Whether it can be done.
            picture.refresh(copy)?;
        }
        let source = picture.source(copy.as_ref())?;
        if let Some(encoder) = self.reuse(&source, &cfg) {
            let rendition = self.list[i].here.as_mut().expect(HERE);
            rendition.encoder = Some((encoder, copy));
            // It starts from nothing.
            rendition.dirty = true;
            return Ok(());
        }
        if self.opener.is_none() {
            self.opener = Some(Opener::start(self.audience.waker().clone())?);
        }
        // Large ones are of more use.
        self.spares.sort_by_key(|spare| Reverse(spare.room()));
        let open = self.list.iter().filter(|listed| listed.is_open()).count();
        let room = MOST.saturating_sub(open + self.opening.len() + 1);
        for spare in self.spares.split_off(room.min(self.spares.len())) {
            self.close(spare);
        }
        self.tickets += 1;
        let opening = Opening {
            ticket: self.tickets,
            source,
            cfg,
            copy,
            retried: false,
        };
        self.request(i, opening);
        Ok(())
    }

    /// Asks for an encoder for the rendition at `i`.
    fn request(&mut self, i: usize, opening: Opening) {
        let opener = self.opener.as_ref().expect("an opener");
        let job = Job::Open {
            ticket: opening.ticket,
            source: opening.source.clone(),
            cfg: opening.cfg,
        };
        // It runs until this is gone.
        let _ = opener.jobs.send(job);
        self.list[i].here.as_mut().expect(HERE).opening = Some(opening.ticket);
        self.opening.push(opening);
    }

    /// An encoder of `source` that's left over, if one will do.
    fn reuse(&mut self, source: &Source, cfg: &EncoderConfig) -> Option<Encoder> {
        let fitting = self.spares.iter().enumerate();
        let fitting = fitting.filter(|(_, spare)| spare.fits(source));
        let (i, _) = fitting.min_by_key(|(_, spare)| spare.room())?;
        let mut spare = self.spares.swap_remove(i);
        match spare.reuse(source, cfg) {
            Ok(()) => Some(spare),
            Err(e) => {
                tracing::warn!("{e:#}; opening another encoder");
                // It may read the picture still.
                drop(spare);
                None
            }
        }
    }

    /// What went out since the last call: of the best rendition, and in all.
    pub fn take_tally(&mut self) -> (Tally, Tally) {
        let (mut best, mut all) = (Tally::default(), Tally::default());
        self.list
            .sort_by_key(|listed| Reverse(cost(listed.quality)));
        for (i, listed) in self.list.iter_mut().enumerate() {
            listed.count();
            let tally = mem::take(&mut listed.tally);
            all += tally;
            if i == 0 {
                best = tally;
            }
        }
        (best, all)
    }
}

impl Drop for Renditions {
    fn drop(&mut self) {
        // Whatever their threads do with the picture is done before it's gone.
        let _ = self.take_back(true);
        // The thread is done before what its encoders read is gone, and so is the GPU.
        if let Some(opener) = self.opener.take() {
            for (_, encoder) in opener.stop() {
                drop(encoder); // here, while what it reads is still there
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        gpu::Gpu,
        share::tests::Outbox,
        testing::{self, Scene},
    };
    use koeyo_common::proto::Wishes;
    use std::collections::HashSet;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    const SIZE: (u32, u32) = (2560, 1440);

    /// At 100 fps and 20 Mbps.
    fn renditions() -> (Renditions, Arc<Audience>) {
        renditions_to(Arc::default())
    }

    fn renditions_to(outbox: Arc<Outbox>) -> (Renditions, Arc<Audience>) {
        let cfg = EncoderConfig {
            bitrate: 20_000_000,
            fps: 100,
        };
        let audience = Arc::new(Audience::new(Waker::new().unwrap()));
        let wire = Arc::new(Wire::new(SessionId(0), outbox, Arc::new(|_| {})));
        let interval = Duration::from_millis(10);
        let renditions = Renditions::new(cfg, interval, audience.clone(), wire);
        (renditions, audience)
    }

    fn lines(lines: u16) -> Quality {
        Quality { lines, ..ORIGINAL }
    }

    fn want(audience: &Audience, id: u16, quality: Quality) {
        let wishes = Wishes {
            quality,
            sound: false,
        };
        audience.watch(SessionId(id), wishes);
    }

    /// What viewers get, and who gets it.
    fn given(renditions: &Renditions) -> Vec<(Quality, Vec<u16>)> {
        let viewers = |listed: &Listed| listed.viewers().iter().map(|id| id.0).collect();
        (renditions.list.iter())
            .map(|listed| (listed.quality, viewers(listed)))
            .collect()
    }

    #[test]
    fn limits_are_steps_below_the_original() {
        assert_eq!(limit(0, LINES, 1440), 0);
        assert_eq!(limit(1080, LINES, 1440), 1080);
        assert_eq!(limit(1100, LINES, 1440), 1080);
        assert_eq!(limit(1440, LINES, 1440), 0);
        assert_eq!(limit(2160, LINES, 1440), 0);
        assert_eq!(limit(u16::MAX, LINES, 1440), 0);
        assert_eq!(limit(1, LINES, 1440), 360);
        assert_eq!(limit(1, LINES, 200), 0);
    }

    #[test]
    fn scaled_pictures_keep_their_shape() {
        assert_eq!(scaled(SIZE, 0), SIZE);
        assert_eq!(scaled(SIZE, 1080), (1920, 1080));
        assert_eq!(scaled(SIZE, 1440), SIZE);
        assert_eq!(scaled((1440, 2560), 1080), (1080, 1920));
        assert_eq!(scaled((3440, 1440), 1080), (2580, 1080));
        assert_eq!(scaled((1366, 768), 720), (1280, 720));
        assert_eq!(scaled((640, 480), 720), (640, 480));
    }

    #[test]
    fn what_cannot_differ_is_the_same() {
        let (mut renditions, _) = renditions();
        let settle = |wish| renditions.settle(wish, Some(SIZE));
        assert_eq!(settle(ORIGINAL), ORIGINAL);
        let more = Quality {
            lines: 2160,
            fps: 120,
            kbps: 50_000,
        };
        assert_eq!(settle(more), ORIGINAL);
        let less = Quality {
            lines: 720,
            fps: 30,
            kbps: 2500,
        };
        assert_eq!(settle(less), Quality { kbps: 2000, ..less });
        // A picture that small doesn't take that much anyway.
        let small = Quality {
            kbps: 15_000,
            ..lines(720)
        };
        assert_eq!(settle(small), lines(720));
        // Once there's no encoder for it, it's the original.
        renditions.refused.push(lines(720));
        assert_eq!(renditions.settle(small, Some(SIZE)), ORIGINAL);
    }

    #[test]
    fn less_takes_less() {
        let (renditions, _) = renditions();
        let bitrate = |quality| renditions.bitrate(quality, Some(SIZE));
        assert_eq!(bitrate(ORIGINAL), 20_000_000);
        // A quarter of the pixels gets more than a quarter of the bitrate.
        assert!((5_500_000..8_500_000).contains(&bitrate(lines(720))));
        assert!(bitrate(lines(360)) < bitrate(lines(720)));
        let slow = Quality {
            fps: 30,
            ..ORIGINAL
        };
        assert!((6_500_000..9_500_000).contains(&bitrate(slow)));
        let cheap = Quality {
            kbps: 1000,
            ..lines(1080)
        };
        assert_eq!(bitrate(cheap), 1_000_000);
        let least = Quality {
            lines: 360,
            fps: 10,
            ..ORIGINAL
        };
        assert_eq!(renditions.bitrate(least, Some((7680, 4320))), MIN_BITRATE);
    }

    #[test]
    fn the_closest_exceeds_nothing_if_possible() {
        let all = [ORIGINAL, lines(1080), lines(720)];
        let closest = |wish| closest(wish, all.into_iter()).unwrap();
        assert_eq!(closest(lines(1440)), lines(1080));
        assert_eq!(closest(lines(900)), lines(720));
        assert_eq!(closest(lines(360)), lines(720));
        let slow = Quality {
            fps: 30,
            ..ORIGINAL
        };
        assert_eq!(closest(slow), lines(720));
    }

    #[test]
    fn viewers_share_renditions() {
        let (mut renditions, audience) = renditions();
        renditions.sync(Some(SIZE)).unwrap();
        assert_eq!(given(&renditions), []);
        assert_eq!(renditions.due(), None);
        want(&audience, 1, ORIGINAL);
        want(&audience, 2, lines(1080));
        renditions.sync(Some(SIZE)).unwrap();
        let both = [(ORIGINAL, vec![1]), (lines(1080), vec![2])];
        assert_eq!(given(&renditions), both);
        assert!(renditions.due().is_some_and(|due| due <= Instant::now()));
        // One changes its mind.
        want(&audience, 2, lines(1440));
        renditions.sync(Some(SIZE)).unwrap();
        assert_eq!(given(&renditions), [(ORIGINAL, vec![1, 2])]);
        // The picture got larger.
        renditions.sync(Some((3840, 2160))).unwrap();
        let both = [(ORIGINAL, vec![1]), (lines(1440), vec![2])];
        assert_eq!(given(&renditions), both);
        // Whoever leaves gets nothing.
        audience.unwatch(SessionId(1));
        renditions.sync(Some((3840, 2160))).unwrap();
        assert_eq!(given(&renditions), [(lines(1440), vec![2])]);
        audience.unwatch(SessionId(2));
        renditions.sync(Some((3840, 2160))).unwrap();
        assert_eq!(given(&renditions), []);
    }

    #[test]
    fn there_are_not_too_many_renditions() {
        let (mut renditions, audience) = renditions();
        let viewers = 0..MOST as u16 + 2;
        for (id, lines_wanted) in viewers.zip(&LINES[2..]) {
            want(&audience, id, lines(*lines_wanted));
        }
        renditions.sync(Some(SIZE)).unwrap();
        assert_eq!(renditions.list.len(), MOST);
        let last = SessionId(MOST as u16);
        assert_eq!(renditions.list[MOST - 1].quality, lines(540));
        assert!(renditions.list[MOST - 1].has(last));
        // Nothing changes by itself.
        renditions.sync(Some(SIZE)).unwrap();
        assert!(renditions.list[MOST - 1].has(last));
        // There's room once one isn't wanted anymore.
        audience.unwatch(SessionId(0));
        renditions.sync(Some(SIZE)).unwrap();
        renditions.sync(Some(SIZE)).unwrap();
        assert_eq!(renditions.list.len(), MOST);
        let own = renditions.list.iter().find(|listed| listed.has(last));
        assert_eq!(own.unwrap().quality, lines(480));
        // Whoever has one alone may have another instead.
        want(&audience, 1, lines(1080));
        renditions.sync(Some(SIZE)).unwrap();
        let own = (renditions.list.iter()).find(|listed| listed.has(SessionId(1)));
        assert_eq!(own.unwrap().quality, lines(1080));
    }

    #[test]
    fn everyone_gets_pictures_of_their_own() {
        for gpu in testing::gpus() {
            let size = (1280, 720);
            let mut scene = Scene::new(&gpu, size);
            scene.draw(1);
            let mut picture = Picture::of(&gpu, scene.texture.clone(), size);
            let outbox = Arc::new(Outbox::default());
            let (mut renditions, audience) = renditions_to(outbox.clone());
            // As large as the original, though it takes less.
            let slower = Quality {
                kbps: 5_000,
                ..ORIGINAL
            };
            for (id, wish) in (1..).zip([lines(480), slower, ORIGINAL, lines(360)]) {
                want(&audience, id, wish);
            }
            let started = Instant::now();
            let mut frames = HashMap::<u8, HashSet<u32>>::new();
            while frames.len() < 4 || frames.values().any(|frames| frames.len() < 5) {
                assert!(started.elapsed().as_secs() < 20, "{}: {frames:?}", gpu.name);
                renditions.captured(Instant::now());
                renditions.sync(Some(size)).unwrap();
                renditions.send_due(&mut picture).unwrap();
                for (header, _) in outbox.video() {
                    frames
                        .entry(header.rendition)
                        .or_default()
                        .insert(header.frame);
                }
                thread::sleep(Duration::from_millis(5));
            }
            // Only the original is encoded here.
            for listed in &renditions.list {
                assert_eq!(listed.helper.is_none(), listed.quality == ORIGINAL);
            }
            // They're of another size from now on.
            renditions.release().unwrap();
            assert!(
                renditions
                    .here()
                    .all(|rendition| rendition.encoder.is_none())
            );
            assert_eq!(renditions.here().count(), 4);
        }
    }

    /// Sends a rendition away to be encoded, though to no thread: that's up to who gets this.
    #[allow(clippy::type_complexity)]
    fn send_away(
        renditions: &mut Renditions,
        i: usize,
        gpu: &Gpu,
    ) -> (
        Receiver<(Box<Rendition>, Shot)>,
        mpsc::Sender<(Box<Rendition>, Result<bool>)>,
    ) {
        let (jobs, inbox) = mpsc::channel();
        let (outbox, done) = mpsc::channel();
        renditions.list[i].helper = Some(Helper { jobs, done });
        let shot = Shot {
            texture: (gpu.texture(DXGI_FORMAT_B8G8R8A8_UNORM, SIZE, None)).unwrap(),
            size: SIZE,
            original: SIZE,
            frame: None,
        };
        let waker = renditions.audience.waker().clone();
        renditions.list[i].send_away(shot, &waker).unwrap();
        (inbox, outbox)
    }

    #[test]
    fn nothing_is_forgotten_while_a_thread_has_it() {
        let Ok(gpu) = Gpu::new() else { return };
        let (mut renditions, audience) = renditions();
        want(&audience, 1, ORIGINAL);
        want(&audience, 2, lines(1080));
        renditions.sync(Some(SIZE)).unwrap();
        let start = Instant::now();
        renditions.captured(start);
        let (inbox, outbox) = send_away(&mut renditions, 1, &gpu);
        // Nobody waits for it: the original is due, and pictures come.
        let later = start + Duration::from_millis(5);
        renditions.captured(later);
        renditions.sync(Some(SIZE)).unwrap();
        assert!(renditions.list[1].here.is_none());
        assert!(renditions.due().is_some());
        let both = [(ORIGINAL, vec![1]), (lines(1080), vec![2])];
        assert_eq!(given(&renditions), both);
        // It sent one, and is back. Meanwhile, someone left, and someone else wants the same.
        let (mut rendition, _) = inbox.recv().unwrap();
        rendition.broadcast.tally.pictures += 1;
        (rendition.dirty, rendition.seen) = (false, None);
        outbox.send((rendition, Ok(false))).unwrap();
        audience.unwatch(SessionId(2));
        want(&audience, 3, lines(1080));
        renditions.sync(Some(SIZE)).unwrap();
        let both = [(ORIGINAL, vec![1]), (lines(1080), vec![3])];
        assert_eq!(given(&renditions), both);
        let back = renditions.list[1].here.as_ref().unwrap();
        assert_eq!((back.dirty, back.seen), (true, Some(later)));
        assert_eq!(renditions.take_tally().1.pictures, 1);
    }

    #[test]
    fn a_crashed_thread_is_noticed() {
        let Ok(gpu) = Gpu::new() else { return };
        let (mut renditions, audience) = renditions();
        want(&audience, 1, lines(1080));
        renditions.sync(Some(SIZE)).unwrap();
        drop(send_away(&mut renditions, 0, &gpu));
        assert!(renditions.sync(Some(SIZE)).is_err());
        assert!(
            renditions.take_back(true).is_err(),
            "and nobody waits for it"
        );
    }

    #[test]
    fn slow_connections_hold_nobody_up() {
        let start = Instant::now();
        let secs = Duration::from_secs_f64;
        let mut link = Link::default();
        // Alone, it's the rendition that gets a lower bitrate.
        link.follow(start, 3_000_000, 20_000_000, None);
        link.follow(start + secs(9.0), 3_000_000, 20_000_000, None);
        assert_eq!(link.most, ORIGINAL);
        // It has to last.
        link.follow(start + secs(10.0), 3_000_000, 20_000_000, Some(20_000_000));
        link.follow(start + secs(11.0), 3_000_000, 20_000_000, Some(20_000_000));
        assert_eq!(link.most, ORIGINAL);
        link.follow(start + secs(12.0), 3_200_000, 20_000_000, Some(20_000_000));
        let lower = Quality {
            kbps: 3_000,
            lines: 720,
            fps: 0,
        };
        assert_eq!(link.most, lower);
        // Once that's fine for long enough, it tries again, and takes longer the next time.
        link.follow(start + secs(13.0), 3_000_000, 3_000_000, None);
        link.follow(start + secs(27.0), 3_000_000, 3_000_000, None);
        assert_eq!(link.most, lower);
        link.follow(start + secs(28.0), 3_000_000, 3_000_000, None);
        assert_eq!(link.most, ORIGINAL);
        link.follow(start + secs(30.0), 3_000_000, 20_000_000, Some(20_000_000));
        link.follow(start + secs(32.0), 3_000_000, 20_000_000, Some(20_000_000));
        link.follow(start + secs(33.0), 3_000_000, 3_000_000, None);
        link.follow(start + secs(60.0), 3_000_000, 3_000_000, None);
        assert_eq!(link.most, lower);
        link.follow(start + secs(63.0), 3_000_000, 3_000_000, None);
        assert_eq!(link.most, ORIGINAL);
        let wish = Quality {
            kbps: 1_000,
            ..lines(1080)
        };
        assert_eq!(within(wish, lower), Quality { lines: 720, ..wish });
    }
}
