//! QUIC connections between client and server.
//!
//! A server has no name a certificate authority could vouch for: it makes its own
//! certificate, once, and clients know it by that certificate's [`Fingerprint`], like SSH
//! does. The first time, the user has to say whether it's the right one.

pub use crate::congestion::set_video;

use crate::{
    congestion::WithFloor,
    proto::{NEWER, VERSION},
};
use bytes::Bytes;
use quinn::{
    AckFrequencyConfig, ClientConfig, Connection, ConnectionError, Endpoint, EndpointConfig,
    IdleTimeout, ServerConfig, TokioRuntime, TransportConfig, VarInt,
    crypto::rustls::{HandshakeData, QuicClientConfig, QuicServerConfig},
};
use quinn_proto::RandomConnectionIdGenerator;
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    error::Error,
    fmt, fs, io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    path::Path,
    str::FromStr,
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

/// What the server closes a connection with whose user was taken off it.
pub const REMOVED: VarInt = VarInt::from_u32(4);

type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

/// Whoever hears nothing from the other side for this long takes it for gone...
const TIMEOUT: Duration = Duration::from_secs(15);

/// ...so the client says something this often, which also keeps the path through NATs open.
const KEEP_ALIVE: Duration = Duration::from_secs(5);

/// What tells one server from all others: the SHA-256 hash of its certificate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    fn of(certificate: &CertificateDer) -> Self {
        Self(Sha256::digest(certificate).into())
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (i, pair) in self.0.chunks(2).enumerate() {
            let separator = if i > 0 { "-" } else { "" };
            write!(f, "{separator}{:02x}{:02x}", pair[0], pair[1])?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a fingerprint")]
pub struct NotAFingerprint;

impl FromStr for Fingerprint {
    type Err = NotAFingerprint;

    fn from_str(s: &str) -> std::result::Result<Self, NotAFingerprint> {
        let digits: Vec<u8> = s
            .chars()
            .filter(|&c| c != '-')
            .map(|c| c.to_digit(16).map(|digit| digit as u8))
            .collect::<Option<_>>()
            .ok_or(NotAFingerprint)?;
        let (pairs, []) = digits.as_chunks::<2>() else {
            return Err(NotAFingerprint);
        };
        let bytes: Vec<u8> = pairs.iter().map(|[high, low]| high << 4 | low).collect();
        Ok(Self(bytes.try_into().map_err(|_| NotAFingerprint)?))
    }
}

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

/// How many files a client may send at once.
pub const MOST_UPLOADS: u32 = 3;

/// How many files a client may fetch at once.
pub const MOST_FETCHES: u32 = 6;

fn provider() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    // The quickest first, as all that's sent is encrypted: a server does it for each viewer.
    let quickest = aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256;
    (provider.cipher_suites).sort_by_key(|suite| suite.suite() != quickest.suite());
    Arc::new(provider)
}

/// Which of [`NEWER`] both sides speak, counted from the oldest: 0 for none, 1 for the first that
/// came after [`VERSION`].
pub fn minor(connection: &Connection) -> usize {
    let told = connection.handshake_data();
    let told = told.and_then(|data| data.downcast::<HandshakeData>().ok());
    let spoken = told.and_then(|told| told.protocol);
    let at = NEWER.iter().position(|v| spoken.as_deref() == Some(*v));
    at.map_or(0, |at| NEWER.len() - at)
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
    if connection.datagram_send_buffer_space() >= MOST_WAITING - VOICE_WAITING {
        // If it doesn't work, the connection is about to end.
        let _ = connection.send_datagram(datagram);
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
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![identity.certificate], identity.key)?;
    tls.alpn_protocols = versions().into_iter().map(<[u8]>::to_vec).collect();
    let mut config = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    let mut transport = transport();
    // Everything goes over the one stream that the client opens first, but files: they're
    // sent on streams of their own, and fetched on others.
    transport.max_concurrent_bidi_streams(VarInt::from_u32(1 + MOST_FETCHES));
    transport.max_concurrent_uni_streams(VarInt::from_u32(MOST_UPLOADS));
    config.transport_config(Arc::new(transport));
    endpoint(addr, Some(config))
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
    Ok((connection, Fingerprint::of(certificate)))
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
    fn fingerprints_read_as_written() {
        let fingerprint = Identity::generate().unwrap().fingerprint();
        assert_eq!(fingerprint.to_string().parse(), Ok(fingerprint));
        for wrong in ["", "abcd", "xyz", &"0".repeat(63), &"0".repeat(66)] {
            assert_eq!(
                wrong.parse::<Fingerprint>(),
                Err(NotAFingerprint),
                "{wrong}"
            );
        }
    }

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
        let window = || connection.stats().path.cwnd;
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
            let accepted = async { server.accept().await.unwrap().await.unwrap() };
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
        let accepted = async { server.accept().await.unwrap().await.unwrap() };
        let (connected, accepted) = tokio::join!(connect(&client, addr), accepted);
        let (connected, _) = connected.unwrap();
        // Until all that the connection begins with is over.
        tokio::time::sleep(Duration::from_millis(500)).await;
        for (from, to, id) in [
            (&connected, &accepted, SERVER_ID),
            (&accepted, &connected, CLIENT_ID),
        ] {
            let before = from.stats().udp_tx;
            for _ in 0..100 {
                from.send_datagram(vec![7; 1000].into()).unwrap();
                assert_eq!(to.read_datagram().await.unwrap().len(), 1000);
            }
            let after = from.stats().udp_tx;
            let packets = after.datagrams - before.datagrams;
            let each = (after.bytes - before.bytes - 100 * 1000) as f64 / 100.0;
            // Flags, the packet's number, what's in it and how long that is, and the seal.
            let least = (1 + id + 1 + 3 + 16) as f64;
            assert!((least..least + 3.0).contains(&each), "{each} in {packets}");
        }
    }
}
