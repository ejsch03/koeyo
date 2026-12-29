//! Pictures in messages, and GIFs: fetched once they show, made as large as they show, and
//! moving, if they do, while enough of them is on the screen.
//!
//! They'd soon take more memory than everything else, so little of them is kept: a still picture
//! as large as it shows, and of a GIF its file, what shows, and what shows next, none of it larger
//! than the GIF is. Once they take more than [`MOST_KEPT`] all the same, those that aren't on the
//! screen are let go of, and fetched again when they're back on it.

// (In a browser, others do it in a worker.)
#[cfg_attr(target_arch = "wasm32", path = "web/media.rs")]
pub mod work;

use anyhow::{Context, Result};
use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image as Plane, ImageRef},
};
use image::{
    AnimationDecoder, DynamicImage, Frames, ImageReader, Limits,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
};
use koeyo_common::{
    net::MOST_FETCHES,
    proto::{Fetch, FileId},
    time::{Duration, Instant},
};
use slint::{
    Image, Model, ModelNotify, ModelRc, ModelTracker, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::Cursor,
    rc::Rc,
    sync::Arc,
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};
use work::Workers;

/// How large pictures in messages show at most, in logical pixels.
pub const MOST_SHOWN: (f32, f32) = (400.0, 300.0);

/// How many bytes of pictures are kept once they aren't on the screen anymore.
const MOST_KEPT: usize = 64 << 20;

/// How many are fetched at once. The others wait here rather than for the server, so that what the
/// user looks at by then goes first. (It takes one more at once: there's room for a file that's
/// saved.)
const AT_ONCE: usize = MOST_FETCHES as usize - 1;

/// How long pictures have to say that they're on the screen, before the others are let go of.
const ASKED_FOR: Duration = Duration::from_millis(900);

/// What a GIF waits at least between its pictures, as browsers do.
const SHORTEST_DELAY: Duration = Duration::from_millis(20);
const USUAL_DELAY: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    File(FileId),
    Gif(String),
    /// A picture made larger, for the viewer.
    Large(FileId),
}

impl Key {
    fn fetch(&self) -> Fetch {
        match self {
            Key::File(id) | Key::Large(id) => Fetch::File(*id),
            Key::Gif(id) => Fetch::GifPreview(id.clone()),
        }
    }

    /// What may wait for what's fetched.
    fn waiting(fetch: &Fetch) -> Vec<Self> {
        match fetch {
            Fetch::File(id) => vec![Key::File(*id), Key::Large(*id)],
            Fetch::GifPreview(id) => vec![Key::Gif(id.clone())],
        }
    }
}

/// A picture's pixels.
#[derive(Clone)]
enum Pixels {
    /// Most pictures aren't see-through.
    Opaque(SharedPixelBuffer<Rgb8Pixel>),
    Clear(SharedPixelBuffer<Rgba8Pixel>),
}

impl Pixels {
    fn image(&self) -> Image {
        match self {
            Pixels::Opaque(pixels) => Image::from_rgb8(pixels.clone()),
            Pixels::Clear(pixels) => Image::from_rgba8(pixels.clone()),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Pixels::Opaque(pixels) => pixels.as_bytes().len(),
            Pixels::Clear(pixels) => pixels.as_bytes().len(),
        }
    }
}

/// What a picture became, on another thread.
pub struct Decoded {
    slot: usize,
    round: u32,
    what: What,
}

enum What {
    Still(Pixels),
    /// The next picture of what moves, and how long it shows.
    Next(Pixels, Duration),
    /// It doesn't move after all: there's only the one picture.
    Only,
}

/// The pictures that show, as the window reads them. Each has a model of its own, in which there's
/// nothing else: what reads one of a model's rows is drawn anew once any row changes that was read,
/// so with all of them in one, each picture of a GIF had everything on the screen drawn that's a
/// picture. (None is ever taken away, nor told of before it's there: nobody has to hear of that.)
struct Shelf {
    places: RefCell<Vec<Rc<Place>>>,
    calls: Rc<Calls>,
}

/// Where one of them shows. Whatever is read there is on the screen, or right beside it.
struct Place {
    slot: usize,
    image: RefCell<Image>,
    marks: Cell<Marks>,
    notify: ModelNotify,
    calls: Rc<Calls>,
}

#[derive(Clone, Copy, Default)]
struct Marks {
    /// It was read since it last changed.
    seen: bool,
    /// Someone waits for it to be read.
    awaited: bool,
    /// The turn in which it was last read, if it ever was.
    read: u32,
}

struct Calls {
    /// Those that were waited for, and were read.
    called: RefCell<Vec<usize>>,
    call: Box<dyn Fn()>,
    /// It goes up whenever it matters whether something is read before or after that. (It's never
    /// 0, which is for what was never read.)
    turn: Cell<u32>,
}

impl Model for Shelf {
    type Data = ModelRc<Image>;

    fn row_count(&self) -> usize {
        self.places.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<ModelRc<Image>> {
        let place = self.places.borrow().get(row)?.clone();
        Some(ModelRc::from(place))
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &()
    }
}

impl Model for Place {
    type Data = Image;

    fn row_count(&self) -> usize {
        1
    }

    fn row_data(&self, row: usize) -> Option<Image> {
        if row != 0 {
            return None;
        }
        let marks = self.marks.replace(Marks {
            seen: true,
            awaited: false,
            read: self.calls.turn.get(),
        });
        if marks.awaited {
            let first = self.calls.called.borrow().is_empty();
            self.calls.called.borrow_mut().push(self.slot);
            if first {
                (self.calls.call)();
            }
        }
        Some(self.image.borrow().clone())
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

impl Place {
    /// If it's on the screen, it's read again.
    fn unsee(&self) {
        let marks = self.marks.get();
        self.marks.set(Marks {
            seen: false,
            ..marks
        });
        self.notify.row_changed(0);
    }
}

impl Shelf {
    fn new(called: impl Fn() + 'static) -> Self {
        Self {
            places: RefCell::default(),
            calls: Rc::new(Calls {
                called: RefCell::default(),
                call: Box::new(called),
                turn: Cell::new(1),
            }),
        }
    }

    fn push(&self) -> usize {
        let mut places = self.places.borrow_mut();
        let slot = places.len();
        places.push(Rc::new(Place {
            slot,
            image: RefCell::default(),
            marks: Cell::default(),
            notify: ModelNotify::default(),
            calls: self.calls.clone(),
        }));
        slot
    }

    fn at(&self, slot: usize) -> Rc<Place> {
        self.places.borrow()[slot].clone()
    }

    /// Shows a picture there, which nobody has seen yet.
    fn set(&self, slot: usize, image: Image) {
        let place = self.at(slot);
        place.image.replace(image);
        place.unsee();
    }

    fn unsee(&self, slot: usize) {
        self.at(slot).unsee();
    }

    fn is_seen(&self, slot: usize) -> bool {
        self.at(slot).marks.get().seen
    }

    /// The turn in which it was last read, or 0.
    fn read(&self, slot: usize) -> u32 {
        self.at(slot).marks.get().read
    }

    /// Another turn begins.
    fn next_turn(&self) -> u32 {
        let turn = &self.calls.turn;
        turn.set(turn.get() + 1);
        turn.get()
    }

    /// Whoever reads it next is to say so.
    fn wait_for(&self, slot: usize) {
        let marks = &self.at(slot).marks;
        marks.set(Marks {
            seen: false,
            awaited: true,
            ..marks.get()
        });
    }

    /// Something else is there now, which nobody has read.
    fn renew(&self, slot: usize) {
        self.at(slot).marks.take();
    }
}

struct Slot {
    /// What it's fetched by, unless it was never anywhere but here.
    key: Option<Key>,
    /// How many physical pixels it's made for.
    size: (u32, u32),
    /// How many bytes what shows takes, if something does.
    shows: Option<usize>,
    moves: Option<Moves>,
    /// Too little of it is on the screen for it to move.
    rests: bool,
    /// What's still on its way from an earlier one isn't for it anymore.
    round: u32,
    /// Whether it was asked for, and whether it came.
    asked: bool,
    done: bool,
}

/// What a GIF has besides what shows.
struct Moves {
    next: Option<(Pixels, Duration)>,
    until: Instant,
    /// The file that it's read from, and more.
    bytes: usize,
}

impl Slot {
    fn new(key: Option<Key>, size: (u32, u32)) -> Self {
        Self {
            key,
            size,
            shows: None,
            moves: None,
            rests: false,
            round: 0,
            asked: false,
            done: false,
        }
    }

    fn bytes(&self) -> usize {
        self.shows.unwrap_or(0) + self.moves.as_ref().map_or(0, |moves| moves.bytes)
    }
}

pub struct Media {
    shelf: Rc<Shelf>,
    slots: HashMap<Key, usize>,
    state: Vec<Slot>,
    /// Slots that nobody shows anymore.
    free: Vec<usize>,
    /// What's to be fetched, and what's on its way.
    wanted: Vec<Fetch>,
    coming: Vec<Fetch>,
    work: Workers,
    /// Since when those on the screen are asked to say so, and since which turn.
    asking: Option<(Instant, u32)>,
}

impl Media {
    /// `decoded` takes what becomes of pictures, for [`Media::decoded`]. `called` is called while
    /// the window draws, for [`Media::called`] to be called after it.
    pub fn new(decoded: UnboundedSender<Decoded>, called: impl Fn() + 'static) -> Self {
        Self {
            shelf: Rc::new(Shelf::new(called)),
            slots: HashMap::new(),
            state: Vec::new(),
            free: Vec::new(),
            wanted: Vec::new(),
            coming: Vec::new(),
            work: Workers::start(decoded),
            asking: None,
        }
    }

    /// All pictures by their slots, each in a model with nothing else in it.
    pub fn images(&self) -> ModelRc<ModelRc<Image>> {
        ModelRc::from(self.shelf.clone())
    }

    fn add(&mut self, slot: Slot) -> usize {
        match self.free.pop() {
            Some(at) => {
                let round = self.state[at].round;
                self.state[at] = Slot { round, ..slot };
                self.shelf.renew(at);
                at
            }
            None => {
                self.state.push(slot);
                self.shelf.push()
            }
        }
    }

    /// Where the picture shows, which is fetched if it isn't here yet: `size` is how large it
    /// shows, in physical pixels.
    pub fn slot(&mut self, key: Key, size: (u32, u32)) -> usize {
        if let Some(&slot) = self.slots.get(&key) {
            let state = &mut self.state[slot];
            // The window has more or fewer pixels for it now. What's there shows until it's made
            // for those.
            if std::mem::replace(&mut state.size, size) != size && state.done {
                self.ask(slot);
            }
            return slot;
        }
        let slot = self.add(Slot::new(Some(key.clone()), size));
        self.slots.insert(key, slot);
        self.ask(slot);
        slot
    }

    /// The same for the one that the viewer shows: there's only one of those at a time.
    pub fn large(&mut self, id: FileId, size: (u32, u32)) -> usize {
        let key = Key::Large(id);
        let others = self.slots.iter().filter(|&(other, &at)| {
            matches!(other, Key::Large(_)) && (*other != key || self.state[at].size != size)
        });
        for (other, at) in others.map(|(k, at)| (k.clone(), *at)).collect::<Vec<_>>() {
            self.slots.remove(&other);
            self.forget(at);
        }
        self.slot(key, size)
    }

    /// A picture that's chosen to be sent, which shows before it is.
    pub fn local(&mut self, content: Vec<u8>, size: (u32, u32)) -> usize {
        let slot = self.add(Slot::new(None, size));
        self.decode(slot, content);
        slot
    }

    /// Nobody shows it anymore, nor will.
    pub fn forget(&mut self, slot: usize) {
        if slot < self.state.len() && !self.free.contains(&slot) {
            self.let_go(slot);
            self.state[slot].key = None;
            self.free.push(slot);
        }
    }

    /// Another server has other files by the same names.
    pub fn start_over(&mut self) {
        self.wanted.clear();
        self.coming.clear();
        for (_, slot) in std::mem::take(&mut self.slots) {
            self.forget(slot);
        }
    }

    /// The server is there again after the connection was lost, and with it all that was on its
    /// way.
    pub fn ask_again(&mut self) {
        self.coming.clear();
        for slot in 0..self.state.len() {
            let state = &self.state[slot];
            if state.shows.is_none() && (state.asked || state.done) {
                self.ask(slot);
            }
        }
    }

    /// Asks the server for a picture.
    fn ask(&mut self, slot: usize) {
        let state = &mut self.state[slot];
        let Some(key) = &state.key else { return };
        let fetch = key.fetch();
        (state.asked, state.done) = (true, false);
        // (Whatever it's for, it comes once.)
        if !self.wanted.contains(&fetch) && !self.coming.contains(&fetch) {
            self.wanted.push(fetch);
        }
    }

    /// What to ask the server for now. It's to be asked again whenever something came. What came to
    /// the screen last goes first, and of all others the last, which is the newest message's.
    pub fn wanted(&mut self) -> Vec<Fetch> {
        let read = |fetch: &Fetch| {
            let slots = Key::waiting(fetch).into_iter();
            let slots = slots.filter_map(|key| self.slots.get(&key));
            slots.map(|&slot| self.shelf.read(slot)).max()
        };
        let mut now = Vec::new();
        while self.coming.len() < AT_ONCE
            && let Some(next) = (0..self.wanted.len()).max_by_key(|&i| read(&self.wanted[i]))
        {
            let fetch = self.wanted.remove(next);
            self.coming.push(fetch.clone());
            now.push(fetch);
        }
        self.shelf.next_turn();
        now
    }

    /// The server sent what was asked for, if it could. Whether it was.
    pub fn arrived(&mut self, fetch: &Fetch, content: Option<Vec<u8>>) -> bool {
        self.coming.retain(|coming| coming != fetch);
        let slots = Key::waiting(fetch)
            .into_iter()
            .filter_map(|key| self.slots.get(&key).copied());
        let waiting: Vec<usize> = slots
            .filter(|&slot| self.state[slot].asked && !self.state[slot].done)
            .collect();
        for &slot in &waiting {
            self.state[slot].asked = false;
            match &content {
                Some(content) => self.decode(slot, content.clone()),
                // (It may only have been bad luck: whoever scrolls back to it asks again.)
                None => self.shelf.wait_for(slot),
            }
        }
        !waiting.is_empty()
    }

    fn decode(&mut self, slot: usize, content: Vec<u8>) {
        let state = &mut self.state[slot];
        state.round = state.round.wrapping_add(1);
        // (Until something comes of it, nothing needs to be asked for again.)
        state.done = true;
        let (round, size) = (state.round, state.size);
        if moves(&content) {
            state.moves = Some(Moves {
                next: None,
                until: Instant::now(),
                bytes: content.len(),
            });
            self.work.follow(Movie::Open {
                slot,
                round,
                content: content.into(),
                size,
            });
            self.work.follow(Movie::Next(slot));
        } else {
            self.work.decode(Still {
                slot,
                round,
                content,
                size,
            });
        }
    }

    /// What was decoded shows, or will.
    pub fn decoded(&mut self, decoded: Decoded) {
        let Decoded { slot, round, what } = decoded;
        let Some(state) = self
            .state
            .get_mut(slot)
            .filter(|state| state.round == round)
        else {
            return;
        };
        match what {
            What::Still(pixels) => {
                state.shows = Some(pixels.bytes());
                self.shelf.set(slot, pixels.image());
            }
            What::Next(pixels, delay) => {
                let Some(moves) = &mut state.moves else {
                    return;
                };
                if state.shows.is_some() {
                    moves.next = Some((pixels, delay));
                    return;
                }
                moves.until = Instant::now() + delay;
                // (The next one takes as much as what shows, and so does what it's put together
                // on, or more.)
                moves.bytes += 3 * pixels.bytes();
                state.shows = Some(pixels.bytes());
                self.shelf.set(slot, pixels.image());
                self.work.follow(Movie::Next(slot));
            }
            What::Only => state.moves = None,
        }
    }

    /// Lets go of a picture.
    fn let_go(&mut self, slot: usize) {
        let state = &mut self.state[slot];
        state.round = state.round.wrapping_add(1);
        (state.shows, state.asked, state.done) = (None, false, false);
        if state.moves.take().is_some() {
            self.work.follow(Movie::Close(slot));
        }
        self.shelf.set(slot, Image::default());
    }

    /// Some pictures are back on the screen: those that were let go of are asked for. Whether
    /// any of the others moves.
    pub fn called(&mut self) -> bool {
        let mut moves = false;
        for slot in self.shelf.calls.called.take() {
            let state = &self.state[slot];
            if state.moves.is_some() {
                moves = true;
            } else if state.shows.is_none() && !state.asked && !state.done {
                self.ask(slot);
            }
        }
        moves
    }

    /// Each second: lets go of pictures that aren't on the screen, if all of them take too much.
    /// `visible` is whether the window is.
    pub fn tidy(&mut self, visible: bool, now: Instant) {
        self.tidy_to(MOST_KEPT, visible, now);
    }

    fn tidy_to(&mut self, most: usize, visible: bool, now: Instant) {
        let mut total: usize = self.state.iter().map(Slot::bytes).sum();
        if total <= most {
            self.asking = None;
            return;
        }
        // (Those that are chosen to be sent aren't anywhere else.)
        let kept = |slot: &usize| self.state[*slot].key.is_some() && self.state[*slot].bytes() > 0;
        let kept: Vec<usize> = (0..self.state.len()).filter(kept).collect();
        match self.asking {
            None if visible => {
                self.asking = Some((now, self.shelf.next_turn()));
                for slot in kept {
                    self.shelf.unsee(slot);
                }
            }
            Some((since, _)) if visible && now.duration_since(since) < ASKED_FOR => {}
            // The oldest first. (What the window shows once it's back comes back with it.)
            asked => {
                // (Not whether they're seen: of what moves, nobody has seen the next picture yet.)
                let asked = asked.map_or(0, |(_, turn)| turn);
                for slot in kept {
                    if total <= most / 4 * 3 {
                        break;
                    }
                    if !visible || self.shelf.read(slot) < asked {
                        total -= self.state[slot].bytes();
                        self.let_go(slot);
                        self.shelf.wait_for(slot);
                    }
                }
                self.asking = None;
            }
        }
    }

    /// Whether enough of a picture is on the screen for it to move. Whether something may move
    /// now that didn't.
    pub fn show_enough(&mut self, slot: usize, enough: bool) -> bool {
        let Some(state) = self.state.get_mut(slot) else {
            return false;
        };
        state.rests = !enough;
        enough && state.moves.is_some()
    }

    /// Whether anything moves, if it's on the screen.
    pub fn is_moving(&self) -> bool {
        self.state.iter().any(|state| state.moves.is_some())
    }

    /// Shows the next picture of those that move, where it's time. Whether any of them is on
    /// the screen: until one is, there's nothing to do.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut awake = false;
        for (slot, state) in self.state.iter_mut().enumerate() {
            let Some(moves) = &mut state.moves else {
                continue;
            };
            // (Until then, its first picture shows.)
            if state.rests && state.shows.is_some() {
                continue;
            }
            if now < moves.until || state.shows.is_none() {
                awake = true;
                continue;
            }
            if !self.shelf.is_seen(slot) {
                self.shelf.wait_for(slot);
                continue;
            }
            awake = true;
            // (If it isn't ready, what shows stays a little longer.)
            let Some((pixels, delay)) = moves.next.take() else {
                continue;
            };
            // Behind (as after it wasn't on the screen), it goes on from now.
            let until = moves.until + delay;
            moves.until = if until > now { until } else { now + delay };
            self.shelf.set(slot, pixels.image());
            self.work.follow(Movie::Next(slot));
        }
        awake
    }

    /// Whether it was decoded.
    #[cfg(test)]
    pub fn is_loaded(&self, key: &Key) -> bool {
        self.slots
            .get(key)
            .is_some_and(|&slot| self.state[slot].shows.is_some())
    }
}

/// A still picture to decode.
pub struct Still {
    slot: usize,
    round: u32,
    content: Vec<u8>,
    size: (u32, u32),
}

impl Still {
    /// Makes it as large as it shows, if it can be shown.
    fn decode(self) -> Option<Decoded> {
        let Self {
            slot,
            round,
            content,
            size,
        } = self;
        let pixels = still(&content, size)
            .inspect_err(|e| debug!("a picture can't be shown: {e:#}"))
            .ok()?;
        let what = What::Still(pixels);
        Some(Decoded { slot, round, what })
    }
}

/// What's done with something that moves.
pub enum Movie {
    Open {
        slot: usize,
        round: u32,
        content: Arc<[u8]>,
        size: (u32, u32),
    },
    /// Its next picture is wanted.
    Next(usize),
    Close(usize),
}

/// Who reads those that move, one picture at a time.
#[derive(Default)]
pub struct Players(HashMap<usize, Player>);

struct Player {
    round: u32,
    content: Arc<[u8]>,
    size: (u32, u32),
    frames: Option<Frames<'static>>,
    /// How many of its pictures were read since it last started.
    read: usize,
}

impl Players {
    /// Does that. Returns what comes of it, if something does.
    pub fn follow(&mut self, order: Movie) -> Option<Decoded> {
        match order {
            Movie::Open {
                slot,
                round,
                content,
                size,
            } => {
                let player = Player {
                    round,
                    content,
                    size,
                    frames: None,
                    read: 0,
                };
                self.0.insert(slot, player);
                None
            }
            Movie::Close(slot) => {
                self.0.remove(&slot);
                None
            }
            Movie::Next(slot) => {
                let player = self.0.get_mut(&slot)?;
                let round = player.round;
                let what = match player.next() {
                    Ok(Some((pixels, delay))) => What::Next(pixels, delay),
                    Ok(None) => What::Only,
                    Err(e) => {
                        debug!("a GIF can't be shown: {e:#}");
                        What::Only
                    }
                };
                if matches!(what, What::Only) {
                    self.0.remove(&slot);
                }
                Some(Decoded { slot, round, what })
            }
        }
    }
}

impl Player {
    /// Its next picture, which is the first again after the last. `None` if there's only one,
    /// and that was read.
    fn next(&mut self) -> Result<Option<(Pixels, Duration)>> {
        loop {
            let frames = match &mut self.frames {
                Some(frames) => frames,
                None => self.frames.insert(frames(self.content.clone())?),
            };
            // (One that breaks off is as long as what can be read of it.)
            if let Some(Ok(frame)) = frames.next() {
                self.read += 1;
                let (numerator, denominator) = frame.delay().numer_denom_ms();
                let delay = Duration::from_millis(u64::from(numerator / denominator.max(1)));
                let delay = if delay < SHORTEST_DELAY {
                    USUAL_DELAY
                } else {
                    delay
                };
                let picture = frame.into_buffer();
                let size = not_enlarged(picture.dimensions(), self.size);
                let pixels = clear(picture.as_raw(), picture.dimensions(), size)?;
                return Ok(Some((pixels, delay)));
            }
            if self.read < 2 {
                return Ok(None);
            }
            (self.frames, self.read) = (None, 0);
        }
    }
}

/// How large a picture is made that's to fill `to`: only its own pixels, if it has fewer. The
/// graphics card enlarges it then, for next to nothing, where each picture of a GIF would be work
/// otherwise, and nine times the memory on a phone's screen.
fn not_enlarged(from: (u32, u32), to: (u32, u32)) -> (u32, u32) {
    let across = to.0.max(1) as f32 / from.0.max(1) as f32;
    let down = to.1.max(1) as f32 / from.1.max(1) as f32;
    let by = across.max(down).max(1.0);
    let within = |to: u32, from: u32| ((to as f32 / by).round() as u32).clamp(1, from.max(1));
    if by > 1.0 {
        (within(to.0, from.0), within(to.1, from.1))
    } else {
        to
    }
}

fn frames(content: Arc<[u8]>) -> Result<Frames<'static>> {
    Ok(match content.starts_with(b"GIF8") {
        true => GifDecoder::new(Cursor::new(content))?.into_frames(),
        false => WebPDecoder::new(Cursor::new(content))?.into_frames(),
    })
}

/// How large a picture shows, in logical pixels: as it is, or smaller to fit.
pub fn shown_size(width: u32, height: u32, most: (f32, f32)) -> (f32, f32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (most.0 / w).min(most.1 / h).min(1.0);
    ((w * scale).round().max(16.0), (h * scale).round().max(16.0))
}

/// How large a picture shows in the viewer, in logical pixels: larger than in its message, as
/// large as it is if there's room, and within `room`.
pub fn viewed_size(width: u32, height: u32, room: (f32, f32)) -> (f32, f32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let (thumb, _) = shown_size(width, height, MOST_SHOWN);
    let grown = (1.5 * thumb / w).max(1.0);
    let scale = (room.0.max(16.0) / w).min(room.1.max(16.0) / h).min(grown);
    ((w * scale).round().max(16.0), (h * scale).round().max(16.0))
}

/// A still picture, made `size` large.
fn still(content: &[u8], size: (u32, u32)) -> Result<Pixels> {
    let mut reader = ImageReader::new(Cursor::new(content)).with_guessed_format()?;
    let mut limits = Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(16_384), Some(16_384));
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let picture = reader.decode()?;
    let from = (picture.width(), picture.height());
    match picture {
        DynamicImage::ImageRgb8(picture) => opaque(picture.as_raw(), from, size),
        picture if picture.color().has_alpha() => {
            let made = clear(picture.into_rgba8().as_raw(), from, size)?;
            // (Many could be see-through, but aren't.)
            let Pixels::Clear(pixels) = &made else {
                return Ok(made);
            };
            if pixels.as_slice().iter().any(|p| p.a < 255) {
                return Ok(made);
            }
            let mut plain = SharedPixelBuffer::<Rgb8Pixel>::new(pixels.width(), pixels.height());
            for (to, p) in plain.make_mut_slice().iter_mut().zip(pixels.as_slice()) {
                *to = Rgb8Pixel::new(p.r, p.g, p.b);
            }
            Ok(Pixels::Opaque(plain))
        }
        picture => opaque(picture.into_rgb8().as_raw(), from, size),
    }
}

/// A picture, made for where it shows: this many physical pixels, which it fills, or all of it
/// is within them. (The window doesn't smooth what it shrinks.)
pub fn fitted(image: &Image, room: (f32, f32), whole: bool) -> Image {
    let from = (image.size().width, image.size().height);
    if from.0 == 0 || from.1 == 0 || room.0 < 1.0 || room.1 < 1.0 {
        return image.clone();
    }
    let (w, h) = (from.0 as f32, from.1 as f32);
    let scale = (room.0 / w).min(room.1 / h);
    let to = if whole { (w * scale, h * scale) } else { room };
    let to = (to.0.round().max(1.0) as u32, to.1.round().max(1.0) as u32);
    if to == from {
        return image.clone();
    }
    let made = match image.to_rgb8() {
        Some(pixels) => opaque(pixels.as_bytes(), from, to),
        None => match image.to_rgba8() {
            Some(pixels) => clear(pixels.as_bytes(), from, to),
            None => return image.clone(),
        },
    };
    match made {
        Ok(made) => made.image(),
        Err(e) => {
            warn!("a picture can't be made as large as it shows: {e:#}");
            image.clone()
        }
    }
}

/// Whether what's in the file moves, as far as its start tells.
fn moves(content: &[u8]) -> bool {
    content.starts_with(b"GIF8") || content.starts_with(b"RIFF") && is_animated_webp(content)
}

/// Whether a WebP file has more than one picture.
fn is_animated_webp(content: &[u8]) -> bool {
    // The extended format says so in its flags.
    content.get(12..16) == Some(b"VP8X") && content.get(20).is_some_and(|flags| flags & 0x02 != 0)
}

fn opaque(pixels: &[u8], from: (u32, u32), to: (u32, u32)) -> Result<Pixels> {
    let to = (to.0.max(1), to.1.max(1));
    let mut made = SharedPixelBuffer::<Rgb8Pixel>::new(to.0, to.1);
    cover(pixels, from, made.make_mut_bytes(), to, PixelType::U8x3)?;
    Ok(Pixels::Opaque(made))
}

fn clear(pixels: &[u8], from: (u32, u32), to: (u32, u32)) -> Result<Pixels> {
    let to = (to.0.max(1), to.1.max(1));
    let mut made = SharedPixelBuffer::<Rgba8Pixel>::new(to.0, to.1);
    cover(pixels, from, made.make_mut_bytes(), to, PixelType::U8x4)?;
    Ok(Pixels::Clear(made))
}

/// Makes a picture as large as it shows, cut to fill all of it.
fn cover(
    pixels: &[u8],
    from: (u32, u32),
    made: &mut [u8],
    to: (u32, u32),
    kind: PixelType,
) -> Result<()> {
    if from == to {
        made.copy_from_slice(pixels);
        return Ok(());
    }
    let grows = from.0 < to.0 || from.1 < to.1;
    let filter = if grows {
        FilterType::CatmullRom
    } else {
        FilterType::Bilinear
    };
    let how = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(filter))
        .fit_into_destination(Some((0.5, 0.5)));
    let picture =
        ImageRef::new(from.0, from.1, pixels, kind).context("a picture without its pixels")?;
    let mut made = Plane::from_slice_u8(to.0, to.1, made, kind)?;
    Resizer::new().resize(&picture, &mut made, &how)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, RgbaImage, codecs::gif::GifEncoder};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    fn gif(frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = GifEncoder::new(&mut out);
        for i in 0..frames {
            let shade = (i * 60) as u8;
            let buffer = RgbaImage::from_pixel(40, 20, image::Rgba([shade, 0, 0, 255]));
            let delay = Delay::from_numer_denom_ms(50, 1);
            encoder
                .encode_frame(Frame::from_parts(buffer, 0, 0, delay))
                .unwrap();
        }
        drop(encoder);
        out
    }

    fn png(color: [u8; 4], size: (u32, u32)) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        let picture = RgbaImage::from_pixel(size.0, size.1, image::Rgba(color));
        picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn media() -> (Media, UnboundedReceiver<Decoded>, Rc<Cell<u32>>) {
        let (sender, receiver) = unbounded_channel();
        let calls = Rc::new(Cell::new(0));
        let counts = calls.clone();
        (
            Media::new(sender, move || counts.set(counts.get() + 1)),
            receiver,
            calls,
        )
    }

    fn file(id: i64) -> Key {
        Key::File(FileId(id))
    }

    /// What the window reads there.
    fn shown(media: &Media, slot: usize) -> Image {
        let place = media.images().row_data(slot).unwrap();
        place.row_data(0).unwrap()
    }

    /// How red it is, and how large.
    fn looks(media: &Media, slot: usize) -> (u8, u32, u32) {
        let image = shown(media, slot);
        let size = image.size();
        let red = image
            .to_rgba8()
            .map_or(0, |pixels| pixels.as_slice().first().map_or(0, |p| p.r));
        (red, size.width, size.height)
    }

    #[test]
    fn gifs_start_again_after_their_end() {
        let player = |frames| Player {
            round: 0,
            content: gif(frames).into(),
            size: (20, 10),
            frames: None,
            read: 0,
        };
        let mut three = player(3);
        let mut reds = Vec::new();
        for _ in 0..7 {
            let (pixels, delay) = three.next().unwrap().unwrap();
            let Pixels::Clear(pixels) = pixels else {
                panic!("they may be see-through")
            };
            assert_eq!(
                (pixels.width(), pixels.height(), delay),
                (20, 10, Duration::from_millis(50))
            );
            reds.push(pixels.as_slice()[0].r);
        }
        assert_eq!(reds, [0, 60, 120, 0, 60, 120, 0]);
        let mut still = player(1);
        assert!(still.next().unwrap().is_some());
        assert!(still.next().unwrap().is_none());
    }

    #[test]
    fn only_those_that_are_see_through_have_an_alpha() {
        assert!(matches!(
            still(&png([9, 9, 9, 255], (8, 8)), (4, 4)).unwrap(),
            Pixels::Opaque(_)
        ));
        assert!(matches!(
            still(&png([9, 9, 9, 128], (8, 8)), (4, 4)).unwrap(),
            Pixels::Clear(_)
        ));
        assert!(still(b"nothing", (4, 4)).is_err());
    }

    #[test]
    fn pictures_fit_where_they_show() {
        assert_eq!(shown_size(800, 600, MOST_SHOWN), (400.0, 300.0));
        assert_eq!(shown_size(100, 50, MOST_SHOWN), (100.0, 50.0));
        assert_eq!(shown_size(4000, 100, MOST_SHOWN), (400.0, 16.0));
        assert_eq!(shown_size(0, 0, MOST_SHOWN), (16.0, 16.0));
    }

    #[test]
    fn viewed_pictures_are_larger() {
        let room = (1000.0, 700.0);
        // Small ones grow; large ones show as large as they are, or as fits.
        assert_eq!(viewed_size(100, 50, room), (150.0, 75.0));
        assert_eq!(viewed_size(800, 600, room), (800.0, 600.0));
        assert_eq!(viewed_size(4000, 3000, room), (933.0, 700.0));
    }

    #[test]
    fn a_larger_one_comes_with_the_same_file() {
        let (mut media, mut decoded, _) = media();
        let (fetch, content) = (Fetch::File(FileId(7)), png([200, 0, 0, 255], (80, 40)));
        media.slot(file(7), (20, 10));
        media.wanted();
        assert!(media.arrived(&fetch, Some(content.clone())));
        media.decoded(decoded.blocking_recv().unwrap());
        let large = media.large(FileId(7), (80, 40));
        assert_eq!(media.wanted(), std::slice::from_ref(&fetch));
        assert!(media.arrived(&fetch, Some(content.clone())));
        media.decoded(decoded.blocking_recv().unwrap());
        assert_eq!(looks(&media, large), (200, 80, 40));
        // (Once each.)
        assert!(!media.arrived(&fetch, Some(content)));
        // Another takes its place.
        assert_eq!(media.large(FileId(8), (80, 40)), large);
        assert_eq!(looks(&media, large), (0, 0, 0));
    }

    #[test]
    fn slots_are_asked_for_once_and_move_while_they_are_seen() {
        let (mut media, mut decoded, calls) = media();
        let slot = media.slot(file(7), (20, 10));
        assert_eq!(media.slot(file(7), (20, 10)), slot);
        assert_eq!(media.wanted(), [Fetch::File(FileId(7))]);
        assert!(media.wanted().is_empty());
        assert!(media.arrived(&Fetch::File(FileId(7)), Some(gif(2))));
        media.decoded(decoded.blocking_recv().unwrap());
        assert!(media.is_moving() && media.is_loaded(&file(7)));
        media.decoded(decoded.blocking_recv().unwrap());
        // Nobody looks: it rests, until someone does.
        let later = Instant::now() + Duration::from_secs(1);
        assert!(!media.tick(later));
        assert_eq!(calls.get(), 0);
        assert_eq!(looks(&media, slot).0, 0);
        assert_eq!(calls.get(), 1);
        assert!(media.called());
        assert!(media.tick(later));
        assert_eq!(looks(&media, slot).0, 60);
        assert_eq!(calls.get(), 1);
        // It isn't time yet.
        media.decoded(decoded.blocking_recv().unwrap());
        assert!(media.tick(later));
        assert_eq!(looks(&media, slot).0, 60);
        assert!(media.tick(later + Duration::from_secs(1)));
        assert_eq!(looks(&media, slot).0, 0);
        // Too little of it shows, until more does.
        media.decoded(decoded.blocking_recv().unwrap());
        let later = later + Duration::from_secs(2);
        assert!(!media.show_enough(slot, false));
        assert!(!media.tick(later));
        assert_eq!(looks(&media, slot).0, 0);
        assert!(media.show_enough(slot, true));
        assert!(media.tick(later));
        assert_eq!(looks(&media, slot).0, 60);
    }

    #[test]
    fn pictures_are_made_anew_for_a_window_with_other_pixels() {
        let (mut media, mut decoded, _) = media();
        let fetch = Fetch::File(FileId(7));
        let mut arrive = |media: &mut Media| {
            assert_eq!(media.wanted(), std::slice::from_ref(&fetch));
            assert!(media.arrived(&fetch, Some(png([200, 0, 0, 255], (100, 50)))));
            media.decoded(decoded.blocking_recv().unwrap());
        };
        let slot = media.slot(file(7), (20, 10));
        // It isn't here yet: then it's made for those right away.
        assert_eq!(media.slot(file(7), (30, 15)), slot);
        arrive(&mut media);
        assert_eq!(looks(&media, slot), (200, 30, 15));
        assert_eq!(media.slot(file(7), (30, 15)), slot);
        assert_eq!(media.wanted(), []);
        // What's there shows until then.
        assert_eq!(media.slot(file(7), (60, 30)), slot);
        assert_eq!(looks(&media, slot), (200, 30, 15));
        arrive(&mut media);
        assert_eq!(looks(&media, slot), (200, 60, 30));
    }

    #[test]
    fn what_moves_goes_on_in_a_window_with_other_pixels() {
        let (mut media, mut decoded, _) = media();
        let fetch = Fetch::File(FileId(7));
        let slot = media.slot(file(7), (20, 10));
        assert!(media.arrived(&fetch, Some(gif(3))));
        media.decoded(decoded.blocking_recv().unwrap());
        media.decoded(decoded.blocking_recv().unwrap());
        let (_, width, _) = looks(&media, slot);
        media.slot(file(7), (40, 20));
        assert!(media.arrived(&fetch, Some(gif(3))));
        let mut later = Instant::now();
        for _ in 0..3 {
            media.decoded(decoded.blocking_recv().unwrap());
            later += Duration::from_secs(1);
            assert!(media.tick(later));
            assert_eq!(looks(&media, slot).1, 2 * width);
        }
    }

    #[test]
    fn what_is_not_on_the_screen_is_let_go_of_and_comes_back() {
        let (mut media, mut decoded, calls) = media();
        let content = png([200, 0, 0, 255], (100, 100));
        let slots: Vec<usize> = (0..4).map(|id| media.slot(file(id), (100, 100))).collect();
        media.wanted();
        for id in 0..4 {
            assert!(media.arrived(&Fetch::File(FileId(id)), Some(content.clone())));
        }
        for _ in 0..4 {
            media.decoded(decoded.blocking_recv().unwrap());
        }
        let (now, most) = (Instant::now(), 40_000);
        media.tidy_to(most, true, now);
        // The first is on the screen; it's the oldest, but it stays.
        assert_eq!(looks(&media, slots[0]).0, 200);
        media.tidy_to(most, true, now + ASKED_FOR / 2);
        assert!(media.is_loaded(&file(1)));
        media.tidy_to(most, true, now + ASKED_FOR);
        let loaded: Vec<bool> = (0..4).map(|id| media.is_loaded(&file(id))).collect();
        assert_eq!(loaded, [true, false, false, false]);
        // One of them is scrolled back to.
        assert!(media.wanted().is_empty());
        assert_eq!(looks(&media, slots[2]), (0, 0, 0));
        assert_eq!(calls.get(), 1);
        assert!(!media.called());
        assert_eq!(media.wanted(), [Fetch::File(FileId(2))]);
        assert!(media.arrived(&Fetch::File(FileId(2)), Some(content)));
        media.decoded(decoded.blocking_recv().unwrap());
        assert_eq!(looks(&media, slots[2]), (200, 100, 100));
    }

    #[test]
    fn what_moves_stays_while_it_is_on_the_screen() {
        let (mut media, mut decoded, _) = media();
        let slot = media.slot(file(7), (40, 20));
        media.wanted();
        assert!(media.arrived(&Fetch::File(FileId(7)), Some(gif(3))));
        media.decoded(decoded.blocking_recv().unwrap());
        media.decoded(decoded.blocking_recv().unwrap());
        let now = Instant::now() + Duration::from_secs(1);
        looks(&media, slot);
        media.tidy_to(0, true, now);
        looks(&media, slot);
        // Its next picture is there, but the window hasn't drawn it yet.
        assert!(media.tick(now));
        media.tidy_to(0, true, now + ASKED_FOR);
        assert!(media.is_loaded(&file(7)));
        // Then it's scrolled away.
        media.tidy_to(0, true, now + 2 * ASKED_FOR);
        media.tidy_to(0, true, now + 3 * ASKED_FOR);
        assert!(!media.is_loaded(&file(7)));
    }

    #[test]
    fn what_shows_is_fetched_first() {
        let (mut media, _decoded, _) = media();
        let fetch = |id| Fetch::File(FileId(id));
        let slots: Vec<usize> = (0..20).map(|id| media.slot(file(id), (9, 9))).collect();
        // Nobody has looked yet: the newest are at the end.
        assert_eq!(media.wanted(), [19, 18, 17, 16, 15].map(fetch));
        assert_eq!(media.wanted(), []);
        // The user scrolls up, and further.
        for shown in [[10, 11], [3, 4]] {
            for id in shown {
                looks(&media, slots[id]);
            }
            assert_eq!(media.wanted(), []);
        }
        for (came, next) in [(19, 4), (17, 3), (4, 11), (18, 10), (3, 14)] {
            assert!(media.arrived(&fetch(came), None));
            assert_eq!(media.wanted(), [fetch(next)]);
        }
    }

    #[test]
    fn what_was_on_its_way_is_asked_for_again() {
        let (mut media, mut decoded, calls) = media();
        let fetch = |id| Fetch::File(FileId(id));
        for id in 0..2 {
            media.slot(file(id), (10, 10));
        }
        assert_eq!(media.wanted(), [fetch(1), fetch(0)]);
        assert!(media.arrived(&fetch(0), Some(png([200, 0, 0, 255], (10, 10)))));
        media.decoded(decoded.blocking_recv().unwrap());
        // The connection is lost, and another one is there.
        assert_eq!(media.wanted(), []);
        media.ask_again();
        assert_eq!(media.wanted(), [fetch(1)]);
        // It doesn't come, this time. Whoever looks for it asks once more.
        media.arrived(&fetch(1), None);
        assert_eq!(media.wanted(), []);
        looks(&media, 1);
        assert_eq!(calls.get(), 1);
        media.called();
        assert_eq!(media.wanted(), [fetch(1)]);
    }

    #[test]
    fn what_moves_is_not_enlarged() {
        // As large as it is, or smaller.
        assert_eq!(not_enlarged((498, 280), (1050, 590)), (498, 280));
        assert_eq!(not_enlarged((498, 280), (400, 225)), (400, 225));
        // Cut like what it fills.
        assert_eq!(not_enlarged((220, 124), (360, 273)), (164, 124));
        assert_eq!(not_enlarged((40, 400), (100, 100)), (40, 40));
        assert_eq!(not_enlarged((1, 1), (900, 7)), (1, 1));
        let mut player = Player {
            round: 0,
            content: gif(2).into(),
            size: (400, 200),
            frames: None,
            read: 0,
        };
        let (pixels, _) = player.next().unwrap().unwrap();
        assert_eq!(pixels.bytes(), 40 * 20 * 4);
    }

    #[test]
    fn pictures_are_made_as_large_as_they_show() {
        let (mut media, mut decoded, _) = media();
        let slot = media.local(png([200, 0, 0, 255], (100, 50)), (100, 50));
        media.decoded(decoded.blocking_recv().unwrap());
        assert_eq!(looks(&media, slot), (200, 100, 50));
        let image = shown(&media, slot);
        let size = |room, whole| {
            let size = fitted(&image, room, whole).size();
            (size.width, size.height)
        };
        assert_eq!(size((60.4, 60.0), true), (60, 30));
        assert_eq!(size((60.4, 60.0), false), (60, 60));
        assert_eq!(size((0.0, 60.0), false), (100, 50));
        assert_eq!(fitted(&Image::default(), (9.0, 9.0), false).size().width, 0);
        // Once nobody shows it, another can take its place.
        media.forget(slot);
        assert_eq!(looks(&media, slot), (0, 0, 0));
        assert_eq!(media.local(gif(1), (10, 10)), slot);
    }
}
