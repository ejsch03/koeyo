//! Connections to servers from within a browser: what `net.rs` is for everyone else, by the same
//! names. A page can't use QUIC as it likes, but it can use WebTransport, which is QUIC with
//! HTTP/3 around it.
//!
//! The server needs a name for that, and a certificate for it that the browser trusts, as
//! websites do. (So there's nothing to ask the user about who's at the other end.)

pub use crate::ended::*;

use crate::proto::NEWER;
use bytes::Bytes;
use js_sys::{Promise, Reflect, Uint8Array};
use std::{
    cell::{Cell, RefCell},
    fmt,
    rc::Rc,
    time::Duration,
};
use tokio::sync::{Mutex, oneshot, watch};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    ReadableStream, ReadableStreamDefaultReader, WebTransport, WebTransportCloseInfo,
    WebTransportCongestionControl, WebTransportOptions, WritableStream,
    WritableStreamDefaultWriter,
};

/// The most datagrams that wait to be sent, and to be read: large pictures come all at once.
const MOST_WAITING: f64 = 4096.0;

/// How long until another stream is tried, while the server takes no more of them.
const NEXT_TRY: Duration = Duration::from_millis(50);

/// When more datagrams than this wait, voice isn't added to them: it would come too late.
const VOICE_WAITING: usize = 64;

/// Files are written in pieces of this size, for others to have their turn between them.
const PIECE: usize = 64 * 1024;

#[wasm_bindgen]
extern "C" {
    /// The way to send datagrams, as browsers have it now. (The older one is a property.)
    type Datagrams;

    #[wasm_bindgen(method, catch, js_name = createWritable)]
    fn create_writable(this: &Datagrams) -> Result<WritableStream, JsValue>;
}

/// Something didn't work: what the browser says about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trouble(String);

impl From<JsValue> for Trouble {
    fn from(error: JsValue) -> Self {
        let said = Reflect::get(&error, &"message".into()).ok();
        let said = said.and_then(|said| said.as_string());
        Self(
            said.or_else(|| error.as_string())
                .unwrap_or_else(|| format!("{error:?}")),
        )
    }
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Trouble {}

pub type ReadError = Trouble;
pub type WriteError = Trouble;

type Result<T, E = Trouble> = std::result::Result<T, E>;

/// Whether this browser can connect to servers at all.
pub fn is_possible() -> bool {
    Reflect::has(&js_sys::global(), &"WebTransport".into()).unwrap_or(false)
}

/// A connection to a server.
#[derive(Clone)]
pub struct Connection(Rc<Inner>);

struct Inner {
    transport: WebTransport,
    send: WritableStreamDefaultWriter,
    receive: RefCell<Pieces>,
    /// How many datagrams were handed over, but not yet sent.
    waiting: Rc<Cell<usize>>,
    rtt: Cell<Duration>,
    room: Cell<usize>,
    ended: watch::Receiver<Option<Ended>>,
    /// Whose turn it is to open a stream of either kind.
    opening_uni: Mutex<()>,
    opening_bi: Mutex<()>,
    /// This side ended it.
    left: Cell<bool>,
}

/// Connects to a server, given its name and port. It's known by them, too.
pub async fn connect(name: &str, port: u16) -> Result<(Connection, Fingerprint)> {
    let options = WebTransportOptions::new();
    options.set_allow_pooling(false);
    options.set_require_unreliable(true);
    options.set_congestion_control(WebTransportCongestionControl::LowLatency);
    let version = std::str::from_utf8(NEWER[0]).expect("versions are plain text");
    let url = format!("https://{name}:{port}/{version}");
    let transport = WebTransport::new_with_options(&url, &options)?;
    // (Whoever stops waiting has no use for it.)
    let transport = Unwanted(transport);
    let ready = JsFuture::from(transport.0.ready()).await;
    if let Err(e) = ready {
        // (It says the same, which nobody would hear.)
        let _ = JsFuture::from(transport.0.closed()).await;
        return Err(e.into());
    }
    let transport = transport.keep();

    let datagrams = transport.datagrams();
    datagrams.set_incoming_high_water_mark(MOST_WAITING);
    datagrams.set_outgoing_high_water_mark(MOST_WAITING);
    let writable = match Reflect::has(&datagrams, &"createWritable".into()) {
        Ok(true) => datagrams.unchecked_ref::<Datagrams>().create_writable()?,
        _ => datagrams.writable(),
    };
    let (tell, ended) = watch::channel(None);
    let closed = transport.closed();
    spawn_local(async move {
        let ended = match JsFuture::from(closed).await {
            Ok(why) => {
                let why = why.unchecked_into::<WebTransportCloseInfo>();
                Ended::Closed {
                    code: why.get_close_code().unwrap_or_default(),
                    reason: why.get_reason().unwrap_or_default(),
                }
            }
            Err(_) => Ended::Lost,
        };
        let _ = tell.send(Some(ended));
    });
    let connection = Connection(Rc::new(Inner {
        send: writable.get_writer()?,
        receive: RefCell::new(Pieces::of(&datagrams.readable())?),
        transport,
        waiting: Rc::default(),
        rtt: Cell::new(Duration::from_millis(50)),
        room: Cell::new(0),
        ended,
        opening_uni: Mutex::default(),
        opening_bi: Mutex::default(),
        left: Cell::new(false),
    }));
    connection.look_at_room();
    // (Different servers may be behind different ports of one name.)
    let known_by = Fingerprint::of(format!("{name}:{port}").as_bytes());
    Ok((connection, known_by))
}

/// Closes a connection that nobody waited for.
struct Unwanted(WebTransport);

impl Unwanted {
    fn keep(self) -> WebTransport {
        let transport = self.0.clone();
        std::mem::forget(self);
        transport
    }
}

impl Drop for Unwanted {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Connection {
    pub async fn open_uni(&self) -> Result<SendStream> {
        let transport = &self.0.transport;
        let open = || transport.create_unidirectional_stream().unchecked_into();
        let stream = self.in_turn(&self.0.opening_uni, open).await?;
        SendStream::of(stream.unchecked_ref())
    }

    pub async fn open_bi(&self) -> Result<(SendStream, RecvStream)> {
        let transport = &self.0.transport;
        let open = || transport.create_bidirectional_stream().unchecked_into();
        let streams = self.in_turn(&self.0.opening_bi, open).await?;
        let writable = Reflect::get(&streams, &"writable".into())?;
        let readable = Reflect::get(&streams, &"readable".into())?;
        let receive = RecvStream(Pieces::of(readable.unchecked_ref())?);
        Ok((SendStream::of(writable.unchecked_ref())?, receive))
    }

    /// Opens a stream as soon as the server takes another. (Browsers don't wait for that: they say
    /// that it can't be done.)
    async fn in_turn(&self, turns: &Mutex<()>, open: impl Fn() -> Promise) -> Result<JsValue> {
        let _turn = turns.lock().await;
        loop {
            match JsFuture::from(open()).await {
                Ok(opened) => return Ok(opened),
                Err(e) if self.ended().is_some() => return Err(e.into()),
                Err(_) => crate::time::sleep(NEXT_TRY).await,
            }
        }
    }

    /// (Only one at a time may wait for them.)
    #[expect(clippy::await_holding_refcell_ref, reason = "only one waits at a time")]
    pub async fn read_datagram(&self) -> Result<Bytes, Ended> {
        let mut receive = self.0.receive.borrow_mut();
        match receive.next().await {
            Ok(Some(datagram)) => Ok(datagram),
            _ => Err(self.closed().await),
        }
    }

    /// Sends a datagram. If it doesn't work, the connection is about to end.
    pub fn send_datagram(&self, datagram: Bytes) {
        let waiting = self.0.waiting.clone();
        waiting.set(waiting.get() + 1);
        let sent = self
            .0
            .send
            .write_with_chunk(&Uint8Array::from(&datagram[..]));
        spawn_local(async move {
            let _ = JsFuture::from(sent).await;
            waiting.set(waiting.get() - 1);
        });
    }

    /// How long datagrams may be.
    pub fn room(&self) -> usize {
        self.0.room.get()
    }

    /// The browser finds out more about that while the connection is used.
    fn look_at_room(&self) {
        let room = self.0.transport.datagrams().max_datagram_size();
        self.0.room.set(room as usize);
    }

    /// How long packets take there and back, as far as [`Connection::took`] was told.
    pub fn rtt(&self) -> Duration {
        self.0.rtt.get()
    }

    /// Something took so long there and back. (Browsers don't all tell what QUIC knows of that.)
    pub fn took(&self, time: Duration) {
        // (As TCP and QUIC smooth it.)
        self.0.rtt.set((self.0.rtt.get() * 7 + time) / 8);
        self.look_at_room();
    }

    /// Ends the connection, and tells the server why.
    pub fn close(&self, code: u32, reason: &str) {
        if self.ended().is_some() {
            return;
        }
        self.0.left.set(true);
        let why = WebTransportCloseInfo::new();
        why.set_close_code(code);
        why.set_reason(reason);
        self.0.transport.close_with_close_info(&why);
    }

    /// Why it's over, if it is.
    pub fn ended(&self) -> Option<Ended> {
        match self.0.left.get() {
            true => Some(Ended::Left),
            false => self.0.ended.borrow().clone(),
        }
    }

    /// Waits until it's over.
    pub async fn closed(&self) -> Ended {
        let mut ended = self.0.ended.clone();
        let over = ended.wait_for(Option::is_some).await;
        let over = over.ok().and_then(|ended| ended.clone());
        self.ended().or(over).unwrap_or(Ended::Lost)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if !self.left.get() && self.ended.borrow().is_none() {
            self.transport.close();
        }
    }
}

/// Which of [`NEWER`] both sides speak: the server only takes what the page asks for.
pub const fn minor(_: &Connection) -> usize {
    NEWER.len()
}

/// Sends a datagram that's only of use soon, unless too much waits already.
pub fn send_soon(connection: &Connection, datagram: Bytes) {
    if connection.0.waiting.get() < VOICE_WAITING {
        connection.send_datagram(datagram);
    }
}

/// How much goes at once is up to the browser.
pub const fn set_video(_: &Connection, _: bool) {}

/// What comes in pieces.
struct Pieces {
    reader: ReadableStreamDefaultReader,
    /// Asked for, but not here yet. (It's still wanted when whoever waited for it did something
    /// else first.)
    coming: Option<JsFuture<JsValue>>,
}

impl Pieces {
    fn of(stream: &ReadableStream) -> Result<Self> {
        let reader = ReadableStreamDefaultReader::new(stream)?;
        Ok(Self {
            reader,
            coming: None,
        })
    }

    /// The next, or `None` at the end.
    async fn next(&mut self) -> Result<Option<Bytes>> {
        let coming = self.coming.get_or_insert_with(|| {
            let coming = self.reader.read().unchecked_into::<js_sys::Promise>();
            JsFuture::from(coming)
        });
        let came = coming.await;
        self.coming = None;
        let came = came?;
        if Reflect::get(&came, &"done".into())?.is_truthy() {
            return Ok(None);
        }
        let piece = Reflect::get(&came, &"value".into())?;
        Ok(Some(piece.unchecked_ref::<Uint8Array>().to_vec().into()))
    }
}

/// What the server sends.
pub struct RecvStream(Pieces);

/// A piece of it.
pub struct Chunk {
    pub bytes: Bytes,
}

impl RecvStream {
    /// The next piece, however long it is, or `None` at the end.
    pub async fn read_chunk(&mut self, _most: usize, _in_order: bool) -> Result<Option<Chunk>> {
        let next = self.0.next().await?;
        Ok(next.map(|bytes| Chunk { bytes }))
    }

    /// Everything until the end, unless that's more than `most` bytes.
    pub async fn read_to_end(&mut self, most: usize) -> Result<Vec<u8>> {
        let mut all = Vec::new();
        while let Some(piece) = self.0.next().await? {
            all.extend_from_slice(&piece);
            if all.len() > most {
                return Err(Trouble("there's more than expected".into()));
            }
        }
        Ok(all)
    }

    /// No more of it is of any use.
    pub fn stop(&mut self, _code: u32) -> Result<()> {
        let stopped = self.0.reader.cancel();
        spawn_local(async move {
            let _ = JsFuture::from(stopped).await;
        });
        Ok(())
    }
}

/// What's sent to the server.
pub struct SendStream {
    writer: WritableStreamDefaultWriter,
    /// Once it's finished: when all of it is there.
    finished: Option<oneshot::Receiver<()>>,
}

impl SendStream {
    fn of(stream: &WritableStream) -> Result<Self> {
        Ok(Self {
            writer: stream.get_writer()?,
            finished: None,
        })
    }

    pub async fn write_chunk(&mut self, content: Bytes) -> Result<()> {
        self.write_all(&content).await
    }

    pub async fn write_all(&mut self, content: &[u8]) -> Result<()> {
        for piece in content.chunks(PIECE) {
            JsFuture::from(self.writer.write_with_chunk(&Uint8Array::from(piece))).await?;
        }
        Ok(())
    }

    /// That was all.
    pub fn finish(&mut self) -> Result<()> {
        let (tell, finished) = oneshot::channel();
        let closed = self.writer.close();
        spawn_local(async move {
            let _ = JsFuture::from(closed).await;
            let _ = tell.send(());
        });
        self.finished = Some(finished);
        Ok(())
    }

    /// Waits until all of it is there, or the server wants no more.
    pub async fn stopped(&mut self) -> Result<()> {
        if let Some(finished) = &mut self.finished {
            let _ = finished.await;
        }
        Ok(())
    }
}

impl Drop for SendStream {
    /// What isn't finished is given up.
    fn drop(&mut self) {
        if self.finished.is_none() {
            let given_up = self.writer.abort();
            spawn_local(async move {
                let _ = JsFuture::from(given_up).await;
            });
        }
    }
}
