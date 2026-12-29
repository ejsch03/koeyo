//! Browsers as clients. A page can't speak QUIC as it likes, but it can speak WebTransport:
//! HTTP/3, in which the first request makes a session of the connection. From there on, it's the
//! same as with everyone else: streams and datagrams, each with a few bytes before it that say
//! which session it belongs to.
//!
//! Browsers only connect to a server whose certificate somebody vouches for, as with websites:
//! it needs a [`WebCertificate`] besides its own [`crate::net::Identity`]. And they don't agree on
//! a version with TLS: the request's path says which one the browser speaks.

use crate::{
    ended::{Ended, MOST_FETCHES, MOST_UPLOADS, OTHER_VERSION},
    net::{Result, minor_of},
};
use bytes::{BufMut, Bytes, BytesMut};
use quinn::{ConnectionError, RecvStream, SendStream};
use rustls::{
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    sign::CertifiedKey,
};
use std::{
    fmt, fs,
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, RwLock},
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{Mutex as Turns, mpsc},
    task::{AbortHandle, JoinSet},
    time::{interval, timeout},
};
use web_transport_proto::{
    Capsule, ConnectRequest, ConnectResponse, Frame, Http3CapsuleReader, Settings, StreamUni,
    VarInt, error_from_http3, http::StatusCode,
};

/// What TLS calls HTTP/3.
pub const HTTP3: &[u8] = b"h3";

/// Browsers open streams of HTTP/3's own that never end: one for control, two for compressing
/// headers, and maybe one that's only there to see whether that's fine.
const CONTROL_STREAMS: u32 = 4;

/// Nothing is wrong, in HTTP/3's codes.
const NO_ERROR: u32 = 0x100;

/// Browsers don't keep a connection alive when nobody says anything, so the server does.
const KEEP_ALIVE: Duration = Duration::from_secs(5);

/// How long a browser has to say which session a stream belongs to.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a browser has to hear why the server ends the connection.
const FAREWELL: Duration = Duration::from_secs(2);

/// What browsers know the server by: a certificate for its name, as websites have.
pub struct WebCertificate {
    chain: PathBuf,
    key: PathBuf,
    provider: Arc<CryptoProvider>,
    current: RwLock<Current>,
}

struct Current {
    certified: Arc<CertifiedKey>,
    /// When the files were written that it's from.
    written: Option<SystemTime>,
}

impl WebCertificate {
    /// Takes the certificates in the file at `chain`, the server's own first, and the private key
    /// in the one at `key`: both PEM, as certbot has them (`fullchain.pem` and `privkey.pem`).
    pub fn load(chain: PathBuf, key: PathBuf) -> Result<Self> {
        let provider = crate::net::provider();
        let current = RwLock::new(Current {
            written: fs::metadata(&chain).and_then(|about| about.modified()).ok(),
            certified: Arc::new(read(&provider, &chain, &key)?),
        });
        Ok(Self {
            chain,
            key,
            provider,
            current,
        })
    }

    /// Reads them again if they're newer than what it has: such certificates only last for some
    /// weeks. Returns whether they are.
    pub fn renew(&self) -> Result<bool> {
        let written = fs::metadata(&self.chain)?.modified().ok();
        if self.current.read().expect("nobody panics here").written == written {
            return Ok(false);
        }
        let certified = Arc::new(read(&self.provider, &self.chain, &self.key)?);
        *self.current.write().expect("nobody panics here") = Current { certified, written };
        Ok(true)
    }

    pub(crate) fn certified(&self) -> Arc<CertifiedKey> {
        let current = self.current.read().expect("nobody panics here");
        current.certified.clone()
    }
}

impl fmt::Debug for WebCertificate {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "WebCertificate({})", self.chain.display())
    }
}

fn read(provider: &CryptoProvider, chain: &PathBuf, key: &PathBuf) -> Result<CertifiedKey> {
    let chain = fs::read(chain).map_err(|e| format!("{}: {e}", chain.display()))?;
    let chain = CertificateDer::pem_slice_iter(&chain).collect::<Result<Vec<_>, _>>()?;
    if chain.is_empty() {
        return Err("there's no certificate in it".into());
    }
    let key = PrivateKeyDer::from_pem_slice(
        &fs::read(key).map_err(|e| format!("{}: {e}", key.display()))?,
    )?;
    Ok(CertifiedKey::from_der(chain, key, provider)?)
}

/// What a browser's connection has besides QUIC's.
pub(crate) struct Session {
    quic: quinn::Connection,
    /// What each stream and each datagram begins with.
    before_uni: Bytes,
    before_bi: Bytes,
    before_datagrams: Bytes,
    /// Which of [`crate::proto::NEWER`] it speaks.
    pub minor: usize,
    /// The streams that the browser opens for the session.
    uni: Turns<mpsc::UnboundedReceiver<RecvStream>>,
    bi: Turns<mpsc::UnboundedReceiver<(SendStream, RecvStream)>>,
    /// What the browser says when it ends the session.
    said: Arc<OnceLock<Ended>>,
    /// Where it's told why the server does, until it is.
    farewell: Mutex<Option<SendStream>>,
    /// It must not end before the session does.
    _control: SendStream,
    sorting: AbortHandle,
}

impl Session {
    /// Waits for the browser's request, and says yes. (Or no, which pages don't get to know why:
    /// so one that speaks no version in common is let in and told.)
    pub async fn accept(quic: quinn::Connection) -> Result<Arc<Self>> {
        // (None of these end, so there would be no room for others.)
        quic.set_max_concurrent_uni_streams((MOST_UPLOADS + CONTROL_STREAMS).into());
        quic.set_max_concurrent_bi_streams((1 + MOST_FETCHES + 1).into());
        let control = control(&quic).await?;
        let (mut answer, mut asked) = quic.accept_bi().await?;
        let request = ConnectRequest::read(&mut asked).await?;
        let speaks = request.url.path().trim_start_matches('/');
        let minor = minor_of(speaks.as_bytes());
        let yes = ConnectResponse::new(StatusCode::OK);
        yes.write(&mut answer).await?;
        let session = Self::new(quic, minor.unwrap_or_default(), control, answer, asked);
        if minor.is_none() {
            session.close(OTHER_VERSION, "this server speaks another version");
            return Err(format!("it speaks {speaks:?}").into());
        }
        Ok(session)
    }

    /// Asks a server for a session, as browsers do.
    pub async fn ask(quic: quinn::Connection, url: &str, minor: usize) -> Result<Arc<Self>> {
        let control = control(&quic).await?;
        let (mut ask, mut answered) = quic.open_bi().await?;
        let url = web_transport_proto::ConnectRequest::new(url.parse::<url::Url>()?);
        url.write(&mut ask).await?;
        let answer = ConnectResponse::read(&mut answered).await?;
        if answer.status != StatusCode::OK {
            return Err(format!("the server says {}", answer.status).into());
        }
        Ok(Self::new(quic, minor, control, ask, answered))
    }

    fn new(
        quic: quinn::Connection,
        minor: usize,
        control: SendStream,
        farewell: SendStream,
        capsules: RecvStream,
    ) -> Arc<Self> {
        // The session goes by the stream of its request, and datagrams by a quarter of that.
        let stream = u64::from(quinn::VarInt::from(farewell.id()));
        let id = VarInt::try_from(stream).expect("streams' ids are that short");
        let quarter = VarInt::try_from(stream / 4).expect("it's less");
        let mut before = [BytesMut::new(), BytesMut::new(), BytesMut::new()];
        StreamUni::WEBTRANSPORT.encode(&mut before[0]);
        id.encode(&mut before[0]);
        Frame::WEBTRANSPORT.encode(&mut before[1]);
        id.encode(&mut before[1]);
        quarter.encode(&mut before[2]);
        let [before_uni, before_bi, before_datagrams] = before.map(BytesMut::freeze);

        let (sorted_uni, uni) = mpsc::unbounded_channel();
        let (sorted_bi, bi) = mpsc::unbounded_channel();
        let said = Arc::new(OnceLock::new());
        let sorting = tokio::spawn(sort(
            quic.clone(),
            id,
            before_datagrams.clone(),
            sorted_uni,
            sorted_bi,
        ));
        tokio::spawn(listen(quic.clone(), capsules, said.clone()));
        Arc::new(Self {
            quic,
            before_uni,
            before_bi,
            before_datagrams,
            minor,
            uni: Turns::new(uni),
            bi: Turns::new(bi),
            said,
            farewell: Mutex::new(Some(farewell)),
            _control: control,
            sorting: sorting.abort_handle(),
        })
    }

    pub async fn accept_uni(&self) -> Result<RecvStream, Ended> {
        let stream = self.uni.lock().await.recv().await;
        self.or_ended(stream).await
    }

    pub async fn accept_bi(&self) -> Result<(SendStream, RecvStream), Ended> {
        let streams = self.bi.lock().await.recv().await;
        self.or_ended(streams).await
    }

    /// (There are no more streams once the connection is over.)
    async fn or_ended<T>(&self, stream: Option<T>) -> Result<T, Ended> {
        match stream {
            Some(_) if self.is_left() => Err(Ended::Left),
            Some(stream) => Ok(stream),
            None => Err(self.ended(self.quic.closed().await)),
        }
    }

    pub async fn open_uni(&self) -> Result<SendStream, Ended> {
        let opened = self.quic.open_uni().await;
        let mut stream = opened.map_err(|e| self.ended(e))?;
        // (If it doesn't work, writing more doesn't either.)
        let _ = stream.write_all(&self.before_uni).await;
        Ok(stream)
    }

    pub async fn open_bi(&self) -> Result<(SendStream, RecvStream), Ended> {
        let opened = self.quic.open_bi().await;
        let (mut stream, answers) = opened.map_err(|e| self.ended(e))?;
        let _ = stream.write_all(&self.before_bi).await;
        Ok((stream, answers))
    }

    /// A datagram as it's sent.
    pub fn address(&self, datagram: &[u8]) -> Bytes {
        let mut addressed = BytesMut::with_capacity(self.before_datagrams.len() + datagram.len());
        addressed.put_slice(&self.before_datagrams);
        addressed.put_slice(datagram);
        addressed.freeze()
    }

    /// What's in a datagram, if it's for the session. (The empty ones only keep the connection
    /// alive.)
    pub fn open(&self, mut datagram: Bytes) -> Option<Bytes> {
        let address = datagram.split_to_checked(self.before_datagrams.len())?;
        (address == self.before_datagrams && !datagram.is_empty()).then_some(datagram)
    }

    /// How much of each datagram is taken by the session's address.
    pub fn extra(&self) -> usize {
        self.before_datagrams.len()
    }

    /// Why it's over, given what QUIC says.
    pub fn ended(&self, error: ConnectionError) -> Ended {
        self.said.get().cloned().unwrap_or_else(|| error.into())
    }

    /// Whether this side has ended it, although QUIC's connection may last a moment longer.
    pub fn is_left(&self) -> bool {
        self.farewell.lock().expect("nobody panics here").is_none()
    }

    /// Ends the session, and with it the connection, once the browser had the time to hear why.
    pub fn close(&self, code: u32, reason: &str) {
        let farewell = self.farewell.lock().expect("nobody panics here").take();
        let Some(mut farewell) = farewell else { return };
        let (quic, reason) = (self.quic.clone(), reason.to_owned());
        tokio::spawn(async move {
            let told = async {
                let mut capsule = Vec::new();
                Capsule::CloseWebTransportSession { code, reason }.encode(&mut capsule);
                let mut frame = Vec::new();
                Frame::DATA.encode(&mut frame);
                VarInt::try_from(capsule.len())?.encode(&mut frame);
                frame.append(&mut capsule);
                farewell.write_all(&frame).await?;
                farewell.finish()?;
                quic.closed().await;
                Result::<()>::Ok(())
            };
            let _ = timeout(FAREWELL, told).await;
            quic.close(NO_ERROR.into(), b"");
        });
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.sorting.abort();
        if !self.is_left() {
            self.quic.close(NO_ERROR.into(), b"");
        }
    }
}

trait SplitChecked: Sized {
    fn split_to_checked(&mut self, at: usize) -> Option<Self>;
}

impl SplitChecked for Bytes {
    fn split_to_checked(&mut self, at: usize) -> Option<Self> {
        (self.len() >= at).then(|| self.split_to(at))
    }
}

/// Says that this side speaks WebTransport. The stream has to stay open.
async fn control(quic: &quinn::Connection) -> Result<SendStream> {
    let mut settings = Settings::default();
    settings.enable_webtransport(1);
    let mut control = quic.open_uni().await?;
    settings.write(&mut control).await?;
    Ok(control)
}

/// Tells the session's streams from HTTP/3's own, as they come, and keeps the connection alive.
async fn sort(
    quic: quinn::Connection,
    session: VarInt,
    nothing: Bytes,
    uni: mpsc::UnboundedSender<RecvStream>,
    bi: mpsc::UnboundedSender<(SendStream, RecvStream)>,
) {
    // Side by side, so nobody waits for what doesn't come.
    let mut streams = JoinSet::new();
    let mut beat = interval(KEEP_ALIVE);
    loop {
        tokio::select! {
            stream = quic.accept_uni() => {
                let (Ok(mut stream), uni) = (stream, uni.clone()) else { return };
                streams.spawn(async move {
                    let kind = in_time(VarInt::read(&mut stream)).await.map(StreamUni);
                    if kind != Some(StreamUni::WEBTRANSPORT) {
                        // Nothing in HTTP/3's own is of interest, but they must be read.
                        while let Ok(Some(_)) = stream.read_chunk(usize::MAX, false).await {}
                    } else if in_time(VarInt::read(&mut stream)).await == Some(session) {
                        let _ = uni.send(stream);
                    }
                });
            }
            streams_ = quic.accept_bi() => {
                let (Ok((send, mut stream)), bi) = (streams_, bi.clone()) else { return };
                streams.spawn(async move {
                    let kind = in_time(VarInt::read(&mut stream)).await.map(Frame);
                    if kind == Some(Frame::WEBTRANSPORT)
                        && in_time(VarInt::read(&mut stream)).await == Some(session)
                    {
                        let _ = bi.send((send, stream));
                    }
                });
            }
            Some(_) = streams.join_next() => {}
            _ = beat.tick() => {
                let _ = quic.send_datagram(nothing.clone());
            }
        }
    }
}

async fn in_time<T, E>(read: impl Future<Output = Result<T, E>>) -> Option<T> {
    timeout(HEADER_TIMEOUT, read).await.ok()?.ok()
}

/// Waits until the other side ends the session, and hears why.
async fn listen(quic: quinn::Connection, capsules: RecvStream, said: Arc<OnceLock<Ended>>) {
    let mut capsules = Http3CapsuleReader::new(capsules);
    let (code, reason) = loop {
        match capsules.read().await {
            Ok(Some(Capsule::CloseWebTransportSession { code, reason })) => break (code, reason),
            Ok(Some(_)) => {}
            Ok(None) => break (0, String::new()),
            Err(_) => return, // the connection is over, or about to be
        }
    };
    let _ = said.set(Ended::Closed { code, reason });
    quic.close(NO_ERROR.into(), b"");
}

/// The code that a session was ended with, given HTTP/3's.
pub(crate) fn code(http3: u64) -> u32 {
    error_from_http3(http3).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        net::{self, Identity},
        proto::NEWER,
    };
    use std::net::Ipv4Addr;

    /// Files with a new certificate, as certbot would have them.
    fn certificate(name: &str) -> (PathBuf, PathBuf) {
        let folder = std::env::temp_dir().join(format!("koeyo-web-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let made = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
        let chain = folder.join(format!("{name}-chain.pem"));
        let key = folder.join(format!("{name}-key.pem"));
        fs::write(&chain, made.cert.pem()).unwrap();
        fs::write(&key, made.signing_key.serialize_pem()).unwrap();
        (chain, key)
    }

    async fn meet(name: &str) -> (net::Connection, net::Connection, quinn::Endpoint) {
        let (chain, key) = certificate(name);
        let web = Arc::new(WebCertificate::load(chain, key).unwrap());
        let any = (Ipv4Addr::LOCALHOST, 0).into();
        let server = net::listen_to_all(any, Identity::generate().unwrap(), Some(web)).unwrap();
        let addr = server.local_addr().unwrap();
        let accepted = async { net::accept(server.accept().await.unwrap()).await.unwrap() };
        let connected = net::connect_as_browser(addr, NEWER[0]);
        let (connected, accepted) = tokio::join!(connected, accepted);
        (connected.unwrap(), accepted, server)
    }

    #[tokio::test]
    async fn a_browser_has_streams_and_datagrams() {
        let (browser, server, _endpoint) = meet("streams").await;
        assert_eq!([&browser, &server].map(net::minor), [NEWER.len(); 2]);

        let (mut ask, mut answer) = browser.open_bi().await.unwrap();
        ask.write_all(b"what").await.unwrap();
        ask.finish().unwrap();
        let (mut say, mut asked) = server.accept_bi().await.unwrap();
        assert_eq!(asked.read_to_end(100).await.unwrap(), b"what");
        say.write_all(b"that").await.unwrap();
        say.finish().unwrap();
        assert_eq!(answer.read_to_end(100).await.unwrap(), b"that");

        // As many files at once as others may send.
        let mut files = Vec::new();
        for i in 0..MOST_UPLOADS as u8 {
            let mut file = browser.open_uni().await.unwrap();
            file.write_all(&[i; 3]).await.unwrap();
            files.push(file);
            let mut stream = server.accept_uni().await.unwrap();
            let mut came = [0; 3];
            stream.read_exact(&mut came).await.unwrap();
            assert_eq!(came, [i; 3]);
        }

        for (from, to) in [(&browser, &server), (&server, &browser)] {
            from.send_datagram(vec![7; 1000].into());
            assert_eq!(to.read_datagram().await.unwrap(), vec![7; 1000]);
        }
        assert!(
            server.room() >= crate::video::MAX_PACKET,
            "{}",
            server.room()
        );
    }

    #[tokio::test]
    async fn each_side_hears_why_the_other_goes() {
        let (browser, server, _endpoint) = meet("farewell").await;
        server.close(3, "it's late");
        assert_eq!(server.ended(), Some(Ended::Left));
        let why = Ended::Closed {
            code: 3,
            reason: "it's late".into(),
        };
        assert_eq!(browser.closed().await, why);

        let (browser, server, _endpoint) = meet("farewell").await;
        browser.close(0, "");
        let why = Ended::Closed {
            code: 0,
            reason: String::new(),
        };
        assert_eq!(server.closed().await, why);
        assert!(server.accept_uni().await.is_err());
    }

    #[tokio::test]
    async fn a_connection_that_is_let_go_of_ends() {
        let (browser, server, _endpoint) = meet("drop").await;
        drop(server);
        let ended = timeout(Duration::from_secs(5), browser.closed()).await;
        ended.expect("it goes on");
    }

    #[tokio::test]
    async fn a_browser_with_another_version_is_told() {
        let (chain, key) = certificate("version");
        let web = Arc::new(WebCertificate::load(chain, key).unwrap());
        let any = (Ipv4Addr::LOCALHOST, 0).into();
        let server = net::listen_to_all(any, Identity::generate().unwrap(), Some(web)).unwrap();
        let addr = server.local_addr().unwrap();
        let accepted = async { net::accept(server.accept().await.unwrap()).await };
        let connected = net::connect_as_browser(addr, b"koeyo/99");
        let (connected, accepted) = tokio::join!(connected, accepted);
        assert!(accepted.is_err());
        let ended = connected.unwrap().closed().await;
        assert!(
            matches!(
                ended,
                Ended::Closed {
                    code: OTHER_VERSION,
                    ..
                }
            ),
            "{ended:?}"
        );
    }

    #[tokio::test]
    async fn without_a_certificate_there_are_no_browsers() {
        let any = (Ipv4Addr::LOCALHOST, 0).into();
        let server = net::listen(any, Identity::generate().unwrap()).unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move { net::accept(server.accept().await.unwrap()).await.is_ok() });
        assert!(net::connect_as_browser(addr, NEWER[0]).await.is_err());
    }

    #[test]
    fn a_newer_certificate_is_taken() {
        let (chain, key) = certificate("renewed");
        let web = WebCertificate::load(chain.clone(), key).unwrap();
        let before = web.certified();
        assert!(!web.renew().unwrap());
        certificate("renewed");
        let later = SystemTime::now() + Duration::from_secs(60);
        let file = fs::File::options().write(true).open(&chain).unwrap();
        file.set_modified(later).unwrap();
        assert!(web.renew().unwrap());
        assert_ne!(before.cert, web.certified().cert);
    }
}
