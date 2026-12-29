//! QUIC connections between client and server.
//!
//! A server has no name a certificate authority could vouch for: it makes its own
//! certificate, once, and clients know it by that certificate's [`Fingerprint`], like SSH
//! does. The first time, the user has to say whether it's the right one.
//!
//! Browsers are clients too, in their own way: see [`crate::web`] for the server's side of that,
//! and `browser.rs` for theirs, which has the same names as this.

pub use crate::{congestion::set_video, ended::*, web::WebCertificate};
pub use quinn::{ReadError, RecvStream, SendStream, WriteError};

use crate::{
    congestion::WithFloor,
    proto::{NEWER, VERSION},
    web::{self, HTTP3, Session},
};
use bytes::Bytes;
use quinn::{
    AckFrequencyConfig, ClientConfig, ConnectionError, Endpoint, EndpointConfig, IdleTimeout,
    Incoming, ServerConfig, TokioRuntime, TransportConfig, VarInt,
    crypto::rustls::{HandshakeData, QuicClientConfig, QuicServerConfig},
};
use quinn_proto::RandomConnectionIdGenerator;
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    error::Error,
    fmt, fs, io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    path::Path,
    sync::Arc,
    time::Duration,
};

/// The most bytes of datagrams that wait to be sent. When there are more, the oldest are
/// dropped. That's for large pictures, which come all at once: usually, nothing waits.
const MOST_WAITING: usize = 2 * 1024 * 1024;

/// When more than this waits, voice isn't added to it: it would come too late.
const VOICE_WAITING: usize = 64 * 1024;

/// Received bytes that the system keeps until they're read, if it lets us have that much. (As
/// large pictures come all at once, too.)
const SOCKET_BUFFER: usize = 4 * 1024 * 1024;

/// Every so many packets are acknowledged, instead of every second one: there are thousands
/// per second with video, and it's not QUIC that makes up for lost ones. (With many more, files
/// would wait for it: only so many packets may be on their way.)
const ACKNOWLEDGED: VarInt = VarInt::from_u32(20);

/// Each packet begins with an id of the connection, of so many bytes, which whoever gets it
/// picked. QUIC's own have 8. A server tells all its connections apart by that; a client has one,
/// or two for a moment, each with a few ids.
const SERVER_ID: usize = 3;
const CLIENT_ID: usize = 1;

pub(crate) type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

/// Whoever hears nothing from the other side for this long takes it for gone...
const TIMEOUT: Duration = Duration::from_secs(15);

/// ...so the client says something this often, which also keeps the path through NATs open.
const KEEP_ALIVE: Duration = Duration::from_secs(5);

/// A server's certificate and its private key.
pub struct Identity {
    certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        Self::from_pem(&Self::generate_pem()?)
    }

    /// The identity kept in the file at `path`, which is made if there's none yet.
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(pem) => Self::from_pem(&pem),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let pem = Self::generate_pem()?;
                write_secret(path, &pem)?;
                Self::from_pem(&pem)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn generate_pem() -> Result<Vec<u8>> {
        // Clients don't look at the name.
        let made = rcgen::generate_simple_self_signed(["koeyo".to_owned()])?;
        Ok((made.cert.pem() + &made.signing_key.serialize_pem()).into_bytes())
    }

    fn from_pem(pem: &[u8]) -> Result<Self> {
        Ok(Self {
            certificate: CertificateDer::from_pem_slice(pem)?,
            key: PrivateKeyDer::from_pem_slice(pem)?,
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.certificate)
    }
}

/// Writes a new file that only the user can read. (On Windows, it's as private as the
/// folder it's in.)
fn write_secret(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    io::Write::write_all(&mut options.open(path)?, content)
}

pub(crate) fn provider() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    // The quickest first, as all that's sent is encrypted: a server does it for each viewer.
    let quickest = aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256;
    (provider.cipher_suites).sort_by_key(|suite| suite.suite() != quickest.suite());
    Arc::new(provider)
}

/// A connection between client and server.
#[derive(Clone)]
pub struct Connection {
    quic: quinn::Connection,
    /// What a browser's has besides.
    web: Option<Arc<Session>>,
}

impl Connection {
    pub async fn open_uni(&self) -> Result<SendStream, Ended> {
        match &self.web {
            Some(web) => web.open_uni().await,
            None => Ok(self.quic.open_uni().await?),
        }
    }

    pub async fn open_bi(&self) -> Result<(SendStream, RecvStream), Ended> {
        match &self.web {
            Some(web) => web.open_bi().await,
            None => Ok(self.quic.open_bi().await?),
        }
    }

    pub async fn accept_uni(&self) -> Result<RecvStream, Ended> {
        match &self.web {
            Some(web) => web.accept_uni().await,
            None => Ok(self.quic.accept_uni().await?),
        }
    }

    pub async fn accept_bi(&self) -> Result<(SendStream, RecvStream), Ended> {
        match &self.web {
            Some(web) => web.accept_bi().await,
            None => Ok(self.quic.accept_bi().await?),
        }
    }

    pub async fn read_datagram(&self) -> Result<Bytes, Ended> {
        loop {
            let datagram = self.quic.read_datagram().await;
            let datagram = datagram.map_err(|e| self.why(e))?;
            match &self.web {
                None => return Ok(datagram),
                Some(web) => {
                    if let Some(datagram) = web.open(datagram) {
                        return Ok(datagram);
                    }
                }
            }
        }
    }

    /// Sends a datagram. If it doesn't work, the connection is about to end.
    pub fn send_datagram(&self, datagram: Bytes) {
        let datagram = match &self.web {
            Some(web) => web.address(&datagram),
            None => datagram,
        };
        let _ = self.quic.send_datagram(datagram);
    }

    /// How long datagrams may be.
    pub fn room(&self) -> usize {
        let extra = self.web.as_ref().map_or(0, |web| web.extra());
        let room = self.quic.max_datagram_size().unwrap_or_default();
        room.saturating_sub(extra)
    }

    /// How long packets take there and back.
    pub fn rtt(&self) -> Duration {
        self.quic.rtt()
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.quic.remote_address()
    }

    /// Ends the connection, and tells the other side why.
    pub fn close(&self, code: u32, reason: &str) {
        match &self.web {
            Some(web) => web.close(code, reason),
            None => self.quic.close(code.into(), reason.as_bytes()),
        }
    }

    /// Why it's over, if it is.
    pub fn ended(&self) -> Option<Ended> {
        if self.web.as_ref().is_some_and(|web| web.is_left()) {
            return Some(Ended::Left);
        }
        self.quic.close_reason().map(|error| self.why(error))
    }

    /// Waits until it's over.
    pub async fn closed(&self) -> Ended {
        let error = self.quic.closed().await;
        self.why(error)
    }

    fn why(&self, error: ConnectionError) -> Ended {
        match &self.web {
            Some(web) => web.ended(error),
            None => error.into(),
        }
    }

    /// What's under it.
    pub(crate) const fn quic(&self) -> &quinn::Connection {
        &self.quic
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Connection({})", self.remote_address())
    }
}

impl From<quinn::Connection> for Connection {
    fn from(quic: quinn::Connection) -> Self {
        Self { quic, web: None }
    }
}

impl From<ConnectionError> for Ended {
    fn from(error: ConnectionError) -> Self {
        match error {
            ConnectionError::ApplicationClosed(close) => Self::Closed {
                code: match u64::from(close.error_code) {
                    code @ 0..=0xff => code as u32,
                    // (As browsers have it.)
                    http3 => web::code(http3),
                },
                reason: String::from_utf8_lossy(&close.reason).into_owned(),
            },
            ConnectionError::LocallyClosed => Self::Left,
            ConnectionError::TimedOut | ConnectionError::Reset => Self::Lost,
            other => Self::Broken(other.to_string()),
        }
    }
}

/// What TLS agreed on.
fn protocol(quic: &quinn::Connection) -> Option<Vec<u8>> {
    let told = quic.handshake_data()?;
    told.downcast::<HandshakeData>().ok()?.protocol
}

/// Which of [`NEWER`] both sides speak, counted from the oldest: 0 for none, 1 for the first that
/// came after [`VERSION`].
pub fn minor(connection: &Connection) -> usize {
    if let Some(web) = &connection.web {
        return web.minor;
    }
    let spoken = protocol(&connection.quic);
    spoken.and_then(|spoken| minor_of(&spoken)).unwrap_or(0)
}

/// The same of a version, if this koeyo speaks it.
pub(crate) fn minor_of(version: &[u8]) -> Option<usize> {
    let at = versions().iter().position(|v| *v == version)?;
    Some(NEWER.len() - at)
}

/// All versions that this koeyo speaks, the newest first.
fn versions() -> Vec<&'static [u8]> {
    NEWER.into_iter().chain([VERSION]).collect()
}

fn transport() -> TransportConfig {
    let mut transport = TransportConfig::default();
    let timeout = IdleTimeout::try_from(TIMEOUT).expect("seconds fit");
    transport.max_idle_timeout(Some(timeout));
    transport.congestion_controller_factory(Arc::new(WithFloor::default()));
    transport.datagram_send_buffer_size(MOST_WAITING);
    let mut acks = AckFrequencyConfig::default();
    acks.ack_eliciting_threshold(ACKNOWLEDGED);
    transport.ack_frequency_config(Some(acks));
    transport
}

/// Sends a datagram that's only of use soon, unless too much waits already.
pub fn send_soon(connection: &Connection, datagram: Bytes) {
    if connection.quic.datagram_send_buffer_space() >= MOST_WAITING - VOICE_WAITING {
        connection.send_datagram(datagram);
    }
}

/// A socket for QUIC at `addr`.
fn socket(addr: SocketAddr) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    if addr.is_ipv6() {
        // For IPv4 too. Systems differ in what they do without being told.
        socket.set_only_v6(false)?;
    }
    // (Systems may give less.)
    let _ = socket.set_recv_buffer_size(SOCKET_BUFFER);
    let _ = socket.set_send_buffer_size(SOCKET_BUFFER);
    socket.bind(&addr.into())?;
    Ok(socket.into())
}

/// Listens for clients at `addr`. `[::]` stands for every address, of IPv4 too.
pub fn listen(addr: SocketAddr, identity: Identity) -> Result<Endpoint> {
    listen_to_all(addr, identity, None)
}

/// The same, and browsers are taken too if there's a certificate for them.
pub fn listen_to_all(
    addr: SocketAddr,
    identity: Identity,
    web: Option<Arc<WebCertificate>>,
) -> Result<Endpoint> {
    let provider = provider();
    let own = CertifiedKey::from_der(vec![identity.certificate], identity.key, &provider)?;
    let mut spoken = versions();
    if web.is_some() {
        spoken.push(HTTP3);
    }
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Certificates {
            own: Arc::new(own),
            web,
        }));
    tls.alpn_protocols = spoken.into_iter().map(<[u8]>::to_vec).collect();
    let mut config = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    let mut transport = transport();
    // Everything goes over the one stream that the client opens first, but files: they're
    // sent on streams of their own, and fetched on others.
    transport.max_concurrent_bidi_streams(VarInt::from_u32(1 + MOST_FETCHES));
    transport.max_concurrent_uni_streams(VarInt::from_u32(MOST_UPLOADS));
    config.transport_config(Arc::new(transport));
    endpoint(addr, Some(config))
}

/// What the server shows: its own certificate, or the one for browsers.
#[derive(Debug)]
struct Certificates {
    own: Arc<CertifiedKey>,
    web: Option<Arc<WebCertificate>>,
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, client: ClientHello) -> Option<Arc<CertifiedKey>> {
        let is_browser = client
            .alpn()
            .is_some_and(|mut spoken| spoken.any(|protocol| protocol == HTTP3));
        match &self.web {
            Some(web) if is_browser => Some(web.certified()),
            _ => Some(self.own.clone()),
        }
    }
}

/// Lets a client in: once this is done, both know which version they speak.
pub async fn accept(incoming: Incoming) -> Result<Connection> {
    let quic = incoming.await?;
    match protocol(&quic).as_deref() {
        Some(HTTP3) => Ok(Connection {
            web: Some(Session::accept(quic.clone()).await?),
            quic,
        }),
        _ => Ok(quic.into()),
    }
}

fn endpoint(addr: SocketAddr, server: Option<ServerConfig>) -> Result<Endpoint> {
    let id = if server.is_some() {
        SERVER_ID
    } else {
        CLIENT_ID
    };
    let mut config = EndpointConfig::default();
    config.cid_generator(move || Box::new(RandomConnectionIdGenerator::new(id)));
    let runtime = Arc::new(TokioRuntime);
    Ok(Endpoint::new(config, server, socket(addr)?, runtime)?)
}

/// What a client connects to servers from.
pub fn client() -> Result<Endpoint> {
    client_speaking(&versions())
}

/// The same of one that speaks only these versions, the best first: for tests with older ones.
pub fn client_speaking(versions: &[&[u8]]) -> Result<Endpoint> {
    let mut tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyServer(provider())))
        .with_no_client_auth();
    tls.alpn_protocols = versions.iter().map(|version| version.to_vec()).collect();
    let mut config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    let mut transport = transport();
    transport.keep_alive_interval(Some(KEEP_ALIVE));
    config.transport_config(Arc::new(transport));

    // The second is for computers that have IPv6 turned off.
    let mut endpoint = endpoint((Ipv6Addr::UNSPECIFIED, 0).into(), None)
        .or_else(|_| endpoint((Ipv4Addr::UNSPECIFIED, 0).into(), None))?;
    endpoint.set_default_client_config(config);
    Ok(endpoint)
}

/// Connects to the server at `addr`, whichever it is: what's at the other end is only known
/// by the fingerprint, which the caller has to check before it says anything.
pub async fn connect(endpoint: &Endpoint, addr: SocketAddr) -> Result<(Connection, Fingerprint)> {
    let connection = endpoint.connect(addr, "koeyo")?.await?;
    let identity = connection.peer_identity().ok_or("no certificate")?;
    let certificates = identity
        .downcast::<Vec<CertificateDer>>()
        .map_err(|_| "not a certificate")?;
    let certificate = certificates.first().ok_or("no certificate")?;
    Ok((connection.into(), Fingerprint::of(certificate)))
}

/// Connects as a browser does whose page speaks this version, but takes any certificate: for
/// tests, without a browser.
pub async fn connect_as_browser(addr: SocketAddr, version: &[u8]) -> Result<Connection> {
    let endpoint = client_speaking(&[HTTP3])?;
    let quic = endpoint.connect(addr, "localhost")?.await?;
    let version = std::str::from_utf8(version)?;
    let url = format!("https://localhost:{}/{version}", addr.port());
    let minor = minor_of(version.as_bytes()).unwrap_or_default();
    let web = Session::ask(quic.clone(), &url, minor).await?;
    Ok(Connection {
        quic,
        web: Some(web),
    })
}

/// Whether connecting failed because the server speaks another version of the protocol.
pub fn is_other_version(error: &(dyn Error + 'static)) -> bool {
    /// TLS's alert `no_application_protocol`, as QUIC tells it.
    const NO_COMMON_VERSION: u64 = 0x100 + 120;
    let code = match error.downcast_ref::<ConnectionError>() {
        Some(ConnectionError::ConnectionClosed(close)) => close.error_code,
        Some(ConnectionError::TransportError(error)) => error.code,
        _ => return false,
    };
    u64::from(code) == NO_COMMON_VERSION
}

/// Takes any certificate, as long as the server proves that it has its private key: so the
/// fingerprint can't be someone else's. See [`connect`].
#[derive(Debug)]
struct AnyServer(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &CertificateDer,
        _: &[CertificateDer],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signed, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signed, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identity_is_kept() {
        let path = std::env::temp_dir().join(format!("koeyo-identity-{}", std::process::id()));
        let made = Identity::load(&path).unwrap().fingerprint();
        let kept = Identity::load(&path).unwrap().fingerprint();
        fs::remove_file(&path).unwrap();
        assert_eq!(made, kept);
    }

    #[tokio::test]
    async fn a_client_sees_the_fingerprint_of_the_server() {
        let identity = Identity::generate().unwrap();
        let expected = identity.fingerprint();
        let server = listen((Ipv4Addr::LOCALHOST, 0).into(), identity).unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move { server.accept().await.unwrap().await });
        let (_connection, seen) = connect(&client().unwrap(), addr).await.unwrap();
        assert_eq!(seen, expected);
    }

    #[tokio::test]
    async fn video_is_sent_at_once() {
        let identity = Identity::generate().unwrap();
        let server = listen((Ipv4Addr::LOCALHOST, 0).into(), identity).unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move { server.accept().await.unwrap().await });
        let (connection, _) = connect(&client().unwrap(), addr).await.unwrap();
        let window = || connection.quic().stats().path.cwnd;
        let before = window();
        set_video(&connection, true);
        assert!(window() > 4_000_000 && before < 100_000, "{before}");
        set_video(&connection, false);
        assert!(window() < 100_000);
    }

    #[tokio::test]
    async fn every_address_includes_ipv4() {
        let any = (std::net::Ipv6Addr::UNSPECIFIED, 0).into();
        let server = listen(any, Identity::generate().unwrap()).unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move { server.accept().await.unwrap().await });
        let connecting =
            async { connect(&client().unwrap(), (Ipv4Addr::LOCALHOST, port).into()).await };
        let connected = tokio::time::timeout(Duration::from_secs(5), connecting).await;
        connected.expect("the server hears it").unwrap();
    }

    #[tokio::test]
    async fn another_version_is_told_from_other_errors() {
        let server = listen(
            (Ipv4Addr::LOCALHOST, 0).into(),
            Identity::generate().unwrap(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            while let Some(client) = server.accept().await {
                let _ = client.await;
            }
        });
        let newer = client_speaking(&[b"koeyo/99"]).unwrap();
        let error = connect(&newer, addr).await.unwrap_err();
        assert!(is_other_version(&*error), "{error:?}");
        assert!(!is_other_version(&ConnectionError::TimedOut));
    }

    #[tokio::test]
    async fn both_know_how_new_the_other_is() {
        let server = listen(
            (Ipv4Addr::LOCALHOST, 0).into(),
            Identity::generate().unwrap(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let mut spoken = versions();
        // (A newer client than this has more to offer.)
        spoken.insert(0, b"koeyo/6.99");
        for (skipped, minor) in [(0, 2), (1, 2), (2, 1), (3, 0)] {
            let client = client_speaking(&spoken[skipped..]).unwrap();
            let accepted = async { accept(server.accept().await.unwrap()).await.unwrap() };
            let (connected, accepted) = tokio::join!(connect(&client, addr), accepted);
            let (connected, _) = connected.unwrap();
            assert_eq!([&connected, &accepted].map(super::minor), [minor; 2]);
        }
    }

    /// Every byte that packets have besides what's in them is there thousands of times a second.
    #[tokio::test]
    async fn packets_have_little_besides_what_is_in_them() {
        let server = listen(
            (Ipv4Addr::LOCALHOST, 0).into(),
            Identity::generate().unwrap(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let client = client().unwrap();
        let accepted = async { accept(server.accept().await.unwrap()).await.unwrap() };
        let (connected, accepted) = tokio::join!(connect(&client, addr), accepted);
        let (connected, _) = connected.unwrap();
        // Until all that the connection begins with is over.
        tokio::time::sleep(Duration::from_millis(500)).await;
        for (from, to, id) in [
            (&connected, &accepted, SERVER_ID),
            (&accepted, &connected, CLIENT_ID),
        ] {
            let before = from.quic().stats().udp_tx;
            for _ in 0..100 {
                from.send_datagram(vec![7; 1000].into());
                assert_eq!(to.read_datagram().await.unwrap().len(), 1000);
            }
            let after = from.quic().stats().udp_tx;
            let packets = after.datagrams - before.datagrams;
            let each = (after.bytes - before.bytes - 100 * 1000) as f64 / 100.0;
            // Flags, the packet's number, what's in it and how long that is, and the seal.
            let least = (1 + id + 1 + 3 + 16) as f64;
            assert!((least..least + 3.0).contains(&each), "{each} in {packets}");
        }
    }
}
