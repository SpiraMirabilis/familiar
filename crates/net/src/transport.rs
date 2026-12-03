use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::Error;

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    /// Check the server certificate. Many MU*s use self-signed certificates, so this can be off.
    pub verify_certificate: bool,
    pub force_ipv4: bool,
    pub timeout: Duration,
}

impl ConnectOptions {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            tls: false,
            verify_certificate: true,
            force_ipv4: false,
            timeout: Duration::from_secs(15),
        }
    }
}

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Stagger between parallel connection attempts (RFC 8305 Happy Eyeballs).
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);

/// Interleaves IPv6 and IPv4 addresses so Happy Eyeballs races both families without letting
/// multiple broken addresses of one family delay the other.
fn interleave_families(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut v6 = std::collections::VecDeque::new();
    let mut v4 = std::collections::VecDeque::new();
    let first_is_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    for addr in addrs {
        if addr.is_ipv6() {
            v6.push_back(addr);
        } else {
            v4.push_back(addr);
        }
    }
    let mut out = Vec::with_capacity(v6.len() + v4.len());
    let mut take_v6 = first_is_v6;
    while !v6.is_empty() || !v4.is_empty() {
        if take_v6 {
            if let Some(a) = v6.pop_front() {
                out.push(a);
            }
        } else if let Some(a) = v4.pop_front() {
            out.push(a);
        }
        take_v6 = !take_v6;
    }
    out
}

fn configure_tcp(tcp: &TcpStream) {
    let _ = tcp.set_nodelay(true);
    let keepalive = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(15));
    let _ = socket2::SockRef::from(tcp).set_tcp_keepalive(&keepalive);
}

type Connected = (Box<dyn Stream>, SocketAddr);

async fn connect_one(addr: SocketAddr, opts: ConnectOptions) -> Result<Connected, Error> {
    let tcp = TcpStream::connect(addr).await.map_err(Error::Io)?;
    configure_tcp(&tcp);
    if !opts.tls {
        return Ok((Box::new(tcp), addr));
    }
    let stream = tls_handshake(tcp, &opts).await?;
    Ok((stream, addr))
}

/// Resolves the host and connects using Happy Eyeballs (racing IPv6 and IPv4 with a short
/// stagger), then does the TLS handshake if asked. Returns the stream and the connected address.
pub async fn connect(opts: &ConnectOptions) -> Result<Connected, Error> {
    let target = format!("{}:{}", opts.host, opts.port);
    let deadline = Instant::now() + opts.timeout;
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let addrs: Vec<SocketAddr> = tokio::time::timeout(remaining(), tokio::net::lookup_host((opts.host.as_str(), opts.port)))
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::Resolve(target.clone(), e))?
        .filter(|a| !opts.force_ipv4 || a.is_ipv4())
        .collect();
    if addrs.is_empty() {
        return Err(Error::NoAddresses(target));
    }

    let mut queue = std::collections::VecDeque::from(interleave_families(addrs));
    let mut in_flight: tokio::task::JoinSet<Result<Connected, Error>> = tokio::task::JoinSet::new();
    let mut last_error = Error::NoAddresses(target);

    if let Some(first) = queue.pop_front() {
        in_flight.spawn(connect_one(first, opts.clone()));
    }

    loop {
        let left = remaining();
        if left.is_zero() {
            return Err(if matches!(last_error, Error::NoAddresses(_)) { Error::Timeout } else { last_error });
        }
        let next_stagger = if queue.is_empty() { left } else { HAPPY_EYEBALLS_DELAY.min(left) };
        tokio::select! {
            joined = in_flight.join_next(), if !in_flight.is_empty() => match joined {
                Some(Ok(Ok(connected))) => return Ok(connected),
                Some(Ok(Err(e))) => {
                    last_error = e;
                    // Don't wait out the stagger if the attempt failed quickly.
                    if let Some(next) = queue.pop_front() {
                        in_flight.spawn(connect_one(next, opts.clone()));
                    } else if in_flight.is_empty() {
                        return Err(last_error);
                    }
                }
                Some(Err(_)) => {
                    if in_flight.is_empty() && queue.is_empty() {
                        return Err(last_error);
                    }
                }
                None => return Err(last_error),
            },
            _ = tokio::time::sleep(next_stagger) => {
                if let Some(next) = queue.pop_front() {
                    in_flight.spawn(connect_one(next, opts.clone()));
                } else {
                    return Err(Error::Timeout);
                }
            }
        }
    }
}

fn tls_config(verify_certificate: bool) -> Result<Arc<ClientConfig>, rustls::Error> {
    if verify_certificate {
        static VERIFIED: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
        let cached = VERIFIED.get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_platform_verifier()
                .map_err(|e| e.to_string())?
                .with_no_client_auth();
            Ok(Arc::new(config))
        });
        match cached {
            Ok(cfg) => Ok(Arc::clone(cfg)),
            Err(msg) => Err(rustls::Error::General(msg.clone())),
        }
    } else {
        static INSECURE: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
        let cached = INSECURE.get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoVerification(provider.signature_verification_algorithms)))
                .with_no_client_auth();
            Ok(Arc::new(config))
        });
        match cached {
            Ok(cfg) => Ok(Arc::clone(cfg)),
            Err(msg) => Err(rustls::Error::General(msg.clone())),
        }
    }
}

async fn tls_handshake(tcp: TcpStream, opts: &ConnectOptions) -> Result<Box<dyn Stream>, Error> {
    let config = tls_config(opts.verify_certificate)?;
    let name = ServerName::try_from(opts.host.clone()).map_err(|_| Error::ServerName(opts.host.clone()))?;
    let stream = TlsConnector::from(config).connect(name, tcp).await?;
    Ok(Box::new(stream))
}

/// Accepts any certificate. Only used when the user turns verification off for a server.
#[derive(Debug)]
struct NoVerification(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for NoVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}
