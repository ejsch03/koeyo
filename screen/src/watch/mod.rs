//! Watching what someone shares: pictures are put together, decoded on the GPU, and shown as
//! soon as they're there.

mod reception;

pub use crate::kinds::watch::{Event, Stats};
use crate::{
    CRASHED, IfCrashed, Network,
    clocks::{Clocks, Work},
    control::take::Controller,
    decoder::Decoder,
    gpu::Gpu,
    surface::{Canvas, Painter},
    timer::{Awake, FineTimer},
};
use anyhow::{Context as _, Result};
use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    proto::{Loan, SessionId},
    video::Clock,
};
use reception::Reception;
use std::{
    iter,
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

/// How often it's told how it goes.
const TOLD: Duration = Duration::from_millis(500);

/// What fails is tried again after this long: the GPU may have been reset...
const RETRY: Duration = Duration::from_millis(500);

/// ...but not more often than this in a row.
const MOST_RETRIES: u32 = 5;

enum Message {
    Datagram(Kind, Bytes, Instant),
    /// The window's size or place changed.
    Repaint,
    /// The app wants a small picture of what shows.
    Look,
}

/// A stream that's watched. It ends when this is dropped.
pub struct Watch {
    inbox: Sender<Message>,
    me: SessionId,
    canvas: Canvas,
    network: Arc<dyn Network>,
    tell: Arc<dyn Fn(Event) + Send + Sync>,
    /// While the sharer lets the user control it.
    controller: Option<Controller>,
}

impl Watch {
    /// Shows what `sharer` shares on `canvas`.
    pub fn start(
        me: SessionId,
        sharer: SessionId,
        canvas: Canvas,
        network: Arc<dyn Network>,
        tell: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self> {
        let (inbox, messages) = mpsc::channel();
        let tell: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(tell);
        let watcher = Watcher {
            messages,
            canvas: canvas.clone(),
            network: network.clone(),
            tell: tell.clone(),
            epoch: Instant::now(),
            reception: Reception::new(me, sharer),
            size: None,
            clock: None,
            tally: Tally::default(),
            asked: false,
        };
        thread::Builder::new()
            .name("watch".into())
            .spawn(move || watcher.run())?;
        Ok(Self {
            inbox,
            me,
            canvas,
            network,
            tell,
            controller: None,
        })
    }

    /// The sharer lets the user control it, or not anymore.
    pub fn lend(&mut self, loan: Option<Loan>) -> Result<()> {
        self.controller = None;
        if let Some(loan) = loan {
            let (canvas, network) = (self.canvas.clone(), self.network.clone());
            let tell = self.tell.clone();
            let holds = move |holds| tell(Event::Holds(holds));
            self.controller = Some(Controller::start(self.me, loan, canvas, network, holds)?);
        }
        Ok(())
    }

    /// Hands the user's mouse and keyboard to the sharer, or takes them back, if they let them.
    pub fn hold(&self, hold: bool) {
        if let Some(controller) = &self.controller {
            controller.hold(hold);
        }
    }

    /// The app's window heard of a key, by its scan code, which may be for the sharer (see
    /// [`Controller::typed`]).
    pub fn typed(&self, scan: u32, up: bool) {
        if let Some(controller) = &self.controller {
            controller.typed(scan, up);
        }
    }

    /// Takes what's in a datagram from the sharer: of [`Kind::Video`], [`Kind::Tight`],
    /// [`Kind::Clock`] or [`Kind::Pointer`].
    pub fn datagram(&self, kind: Kind, content: Bytes) {
        if kind == Kind::Pointer {
            if let Some(controller) = &self.controller {
                controller.pointer(content);
            }
            return;
        }
        // If it failed, nobody's there.
        let _ = self
            .inbox
            .send(Message::Datagram(kind, content, Instant::now()));
    }

    /// Shows the last picture again: the window's size or place changed.
    pub fn repaint(&self) {
        let _ = self.inbox.send(Message::Repaint);
    }

    /// Asks for a small picture of what shows, which comes as [`Event::Looks`] if there is any.
    pub fn look(&self) {
        let _ = self.inbox.send(Message::Look);
    }
}

/// The thread that does it.
struct Watcher {
    messages: Receiver<Message>,
    canvas: Canvas,
    network: Arc<dyn Network>,
    tell: Arc<dyn Fn(Event) + Send + Sync>,
    epoch: Instant,
    reception: Reception,
    /// As it was told last.
    size: Option<(u32, u32)>,
    clock: Option<Clock>,
    tally: Tally,
    /// The app wants a small picture of what shows.
    asked: bool,
}

/// What was shown since it was told last.
struct Tally {
    since: Instant,
    pictures: u32,
    /// How long they took from their first packet to being shown, in all.
    took: Duration,
    /// How many pixels they had, in all.
    pixels: u64,
}

impl Default for Tally {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            pictures: 0,
            took: Duration::ZERO,
            pixels: 0,
        }
    }
}

/// What it takes to show pictures.
struct Screen {
    decoder: Decoder,
    painter: Painter,
    clocks: Clocks,
}

impl Screen {
    fn new(canvas: &Canvas) -> Result<Self> {
        // That's done by the time that the GPU is open.
        let _ = thread::Builder::new().spawn(Painter::prepare);
        let first = canvas.gpu()?;
        let mut why = None;
        // One that the window isn't on will do, if that can't decode. (They're only opened then.)
        let others = iter::once_with(Gpu::all).flatten().flatten();
        for gpu in [first].into_iter().chain(others) {
            match Decoder::new(&gpu) {
                Ok(decoder) => {
                    tracing::info!(gpu = gpu.name, "watching");
                    return Ok(Self {
                        decoder,
                        painter: Painter::new(&gpu, canvas)?,
                        clocks: Clocks::new(&gpu),
                    });
                }
                Err(e) => why = why.or(Some(e)),
            }
        }
        Err(why.context("there's no GPU")?).context("this computer can't decode HEVC")
    }
}

/// It isn't watched anymore.
struct Over;

impl Watcher {
    fn now(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    fn run(mut self) {
        let tell = self.tell.clone();
        let _guard = IfCrashed(move || tell(Event::Failed(CRASHED.into())));
        let _timer = FineTimer::start();
        let _awake = Awake::start();
        let mut tries = 0;
        loop {
            let pictures = self.tally.pictures;
            let failed = match self.show() {
                Ok(Over) => return,
                Err(e) => e,
            };
            // Unless it worked meanwhile.
            tries = if self.tally.pictures > pictures {
                1
            } else {
                tries + 1
            };
            if tries > MOST_RETRIES {
                tracing::error!("watching failed: {failed:#}");
                return (self.tell)(Event::Failed(format!("{failed:#}")));
            }
            tracing::warn!("watching failed, and is tried again: {failed:#}");
            let until = Instant::now() + RETRY;
            while Instant::now() < until {
                if let Err(Over) = self.receive(until - Instant::now()) {
                    return;
                }
            }
            self.reception.start_over();
        }
    }

    /// Shows what comes.
    fn show(&mut self) -> Result<Over> {
        let mut screen = Screen::new(&self.canvas)?;
        loop {
            let rest = self.reception.rest(self.now());
            let told = (self.tally.since + TOLD).saturating_duration_since(Instant::now());
            let Ok(repaint) = self.receive(rest.min(told)) else {
                return Ok(Over);
            };
            // What comes while pictures are shown isn't missing: it wasn't looked at.
            let now = self.now();
            let shown = self.show_new(&mut screen)?;
            if repaint && !shown {
                screen.painter.repaint()?;
            }
            if std::mem::take(&mut self.asked) {
                match screen.painter.look() {
                    Ok(None) => {}
                    Ok(Some(look)) => (self.tell)(Event::Looks(look)),
                    Err(e) => tracing::warn!("no small picture of what shows: {e:#}"),
                }
            }
            let rtt = self.network.rtt().as_micros() as u64;
            let trip = self.clock.map_or(0, |clock| 2 * u64::from(clock.trip_us));
            let network = &self.network;
            (self.reception).look(now, rtt, trip, |datagram| network.send(datagram));
            let since = self.tally.since.elapsed();
            if since >= TOLD {
                let work = Work::decoding(self.tally.pixels);
                screen.clocks.follow(work, since);
                self.tell_how_it_goes();
            }
        }
    }

    /// Waits for something to come, and takes all that's there. Returns whether to show the
    /// last picture again.
    fn receive(&mut self, at_most: Duration) -> Result<bool, Over> {
        let mut repaint = false;
        let mut next = match self.messages.recv_timeout(at_most) {
            Ok(message) => Some(message),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Err(Over),
        };
        while let Some(message) = next {
            match message {
                Message::Datagram(kind @ (Kind::Video | Kind::Tight), content, at) => {
                    let at = at.saturating_duration_since(self.epoch).as_micros() as u64;
                    self.reception.packet(kind, content, at);
                }
                Message::Datagram(Kind::Clock, content, _) => {
                    self.clock = datagram::decode(&content).or(self.clock);
                }
                Message::Datagram(..) => {}
                Message::Repaint => repaint = true,
                Message::Look => self.asked = true,
            }
            next = self.messages.try_recv().ok();
        }
        Ok(repaint)
    }

    /// Decodes what came, and shows the newest of that. Returns whether there was any.
    fn show_new(&mut self, screen: &mut Screen) -> Result<bool> {
        let mut next = self.reception.take();
        let any = next.is_some();
        while let Some(frame) = next {
            let started = Instant::now();
            let picture = screen.decoder.decode(&frame.data)?;
            let decoded = started.elapsed();
            next = self.reception.take();
            let size = picture.size;
            if self.size != Some(size) {
                self.size = Some(size);
                (self.tell)(Event::Size(size));
            }
            if next.is_none() {
                screen.painter.paint(&picture)?;
            }
            tracing::trace!(frame = frame.id, ?decoded, shown = ?started.elapsed(), "shown");
            let took = self.now().saturating_sub(frame.came);
            self.tally.took += Duration::from_micros(took);
            self.tally.pictures += 1;
            self.tally.pixels += u64::from(size.0) * u64::from(size.1);
        }
        Ok(any)
    }

    fn tell_how_it_goes(&mut self) {
        let tally = std::mem::take(&mut self.tally);
        let secs = tally.since.elapsed().as_secs_f64();
        let took = tally.took.checked_div(tally.pictures);
        let latency = took.zip(self.clock).map(|(took, clock)| {
            let before = u64::from(clock.took_us) + u64::from(clock.trip_us);
            Duration::from_micros(before) + self.network.rtt() / 2 + took
        });
        (self.tell)(Event::Goes(Stats {
            fps: (f64::from(tally.pictures) / secs) as f32,
            bitrate: (self.reception.take_bytes() as f64 * 8.0 / secs) as u32,
            latency,
            loss: self.reception.loss(),
        }));
    }
}
