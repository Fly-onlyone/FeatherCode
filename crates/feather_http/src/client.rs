use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::{Duration, Instant};

use async_compression::tokio::bufread::{
    BrotliDecoder, DeflateDecoder, GzipDecoder, ZlibDecoder, ZstdDecoder,
};
use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::{self, FuturesUnordered};
use http::header::{
    ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH, COOKIE,
    HOST, LOCATION, PROXY_AUTHORIZATION, SET_COOKIE, TE, TRANSFER_ENCODING, UPGRADE, USER_AGENT,
};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Uri, Version};
use http_body::Body as _;
use hyper::body::Incoming;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::{TokioExecutor, TokioIo};
use parking_lot::Mutex;
use rustls::pki_types::ServerName;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite,
    AsyncWriteExt as _, BufReader,
};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_util::io::StreamReader;

use crate::auth::DigestChallenge;
use crate::body::{Activity, BodyWriter, OutgoingBody, RequestBody, ResponseBody};
use crate::cookies::CookieJar;
use crate::encoding::{Scheme, Target};
use crate::error::{HttpError, describe_chain, describe_duration};
use crate::events::EventReader;
use crate::parser::HttpVersion;
use crate::proxy::{ProxyKind, ProxyServer, find_proxy};
use crate::stream::{
    CommandQueue, Conversation, MessageLog, StreamCommand, StreamDirection, StreamHandle,
    StreamMessage,
};
use crate::tls::{self, TlsChoice};

const MAXIMUM_REDIRECTS: usize = 20;
/// The next address of a host is tried after this time, while the first may still answer.
const ADDRESS_DELAY: Duration = Duration::from_millis(250);
const MAXIMUM_PROXY_ANSWER: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct ClientSettings {
    pub user_agent: String,
    pub proxy: ProxyChoice,
    pub root_certificates: RootCertificates,
    /// Bodies of responses that are larger than this lie in a temporary file.
    pub memory_limit: usize,
    /// Zero means no limit. The tags of a request come first.
    pub connect_timeout: Duration,
    /// The time without any data from the server.
    pub read_timeout: Duration,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            user_agent: "Feather".to_string(),
            proxy: ProxyChoice::default(),
            root_certificates: RootCertificates::default(),
            memory_limit: 8 * 1024 * 1024,
            connect_timeout: Duration::from_secs(60),
            read_timeout: Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProxyChoice {
    /// The environment variables, then the setting of the system.
    #[default]
    System,
    Direct,
    /// The `proxy` setting of the IDE.
    Url(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RootCertificates {
    #[default]
    System,
    /// Only these certificates in DER form.
    Only(Vec<Vec<u8>>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateCheck {
    /// The connection was not encrypted.
    NoCertificate,
    Accepted,
    /// The private environment file excepts the host from the check.
    Skipped,
}

/// How long each part took. A part that did not happen is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    pub lookup: Option<Duration>,
    pub connect: Option<Duration>,
    pub tls: Option<Duration>,
    pub send: Option<Duration>,
    /// From the end of the request to the first byte of the response.
    pub wait: Option<Duration>,
    pub download: Option<Duration>,
    pub total: Duration,
}

/// One request that was sent and the head of its response.
#[derive(Clone, Debug)]
pub struct Exchange {
    pub method: String,
    pub url: String,
    /// The headers that were sent. The values that hold credentials are marked as sensitive.
    pub request_headers: Vec<(HeaderName, HeaderValue)>,
    pub status: StatusCode,
    pub version: Version,
    pub headers: HeaderMap,
    pub certificate: CertificateCheck,
    pub remote_address: Option<SocketAddr>,
    pub timing: Timing,
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: StatusCode,
    pub version: Version,
    /// For WebSocket, gRPC and GraphQL over WebSocket, `Content-Type` names the text in `body`.
    /// The last exchange has the headers as they came.
    pub headers: HeaderMap,
    /// Without its `Content-Encoding`. For WebSocket, gRPC and GraphQL over WebSocket, the
    /// received messages as text.
    pub body: ResponseBody,
    /// Why the body is not complete, for example when the server closed the connection.
    pub body_error: Option<String>,
    /// Every request on the way, with redirects and answers to challenges. The last one belongs
    /// to this response.
    pub exchanges: Vec<Exchange>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    /// The content type without its parameters, in lower case.
    pub fn mime_type(&self) -> Option<String> {
        let value = self.header("content-type")?;
        Some(
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase(),
        )
    }

    pub fn charset(&self) -> Option<String> {
        content_type_parameter(self.header("content-type")?, "charset")
    }

    /// At most `limit` bytes of the body as text in its charset.
    pub async fn text(&self, limit: u64) -> io::Result<String> {
        let bytes = self.body.read(limit).await?;
        let encoding = self
            .charset()
            .and_then(|charset| encoding_rs::Encoding::for_label(charset.as_bytes()))
            .unwrap_or(encoding_rs::UTF_8);
        Ok(encoding.decode(&bytes).0.into_owned())
    }

    /// The single messages of an event stream, a WebSocket, a gRPC call or a GraphQL
    /// subscription. `None` for an ordinary response.
    pub fn conversation(&self) -> Option<&Conversation> {
        self.body.conversation()
    }

    pub fn timing(&self) -> Timing {
        self.exchanges
            .last()
            .map(|exchange| exchange.timing)
            .unwrap_or_default()
    }

    pub fn certificate(&self) -> CertificateCheck {
        self.exchanges
            .last()
            .map_or(CertificateCheck::NoCertificate, |exchange| {
                exchange.certificate
            })
    }
}

pub(crate) fn content_type_parameter(content_type: &str, name: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|parameter| {
        let (key, value) = parameter.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().trim_matches('"').to_string())
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Transport {
    #[default]
    Http,
    WebSocket,
    Grpc,
}

/// A request with every variable replaced.
#[derive(Clone, Debug)]
pub(crate) struct PreparedRequest {
    pub method: Method,
    pub target: Target,
    pub version: Option<HttpVersion>,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub body: RequestBody,
    /// User and password for a digest challenge.
    pub digest: Option<(String, String)>,
    pub follow_redirects: bool,
    pub store_cookies: bool,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    /// The time from `@timeout`. A stream may be quiet for as long as it likes without it.
    pub stream_timeout: Option<Duration>,
    pub transport: Transport,
}

#[derive(Clone, Debug)]
pub(crate) enum ClientEvent {
    Head {
        status: StatusCode,
        headers: HeaderMap,
    },
    Chunk(Bytes),
    Opened(StreamHandle),
    Message(StreamMessage),
}

pub(crate) struct SendContext<'a> {
    pub settings: &'a ClientSettings,
    pub tls: TlsChoice,
    pub cookies: Option<&'a Mutex<CookieJar>>,
    pub observer: &'a (dyn Fn(ClientEvent) + Send + Sync),
}

struct ActiveDigest {
    challenge: DigestChallenge,
    uses: u32,
}

/// A final response whose body was not read yet, and the way to it.
pub(crate) struct Opened {
    pub open: OpenResponse,
    pub method: Method,
    pub target: Target,
    pub request_headers: Vec<(HeaderName, HeaderValue)>,
    /// The requests before this one.
    pub exchanges: Vec<Exchange>,
}

/// Sends a request and follows where it leads. Dropping the future closes the connection.
pub(crate) async fn send(
    request: &PreparedRequest,
    context: &SendContext<'_>,
) -> Result<Response, HttpError> {
    let opened = open_response(request, context).await?;
    finish_response(opened, request, context).await
}

pub(crate) async fn finish_response(
    opened: Opened,
    request: &PreparedRequest,
    context: &SendContext<'_>,
) -> Result<Response, HttpError> {
    let Opened {
        open,
        method,
        target,
        request_headers,
        mut exchanges,
    } = opened;
    (context.observer)(ClientEvent::Head {
        status: open.status,
        headers: open.headers.clone(),
    });
    let status = open.status;
    let version = open.version;
    let headers = open.headers.clone();
    let (body, body_error, last) = read_response(
        open,
        &method,
        &target,
        request_headers,
        request.stream_timeout,
        context,
    )
    .await?;
    exchanges.push(last);
    Ok(Response {
        status,
        version,
        headers,
        body,
        body_error,
        exchanges,
    })
}

/// Sends a request, follows redirects and answers challenges.
pub(crate) async fn open_response(
    request: &PreparedRequest,
    context: &SendContext<'_>,
) -> Result<Opened, HttpError> {
    let mut method = request.method.clone();
    let mut target = request.target.clone();
    let mut sends_body = true;
    let mut exchanges = Vec::new();
    let mut redirects = 0;
    let mut digest: Option<ActiveDigest> = None;
    let mut challenges = 0;
    loop {
        let is_trusted_host = target.shares_credentials_with(&request.target);
        let authorization = match (&mut digest, &request.digest) {
            (Some(active), Some((user, password))) if is_trusted_host => {
                active.uses += 1;
                Some(active.challenge.answer(
                    user,
                    password,
                    method.as_str(),
                    &target.path_and_query,
                    active.uses,
                ))
            }
            _ => None,
        };
        let headers = hop_headers(
            request,
            context,
            &method,
            &target,
            sends_body,
            is_trusted_host,
            authorization,
        )?;
        let body = if sends_body {
            request.body.clone()
        } else {
            RequestBody::default()
        };
        let tls = if is_trusted_host {
            context.tls.clone()
        } else {
            TlsChoice::default()
        };
        let open = exchange(request, context, &method, &target, &headers, body, &tls).await?;

        take_cookies(request, context, &open.headers, &target);

        let status = open.status;
        if status == StatusCode::UNAUTHORIZED
            && request.digest.is_some()
            && is_trusted_host
            && let Some(challenge) = DigestChallenge::parse(&open.headers)
            && challenges < challenge.attempts()
        {
            challenges += 1;
            digest = Some(ActiveDigest { challenge, uses: 0 });
            exchanges.push(open.into_exchange(&method, &target, headers));
            continue;
        }

        if request.follow_redirects
            && matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(location) = open.headers.get(LOCATION)
        {
            let location = String::from_utf8_lossy(location.as_bytes()).into_owned();
            let next = target.redirect(&location).map_err(|error| {
                HttpError::Redirect(format!(
                    "The server redirects to \"{location}\", which can't be opened: {error}."
                ))
            })?;
            redirects += 1;
            if redirects > MAXIMUM_REDIRECTS {
                return Err(HttpError::Redirect(format!(
                    "Stopped after {MAXIMUM_REDIRECTS} redirects. The last one leads to {next}."
                )));
            }
            exchanges.push(open.into_exchange(&method, &target, headers));
            let becomes_get = match status.as_u16() {
                303 => method != Method::HEAD,
                301 | 302 => method == Method::POST,
                _ => false,
            };
            if becomes_get {
                method = Method::GET;
                sends_body = false;
            }
            target = next;
            continue;
        }

        return Ok(Opened {
            open,
            method,
            target,
            request_headers: headers,
            exchanges,
        });
    }
}

pub(crate) fn take_cookies(
    request: &PreparedRequest,
    context: &SendContext<'_>,
    headers: &HeaderMap,
    target: &Target,
) {
    if request.store_cookies
        && let Some(cookies) = context.cookies
    {
        let mut cookies = cookies.lock();
        for cookie in headers.get_all(SET_COOKIE) {
            cookies.receive(&String::from_utf8_lossy(cookie.as_bytes()), target);
        }
    }
}

/// The headers of one request on the way: those of the file in their order, then those that the
/// file does not have.
pub(crate) fn hop_headers(
    request: &PreparedRequest,
    context: &SendContext<'_>,
    method: &Method,
    target: &Target,
    sends_body: bool,
    is_trusted_host: bool,
    authorization: Option<String>,
) -> Result<Vec<(HeaderName, HeaderValue)>, HttpError> {
    let is_same_host = target.host == request.target.host && target.port == request.target.port;
    let is_chunked = sends_body
        && request
            .headers
            .iter()
            .any(|(name, _)| *name == TRANSFER_ENCODING);
    let length = if sends_body { request.body.len() } else { 0 };
    let mut jar_cookies = context
        .cookies
        .map(|cookies| cookies.lock().matching(target))
        .unwrap_or_default();

    let mut headers: Vec<(HeaderName, HeaderValue)> = Vec::new();
    for (name, value) in &request.headers {
        let mut value = value.clone();
        if *name == HOST && !is_same_host {
            continue;
        }
        if !is_trusted_host
            && (*name == AUTHORIZATION || *name == COOKIE || *name == PROXY_AUTHORIZATION)
        {
            continue;
        }
        if *name == CONTENT_LENGTH {
            if is_chunked || !sends_body || request.transport != Transport::Http {
                continue;
            }
            value = HeaderValue::from(length);
        }
        if !sends_body && (name.as_str().starts_with("content-") || *name == TRANSFER_ENCODING) {
            continue;
        }
        if *name == COOKIE {
            let written = String::from_utf8_lossy(value.as_bytes()).into_owned();
            jar_cookies.retain(|(cookie, _)| !names_cookie(&written, cookie));
            if !jar_cookies.is_empty() {
                let more = join_cookies(&std::mem::take(&mut jar_cookies));
                value = header_value(&format!("{written}; {more}"))?;
            }
        }
        headers.push((name.clone(), value));
    }

    let has = |headers: &[(HeaderName, HeaderValue)], name: &HeaderName| {
        headers.iter().any(|(known, _)| known == name)
    };
    if !has(&headers, &HOST) {
        headers.insert(0, (HOST, header_value(&target.authority())?));
    }
    if request.transport == Transport::Http
        && !has(&headers, &CONTENT_LENGTH)
        && !is_chunked
        && (length > 0 || matches!(*method, Method::POST | Method::PUT | Method::PATCH))
    {
        headers.push((CONTENT_LENGTH, HeaderValue::from(length)));
    }
    if !has(&headers, &USER_AGENT) {
        headers.push((USER_AGENT, header_value(&context.settings.user_agent)?));
    }
    // gRPC has its own headers for this.
    let is_grpc = request.transport == Transport::Grpc;
    if !is_grpc && !has(&headers, &ACCEPT) {
        headers.push((ACCEPT, HeaderValue::from_static("*/*")));
    }
    if !is_grpc && !has(&headers, &ACCEPT_ENCODING) {
        headers.push((
            ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, deflate, br, zstd"),
        ));
    }
    if !jar_cookies.is_empty() {
        headers.push((COOKIE, header_value(&join_cookies(&jar_cookies))?));
    }
    if let Some(authorization) = authorization {
        headers.push((AUTHORIZATION, header_value(&authorization)?));
    }
    for (name, value) in &mut headers {
        if *name == AUTHORIZATION || *name == COOKIE || *name == PROXY_AUTHORIZATION {
            value.set_sensitive(true);
        }
    }
    Ok(headers)
}

fn names_cookie(header: &str, name: &str) -> bool {
    header.split(';').any(|cookie| {
        cookie
            .split_once('=')
            .map_or(cookie, |(known, _)| known)
            .trim()
            == name
    })
}

fn join_cookies(cookies: &[(String, String)]) -> String {
    cookies
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

pub(crate) fn header_value(text: &str) -> Result<HeaderValue, HttpError> {
    HeaderValue::from_bytes(text.as_bytes()).map_err(|_| {
        HttpError::Request(
            "The value of a header has a line break or another character that can't be sent."
                .to_string(),
        )
    })
}

pub(crate) trait ByteStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> ByteStream for T {}

type BoxedStream = Box<dyn ByteStream>;

pub(crate) struct Connected {
    pub stream: BoxedStream,
    pub remote_address: SocketAddr,
    is_http2: bool,
    pub certificate: CertificateCheck,
    /// A plain HTTP proxy gets the whole address in the request line.
    plain_proxy: Option<ProxyServer>,
    pub timing: Timing,
}

pub(crate) struct AbortOnDrop(pub JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A response whose body was not read yet.
pub(crate) struct OpenResponse {
    pub status: StatusCode,
    version: Version,
    pub headers: HeaderMap,
    incoming: Incoming,
    /// The connection itself, when the server changed to another protocol.
    pub upgrade: Option<OnUpgrade>,
    certificate: CertificateCheck,
    remote_address: SocketAddr,
    timing: Timing,
    started: Instant,
    read_timeout: Duration,
    host: String,
    _connection: AbortOnDrop,
}

impl OpenResponse {
    /// Gives up the body, and with it the connection.
    pub fn into_exchange(
        self,
        method: &Method,
        target: &Target,
        request_headers: Vec<(HeaderName, HeaderValue)>,
    ) -> Exchange {
        let mut timing = self.timing;
        timing.total = self.started.elapsed();
        Exchange {
            method: method.to_string(),
            url: target.to_string(),
            request_headers,
            status: self.status,
            version: self.version,
            headers: self.headers,
            certificate: self.certificate,
            remote_address: Some(self.remote_address),
            timing,
        }
    }
}

pub(crate) async fn connect_in_time(
    request: &PreparedRequest,
    context: &SendContext<'_>,
    target: &Target,
    tls: &TlsChoice,
) -> Result<Connected, HttpError> {
    let connecting = connect(
        context.settings,
        target,
        request.version,
        request.transport,
        tls,
    );
    if request.connect_timeout.is_zero() {
        return connecting.await;
    }
    tokio::time::timeout(request.connect_timeout, connecting)
        .await
        .map_err(|_| HttpError::Timeout {
            what: "Connecting to the server",
            after: request.connect_timeout,
        })?
}

async fn exchange(
    request: &PreparedRequest,
    context: &SendContext<'_>,
    method: &Method,
    target: &Target,
    headers: &[(HeaderName, HeaderValue)],
    body: RequestBody,
    tls: &TlsChoice,
) -> Result<OpenResponse, HttpError> {
    let started = Instant::now();
    let connected = connect_in_time(request, context, target, tls).await?;
    let host = target.authority();
    let mut timing = connected.timing;

    let activity = Activity::new();
    let outgoing = OutgoingBody::new(body, activity.clone());
    let message = build_message(request, &connected, method, target, headers, outgoing)?;
    let sending = Instant::now();
    let broken = |error: hyper::Error| connection_error(&host, &error);

    // The connection does the reading and writing, so it runs beside the request.
    let io = TokioIo::new(connected.stream);
    let (connection, response) = if connected.is_http2 {
        let (mut sender, connection) =
            hyper::client::conn::http2::Builder::new(TokioExecutor::new())
                .handshake(io)
                .await
                .map_err(broken)?;
        let task = AbortOnDrop(tokio::spawn(async move {
            if let Err(error) = connection.await {
                log::debug!("HTTP/2 connection ended: {error}");
            }
        }));
        let response = within_silence_limit(
            sender.send_request(message),
            &activity,
            request.read_timeout,
        )
        .await;
        (task, response)
    } else {
        let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
            .title_case_headers(true)
            .handshake(io)
            .await
            .map_err(broken)?;
        let connection = connection.with_upgrades();
        let task = AbortOnDrop(tokio::spawn(async move {
            if let Err(error) = connection.await {
                log::debug!("HTTP/1 connection ended: {error}");
            }
        }));
        let response = within_silence_limit(
            sender.send_request(message),
            &activity,
            request.read_timeout,
        )
        .await;
        (task, response)
    };
    let mut response = response
        .ok_or(HttpError::Timeout {
            what: "Waiting for the response",
            after: request.read_timeout,
        })?
        .map_err(broken)?;

    let sent = activity.finished().unwrap_or_else(Instant::now);
    timing.send = Some(sent.saturating_duration_since(sending));
    timing.wait = Some(sent.elapsed());
    let upgrade = (response.status() == StatusCode::SWITCHING_PROTOCOLS)
        .then(|| hyper::upgrade::on(&mut response));
    let (parts, incoming) = response.into_parts();
    Ok(OpenResponse {
        status: parts.status,
        version: parts.version,
        headers: parts.headers,
        incoming,
        upgrade,
        certificate: connected.certificate,
        remote_address: connected.remote_address,
        timing,
        started,
        read_timeout: request.read_timeout,
        host,
        _connection: connection,
    })
}

/// Runs the future until it is done, or until nothing was sent for the given time.
async fn within_silence_limit<F: Future>(
    future: F,
    activity: &Activity,
    limit: Duration,
) -> Option<F::Output> {
    if limit.is_zero() {
        return Some(future.await);
    }
    tokio::pin!(future);
    loop {
        let deadline = activity.last() + limit;
        tokio::select! {
            output = &mut future => return Some(output),
            () = tokio::time::sleep_until(deadline.into()) => {
                if activity.last() + limit <= Instant::now() {
                    return None;
                }
            }
        }
    }
}

fn build_message(
    request: &PreparedRequest,
    connected: &Connected,
    method: &Method,
    target: &Target,
    headers: &[(HeaderName, HeaderValue)],
    body: OutgoingBody,
) -> Result<Request<OutgoingBody>, HttpError> {
    let needs_whole_address = connected.is_http2 || connected.plain_proxy.is_some();
    let host_header = headers
        .iter()
        .find(|(name, _)| *name == HOST)
        .and_then(|(_, value)| value.to_str().ok());
    let uri = if needs_whole_address && target.path_and_query != "*" {
        // HTTP/2 has no Host header, its value is a part of the address.
        let authority = match host_header {
            Some(host) if connected.is_http2 => host.to_string(),
            _ => target.authority(),
        };
        Uri::builder()
            .scheme(target.scheme.as_str())
            .authority(authority)
            .path_and_query(target.path_and_query.as_str())
            .build()
            .map_err(|error| error.to_string())
    } else {
        target
            .path_and_query
            .parse::<Uri>()
            .map_err(|error| error.to_string())
    }
    .map_err(|error| HttpError::Request(format!("The address can't be sent: {error}.")))?;

    let version = if connected.is_http2 {
        Version::HTTP_2
    } else if request.version == Some(HttpVersion::Http10) {
        Version::HTTP_10
    } else {
        Version::HTTP_11
    };
    let mut message = Request::new(body);
    *message.method_mut() = method.clone();
    *message.uri_mut() = uri;
    *message.version_mut() = version;
    for (name, value) in headers {
        if connected.is_http2 && is_connection_header(name, value) {
            continue;
        }
        message.headers_mut().append(name.clone(), value.clone());
    }
    if let Some(authorization) = connected
        .plain_proxy
        .as_ref()
        .and_then(|proxy| proxy.authorization.as_ref())
    {
        message
            .headers_mut()
            .insert(PROXY_AUTHORIZATION, authorization.clone());
    }
    Ok(message)
}

/// Headers that belong to one HTTP/1 connection and make an HTTP/2 request invalid.
pub(crate) fn is_connection_header(name: &HeaderName, value: &HeaderValue) -> bool {
    *name == HOST
        || *name == CONNECTION
        || *name == TRANSFER_ENCODING
        || *name == UPGRADE
        || name.as_str() == "keep-alive"
        || name.as_str() == "proxy-connection"
        || name.as_str() == "http2-settings"
        || (*name == TE && value.as_bytes() != b"trailers")
}

/// hyper reports a body that ends too early as an error of reading, not as an incomplete message.
fn is_cut_off(error: &hyper::Error) -> bool {
    error.is_incomplete_message()
        || std::error::Error::source(error)
            .and_then(|source| source.downcast_ref::<io::Error>())
            .is_some_and(|source| source.kind() == io::ErrorKind::UnexpectedEof)
}

fn connection_error(host: &str, error: &hyper::Error) -> HttpError {
    let message = if error.is_incomplete_message() {
        "the server closed it without a complete answer".to_string()
    } else if error.is_parse() {
        format!("the answer is not HTTP ({})", describe_chain(error))
    } else {
        describe_chain(error)
    };
    HttpError::Connection {
        host: host.to_string(),
        message,
    }
}

async fn connect(
    settings: &ClientSettings,
    target: &Target,
    version: Option<HttpVersion>,
    transport: Transport,
    choice: &TlsChoice,
) -> Result<Connected, HttpError> {
    let proxy = find_proxy(&settings.proxy, target);
    let host = target.host_without_brackets();
    // A proxy can pass on a single plain request, everything else needs a way through it.
    let needs_tunnel = target.scheme == Scheme::Https || transport != Transport::Http;
    let mut timing = Timing::default();
    let (mut stream, remote_address): (BoxedStream, SocketAddr) = match &proxy {
        Some(proxy) => {
            let (stream, address) = connect_tcp(&proxy.host, proxy.port, &mut timing).await?;
            (
                open_proxy(settings, proxy, stream, target, needs_tunnel).await?,
                address,
            )
        }
        None => {
            let (stream, address) = connect_tcp(host, target.port, &mut timing).await?;
            let stream: BoxedStream = Box::new(stream);
            (stream, address)
        }
    };

    let mut is_http2 = version == Some(HttpVersion::Http2PriorKnowledge);
    let mut certificate = CertificateCheck::NoCertificate;
    if target.scheme == Scheme::Https {
        let protocols: &[&str] = match version {
            None | Some(HttpVersion::Http2) => &["h2", "http/1.1"],
            Some(HttpVersion::Http2PriorKnowledge) => &["h2"],
            Some(HttpVersion::Http10 | HttpVersion::Http11 | HttpVersion::Unknown) => &["http/1.1"],
        };
        let config = tls::client_config(&settings.root_certificates, choice, protocols)?;
        let started = Instant::now();
        let encrypted = start_tls(config, host, stream).await?;
        timing.tls = Some(started.elapsed());
        is_http2 |= encrypted.get_ref().1.alpn_protocol() == Some(b"h2".as_slice());
        certificate = if choice.skip_verification {
            CertificateCheck::Skipped
        } else {
            CertificateCheck::Accepted
        };
        stream = Box::new(encrypted);
    }
    let plain_proxy = proxy
        .filter(|proxy| !needs_tunnel && matches!(proxy.kind, ProxyKind::Http | ProxyKind::Https));
    Ok(Connected {
        stream,
        remote_address,
        is_http2,
        certificate,
        plain_proxy,
        timing,
    })
}

async fn connect_tcp(
    host: &str,
    port: u16,
    timing: &mut Timing,
) -> Result<(TcpStream, SocketAddr), HttpError> {
    let started = Instant::now();
    let lookup_error = |message: String| HttpError::Lookup {
        host: host.to_string(),
        message,
    };
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| lookup_error(error.to_string()))?
        .collect();
    timing.lookup = Some(started.elapsed());

    let started = Instant::now();
    let mut attempts: FuturesUnordered<_> = addresses
        .iter()
        .enumerate()
        .map(|(index, address)| {
            let address = *address;
            async move {
                tokio::time::sleep(ADDRESS_DELAY * index as u32).await;
                TcpStream::connect(address)
                    .await
                    .map(|stream| (stream, address))
            }
        })
        .collect();
    let mut last_error = None;
    while let Some(attempt) = attempts.next().await {
        match attempt {
            Ok((stream, address)) => {
                timing.connect = Some(started.elapsed());
                if let Err(error) = stream.set_nodelay(true) {
                    log::debug!("can't turn off the send delay: {error}");
                }
                return Ok((stream, address));
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(match last_error {
        Some(error) => HttpError::Connect {
            address: format!("{host}:{port}"),
            message: error.to_string(),
        },
        None => lookup_error("there is no address for this name".to_string()),
    })
}

async fn start_tls(
    config: rustls::ClientConfig,
    host: &str,
    stream: BoxedStream,
) -> Result<tokio_rustls::client::TlsStream<BoxedStream>, HttpError> {
    let name = ServerName::try_from(host.to_string()).map_err(|error| HttpError::Tls {
        host: host.to_string(),
        message: error.to_string(),
    })?;
    tokio_rustls::TlsConnector::from(std::sync::Arc::new(config))
        .connect(name, stream)
        .await
        .map_err(|error| {
            let reason = error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>());
            match reason {
                Some(rustls::Error::InvalidCertificate(reason)) => HttpError::Certificate {
                    host: host.to_string(),
                    message: describe_certificate_error(reason),
                },
                Some(reason) => HttpError::Tls {
                    host: host.to_string(),
                    message: reason.to_string(),
                },
                None => HttpError::Tls {
                    host: host.to_string(),
                    message: describe_chain(&error),
                },
            }
        })
}

fn describe_certificate_error(error: &rustls::CertificateError) -> String {
    use rustls::CertificateError;
    match error {
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
            "it has expired".to_string()
        }
        CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
            "it is not valid yet".to_string()
        }
        CertificateError::UnknownIssuer => {
            "it is signed by an authority that this computer doesn't trust".to_string()
        }
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            "it belongs to another host".to_string()
        }
        CertificateError::Revoked => "it was revoked".to_string(),
        other => other.to_string(),
    }
}

/// Makes a connection to the proxy lead to the target. A plain request needs no preparation.
async fn open_proxy(
    settings: &ClientSettings,
    proxy: &ProxyServer,
    stream: TcpStream,
    target: &Target,
    needs_tunnel: bool,
) -> Result<BoxedStream, HttpError> {
    let host = target.host_without_brackets();
    let refused = |message: String| HttpError::Proxy {
        proxy: proxy.address(),
        message,
    };
    let stream: BoxedStream = match proxy.kind {
        ProxyKind::Http => Box::new(stream),
        ProxyKind::Https => {
            let config = tls::client_config(
                &settings.root_certificates,
                &TlsChoice::default(),
                &["http/1.1"],
            )?;
            Box::new(start_tls(config, &proxy.host, Box::new(stream)).await?)
        }
        ProxyKind::Socks4 => {
            let connected = tokio_socks::tcp::socks4::Socks4Stream::connect_with_socket(
                stream,
                (host, target.port),
            )
            .await
            .map_err(|error| refused(error.to_string()))?;
            return Ok(Box::new(connected.into_inner()));
        }
        ProxyKind::Socks5 => {
            let address = (host, target.port);
            let connected = match &proxy.credentials {
                Some((user, password)) => {
                    tokio_socks::tcp::socks5::Socks5Stream::connect_with_password_and_socket(
                        stream, address, user, password,
                    )
                    .await
                }
                None => {
                    tokio_socks::tcp::socks5::Socks5Stream::connect_with_socket(stream, address)
                        .await
                }
            }
            .map_err(|error| refused(error.to_string()))?;
            return Ok(Box::new(connected.into_inner()));
        }
    };
    if !needs_tunnel {
        return Ok(stream);
    }
    open_tunnel(stream, proxy, target)
        .await
        .map_err(|error| refused(error.to_string()))
}

async fn open_tunnel(
    mut stream: BoxedStream,
    proxy: &ProxyServer,
    target: &Target,
) -> io::Result<BoxedStream> {
    let address = format!("{}:{}", target.host, target.port);
    let mut request = format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n").into_bytes();
    if let Some(authorization) = &proxy.authorization {
        request.extend_from_slice(b"Proxy-Authorization: ");
        request.extend_from_slice(authorization.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    stream.write_all(&request).await?;
    stream.flush().await?;

    // One byte at a time, because everything after the empty line belongs to the server.
    let mut answer = Vec::new();
    while !answer.ends_with(b"\r\n\r\n") {
        if answer.len() > MAXIMUM_PROXY_ANSWER {
            return Err(io::Error::other("its answer is too long"));
        }
        answer.push(stream.read_u8().await?);
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut headers);
    response
        .parse(&answer)
        .map_err(|error| io::Error::other(format!("its answer is not HTTP ({error})")))?;
    match response.code {
        Some(200..=299) => Ok(stream),
        Some(407) => Err(io::Error::other("it wants a user and a password")),
        Some(code) => Err(io::Error::other(format!(
            "it answered {code} {}",
            response.reason.unwrap_or_default()
        ))),
        None => Err(io::Error::other("its answer has no status")),
    }
}

async fn read_response(
    open: OpenResponse,
    method: &Method,
    target: &Target,
    request_headers: Vec<(HeaderName, HeaderValue)>,
    stream_timeout: Option<Duration>,
    context: &SendContext<'_>,
) -> Result<(ResponseBody, Option<String>, Exchange), HttpError> {
    let started = Instant::now();
    let encodings = content_encodings(&open.headers);
    let OpenResponse {
        status,
        version,
        headers,
        incoming,
        certificate,
        remote_address,
        mut timing,
        started: request_started,
        mut read_timeout,
        host,
        upgrade: _,
        _connection,
    } = open;
    let mut events = EventReader::for_headers(&headers);
    let mut log = MessageLog::new(context);
    let mut commands = None;
    if events.is_some() {
        read_timeout = stream_timeout.unwrap_or_default();
        let (handle, queue) = StreamHandle::receive_only();
        commands = Some(queue);
        (context.observer)(ClientEvent::Opened(handle));
    }
    let network = stream::try_unfold(incoming, move |mut incoming| async move {
        loop {
            let next = std::future::poll_fn(|context| Pin::new(&mut incoming).poll_frame(context));
            let frame = if read_timeout.is_zero() {
                next.await
            } else {
                tokio::time::timeout(read_timeout, next)
                    .await
                    .map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "The server sent nothing for {}.",
                                describe_duration(&read_timeout)
                            ),
                        )
                    })?
            };
            match frame {
                None => return Ok(None),
                // Trailers are not data, the next frame is the end.
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Ok(Some((data, incoming)));
                    }
                }
                Some(Err(error)) => {
                    return Err(io::Error::other(if is_cut_off(&error) {
                        "The server closed the connection before the body was complete.".to_string()
                    } else {
                        format!("The connection broke: {}.", describe_chain(&error))
                    }));
                }
            }
        }
    });
    let mut writer = BodyWriter::new(context.settings.memory_limit);
    let raw: BoxedReader = Box::pin(StreamReader::new(network.boxed()));
    let nothing = || -> BoxedReader { Box::pin(tokio::io::empty()) };
    // To find out how a body is compressed, its first bytes are needed, and they can take long.
    let decoded = tokio::select! {
        decoded = decode(raw, &encodings) => decoded,
        () = wait_for_close(&mut commands) => Ok((nothing(), None)),
    };
    let (mut reader, mut body_error) = match decoded {
        Ok(decoded) => decoded,
        Err(error) => (nothing(), Some(error.to_string())),
    };
    let mut is_complete = false;
    loop {
        let read = tokio::select! {
            read = async { reader.fill_buf().await.map(Bytes::copy_from_slice) } => read,
            () = wait_for_close(&mut commands) => break,
        };
        let chunk = match read {
            Ok(chunk) => chunk,
            Err(error) => {
                body_error = Some(
                    if error.kind() == io::ErrorKind::TimedOut || encodings.is_empty() {
                        error.to_string()
                    } else {
                        format!("The compressed body is damaged or not complete: {error}")
                    },
                );
                break;
            }
        };
        if chunk.is_empty() {
            is_complete = true;
            break;
        }
        reader.consume(chunk.len());
        writer
            .write(&chunk)
            .await
            .map_err(|error| HttpError::Connection {
                host: host.clone(),
                message: format!("the response can't be stored ({error})"),
            })?;
        if let Some(events) = &mut events {
            events.read(&chunk, &mut |content| {
                log.add(StreamDirection::Received, content);
            });
        }
        (context.observer)(ClientEvent::Chunk(chunk));
    }
    let mut body = writer
        .finish()
        .await
        .map_err(|error| HttpError::Connection {
            host,
            message: format!("the response can't be stored ({error})"),
        })?;
    if let Some(events) = events {
        let note = events.finish(is_complete, &mut |content| {
            log.add(StreamDirection::Received, content);
        });
        let mut conversation = log.finish();
        conversation.notes.extend(note);
        body = body.with_conversation(conversation);
    }
    timing.download = Some(started.elapsed());
    timing.total = request_started.elapsed();
    let exchange = Exchange {
        method: method.to_string(),
        url: target.to_string(),
        request_headers,
        status,
        version,
        headers,
        certificate,
        remote_address: Some(remote_address),
        timing,
    };
    Ok((body, body_error, exchange))
}

/// Ends when the user ends the stream, and never without one.
async fn wait_for_close(commands: &mut Option<CommandQueue>) {
    loop {
        let command = match commands {
            Some(commands) => commands.next().await,
            None => std::future::pending().await,
        };
        if matches!(
            command,
            Some(StreamCommand::Close(_) | StreamCommand::Finish)
        ) {
            return;
        }
    }
}

fn content_encodings(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(CONTENT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|encoding| encoding.trim().to_ascii_lowercase())
        .filter(|encoding| !encoding.is_empty() && encoding != "identity")
        .collect()
}

type BoxedReader = Pin<Box<dyn AsyncBufRead + Send>>;

/// Undoes the encodings, the last one first. Stops with a note at one that is not known.
async fn decode(
    mut reader: BoxedReader,
    encodings: &[String],
) -> io::Result<(BoxedReader, Option<String>)> {
    for encoding in encodings.iter().rev() {
        // The answer to HEAD names an encoding and has no body.
        let start = reader.fill_buf().await?;
        if start.is_empty() {
            break;
        }
        let has_zlib_header = matches!(
            start,
            [first, second, ..]
                if first & 0x0f == 8 && u16::from_be_bytes([*first, *second]).is_multiple_of(31)
        );
        reader = match encoding.as_str() {
            "gzip" | "x-gzip" => {
                let mut decoder = GzipDecoder::new(reader);
                decoder.multiple_members(true);
                Box::pin(BufReader::new(decoder))
            }
            // Many servers send raw deflate data under this name.
            "deflate" if has_zlib_header => Box::pin(BufReader::new(ZlibDecoder::new(reader))),
            "deflate" => Box::pin(BufReader::new(DeflateDecoder::new(reader))),
            "br" => Box::pin(BufReader::new(BrotliDecoder::new(reader))),
            "zstd" => Box::pin(BufReader::new(ZstdDecoder::new(reader))),
            other => {
                return Ok((
                    reader,
                    Some(format!(
                        "The body is shown as it came, because its encoding \"{other}\" is not known."
                    )),
                ));
            }
        };
    }
    Ok((reader, None))
}
