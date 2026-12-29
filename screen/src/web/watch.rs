//! Watching what someone shares, in the worker that has the connection: pictures are put together,
//! decoded by the browser, and drawn as soon as they're there.

use super::{
    control::Controller,
    decoder::{Decoder, Stream},
    said,
    surface::{Area, Canvas},
};
pub use crate::kinds::watch::{Event, Stats};
use crate::{Network, kinds::sources::Thumbnail, reception::Reception};
use anyhow::{Context as _, Result, anyhow, bail};
use bytes::Bytes;
use js_sys::Reflect;
use koeyo_common::{
    datagram::{self, Kind},
    proto::{Loan, SessionId},
    time::{Duration, Instant, timeout},
    video::{Clock, Frame},
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::Arc,
};
use tokio::sync::Notify;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{OffscreenCanvas, OffscreenCanvasRenderingContext2d, VideoFrame};

/// How often it's told how it goes.
const TOLD: Duration = Duration::from_millis(500);

/// What fails is tried again after this long...
const RETRY: Duration = Duration::from_millis(500);

/// ...but not more often than this in a row.
const MOST_RETRIES: u32 = 5;

/// A picture that isn't decoded after this long never will be, or much too late.
const STUCK: Duration = Duration::from_secs(1);

/// How large a small picture of what shows is, at most.
const SMALL: Area = Area {
    x: 0,
    y: 0,
    width: 480,
    height: 480,
};

/// Why there's nothing to see, if that's it.
const NO_DECODER: &str = "this browser can't decode HEVC, which is what screens are sent in \
                          (Chrome, Edge and Safari can, on most computers and phones)";

thread_local! {
    /// What can be drawn on.
    static CANVASES: RefCell<HashMap<Canvas, OffscreenCanvas>> = RefCell::default();
}

/// Keeps what's drawn on, which came from the page.
pub fn keep(canvas: Canvas, drawn: OffscreenCanvas) {
    CANVASES.with_borrow_mut(|canvases| canvases.insert(canvas, drawn));
}

/// A stream that's watched. It ends when this is dropped.
pub struct Watch {
    watcher: Rc<Watcher>,
    me: SessionId,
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
        tell: impl Fn(Event) + 'static,
    ) -> Result<Self> {
        let canvas = CANVASES.with_borrow(|canvases| canvases.get(&canvas).cloned());
        let watcher = Rc::new(Watcher {
            painter: Painter::new(canvas.context("there's nothing to draw on")?)?,
            network,
            tell: Rc::new(tell),
            epoch: Instant::now(),
            reception: RefCell::new(Reception::new(me, sharer)),
            decoder: RefCell::default(),
            decoding: RefCell::default(),
            failed: RefCell::default(),
            size: Cell::new(None),
            has_shown: Cell::new(false),
            clock: Cell::new(None),
            tally: RefCell::default(),
            news: Notify::new(),
            over: Cell::new(false),
        });
        spawn_local(watcher.clone().run());
        Ok(Self {
            watcher,
            me,
            controller: None,
        })
    }

    /// The sharer lets the user control it, or not anymore.
    pub fn lend(&mut self, loan: Option<Loan>) -> Result<()> {
        self.controller = None;
        self.controller = loan.map(|loan| {
            let tell = self.watcher.tell.clone();
            Controller::start(self.me, loan, self.watcher.network.clone(), tell)
        });
        Ok(())
    }

    /// Hands the user's mouse and keyboard to the sharer, or takes them back, if they let them.
    pub fn hold(&self, hold: bool) {
        if let Some(controller) = &self.controller {
            controller.hold(hold);
        }
    }

    /// What the user does with them.
    pub fn hand(&self, done: super::control::Done) {
        if let Some(controller) = &self.controller {
            controller.hand(done);
        }
    }

    /// Takes what's in a datagram from the sharer: of [`Kind::Video`], [`Kind::Tight`],
    /// [`Kind::Clock`] or [`Kind::Pointer`].
    pub fn datagram(&self, kind: Kind, content: Bytes) {
        let watcher = &self.watcher;
        match kind {
            Kind::Video | Kind::Tight => {
                let mut reception = watcher.reception.borrow_mut();
                reception.packet(kind, content, watcher.now());
                watcher.news.notify_one();
            }
            Kind::Clock => {
                let clock = datagram::decode(&content).or(watcher.clock.get());
                watcher.clock.set(clock);
            }
            Kind::Pointer => {
                if let Some(controller) = &self.controller {
                    controller.pointer(&content);
                }
            }
            _ => {}
        }
    }

    /// The browser does that by itself.
    pub const fn repaint(&self) {}

    /// Asks for a small picture of what shows, which comes as [`Event::Looks`] if there is any.
    pub fn look(&self) {
        let watcher = &self.watcher;
        if let Some(size) = watcher.size.get() {
            match watcher.painter.look(size) {
                Ok(look) => (watcher.tell)(Event::Looks(look)),
                Err(e) => tracing::warn!("no small picture of what shows: {e:#}"),
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let watcher = &self.watcher;
        self.controller = None;
        watcher.over.set(true);
        watcher.decoder.take();
        watcher.news.notify_one();
    }
}

/// What does it.
struct Watcher {
    painter: Painter,
    network: Arc<dyn Network>,
    tell: Rc<dyn Fn(Event)>,
    epoch: Instant,
    reception: RefCell<Reception>,
    /// Once there was a keyframe.
    decoder: RefCell<Option<Decoder>>,
    /// The times of the pictures that are being decoded, and since when.
    decoding: RefCell<VecDeque<(u64, Instant)>>,
    /// Why the decoder gave up, if it did.
    failed: RefCell<Option<String>>,
    /// As it was told last.
    size: Cell<Option<(u32, u32)>>,
    /// Whether there were any pictures since it was tried last.
    has_shown: Cell<bool>,
    clock: Cell<Option<Clock>>,
    tally: RefCell<Tally>,
    /// Something came, or failed, or it's over.
    news: Notify,
    over: Cell<bool>,
}

/// What was shown since it was told last.
struct Tally {
    since: Instant,
    pictures: u32,
    /// How long they took from their first packet to being shown, in all.
    took: Duration,
}

impl Default for Tally {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            pictures: 0,
            took: Duration::ZERO,
        }
    }
}

impl Watcher {
    fn now(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    async fn run(self: Rc<Self>) {
        let mut tries = 0;
        loop {
            self.has_shown.set(false);
            let Err(failed) = self.show().await else {
                return; // it's over
            };
            if self.over.get() {
                return;
            }
            // Unless it worked meanwhile.
            tries = if self.has_shown.get() { 1 } else { tries + 1 };
            if tries > MOST_RETRIES || failed.is::<NoDecoder>() {
                tracing::error!("watching failed: {failed:#}");
                return (self.tell)(Event::Failed(format!("{failed:#}")));
            }
            tracing::warn!("watching failed, and is tried again: {failed:#}");
            self.decoder.take();
            self.decoding.take();
            koeyo_common::time::sleep(RETRY).await;
            self.failed.take();
            self.reception.borrow_mut().start_over();
        }
    }

    /// Shows what comes.
    async fn show(self: &Rc<Self>) -> Result<()> {
        while !self.over.get() {
            let rest = self.reception.borrow().rest(self.now());
            let told = (self.tally.borrow().since + TOLD).saturating_duration_since(Instant::now());
            let _ = timeout(rest.min(told), self.news.notified()).await;
            // What comes while pictures are decoded isn't missing: it wasn't looked at.
            let now = self.now();
            loop {
                let next = self.reception.borrow_mut().take();
                let Some(frame) = next else { break };
                self.decode(&frame).await?;
            }
            if let Some(why) = self.failed.take() {
                bail!(why);
            }
            let since = self.decoding.borrow().front().map(|(_, since)| *since);
            if since.is_some_and(|since| since.elapsed() > STUCK) {
                bail!("the browser's decoder doesn't get on");
            }
            let rtt = self.network.rtt().as_micros() as u64;
            let trip = (self.clock.get()).map_or(0, |clock| 2 * u64::from(clock.trip_us));
            let send = |datagram| self.network.send(datagram);
            self.reception.borrow_mut().look(now, rtt, trip, send);
            if self.tally.borrow().since.elapsed() >= TOLD {
                self.tell_how_it_goes();
            }
        }
        Ok(())
    }

    /// Has a picture decoded. It shows once it is.
    async fn decode(self: &Rc<Self>, frame: &Frame) -> Result<()> {
        if self.over.get() {
            return Ok(());
        }
        if frame.keyframe {
            let stream = Stream::read(&frame.data)?;
            let is_known =
                (self.decoder.borrow().as_ref()).is_some_and(|it| *it.stream() == stream);
            if !is_known {
                if !stream.is_supported().await {
                    tracing::warn!(?stream, "this isn't decoded here");
                    return Err(NoDecoder.into());
                }
                tracing::info!(?stream, "watching");
                let (shows, fails) = (Rc::downgrade(self), Rc::downgrade(self));
                let shows = move |picture: VideoFrame| {
                    if let Some(watcher) = shows.upgrade() {
                        watcher.shows(&picture);
                    }
                    picture.close();
                };
                let fails = move |why| {
                    if let Some(watcher) = fails.upgrade() {
                        *watcher.failed.borrow_mut() = Some(why);
                        watcher.news.notify_one();
                    }
                };
                let decoder = Decoder::new(stream, shows, fails)?;
                self.decoding.take();
                self.decoder.replace(Some(decoder));
            }
        }
        let mut decoder = self.decoder.borrow_mut();
        // (There's always a keyframe first.)
        let decoder = decoder.as_mut().context("it doesn't start")?;
        let time = decoder.decode(frame)?;
        self.decoding.borrow_mut().push_back((time, Instant::now()));
        Ok(())
    }

    /// A picture was decoded.
    fn shows(&self, picture: &VideoFrame) {
        if self.over.get() {
            return;
        }
        let time = picture.timestamp() as u64;
        // (Those before it won't come anymore.)
        self.decoding.borrow_mut().retain(|(of, _)| *of > time);
        let size = (picture.display_width(), picture.display_height());
        if let Err(e) = self.painter.paint(picture, size) {
            *self.failed.borrow_mut() = Some(format!("{e:#}"));
            self.news.notify_one();
            return;
        }
        if self.size.replace(Some(size)) != Some(size) {
            (self.tell)(Event::Size(size));
        }
        self.has_shown.set(true);
        let mut tally = self.tally.borrow_mut();
        tally.pictures += 1;
        tally.took += Duration::from_micros(self.now().saturating_sub(time));
    }

    fn tell_how_it_goes(&self) {
        let tally = self.tally.take();
        let secs = tally.since.elapsed().as_secs_f64();
        let took = tally.took.checked_div(tally.pictures);
        let latency = took.zip(self.clock.get()).map(|(took, clock)| {
            let before = u64::from(clock.took_us) + u64::from(clock.trip_us);
            Duration::from_micros(before) + self.network.rtt() / 2 + took
        });
        let mut reception = self.reception.borrow_mut();
        let stats = Stats {
            fps: (f64::from(tally.pictures) / secs) as f32,
            bitrate: (reception.take_bytes() as f64 * 8.0 / secs) as u32,
            latency,
            loss: reception.loss(),
        };
        drop(reception);
        (self.tell)(Event::Goes(stats));
    }
}

/// There's no use in trying again.
#[derive(Debug)]
struct NoDecoder;

impl std::fmt::Display for NoDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(NO_DECODER)
    }
}

impl std::error::Error for NoDecoder {}

/// Draws pictures where they show.
struct Painter {
    canvas: OffscreenCanvas,
    context: OffscreenCanvasRenderingContext2d,
}

/// How to draw on a canvas.
pub fn context(canvas: &OffscreenCanvas) -> Result<OffscreenCanvasRenderingContext2d> {
    let how = js_sys::Object::new();
    // (Nothing is to be seen through it, which browsers draw faster.)
    let _ = Reflect::set(&how, &"alpha".into(), &false.into());
    let context = canvas.get_context_with_context_options("2d", &how);
    let context = context.map_err(|e| said(&e))?;
    let context = context.context("there's nothing to draw with")?;
    context
        .dyn_into()
        .map_err(|_| anyhow!("there's nothing to draw with"))
}

impl Painter {
    fn new(canvas: OffscreenCanvas) -> Result<Self> {
        Ok(Self {
            context: context(&canvas)?,
            canvas,
        })
    }

    /// The page makes it as large as there's room for it.
    fn paint(&self, picture: &VideoFrame, size: (u32, u32)) -> Result<()> {
        if (self.canvas.width(), self.canvas.height()) != size {
            self.canvas.set_width(size.0);
            self.canvas.set_height(size.1);
        }
        let drawn = (self.context).draw_image_with_video_frame(picture, 0.0, 0.0);
        drawn.map_err(|e| said(&e))
    }

    /// A small picture of what shows, which has this size.
    fn look(&self, size: (u32, u32)) -> Result<Thumbnail> {
        let fit = SMALL.fit(size);
        let size = (fit.width.max(1) as u32, fit.height.max(1) as u32);
        let (width, height) = (f64::from(size.0), f64::from(size.1));
        let canvas = OffscreenCanvas::new(size.0, size.1).map_err(|e| said(&e))?;
        let context = context(&canvas)?;
        // (It's made much smaller at once.)
        let _ = Reflect::set(&context, &"imageSmoothingQuality".into(), &"high".into());
        let drawn = context.draw_image_with_offscreen_canvas_and_dw_and_dh(
            &self.canvas,
            0.0,
            0.0,
            width,
            height,
        );
        drawn.map_err(|e| said(&e))?;
        let pixels = context.get_image_data(0, 0, fit.width.max(1), fit.height.max(1));
        Ok(Thumbnail {
            pixels: pixels.map_err(|e| said(&e))?.data().to_vec(),
            size,
        })
    }
}
