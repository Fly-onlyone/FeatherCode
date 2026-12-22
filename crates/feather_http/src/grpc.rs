use std::fmt;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Buf as _, BufMut as _, Bytes, BytesMut};
use h2::client::{ResponseFuture, SendRequest};
use h2::{Reason, RecvStream, SendStream};
use http::header::{CONTENT_TYPE, HOST, TE};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Uri, Version};
use prost::Message as _;
use prost_reflect::{
    DescriptorPool, DeserializeOptions, DynamicMessage, MessageDescriptor, MethodDescriptor,
    SerializeOptions,
};
use prost_types::FileDescriptorProto;

use crate::client::{
    AbortOnDrop, CertificateCheck, ClientEvent, Connected, Exchange, PreparedRequest, Response,
    SendContext, Timing, connect_in_time, header_value, hop_headers, is_connection_header,
    take_cookies,
};
use crate::error::{HttpError, describe_duration};
use crate::proto::{GrpcService, ProtoFiles, ReflectedFiles, find_method};
use crate::stream::{
    MAXIMUM_MESSAGE, MessageLog, Outbox, OutgoingMessage, StreamCommand, StreamContent,
    StreamDirection, StreamHandle, StreamStep, Transcript, too_large, wait_until,
};

const TIMEOUT: &str = "grpc-timeout";
const STATUS: &str = "grpc-status";
const STATUS_MESSAGE: &str = "grpc-message";
const ACCEPT_ENCODING: &str = "grpc-accept-encoding";
/// The compression flag and the length.
const FRAME_HEAD: usize = 5;
const STREAM_WINDOW: u32 = 1024 * 1024;
const CONNECTION_WINDOW: u32 = 4 * 1024 * 1024;
/// A server that describes more files than this is not serious.
const MAXIMUM_REFLECTED_FILES: usize = 10_000;
/// The second is what older servers have. Both speak the same messages.
const REFLECTION_SERVICES: [&str; 2] = [
    "grpc.reflection.v1.ServerReflection",
    "grpc.reflection.v1alpha.ServerReflection",
];

const CANCELLED: u32 = 1;
const UNKNOWN: u32 = 2;
const DEADLINE_EXCEEDED: u32 = 4;
const UNIMPLEMENTED: u32 = 12;

/// How a gRPC call ended. Its text is a sentence for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrpcStatus {
    pub code: u32,
    /// What the server says about it. It can be empty.
    pub message: String,
}

impl GrpcStatus {
    pub fn is_ok(&self) -> bool {
        self.code == 0
    }

    /// The name from the documentation of gRPC, for example `NOT_FOUND`.
    pub fn name(&self) -> &'static str {
        self.describe().0
    }

    fn describe(&self) -> (&'static str, &'static str) {
        match self.code {
            0 => ("OK", "The call succeeded."),
            1 => ("CANCELLED", "The call was cancelled."),
            2 => ("UNKNOWN", "The server failed without a known reason."),
            3 => ("INVALID_ARGUMENT", "The server doesn't accept the message."),
            4 => ("DEADLINE_EXCEEDED", "The call took too long."),
            5 => ("NOT_FOUND", "The server didn't find what was asked for."),
            6 => ("ALREADY_EXISTS", "What should be created exists already."),
            7 => ("PERMISSION_DENIED", "This user is not allowed to do that."),
            8 => (
                "RESOURCE_EXHAUSTED",
                "A quota or the memory of the server is used up.",
            ),
            9 => (
                "FAILED_PRECONDITION",
                "The server is not in the state that the call needs.",
            ),
            10 => (
                "ABORTED",
                "The call was given up, because it collided with another one.",
            ),
            11 => ("OUT_OF_RANGE", "A value is out of the possible range."),
            12 => ("UNIMPLEMENTED", "The server doesn't have this method."),
            13 => ("INTERNAL", "The server has an internal error."),
            14 => ("UNAVAILABLE", "The service is not available at the moment."),
            15 => ("DATA_LOSS", "Data was lost or damaged."),
            16 => ("UNAUTHENTICATED", "The call needs a valid sign-in."),
            _ => (
                "UNKNOWN_CODE",
                "The server ended the call with a code that gRPC doesn't have.",
            ),
        }
    }

    fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let code = headers.get(STATUS)?;
        let code = code
            .to_str()
            .ok()
            .and_then(|code| code.trim().parse().ok())
            .unwrap_or(UNKNOWN);
        let message = headers
            .get(STATUS_MESSAGE)
            .map(|message| {
                percent_encoding::percent_decode(message.as_bytes())
                    .decode_utf8_lossy()
                    .into_owned()
            })
            .unwrap_or_default();
        Some(Self { code, message })
    }
}

impl fmt::Display for GrpcStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, sentence) = self.describe();
        write!(formatter, "{name} ({}): {sentence}", self.code)?;
        if !self.message.is_empty() {
            write!(formatter, " {}", self.message)?;
        }
        Ok(())
    }
}

/// The service and the method in a path such as `/package.Service/Method`.
fn split_path(path_and_query: &str) -> Result<(String, String), HttpError> {
    let path = path_and_query.split('?').next().unwrap_or_default();
    let path = percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .into_owned();
    match path.trim_start_matches('/').split_once('/') {
        Some((service, method))
            if !service.is_empty() && !method.is_empty() && !method.contains('/') =>
        {
            Ok((service.to_string(), method.to_string()))
        }
        _ => Err(HttpError::Request(
            "The address needs a service and a method, as in \"localhost:50051/package.Service/Method\"."
                .to_string(),
        )),
    }
}

/// A message as text and in the form that is sent.
struct EncodedMessage {
    text: String,
    frame: Bytes,
}

/// Turns JSON into a message with its frame.
fn encode(input: &MessageDescriptor, message: &OutgoingMessage) -> Result<Bytes, HttpError> {
    let OutgoingMessage::Text(text) = message else {
        return Err(HttpError::Request(
            "A gRPC message has to be JSON.".to_string(),
        ));
    };
    let text = text.trim();
    let text = if text.is_empty() { "{}" } else { text };
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let message = DynamicMessage::deserialize_with_options(
        input.clone(),
        &mut deserializer,
        &DeserializeOptions::new(),
    )
    .and_then(|message| deserializer.end().map(|()| message))
    .map_err(|error| {
        HttpError::Request(format!(
            "The message doesn't fit {}: {error}.",
            input.full_name()
        ))
    })?;
    frame(&message.encode_to_vec())
}

fn frame(message: &[u8]) -> Result<Bytes, HttpError> {
    let length = u32::try_from(message.len()).map_err(|_| too_large())?;
    if message.len() > MAXIMUM_MESSAGE {
        return Err(too_large());
    }
    let mut frame = BytesMut::with_capacity(FRAME_HEAD + message.len());
    frame.put_u8(0);
    frame.put_u32(length);
    frame.put_slice(message);
    Ok(frame.freeze())
}

fn encode_steps(
    method: &MethodDescriptor,
    steps: &[StreamStep<OutgoingMessage>],
) -> Result<Vec<StreamStep<EncodedMessage>>, HttpError> {
    let name = method.full_name();
    let count = steps
        .iter()
        .filter(|step| matches!(step, StreamStep::Send(_)))
        .count();
    let waits = count < steps.len();
    if waits && !(method.is_client_streaming() && method.is_server_streaming()) {
        return Err(HttpError::Request(format!(
            "\"=== wait-for-server\" needs a method that streams in both directions, which {name} does not."
        )));
    }
    if !method.is_client_streaming() && count > 1 {
        return Err(HttpError::Request(format!(
            "{name} takes one message, but the body has {count}."
        )));
    }
    let input = method.input();
    let encode_one = |message: &OutgoingMessage| -> Result<EncodedMessage, HttpError> {
        Ok(EncodedMessage {
            frame: encode(&input, message)?,
            text: match message {
                OutgoingMessage::Text(text) => text.clone(),
                OutgoingMessage::Binary(_) => String::new(),
            },
        })
    };
    if !method.is_client_streaming() && count == 0 {
        return Ok(vec![StreamStep::Send(encode_one(&OutgoingMessage::from(
            "{}",
        ))?)]);
    }
    steps
        .iter()
        .map(|step| match step {
            StreamStep::Send(message) => encode_one(message).map(StreamStep::Send),
            StreamStep::WaitForServer => Ok(StreamStep::WaitForServer),
        })
        .collect()
}

fn to_json(message: &DynamicMessage, is_pretty: bool) -> Result<String, String> {
    let options = SerializeOptions::new();
    let mut json = Vec::new();
    let written = if is_pretty {
        let mut serializer = serde_json::Serializer::pretty(&mut json);
        message.serialize_with_options(&mut serializer, &options)
    } else {
        let mut serializer = serde_json::Serializer::new(&mut json);
        message.serialize_with_options(&mut serializer, &options)
    };
    written.map_err(|error| error.to_string())?;
    String::from_utf8(json).map_err(|error| error.to_string())
}

/// Takes the messages out of the data of a stream, no matter how it is cut.
#[derive(Default)]
struct FrameReader {
    data: BytesMut,
}

impl FrameReader {
    fn push(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
    }

    fn next(&mut self) -> Result<Option<Bytes>, String> {
        let [flag, a, b, c, d, ..] = self.data[..] else {
            return Ok(None);
        };
        let length = u32::from_be_bytes([a, b, c, d]) as usize;
        match flag {
            0 => {}
            1 => {
                return Err(
                    "The server sent a compressed message, although that was not asked for."
                        .to_string(),
                );
            }
            _ => return Err("The server sent something that is not a gRPC message.".to_string()),
        }
        if length > MAXIMUM_MESSAGE {
            return Err(format!(
                "The server sent a message of {length} bytes. At most {} MB are read.",
                MAXIMUM_MESSAGE / (1024 * 1024)
            ));
        }
        if self.data.len() < FRAME_HEAD + length {
            return Ok(None);
        }
        self.data.advance(FRAME_HEAD);
        Ok(Some(self.data.split_to(length).freeze()))
    }

    fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

/// The value of `grpc-timeout`, which has at most eight digits.
fn format_timeout(timeout: Duration) -> String {
    let milliseconds = timeout.as_millis();
    if milliseconds < 100_000_000 {
        format!("{milliseconds}m")
    } else {
        format!("{}S", timeout.as_secs().min(99_999_999))
    }
}

fn parse_timeout(value: &HeaderValue) -> Option<Duration> {
    let text = value.to_str().ok()?.trim();
    let (number, unit) = text.split_at_checked(text.len().checked_sub(1)?)?;
    let number: u32 = number.parse().ok()?;
    Some(match unit {
        "H" => Duration::from_secs(u64::from(number) * 60 * 60),
        "M" => Duration::from_secs(u64::from(number) * 60),
        "S" => Duration::from_secs(u64::from(number)),
        "m" => Duration::from_millis(u64::from(number)),
        "u" => Duration::from_micros(u64::from(number)),
        "n" => Duration::from_nanos(u64::from(number)),
        _ => return None,
    })
}

/// An HTTP/2 connection to a gRPC server.
struct Channel {
    sender: SendRequest<Bytes>,
    host: String,
    /// The scheme and the host that the server sees.
    origin: (&'static str, String),
    /// With what every gRPC request has.
    headers: Vec<(HeaderName, HeaderValue)>,
    remote: Remote,
    started: Instant,
    _connection: AbortOnDrop,
}

struct Remote {
    address: SocketAddr,
    certificate: CertificateCheck,
    timing: Timing,
}

impl Channel {
    async fn open(request: &PreparedRequest, context: &SendContext<'_>) -> Result<Self, HttpError> {
        let started = Instant::now();
        let target = &request.target;
        let Connected {
            stream,
            remote_address,
            certificate,
            timing,
            ..
        } = connect_in_time(request, context, target, &context.tls).await?;
        let host = target.authority();
        let (sender, connection) = h2::client::Builder::new()
            .initial_window_size(STREAM_WINDOW)
            .initial_connection_window_size(CONNECTION_WINDOW)
            .enable_push(false)
            .handshake::<_, Bytes>(stream)
            .await
            .map_err(|error| broken(&host, &error))?;
        let connection = AbortOnDrop(tokio::spawn(async move {
            if let Err(error) = connection.await {
                log::debug!("gRPC connection ended: {error}");
            }
        }));

        let mut headers = hop_headers(request, context, &Method::POST, target, true, true, None)?;
        let authority = headers
            .iter()
            .find(|(name, _)| *name == HOST)
            .and_then(|(_, value)| value.to_str().ok())
            .map_or_else(|| host.clone(), str::to_string);
        headers.retain(|(name, value)| {
            !is_connection_header(name, value) && *name != CONTENT_TYPE && *name != TE
        });
        headers.push((
            CONTENT_TYPE,
            HeaderValue::from_static("application/grpc+proto"),
        ));
        headers.push((TE, HeaderValue::from_static("trailers")));
        if !headers
            .iter()
            .any(|(name, _)| name.as_str() == ACCEPT_ENCODING)
        {
            headers.push((
                HeaderName::from_static(ACCEPT_ENCODING),
                HeaderValue::from_static("identity"),
            ));
        }
        Ok(Self {
            sender,
            host,
            origin: (target.scheme.as_str(), authority),
            headers,
            remote: Remote {
                address: remote_address,
                certificate,
                timing,
            },
            started,
            _connection: connection,
        })
    }

    async fn start(
        &self,
        path: &str,
        headers: &[(HeaderName, HeaderValue)],
    ) -> Result<(ResponseFuture, SendStream<Bytes>), HttpError> {
        let (scheme, authority) = &self.origin;
        let uri = Uri::builder()
            .scheme(*scheme)
            .authority(authority.as_str())
            .path_and_query(path)
            .build()
            .map_err(|error| HttpError::Request(format!("The address can't be sent: {error}.")))?;
        let mut request = Request::new(());
        *request.method_mut() = Method::POST;
        *request.uri_mut() = uri;
        *request.version_mut() = Version::HTTP_2;
        for (name, value) in headers {
            request.headers_mut().append(name.clone(), value.clone());
        }
        let broken = |error: h2::Error| broken(&self.host, &error);
        let mut sender = self.sender.clone().ready().await.map_err(broken)?;
        sender.send_request(request, false).map_err(broken)
    }
}

fn broken(host: &str, error: &h2::Error) -> HttpError {
    HttpError::Connection {
        host: host.to_string(),
        // What a server without HTTP/2 answers looks like a mistake in the protocol.
        message: if error.is_library() && !error.is_io() {
            format!("gRPC needs HTTP/2, and the server seems not to speak it ({error})")
        } else {
            error.to_string()
        },
    }
}

/// Whether the server answers with gRPC at all. The error is a sentence for the user.
fn check_head(host: &str, status: StatusCode, headers: &HeaderMap) -> Result<(), HttpError> {
    let is_grpc = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("application/grpc"))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['+', ';', ' ']));
    if status == StatusCode::OK && (is_grpc || headers.contains_key(STATUS)) {
        return Ok(());
    }
    Err(HttpError::Protocol(if status == StatusCode::OK {
        format!("{host} answered, but not with gRPC.")
    } else {
        format!("{host} answered {status} and not with gRPC.")
    }))
}

async fn next_head(
    response: &mut Option<ResponseFuture>,
) -> Result<http::Response<RecvStream>, h2::Error> {
    match response {
        Some(response) => response.await,
        None => std::future::pending().await,
    }
}

/// The next piece of data, or the headers at the end.
enum Part {
    Data(Bytes),
    End(Option<HeaderMap>),
}

async fn next_part(incoming: &mut Option<RecvStream>) -> Result<Part, h2::Error> {
    let Some(incoming) = incoming else {
        return std::future::pending().await;
    };
    match incoming.data().await {
        Some(data) => {
            let data = data?;
            incoming.flow_control().release_capacity(data.len())?;
            Ok(Part::Data(data))
        }
        None => Ok(Part::End(incoming.trailers().await?)),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
struct ReflectionRequest {
    #[prost(string, tag = "1")]
    host: String,
    #[prost(oneof = "ReflectionQuestion", tags = "3, 4, 7")]
    question: Option<ReflectionQuestion>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
enum ReflectionQuestion {
    #[prost(string, tag = "3")]
    FileByName(String),
    #[prost(string, tag = "4")]
    FileContainingSymbol(String),
    #[prost(string, tag = "7")]
    ListServices(String),
}

#[derive(Clone, PartialEq, prost::Message)]
struct ReflectionResponse {
    #[prost(oneof = "ReflectionAnswer", tags = "4, 6, 7")]
    answer: Option<ReflectionAnswer>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
enum ReflectionAnswer {
    #[prost(message, tag = "4")]
    Files(ReflectedDescriptors),
    #[prost(message, tag = "6")]
    Services(ReflectedServices),
    #[prost(message, tag = "7")]
    Error(ReflectionError),
}

#[derive(Clone, PartialEq, prost::Message)]
struct ReflectedDescriptors {
    #[prost(bytes = "bytes", repeated, tag = "1")]
    files: Vec<Bytes>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct ReflectedServices {
    #[prost(message, repeated, tag = "1")]
    services: Vec<ReflectedService>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct ReflectedService {
    #[prost(string, tag = "1")]
    name: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct ReflectionError {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
}

enum ReflectionFailure {
    NotSupported,
    Failed(String),
}

impl fmt::Display for ReflectionFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSupported => {
                formatter.write_str("the server doesn't describe its services (no reflection)")
            }
            Self::Failed(message) => write!(formatter, "asking the server failed: {message}"),
        }
    }
}

/// A conversation with the reflection service. It answers one question after another.
struct Reflection {
    host: String,
    outgoing: SendStream<Bytes>,
    response: Option<ResponseFuture>,
    incoming: Option<RecvStream>,
    frames: FrameReader,
}

impl Reflection {
    async fn open(channel: &Channel, service: &str) -> Result<Self, ReflectionFailure> {
        let path = format!("/{service}/ServerReflectionInfo");
        let headers: Vec<_> = channel
            .headers
            .iter()
            .filter(|(name, _)| name.as_str() != TIMEOUT)
            .cloned()
            .collect();
        let (response, outgoing) = channel
            .start(&path, &headers)
            .await
            .map_err(|error| ReflectionFailure::Failed(error.to_string()))?;
        Ok(Self {
            host: channel.host.clone(),
            outgoing,
            response: Some(response),
            incoming: None,
            frames: FrameReader::default(),
        })
    }

    async fn ask(
        &mut self,
        question: ReflectionQuestion,
    ) -> Result<ReflectionAnswer, ReflectionFailure> {
        let failed = ReflectionFailure::Failed;
        if self.response.is_none() && self.incoming.is_none() {
            return Err(failed("it ended".to_string()));
        }
        let request = ReflectionRequest {
            host: String::new(),
            question: Some(question),
        };
        let frame = frame(&request.encode_to_vec()).map_err(|error| failed(error.to_string()))?;
        if let Err(error) = self.outgoing.send_data(frame, false) {
            // The server gave up already, and its answer says why.
            log::debug!("the reflection service takes no question: {error}");
        }
        if self.response.is_some() {
            let response = next_head(&mut self.response)
                .await
                .map_err(|error| failed(error.to_string()))?;
            self.response = None;
            if let Some(status) = GrpcStatus::from_headers(response.headers()) {
                return Err(failure(&status));
            }
            check_head(&self.host, response.status(), response.headers())
                .map_err(|error| failed(error.to_string()))?;
            self.incoming = Some(response.into_body());
        }
        loop {
            if let Some(message) = self.frames.next().map_err(failed)? {
                let response = ReflectionResponse::decode(message)
                    .map_err(|error| failed(error.to_string()))?;
                return response
                    .answer
                    .ok_or_else(|| failed("its answer is empty".to_string()));
            }
            match next_part(&mut self.incoming)
                .await
                .map_err(|error| failed(error.to_string()))?
            {
                Part::Data(data) => self.frames.push(&data),
                Part::End(trailers) => {
                    return Err(trailers
                        .as_ref()
                        .and_then(GrpcStatus::from_headers)
                        .map_or_else(
                            || failed("it ended without an answer".to_string()),
                            |status| failure(&status),
                        ));
                }
            }
        }
    }

    async fn load_service(
        &mut self,
        name: &str,
        files: &mut ReflectedFiles,
    ) -> Result<(), ReflectionFailure> {
        let mut questions = vec![ReflectionQuestion::FileContainingSymbol(name.to_string())];
        while let Some(question) = questions.pop() {
            let file_name = match &question {
                ReflectionQuestion::FileByName(name) => Some(name.clone()),
                _ => None,
            };
            if file_name.as_ref().is_some_and(|name| !files.needs(name)) {
                continue;
            }
            match self.ask(question).await? {
                ReflectionAnswer::Files(found) => {
                    for file in found.files {
                        let file = FileDescriptorProto::decode(file)
                            .map_err(|error| ReflectionFailure::Failed(error.to_string()))?;
                        let missing = files.add(file);
                        questions.extend(missing.into_iter().map(ReflectionQuestion::FileByName));
                    }
                    if files.len() > MAXIMUM_REFLECTED_FILES {
                        return Err(ReflectionFailure::Failed(
                            "it describes too many files".to_string(),
                        ));
                    }
                }
                ReflectionAnswer::Error(error) => {
                    if !file_name.is_some_and(|name| files.add_known(&name)) {
                        return Err(ReflectionFailure::Failed(format!(
                            "it doesn't know {name} ({})",
                            GrpcStatus {
                                code: u32::try_from(error.code).unwrap_or(UNKNOWN),
                                message: error.message,
                            }
                        )));
                    }
                }
                ReflectionAnswer::Services(_) => {
                    return Err(ReflectionFailure::Failed(
                        "it answered another question".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }

    async fn services(&mut self) -> Result<Vec<String>, ReflectionFailure> {
        match self
            .ask(ReflectionQuestion::ListServices(String::new()))
            .await?
        {
            ReflectionAnswer::Services(found) => Ok(found
                .services
                .into_iter()
                .map(|service| service.name)
                .collect()),
            ReflectionAnswer::Error(error) => Err(ReflectionFailure::Failed(error.message)),
            ReflectionAnswer::Files(_) => Err(ReflectionFailure::Failed(
                "it answered another question".to_string(),
            )),
        }
    }
}

fn failure(status: &GrpcStatus) -> ReflectionFailure {
    if status.code == UNIMPLEMENTED {
        ReflectionFailure::NotSupported
    } else {
        ReflectionFailure::Failed(status.to_string())
    }
}

/// Asks the server about one service, or about all of them.
async fn reflect(
    channel: &Channel,
    service: Option<&str>,
) -> Result<DescriptorPool, ReflectionFailure> {
    for reflection_service in REFLECTION_SERVICES {
        match reflect_with(channel, reflection_service, service).await {
            Err(ReflectionFailure::NotSupported) => {}
            answer => return answer,
        }
    }
    Err(ReflectionFailure::NotSupported)
}

async fn reflect_with(
    channel: &Channel,
    reflection_service: &str,
    service: Option<&str>,
) -> Result<DescriptorPool, ReflectionFailure> {
    let mut reflection = Reflection::open(channel, reflection_service).await?;
    let mut files = ReflectedFiles::default();
    match service {
        Some(service) => {
            if let Err(error) = reflection.load_service(service, &mut files).await {
                // The names help more than the error, when the server has some.
                let message = match error {
                    ReflectionFailure::Failed(message) => message,
                    ReflectionFailure::NotSupported => return Err(error),
                };
                return Err(ReflectionFailure::Failed(
                    match reflection.services().await {
                        Ok(services) if !services.iter().any(|known| known == service) => {
                            format!("it has only these services: {}", services.join(", "))
                        }
                        _ => message,
                    },
                ));
            }
        }
        None => {
            for service in reflection.services().await? {
                if !REFLECTION_SERVICES.contains(&service.as_str()) {
                    reflection.load_service(&service, &mut files).await?;
                }
            }
        }
    }
    files.into_pool().map_err(ReflectionFailure::Failed)
}

/// The services that the server describes itself.
pub(crate) async fn reflected_services(
    request: &PreparedRequest,
    context: &SendContext<'_>,
) -> Result<Vec<GrpcService>, HttpError> {
    let channel = Channel::open(request, context).await?;
    let pool = in_time(request.read_timeout, reflect(&channel, None))
        .await?
        .map_err(|failure| HttpError::Protocol(format!("There is no list: {failure}.")))?;
    Ok(pool
        .services()
        .map(|service| GrpcService::from_descriptor(&service))
        .collect())
}

async fn in_time<F: Future>(limit: Duration, future: F) -> Result<F::Output, HttpError> {
    if limit.is_zero() {
        return Ok(future.await);
    }
    tokio::time::timeout(limit, future)
        .await
        .map_err(|_| HttpError::Timeout {
            what: "Asking the server for its services",
            after: limit,
        })
}

/// Calls a method. The description of its messages comes from the project, else from the server.
pub(crate) async fn call(
    request: &PreparedRequest,
    context: &SendContext<'_>,
    steps: &[StreamStep<OutgoingMessage>],
    project_root: &Path,
    request_file: &Path,
) -> Result<Response, HttpError> {
    let (service_name, method_name) = split_path(&request.target.path_and_query)?;
    let local = tokio::task::spawn_blocking({
        let project_root = project_root.to_path_buf();
        let request_file = request_file.to_path_buf();
        let service_name = service_name.clone();
        move || ProtoFiles::find(&project_root, &request_file).find_service(&service_name)
    })
    .await
    .map_err(|error| HttpError::Request(format!("The .proto files can't be read: {error}.")))?;

    // With a file, a mistake in the message is found before anything is sent.
    let (local_method, local_problem) = match local {
        Ok(Some(service)) => match find_method(&service, &method_name) {
            Ok(method) => (Some(method), String::new()),
            Err(problem) => (None, format!("In the .proto files: {problem}")),
        },
        Ok(None) => (
            None,
            format!("No .proto file of the project has the service {service_name}."),
        ),
        Err(error) => (
            None,
            format!("A .proto file of the project can't be used ({error})."),
        ),
    };
    let local_steps = local_method
        .as_ref()
        .map(|method| encode_steps(method, steps))
        .transpose()?;

    let channel = Channel::open(request, context).await?;
    let (method, steps) = match (local_method, local_steps) {
        (Some(method), Some(steps)) => (method, steps),
        _ => {
            let pool = in_time(request.read_timeout, reflect(&channel, Some(&service_name)))
                .await?
                .map_err(|failure| {
                    HttpError::Protocol(format!(
                        "{local_problem} From {}: {failure}.",
                        channel.host
                    ))
                })?;
            let service = pool.get_service_by_name(&service_name).ok_or_else(|| {
                HttpError::Protocol(format!(
                    "{local_problem} The server describes {service_name} without defining it."
                ))
            })?;
            let method = find_method(&service, &method_name).map_err(HttpError::Protocol)?;
            let steps = encode_steps(&method, steps)?;
            (method, steps)
        }
    };
    converse(request, context, channel, &method, steps).await
}

/// What is known about the end of a call.
#[derive(Default)]
struct Ending {
    trailers: HeaderMap,
    status: Option<GrpcStatus>,
    /// Why the answer is not complete.
    error: Option<String>,
}

async fn converse(
    request: &PreparedRequest,
    context: &SendContext<'_>,
    channel: Channel,
    method: &MethodDescriptor,
    steps: Vec<StreamStep<EncodedMessage>>,
) -> Result<Response, HttpError> {
    let path = format!("/{}/{}", method.parent_service().full_name(), method.name());
    let mut request_headers = channel.headers.clone();
    let written_timeout = request_headers
        .iter()
        .find(|(name, _)| name.as_str() == TIMEOUT)
        .and_then(|(_, value)| parse_timeout(value));
    if let Some(timeout) = request.stream_timeout
        && written_timeout.is_none()
    {
        request_headers.push((
            HeaderName::from_static(TIMEOUT),
            header_value(&format_timeout(timeout))?,
        ));
    }
    let deadline_after = written_timeout.or(request.stream_timeout);

    let sending = Instant::now();
    let deadline = deadline_after.map(|after| sending + after);
    let (response, mut outgoing) = channel.start(&path, &request_headers).await?;
    let mut response = Some(response);
    let mut incoming = None;
    let mut head: Option<(StatusCode, HeaderMap)> = None;
    let mut timing = channel.remote.timing;

    let input = method.input();
    let output = method.output();
    let (handle, mut commands) = if method.is_client_streaming() {
        StreamHandle::new(Arc::new(move |message: &OutgoingMessage| {
            encode(&input, message)
        }))
    } else {
        StreamHandle::receive_only()
    };
    (context.observer)(ClientEvent::Opened(handle));
    let is_stream = method.is_server_streaming();
    let mut log = MessageLog::new(context);
    let mut transcript = Transcript::new(context.settings.memory_limit, "\n");
    let mut frames = FrameReader::default();
    let mut outbox = Outbox::new(steps);
    let mut takes_messages = true;
    let mut has_finished = !method.is_client_streaming();
    let mut last_activity = Instant::now();
    let mut has_unknown_fields = false;

    enum Next {
        Head(Result<http::Response<RecvStream>, h2::Error>),
        Part(Result<Part, h2::Error>),
        Command(Option<StreamCommand>),
        Deadline,
        Silence,
    }

    let ending = 'call: loop {
        while takes_messages && let Some(message) = outbox.next_ready() {
            log.add(StreamDirection::Sent, StreamContent::Text(message.text));
            takes_messages = push(&mut outgoing, message.frame, false);
            last_activity = Instant::now();
        }
        if takes_messages && outbox.is_done() && (has_finished || !commands.is_open()) {
            push(&mut outgoing, Bytes::new(), true);
            takes_messages = false;
            timing.send = Some(sending.elapsed());
        }
        // A stream can be quiet for long, but one answer to a complete question can't.
        let silence = (!is_stream && !takes_messages && deadline.is_none())
            .then_some(request.read_timeout)
            .filter(|limit| !limit.is_zero());
        let next = tokio::select! {
            head = next_head(&mut response) => Next::Head(head),
            part = next_part(&mut incoming) => Next::Part(part),
            command = commands.next() => Next::Command(command),
            () = wait_until(deadline) => Next::Deadline,
            () = wait_until(silence.map(|limit| last_activity + limit)) => Next::Silence,
        };
        match next {
            Next::Head(answer) => {
                response = None;
                last_activity = Instant::now();
                let answer = answer.map_err(|error| broken(&channel.host, &error))?;
                let (parts, body) = answer.into_parts();
                check_head(&channel.host, parts.status, &parts.headers)?;
                take_cookies(request, context, &parts.headers, &request.target);
                let sent = timing.send.unwrap_or_default();
                timing.wait = Some(sending.elapsed().saturating_sub(sent));
                (context.observer)(ClientEvent::Head {
                    status: parts.status,
                    headers: parts.headers.clone(),
                });
                head = Some((parts.status, parts.headers));
                incoming = Some(body);
            }
            Next::Part(Ok(Part::Data(data))) => {
                last_activity = Instant::now();
                frames.push(&data);
                loop {
                    let message = match frames.next() {
                        Ok(Some(message)) => message,
                        Ok(None) => break,
                        Err(error) => {
                            break 'call Ending {
                                error: Some(error),
                                ..Ending::default()
                            };
                        }
                    };
                    let decoded = DynamicMessage::decode(output.clone(), message)
                        .map_err(|error| error.to_string())
                        .and_then(|message| {
                            let line = to_json(&message, !is_stream)?;
                            let shown = if is_stream {
                                to_json(&message, true)?
                            } else {
                                line.clone()
                            };
                            Ok((message, line, shown))
                        });
                    let (message, line, shown) = match decoded {
                        Ok(decoded) => decoded,
                        Err(error) => {
                            break 'call Ending {
                                error: Some(format!(
                                    "A message of the server doesn't fit {}: {error}.",
                                    output.full_name()
                                )),
                                ..Ending::default()
                            };
                        }
                    };
                    has_unknown_fields |= message.unknown_fields().next().is_some();
                    transcript.add(&line).await?;
                    outbox.note_received();
                    log.add(StreamDirection::Received, StreamContent::Text(shown));
                }
            }
            Next::Part(Ok(Part::End(trailers))) => {
                // A call that fails at once has its status in the first headers.
                let trailers = trailers.unwrap_or_default();
                let status = GrpcStatus::from_headers(&trailers).or_else(|| {
                    head.as_ref()
                        .and_then(|(_, headers)| GrpcStatus::from_headers(headers))
                });
                let error = if !frames.is_empty() {
                    Some("The last message of the server is not complete.".to_string())
                } else if status.is_none() {
                    Some("The server ended the call without a status.".to_string())
                } else {
                    None
                };
                break Ending {
                    trailers,
                    status,
                    error,
                };
            }
            Next::Part(Err(error)) => {
                break Ending {
                    error: Some(format!("The call broke off: {error}.")),
                    ..Ending::default()
                };
            }
            Next::Command(Some(StreamCommand::Send(message, frame))) => {
                if takes_messages && !has_finished {
                    let text = match message {
                        OutgoingMessage::Text(text) => text,
                        OutgoingMessage::Binary(_) => String::new(),
                    };
                    log.add(StreamDirection::Sent, StreamContent::Text(text));
                    takes_messages = push(&mut outgoing, frame, false);
                    last_activity = Instant::now();
                }
            }
            Next::Command(Some(StreamCommand::Finish)) => has_finished = true,
            Next::Command(Some(StreamCommand::Close(_))) => {
                outgoing.send_reset(Reason::CANCEL);
                break Ending {
                    status: Some(GrpcStatus {
                        code: CANCELLED,
                        message: String::new(),
                    }),
                    ..Ending::default()
                };
            }
            Next::Command(None) => {}
            Next::Deadline => {
                outgoing.send_reset(Reason::CANCEL);
                let after = deadline_after.unwrap_or_default();
                break Ending {
                    status: Some(GrpcStatus {
                        code: DEADLINE_EXCEEDED,
                        message: String::new(),
                    }),
                    error: Some(format!(
                        "The call did not end within {}.",
                        describe_duration(&after)
                    )),
                    ..Ending::default()
                };
            }
            Next::Silence => {
                return Err(HttpError::Timeout {
                    what: "Waiting for the answer",
                    after: request.read_timeout,
                });
            }
        }
    };

    let mut conversation = log.finish();
    conversation.trailers = ending.trailers;
    conversation.grpc_status = ending.status;
    if has_unknown_fields {
        conversation.notes.push(format!(
            "The server sent fields that {} doesn't have in its description. They are not shown.",
            output.full_name()
        ));
    }
    let Some((status, wire_headers)) = head else {
        // Nothing came back, so there is no response to show.
        return Err(match deadline_after {
            Some(after) if ending.error.is_some() => HttpError::Timeout {
                what: "The call",
                after,
            },
            _ => {
                HttpError::Request("The call was cancelled before the server answered.".to_string())
            }
        });
    };
    let mut headers = wire_headers.clone();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static(if is_stream {
            "application/x-ndjson"
        } else {
            "application/json"
        }),
    );
    timing.total = channel.started.elapsed();
    let answered = timing.send.unwrap_or_default() + timing.wait.unwrap_or_default();
    timing.download = Some(sending.elapsed().saturating_sub(answered));
    let exchange = Exchange {
        method: Method::POST.to_string(),
        url: request.target.to_string().replacen("http", "grpc", 1),
        request_headers,
        status,
        version: Version::HTTP_2,
        headers: wire_headers,
        certificate: channel.remote.certificate,
        remote_address: Some(channel.remote.address),
        timing,
    };
    Ok(Response {
        status,
        version: Version::HTTP_2,
        headers,
        body: transcript.finish(conversation).await?,
        body_error: ending.error,
        exchanges: vec![exchange],
    })
}

/// Returns whether the server still takes messages. It can end a call before it has all of them.
fn push(outgoing: &mut SendStream<Bytes>, data: Bytes, is_end: bool) -> bool {
    match outgoing.send_data(data, is_end) {
        Ok(()) => true,
        Err(error) => {
            log::debug!("the server takes no more messages: {error}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn frames_are_the_same_wherever_they_are_cut() {
        let data = [
            frame(b"first").unwrap(),
            frame(b"").unwrap(),
            frame(b"third").unwrap(),
        ]
        .concat();
        for cut in 0..=data.len() {
            let mut reader = FrameReader::default();
            let mut found = Vec::new();
            for part in [&data[..cut], &data[cut..]] {
                reader.push(part);
                while let Some(message) = reader.next().unwrap() {
                    found.push(message);
                }
            }
            assert_eq!(found, ["first", "", "third"], "cut at {cut}");
            assert!(reader.is_empty());
        }
    }

    #[test]
    fn a_timeout_has_at_most_eight_digits() {
        for (timeout, text) in [
            (Duration::from_millis(1500), "1500m"),
            (Duration::from_millis(99_999_999), "99999999m"),
            (Duration::from_secs(100_000), "100000S"),
        ] {
            assert_eq!(format_timeout(timeout), text);
            assert_eq!(
                parse_timeout(&HeaderValue::from_static(text)),
                Some(timeout)
            );
        }
        for text in ["", "5", "S", "5x", "-5S"] {
            assert_eq!(
                parse_timeout(&HeaderValue::from_static(text)),
                None,
                "{text}"
            );
        }
    }

    #[test]
    fn a_path_names_a_service_and_a_method() {
        assert_eq!(
            split_path("/a.B/C?x=1").unwrap(),
            ("a.B".to_string(), "C".to_string())
        );
        for path in ["/", "/a.B", "/a.B/", "//C", "/a.B/C/D"] {
            assert!(split_path(path).is_err(), "{path}");
        }
    }
}
