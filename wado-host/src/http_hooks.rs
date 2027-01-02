//! Custom `WasiHttpHooks` that uses [`crate::tls_trust`]'s augmented
//! trust store for outbound HTTPS.
//!
//! wasmtime's stock `default_send_request` hardcodes `webpki-roots`, which is
//! not sufficient when the host sits behind a TLS-inspecting proxy that signs
//! outgoing HTTPS with a private CA (e.g. a sandboxed dev environment).

use std::future::Future;
use std::io::ErrorKind;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use http::uri::Scheme;
use http_body_util::BodyExt;
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep, sleep, timeout};
use tokio_rustls::TlsConnector;
use wasmtime_wasi_http::{Error as HttpError, RequestOptions, WasiBody, WasiHttpHooks};

use crate::net::{NetPolicy, Unreached};
use crate::sync::joined;
use crate::tls_trust::client_config;

macro_rules! warn_log {
    ($($arg:tt)*) => { eprintln!("warning: {}", format_args!($($arg)*)) };
}

const ALPN_H2: &[u8] = b"h2";
const ALPN_HTTP11: &[u8] = b"http/1.1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WireProtocol {
    Http1,
    Http2,
}

impl WireProtocol {
    fn from_alpn(alpn: Option<&[u8]>) -> Self {
        match alpn {
            Some(ALPN_H2) => Self::Http2,
            Some(_) | None => Self::Http1,
        }
    }
}

pub struct WadoHttpHooks {
    client_config: Arc<rustls::ClientConfig>,
    net: NetPolicy,
}

/// Process-wide `rustls::ClientConfig` shared by every `WadoHttpHooks`.
///
/// `wado serve` builds a fresh `WasiState` per request, and with it a
/// `WadoHttpHooks`. The configuration is immutable after process startup, so
/// it is built once rather than copying the whole root store per request.
fn shared_client_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
        let mut config = client_config();
        config.alpn_protocols = vec![ALPN_H2.to_vec(), ALPN_HTTP11.to_vec()];
        Arc::new(config)
    });
    Arc::clone(&CONFIG)
}

impl WadoHttpHooks {
    /// Hooks that connect only where `net` grants.
    #[must_use]
    pub fn new(net: NetPolicy) -> Self {
        Self {
            client_config: shared_client_config(),
            net,
        }
    }
}

impl WasiHttpHooks for WadoHttpHooks {
    fn send_request(
        &mut self,
        request: http::Request<WasiBody>,
        options: Option<RequestOptions>,
        _fut: Box<dyn Future<Output = Result<(), HttpError>> + Send>,
    ) -> Box<
        dyn Future<
                Output = Result<
                    (
                        http::Response<WasiBody>,
                        Box<dyn Future<Output = Result<(), HttpError>> + Send>,
                    ),
                    HttpError,
                >,
            > + Send,
    > {
        let config = Arc::clone(&self.client_config);
        let net = self.net.clone();
        Box::new(async move {
            let (res, driver) = send_request(config, net, request, options).await?;
            let driver: Box<dyn Future<Output = Result<(), HttpError>> + Send> = Box::new(driver);
            Ok((res.map(BodyExt::boxed_unsync), driver))
        })
    }
}

async fn send_request(
    client_config: Arc<rustls::ClientConfig>,
    net: NetPolicy,
    mut req: http::Request<WasiBody>,
    options: Option<RequestOptions>,
) -> Result<
    (
        http::Response<impl http_body::Body<Data = Bytes, Error = HttpError>>,
        BoxFuture<'static, Result<(), HttpError>>,
    ),
    HttpError,
> {
    let uri = req.uri();
    let authority = uri.authority().ok_or(HttpError::HttpRequestUriInvalid)?;
    let use_tls = uri.scheme() == Some(&Scheme::HTTPS);
    let host = authority.host().trim_matches(['[', ']']).to_string();
    let port = match authority.port_u16() {
        Some(port) => port,
        None if authority.as_str().ends_with(authority.host()) => {
            if use_tls {
                443
            } else {
                80
            }
        }
        None => return Err(HttpError::HttpRequestUriInvalid),
    };

    let connect_timeout = options
        .as_ref()
        .and_then(|o| o.connect_timeout)
        .unwrap_or(Duration::from_mins(10));
    let first_byte_timeout = options
        .as_ref()
        .and_then(|o| o.first_byte_timeout)
        .unwrap_or(Duration::from_mins(10));
    let between_bytes_timeout = options
        .as_ref()
        .and_then(|o| o.between_bytes_timeout)
        .unwrap_or(Duration::from_mins(10));

    let tcp = timeout(connect_timeout, tcp_connect(&net, &host, port))
        .await
        .map_err(|_| HttpError::ConnectionTimeout)??;

    let (mut sender, conn_driver) = if use_tls {
        let tls = tls_connect(client_config, &host, tcp, connect_timeout).await?;
        let protocol = WireProtocol::from_alpn(tls.get_ref().1.alpn_protocol());
        handshake(protocol, tls, connect_timeout).await?
    } else {
        handshake(WireProtocol::Http1, tcp, connect_timeout).await?
    };

    if sender.protocol() == WireProtocol::Http1 {
        *req.uri_mut() = origin_form(req.uri());
    }

    let res = timeout(first_byte_timeout, sender.send_request(req))
        .await
        .map_err(|_| HttpError::ConnectionReadTimeout)?
        .map_err(HttpError::from)?;

    let res = res.map(|incoming| IncomingResponseBody::new(incoming, between_bytes_timeout));

    Ok((res, conn_driver))
}

/// The connection to `port` at `host`, at an address `net` grants.
async fn tcp_connect(net: &NetPolicy, host: &str, port: u16) -> Result<TcpStream, HttpError> {
    let addresses = net.resolve(host, port).await.map_err(|e| match e {
        Unreached::Refused => HttpError::HttpRequestDenied,
        Unreached::Lookup(_) => dns_error("address not available".to_string(), 0),
    })?;
    match TcpStream::connect(&addresses[..]).await {
        Ok(tcp) => Ok(tcp),
        Err(err) if err.kind() == ErrorKind::AddrNotAvailable => {
            Err(dns_error("address not available".to_string(), 0))
        }
        Err(err) => {
            warn_log!("connection refused: {err:?}");
            Err(HttpError::ConnectionRefused)
        }
    }
}

/// The TLS session over `tcp`, which `connect_timeout` bounds as it bounds
/// the TCP connect and the HTTP handshake on either side of it.
async fn tls_connect(
    client_config: Arc<rustls::ClientConfig>,
    host: &str,
    tcp: TcpStream,
    connect_timeout: Duration,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, HttpError> {
    let domain = ServerName::try_from(host)
        .map_err(|e| {
            warn_log!("dns lookup error: {e:?}");
            dns_error("invalid dns name".to_string(), 0)
        })?
        .to_owned();
    let connector = TlsConnector::from(client_config);
    timeout(connect_timeout, connector.connect(domain, tcp))
        .await
        .map_err(|_| HttpError::ConnectionTimeout)?
        .map_err(|e| {
            warn_log!("tls protocol error: {e:?}");
            HttpError::TlsProtocolError
        })
}

fn origin_form(uri: &http::Uri) -> http::Uri {
    http::Uri::builder()
        .path_and_query(
            uri.path_and_query()
                .map(http::uri::PathAndQuery::as_str)
                .unwrap_or("/"),
        )
        .build()
        .expect("comes from valid request")
}

type RequestBody = WasiBody;

enum Sender {
    Http1(hyper::client::conn::http1::SendRequest<RequestBody>),
    Http2(hyper::client::conn::http2::SendRequest<RequestBody>),
}

impl Sender {
    fn protocol(&self) -> WireProtocol {
        match self {
            Self::Http1(_) => WireProtocol::Http1,
            Self::Http2(_) => WireProtocol::Http2,
        }
    }

    async fn send_request(
        &mut self,
        req: http::Request<RequestBody>,
    ) -> hyper::Result<http::Response<hyper::body::Incoming>> {
        match self {
            Self::Http1(sender) => sender.send_request(req).await,
            Self::Http2(sender) => sender.send_request(req).await,
        }
    }
}

async fn handshake<S>(
    protocol: WireProtocol,
    stream: S,
    connect_timeout: Duration,
) -> Result<(Sender, BoxFuture<'static, Result<(), HttpError>>), HttpError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let io = hyper_util::rt::TokioIo::new(stream);
    match protocol {
        WireProtocol::Http1 => {
            let (sender, conn) = await_handshake(
                connect_timeout,
                hyper::client::conn::http1::Builder::new().handshake(io),
            )
            .await?;
            Ok((Sender::Http1(sender), spawn_connection(conn)))
        }
        WireProtocol::Http2 => {
            let (sender, conn) = await_handshake(
                connect_timeout,
                hyper::client::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
                    .handshake(io),
            )
            .await?;
            Ok((Sender::Http2(sender), spawn_connection(conn)))
        }
    }
}

async fn await_handshake<F, T>(connect_timeout: Duration, handshake: F) -> Result<T, HttpError>
where
    F: Future<Output = hyper::Result<T>>,
{
    timeout(connect_timeout, handshake)
        .await
        .map_err(|_| HttpError::ConnectionTimeout)?
        .map_err(HttpError::from)
}

/// The hyper connection must be driven concurrently with `sender.send_request`,
/// otherwise the request never reaches the wire. Spawn the connection on the
/// tokio runtime now, and hand back its join so the caller can still observe
/// completion / errors.
fn spawn_connection<C>(conn: C) -> BoxFuture<'static, Result<(), HttpError>>
where
    C: Future<Output = hyper::Result<()>> + Send + 'static,
{
    let connection = tokio::spawn(async move { conn.await.map_err(from_hyper_response_error) });
    Box::pin(async move { joined(connection.await) })
}

fn from_hyper_response_error(err: hyper::Error) -> HttpError {
    if err.is_timeout() {
        return HttpError::HttpResponseTimeout;
    }
    // `error_to_p3` already unwraps a `wasi:http` error from the hyper error's
    // source, so it travels as is.
    HttpError::Hyper(err)
}

fn dns_error(rcode: String, info_code: u16) -> HttpError {
    HttpError::DnsError {
        rcode: Some(rcode),
        info_code: Some(info_code),
    }
}

/// A response body that fails once `between_bytes` passes with no frame. A
/// `Sleep` rather than an `Interval`, which panics on the zero a guest may set.
struct IncomingResponseBody<B = hyper::body::Incoming> {
    incoming: B,
    between_bytes: Duration,
    deadline: Pin<Box<Sleep>>,
}

impl<B> IncomingResponseBody<B> {
    fn new(incoming: B, between_bytes: Duration) -> Self {
        Self {
            incoming,
            between_bytes,
            deadline: Box::pin(sleep(between_bytes)),
        }
    }
}

impl<B> http_body::Body for IncomingResponseBody<B>
where
    B: http_body::Body<Error = hyper::Error> + Unpin,
{
    type Data = B::Data;
    type Error = HttpError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        match Pin::new(&mut self.as_mut().incoming).poll_frame(cx) {
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(from_hyper_response_error(err)))),
            Poll::Ready(Some(Ok(frame))) => {
                let next = Instant::now() + self.between_bytes;
                self.deadline.as_mut().reset(next);
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Pending => match self.deadline.as_mut().poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(()) => Poll::Ready(Some(Err(HttpError::ConnectionReadTimeout))),
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        self.incoming.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.incoming.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{GrantedBy, NetGrant};
    use crate::sync::current_thread_runtime;

    #[test]
    fn client_config_offers_h2_before_http11() {
        let config = shared_client_config();
        assert_eq!(
            config.alpn_protocols,
            vec![ALPN_H2.to_vec(), ALPN_HTTP11.to_vec()]
        );
    }

    #[test]
    fn only_negotiated_h2_selects_http2() {
        assert_eq!(WireProtocol::from_alpn(Some(ALPN_H2)), WireProtocol::Http2);
        assert_eq!(
            WireProtocol::from_alpn(Some(ALPN_HTTP11)),
            WireProtocol::Http1
        );
        assert_eq!(WireProtocol::from_alpn(None), WireProtocol::Http1);
    }

    #[test]
    fn origin_form_drops_scheme_and_authority() {
        let uri = "https://example.com/v1/greeter?a=1".parse().unwrap();
        assert_eq!(origin_form(&uri), "/v1/greeter?a=1");
    }

    #[test]
    fn a_connection_is_made_only_where_it_is_granted() {
        current_thread_runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let connected = async |grant| {
                let net = NetPolicy::new(grant, GrantedBy::Options);
                tcp_connect(&net, "127.0.0.1", port).await.map(drop)
            };
            let refused = connected(NetGrant::default()).await;
            assert!(matches!(refused, Err(HttpError::HttpRequestDenied)));
            let granted = NetGrant::of(&["127.0.0.1"]).unwrap();
            assert!(connected(granted).await.is_ok());
        });
    }

    #[test]
    fn a_tls_handshake_with_a_silent_server_times_out() {
        current_thread_runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let tcp = TcpStream::connect(addr).await.unwrap();
            let (_silent, _) = listener.accept().await.unwrap();
            let outcome = tls_connect(
                shared_client_config(),
                "localhost",
                tcp,
                Duration::from_millis(100),
            )
            .await;
            assert!(matches!(outcome, Err(HttpError::ConnectionTimeout)));
        });
    }

    #[test]
    fn a_zero_between_bytes_timeout_fails_the_first_wait() {
        current_thread_runtime().block_on(async {
            let silent = http_body_util::StreamBody::new(futures::stream::pending::<
                Result<http_body::Frame<Bytes>, hyper::Error>,
            >());
            let mut body = IncomingResponseBody::new(silent, Duration::ZERO);
            let outcome = body.frame().await;
            assert!(matches!(
                outcome,
                Some(Err(HttpError::ConnectionReadTimeout))
            ));
        });
    }

    #[test]
    fn origin_form_of_empty_path_is_root() {
        let uri = "https://example.com".parse().unwrap();
        assert_eq!(origin_form(&uri), "/");
    }
}
