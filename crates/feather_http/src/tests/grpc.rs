use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use h2::server::SendResponse;
use h2::{RecvStream, SendStream};
use http::{HeaderMap, HeaderValue, Request};
use parking_lot::Mutex;
use pretty_assertions::assert_eq;
use prost::Message as _;
use prost_reflect::{DescriptorPool, DynamicMessage, SerializeOptions};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use super::server::{Server, ok, server_config, tls_config};
use super::{Project, Watcher, assert_masked, body_text, settings, texts};
use crate::{
    CertificateCheck, ClientSettings, GrpcStatus, HttpError, NoInteraction, Response,
    StreamDirection,
};

const TYPES: &str = r#"
syntax = "proto3";
package demo.common;

message Point { int32 x = 1; int32 y = 2; }
enum Color { NONE = 0; RED = 1; DARK_BLUE = 2; }
"#;

const DEMO: &str = r#"
syntax = "proto3";
package demo;

import "common/types.proto";
import "google/protobuf/timestamp.proto";

message Everything {
  double a_double = 1;
  float a_float = 2;
  int32 an_int32 = 3;
  int64 an_int64 = 4;
  uint32 a_uint32 = 5;
  uint64 a_uint64 = 6;
  sint32 a_sint32 = 7;
  sint64 a_sint64 = 8;
  fixed32 a_fixed32 = 9;
  fixed64 a_fixed64 = 10;
  sfixed32 a_sfixed32 = 11;
  sfixed64 a_sfixed64 = 12;
  bool a_bool = 13;
  string a_string = 14;
  bytes some_bytes = 15;
  repeated int32 numbers = 16;
  map<string, int32> counts = 17;
  map<int64, demo.common.Point> points = 18;
  demo.common.Color color = 19;
  oneof choice { string word = 20; int64 number = 21; }
  optional string maybe = 22;
  google.protobuf.Timestamp time = 23;
  repeated demo.common.Color colors = 24;
}

message Item { int32 value = 1; string text = 2; }
message Total { int64 sum = 1; }

service Demo {
  rpc Echo(Everything) returns (Everything);
  rpc Count(Item) returns (stream Item);
  rpc Sum(stream Item) returns (Total);
  rpc Chat(stream Item) returns (stream Item);
  rpc Broken(Item) returns (stream Item);
}
"#;

const REFLECTION: &str = r#"
syntax = "proto3";
package grpc.reflection;

message Request {
  string host = 1;
  oneof question {
    string file_by_filename = 3;
    string file_containing_symbol = 4;
    string list_services = 7;
  }
}
message Response {
  string valid_host = 1;
  Request original_request = 2;
  oneof answer {
    Files file_descriptor_response = 4;
    Services list_services_response = 6;
    Error error_response = 7;
  }
}
message Files { repeated bytes file_descriptor_proto = 1; }
message Services { repeated Service service = 1; }
message Service { string name = 1; }
message Error { int32 error_code = 1; string error_message = 2; }
"#;

fn write_protos(folder: &Path) {
    std::fs::create_dir_all(folder.join("common")).unwrap();
    std::fs::write(folder.join("common/types.proto"), TYPES).unwrap();
    std::fs::write(folder.join("demo.proto"), DEMO).unwrap();
}

fn compile(files: &[(&str, &str)]) -> DescriptorPool {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(folder.path().join("common")).unwrap();
    for (name, content) in files {
        std::fs::write(folder.path().join(name), content).unwrap();
    }
    let mut compiler = protox::Compiler::new([folder.path()]).unwrap();
    for (name, _) in files {
        compiler.open_file(name).unwrap();
    }
    compiler.descriptor_pool()
}

/// What a server got in one call.
#[derive(Clone, Debug)]
struct Call {
    path: String,
    headers: HeaderMap,
    messages: Vec<Value>,
}

struct State {
    pool: DescriptorPool,
    reflection_pool: DescriptorPool,
    /// The version of the reflection service, when there is one.
    reflection: Option<&'static str>,
    calls: Mutex<Vec<Call>>,
    given_up: AtomicUsize,
}

impl State {
    fn bytes(pool: &DescriptorPool, name: &str, value: Value) -> Bytes {
        let descriptor = pool.get_message_by_name(name).unwrap();
        let message = DynamicMessage::deserialize(descriptor, value).unwrap();
        frame(&message.encode_to_vec())
    }

    fn item(&self, value: i32, text: &str) -> Bytes {
        Self::bytes(
            &self.pool,
            "demo.Item",
            json!({"value": value, "text": text}),
        )
    }

    fn json(pool: &DescriptorPool, name: &str, bytes: &[u8]) -> Value {
        let descriptor = pool.get_message_by_name(name).unwrap();
        let message = DynamicMessage::decode(descriptor, bytes).unwrap();
        message
            .serialize_with_options(serde_json::value::Serializer, &SerializeOptions::new())
            .unwrap()
    }
}

fn frame(message: &[u8]) -> Bytes {
    let mut frame = vec![0];
    frame.extend_from_slice(&(message.len() as u32).to_be_bytes());
    frame.extend_from_slice(message);
    Bytes::from(frame)
}

struct GrpcServer {
    address: SocketAddr,
    state: Arc<State>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for GrpcServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl GrpcServer {
    async fn start(reflection: Option<&'static str>) -> Self {
        Self::start_with(reflection, None).await
    }

    async fn start_with(
        reflection: Option<&'static str>,
        tls: Option<rustls::ServerConfig>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(State {
            pool: compile(&[("common/types.proto", TYPES), ("demo.proto", DEMO)]),
            reflection_pool: compile(&[("reflection.proto", REFLECTION)]),
            reflection,
            calls: Mutex::default(),
            given_up: AtomicUsize::new(0),
        });
        let acceptor = tls.map(|config| TlsAcceptor::from(Arc::new(config)));
        let task = tokio::spawn({
            let state = state.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    match &acceptor {
                        Some(acceptor) => {
                            if let Ok(stream) = acceptor.accept(stream).await {
                                tokio::spawn(serve(stream, state.clone()));
                            }
                        }
                        None => {
                            tokio::spawn(serve(stream, state.clone()));
                        }
                    }
                }
            }
        });
        Self {
            address,
            state,
            task,
        }
    }

    fn request(&self, method: &str, body: &str) -> String {
        format!("GRPC {}/demo.Demo/{method}\n\n{body}\n", self.address)
    }

    fn calls(&self) -> Vec<Call> {
        self.state.calls.lock().clone()
    }

    /// Waits until clients broke off the given number of calls.
    async fn wait_for_given_up(&self, count: usize) {
        for _ in 0..1000 {
            if self.state.given_up.load(Ordering::SeqCst) >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the call still runs");
    }
}

async fn serve(stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, state: Arc<State>) {
    let Ok(mut connection) = h2::server::handshake(stream).await else {
        return;
    };
    while let Some(Ok((request, respond))) = connection.accept().await {
        tokio::spawn(answer(request, respond, state.clone()));
    }
}

/// Reads the messages of a client one by one.
struct Incoming {
    body: RecvStream,
    data: Vec<u8>,
}

impl Incoming {
    /// `Err` when the client broke off.
    async fn next(&mut self) -> Result<Option<Vec<u8>>, h2::Error> {
        loop {
            if let Some(head) = self.data.get(1..5) {
                let length = u32::from_be_bytes(head.try_into().unwrap()) as usize;
                if self.data.len() >= 5 + length {
                    let rest = self.data.split_off(5 + length);
                    let message = std::mem::replace(&mut self.data, rest);
                    return Ok(Some(message[5..].to_vec()));
                }
            }
            match self.body.data().await {
                Some(data) => {
                    let data = data?;
                    self.body.flow_control().release_capacity(data.len())?;
                    self.data.extend_from_slice(&data);
                }
                None => return Ok(None),
            }
        }
    }
}

fn response(headers: &[(&'static str, &'static str)]) -> http::Response<()> {
    let mut response = http::Response::new(());
    response.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("application/grpc+proto"),
    );
    for (name, value) in headers {
        response
            .headers_mut()
            .insert(*name, HeaderValue::from_static(value));
    }
    response
}

fn finish(mut stream: SendStream<Bytes>, headers: &[(&'static str, &'static str)]) {
    let mut trailers = HeaderMap::new();
    for (name, value) in headers {
        trailers.insert(*name, HeaderValue::from_static(value));
    }
    stream.send_trailers(trailers).unwrap();
}

const OK: &[(&str, &str)] = &[("grpc-status", "0"), ("x-trailer", "last")];

async fn answer(request: Request<RecvStream>, respond: SendResponse<Bytes>, state: Arc<State>) {
    if try_answer(request, respond, &state).await.is_err() {
        state.given_up.fetch_add(1, Ordering::SeqCst);
    }
}

async fn try_answer(
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    state: &State,
) -> Result<(), h2::Error> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_string();
    let mut incoming = Incoming {
        body,
        data: Vec::new(),
    };
    if let Some(service) = path.strip_suffix("/ServerReflectionInfo") {
        let is_known = state.reflection.is_some_and(|version| {
            service == format!("/grpc.reflection.{version}.ServerReflection")
        });
        if !is_known {
            respond.send_response(response(&[("grpc-status", "12")]), true)?;
            return Ok(());
        }
        return reflect(incoming, respond, state).await;
    }
    let index = {
        let mut calls = state.calls.lock();
        calls.push(Call {
            path: path.clone(),
            headers: parts.headers,
            messages: Vec::new(),
        });
        calls.len() - 1
    };
    let input = if path == "/demo.Demo/Echo" {
        "demo.Everything"
    } else {
        "demo.Item"
    };
    let note = |message: &[u8]| {
        let value = State::json(&state.pool, input, message);
        state.calls.lock()[index].messages.push(value.clone());
        value
    };
    match path.as_str() {
        "/demo.Demo/Echo" => {
            let message = incoming.next().await?.unwrap();
            note(&message);
            assert_eq!(incoming.next().await?, None);
            let mut stream = respond.send_response(response(&[("x-head", "first")]), false)?;
            stream.send_data(frame(&message), false)?;
            finish(stream, OK);
        }
        "/demo.Demo/Count" => {
            let request = note(&incoming.next().await?.unwrap());
            let count = request["value"].as_i64().unwrap_or(0) as i32;
            let text = request["text"].as_str().unwrap_or_default().to_string();
            match text.as_str() {
                "fail at once" => {
                    let status = [("grpc-status", "5"), ("grpc-message", "no%20such%20%C3%A4")];
                    respond.send_response(response(&status), true)?;
                    return Ok(());
                }
                "never" => return wait_for_reset(|context| respond.poll_reset(context)).await,
                "html" => {
                    let mut page = http::Response::new(());
                    *page.status_mut() = http::StatusCode::NOT_FOUND;
                    respond.send_response(page, true)?;
                    return Ok(());
                }
                _ => {}
            }
            let mut stream = respond.send_response(response(&[]), false)?;
            for value in 1..=count {
                // Every byte for itself, and a pause in the middle of a message.
                for (position, byte) in state.item(value, &text).iter().enumerate() {
                    stream.send_data(Bytes::copy_from_slice(&[*byte]), false)?;
                    if position == 3 {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
            match text.as_str() {
                "then fail" => finish(stream, &[("grpc-status", "7"), ("grpc-message", "not you")]),
                "then wait" => return wait_for_reset(|context| stream.poll_reset(context)).await,
                "no status" => stream.send_data(Bytes::new(), true)?,
                _ => finish(stream, OK),
            }
        }
        "/demo.Demo/Sum" => {
            let mut sum = 0;
            while let Some(message) = incoming.next().await? {
                sum += note(&message)["value"].as_i64().unwrap_or(0);
            }
            let mut stream = respond.send_response(response(&[]), false)?;
            stream.send_data(
                State::bytes(&state.pool, "demo.Total", json!({"sum": sum})),
                false,
            )?;
            finish(stream, OK);
        }
        "/demo.Demo/Chat" => {
            let mut stream = respond.send_response(response(&[]), false)?;
            while let Some(message) = incoming.next().await? {
                let value = note(&message)["value"].as_i64().unwrap_or(0) as i32;
                stream.send_data(state.item(value * 2, "answer"), false)?;
            }
            finish(stream, OK);
        }
        "/demo.Demo/Broken" => {
            let request = note(&incoming.next().await?.unwrap());
            let mut stream = respond.send_response(response(&[]), false)?;
            stream.send_data(state.item(1, "good"), false)?;
            let bytes: &[u8] = match request["text"].as_str().unwrap() {
                "compressed" => &[1, 0, 0, 0, 1, 0],
                "flag" => &[9, 0, 0, 0, 1, 0],
                "long" => &[0, 255, 255, 255, 255, 0],
                "short" => &[0, 0, 0, 0, 9, 8],
                "wrong" => &[0, 0, 0, 0, 1, 0xff],
                // Field 9 is not in the description.
                "unknown" => &[0, 0, 0, 0, 4, 0x08, 2, 0x48, 1],
                other => panic!("{other}"),
            };
            stream.send_data(Bytes::copy_from_slice(bytes), false)?;
            finish(stream, OK);
        }
        _ => {
            respond.send_response(response(&[("grpc-status", "12")]), true)?;
        }
    }
    Ok(())
}

/// Ends with an error when the client gives up, which is what the tests want to see.
async fn wait_for_reset(
    poll: impl FnMut(&mut Context<'_>) -> Poll<Result<h2::Reason, h2::Error>>,
) -> Result<(), h2::Error> {
    let reset = tokio::time::timeout(Duration::from_secs(10), std::future::poll_fn(poll));
    Err(h2::Error::from(reset.await.unwrap()?))
}

async fn reflect(
    mut incoming: Incoming,
    mut respond: SendResponse<Bytes>,
    state: &State,
) -> Result<(), h2::Error> {
    let mut stream = None;
    while let Some(message) = incoming.next().await? {
        let question = State::json(&state.reflection_pool, "grpc.reflection.Request", &message);
        let text = |name: &str| question.get(name).and_then(Value::as_str);
        // One file for each question, without its imports, and nothing about Google's.
        let file = if let Some(symbol) = text("fileContainingSymbol") {
            state
                .pool
                .get_service_by_name(symbol)
                .map(|service| service.parent_file())
        } else {
            text("fileByFilename")
                .filter(|name| !name.starts_with("google/"))
                .and_then(|name| state.pool.get_file_by_name(name))
        };
        let answer = if text("listServices").is_some() {
            json!({"listServicesResponse": {"service": [
                {"name": "demo.Demo"}, {"name": "grpc.reflection.v1.ServerReflection"}
            ]}})
        } else {
            match file {
                Some(file) => json!({"fileDescriptorResponse": {
                    "fileDescriptorProto": [BASE64_STANDARD.encode(file.encode_to_vec())]
                }}),
                None => json!({"errorResponse": {"errorCode": 5, "errorMessage": "unknown"}}),
            }
        };
        if stream.is_none() {
            stream = Some(respond.send_response(response(&[]), false)?);
        }
        let bytes = State::bytes(&state.reflection_pool, "grpc.reflection.Response", answer);
        stream.as_mut().unwrap().send_data(bytes, false)?;
    }
    if let Some(stream) = stream {
        finish(stream, OK);
    }
    Ok(())
}

fn project() -> Project {
    let project = Project::new();
    write_protos(&project.root().join("protos"));
    project
}

fn status(response: &Response) -> GrpcStatus {
    response
        .conversation()
        .unwrap()
        .grpc_status
        .clone()
        .unwrap()
}

#[tokio::test]
async fn every_type_goes_there_and_back() {
    let server = GrpcServer::start(None).await;
    let project = project();
    let everything = json!({
        "aDouble": -0.5,
        "aFloat": 1.5,
        "anInt32": -2147483648i64,
        "anInt64": "-9223372036854775808",
        "aUint32": 4294967295u32,
        "aUint64": "18446744073709551615",
        "aSint32": -3,
        "aSint64": "-4",
        "aFixed32": 5,
        "aFixed64": "6",
        "aSfixed32": -7,
        "aSfixed64": "-8",
        "aBool": true,
        "aString": "ä \"quoted\"",
        "someBytes": "AQL/",
        "numbers": [1, 2, 300],
        "counts": {"one": 1, "two": 2},
        "points": {"-5": {"x": 1, "y": 2}},
        "color": "DARK_BLUE",
        "number": "7",
        "maybe": "",
        "time": "2026-01-02T03:04:05Z",
        "colors": ["RED", 9]
    });
    let result = project
        .run_one(&format!(
            "GRPC grpc://{}/demo.Demo/Echo\nX-Key: value\nContent-Type: application/json\nAuthorization: Bearer abc\n\n{everything}\n",
            server.address
        ))
        .await;
    assert!(!result.has_failed(), "{result:?}");
    let response = result.response.unwrap();
    let body = body_text(&response).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), everything);
    assert_eq!(response.mime_type().as_deref(), Some("application/json"));
    assert_eq!(response.status, 200);
    assert!(status(&response).is_ok());
    assert_eq!(
        response.conversation().unwrap().trailers["x-trailer"],
        "last"
    );
    let exchange = &response.exchanges[0];
    assert_eq!(exchange.headers["content-type"], "application/grpc+proto");
    assert_eq!(exchange.headers["x-head"], "first");
    assert!(exchange.url.starts_with("grpc://"), "{}", exchange.url);

    let call = &server.calls()[0];
    assert_eq!(call.messages, [everything]);
    for (name, value) in [
        ("x-key", "value"),
        ("authorization", "Bearer abc"),
        ("te", "trailers"),
        ("content-type", "application/grpc+proto"),
        ("user-agent", "test"),
    ] {
        assert_eq!(call.headers[name], value);
    }
    for name in [
        "content-length",
        "accept",
        "accept-encoding",
        "grpc-timeout",
    ] {
        assert!(!call.headers.contains_key(name), "{name}");
    }

    // The names of the file and numbers that are written as such are fine, too.
    let response = project
        .send(&server.request(
            "Echo",
            r#"{"an_int64": 5, "a_uint32": "6", "color": 1, "word": "x"}"#,
        ))
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&body_text(&response).await).unwrap(),
        json!({"anInt64": "5", "aUint32": 6, "color": "RED", "word": "x"})
    );
}

#[tokio::test]
async fn a_mistake_in_a_message_is_found_before_anything_is_sent() {
    let server = GrpcServer::start(Some("v1")).await;
    let project = project();
    project.write("bytes.bin", [0u8, 159]);
    for (request, part) in [
        (server.request("Echo", r#"{"nothing": 1}"#), "'nothing'"),
        (
            server.request("Echo", r#"{"anInt32": 3000000000}"#),
            "demo.Everything",
        ),
        (server.request("Echo", r#"{"color": "GREEN"}"#), "'GREEN'"),
        (
            server.request("Echo", r#"{"word": "a", "number": 1}"#),
            "oneof",
        ),
        (server.request("Echo", r#"{"word": "a""#), "line 1"),
        (server.request("Echo", "{} {}"), "trailing"),
        (server.request("Echo", "{}\n===\n{}"), "takes one message"),
        (server.request("Echo", "< bytes.bin"), "JSON"),
        (
            server.request("Sum", "{}\n=== wait-for-server\n{}"),
            "both directions",
        ),
        (format!("GRPC {}/demo.Demo\n", server.address), "a method"),
        (format!("GRPC {}\n", server.address), "a method"),
        (
            format!("GRPC ws://{}/demo.Demo/Echo\n", server.address),
            "grpc://",
        ),
    ] {
        let error = project.send_error(&request).await.to_string();
        assert!(error.contains(part), "{request}: {error}");
    }
    assert!(server.calls().is_empty());
    let error = project.send_error(&server.request("Missing", "{}")).await;
    let error = error.to_string();
    assert!(
        error.contains("\"Missing\"") && error.contains("Echo"),
        "{error}"
    );
}

#[tokio::test]
async fn messages_of_a_stream_arrive_one_by_one() {
    let server = GrpcServer::start(None).await;
    let project = project();
    let watcher = Watcher::default();
    let text = server.request("Count", r#"{"value": 3, "text": "a"}"#);
    let started = Instant::now();
    let report = project.run_with(&text, &watcher).await.unwrap();
    let response = report.results[0].response.as_ref().unwrap();
    assert_eq!(
        body_text(response).await,
        "{\"value\":1,\"text\":\"a\"}\n{\"value\":2,\"text\":\"a\"}\n{\"value\":3,\"text\":\"a\"}"
    );
    assert_eq!(
        response.mime_type().as_deref(),
        Some("application/x-ndjson")
    );
    assert_eq!(watcher.received().len(), 3);
    let times: Vec<_> = watcher
        .messages
        .lock()
        .iter()
        .filter(|message| message.direction == StreamDirection::Received)
        .map(|message| message.time)
        .collect();
    assert!(times[2].duration_since(times[0]).unwrap() >= Duration::from_millis(20));
    assert!(started.elapsed() >= Duration::from_millis(60));
}

#[tokio::test]
async fn a_client_streams_its_messages() {
    let server = GrpcServer::start(None).await;
    let project = project();
    let response = project
        .send(&server.request(
            "Sum",
            "{\"value\": 1}\n===\n{\"value\": 2}\n===\n{\"value\": 3}",
        ))
        .await;
    assert_eq!(body_text(&response).await, "{\n  \"sum\": \"6\"\n}");
    assert_eq!(server.calls()[0].messages.len(), 3);
    let response = project.send(&server.request("Sum", "")).await;
    assert_eq!(body_text(&response).await, "{}");

    let watcher = Watcher::keeping();
    let text = server.request("Sum", "{\"value\": 1}");
    let (report, ()) = tokio::join!(project.run_with(&text, &watcher), async {
        let handle = watcher.wait_for(0).await;
        assert!(handle.can_send());
        let error = handle.send("{\"valu\": 1}").unwrap_err().to_string();
        assert!(error.contains("'valu'"), "{error}");
        handle.send("{\"value\": 10}").unwrap();
        handle.finish();
        assert!(handle.send("{\"value\": 100}").is_err());
    });
    let report = report.unwrap();
    let response = report.results[0].response.as_ref().unwrap();
    assert_eq!(body_text(response).await, "{\n  \"sum\": \"11\"\n}");
    assert_eq!(
        texts(response, StreamDirection::Sent),
        ["{\"value\": 1}", "{\"value\": 10}"]
    );
}

#[tokio::test]
async fn both_sides_stream() {
    let server = GrpcServer::start(None).await;
    let project = project();
    let watcher = Watcher::keeping();
    let text = server.request(
        "Chat",
        "{\"value\": 1}\n=== wait-for-server\n{\"value\": 2}",
    );
    let (report, ()) = tokio::join!(project.run_with(&text, &watcher), async {
        let handle = watcher.wait_for(2).await;
        handle.send("{\"value\": 3}").unwrap();
        watcher.wait_for(3).await;
        handle.finish();
    });
    let report = report.unwrap();
    let response = report.results[0].response.as_ref().unwrap();
    assert!(!report.results[0].has_failed(), "{report:?}");
    assert_eq!(
        body_text(response).await,
        "{\"value\":2,\"text\":\"answer\"}\n{\"value\":4,\"text\":\"answer\"}\n{\"value\":6,\"text\":\"answer\"}"
    );
    let directions: Vec<_> = response
        .conversation()
        .unwrap()
        .messages
        .iter()
        .map(|message| message.direction)
        .collect();
    use StreamDirection::{Received, Sent};
    assert_eq!(directions, [Sent, Received, Sent, Received, Sent, Received]);
}

#[tokio::test]
async fn the_server_describes_its_services() {
    for version in ["v1", "v1alpha"] {
        let server = GrpcServer::start(Some(version)).await;
        let project = Project::new();
        let response = project
            .send(&server.request(
                "Echo",
                r#"{"color": "RED", "time": "2026-01-02T03:04:05Z"}"#,
            ))
            .await;
        assert_eq!(
            serde_json::from_str::<Value>(&body_text(&response).await).unwrap(),
            json!({"color": "RED", "time": "2026-01-02T03:04:05Z"})
        );

        project.write("test.http", format!("GRPC {}\n", server.address));
        let services = project
            .session
            .server_services(project.request("test.http"), &NoInteraction)
            .await
            .unwrap();
        assert_eq!(services.len(), 1);
        assert_eq!(services[0].name, "demo.Demo");
        let methods: Vec<_> = services[0]
            .methods
            .iter()
            .map(|method| {
                (
                    method.name.as_str(),
                    method.input.as_str(),
                    method.is_client_streaming,
                    method.is_server_streaming,
                )
            })
            .collect();
        assert_eq!(
            methods[..3],
            [
                ("Echo", "demo.Everything", false, false),
                ("Count", "demo.Item", false, true),
                ("Sum", "demo.Item", true, false),
            ]
        );

        let error = project
            .send_error(&format!("GRPC {}/demo.Other/Echo\n", server.address))
            .await
            .to_string();
        assert!(error.contains("demo.Demo"), "{error}");
    }

    let silent = GrpcServer::start(None).await;
    let error = Project::new()
        .send_error(&silent.request("Echo", "{}"))
        .await
        .to_string();
    assert!(
        error.contains("reflection") && error.contains(".proto"),
        "{error}"
    );
    assert!(silent.calls().is_empty());
}

#[tokio::test]
async fn proto_files_are_found_with_their_imports() {
    let server = GrpcServer::start(None).await;
    let project = Project::new();
    // The imports lie below another folder than the one of the service.
    write_protos(&project.root().join("shared"));
    std::fs::create_dir_all(project.root().join("api/v1")).unwrap();
    std::fs::rename(
        project.root().join("shared/demo.proto"),
        project.root().join("api/v1/demo.proto"),
    )
    .unwrap();
    let request = server.request("Echo", r#"{"color": "RED"}"#);
    let response = project.send(&request).await;
    assert_eq!(body_text(&response).await, "{\n  \"color\": \"RED\"\n}");

    project.write("test.http", &request);
    let services = project
        .session
        .proto_services(project.request("test.http"))
        .await
        .unwrap();
    assert_eq!(services.len(), 1);
    assert_eq!(services[0].name, "demo.Demo");
    assert_eq!(services[0].methods.len(), 5);
    assert!(services[0].methods[3].is_client_streaming);
    assert!(services[0].methods[3].is_server_streaming);

    std::fs::remove_file(project.root().join("shared/common/types.proto")).unwrap();
    let error = project.send_error(&request).await.to_string();
    assert!(
        error.contains("demo.proto") && error.contains("common/types.proto"),
        "{error}"
    );
    project.write("api/v1/demo.proto", "service Demo {\n  oops\n}");
    let error = project.send_error(&request).await.to_string();
    assert!(error.contains("demo.proto:2:"), "{error}");
}

#[tokio::test]
async fn a_failed_call_has_a_status_that_can_be_read() {
    let server = GrpcServer::start(None).await;
    let project = project();
    let result = project
        .run_one(&server.request("Count", r#"{"text": "fail at once"}"#))
        .await;
    // Like a status of HTTP, it is an answer.
    assert!(!result.has_failed(), "{result:?}");
    let response = result.response.unwrap();
    let found = status(&response);
    assert_eq!((found.code, found.name()), (5, "NOT_FOUND"));
    assert_eq!(found.message, "no such ä");
    assert_eq!(
        found.to_string(),
        "NOT_FOUND (5): The server didn't find what was asked for. no such ä"
    );
    assert!(response.body.is_empty());

    let response = project
        .send(&server.request("Count", r#"{"value": 1, "text": "then fail"}"#))
        .await;
    let found = status(&response);
    assert_eq!((found.code, found.name()), (7, "PERMISSION_DENIED"));
    assert_eq!(
        body_text(&response).await,
        "{\"value\":1,\"text\":\"then fail\"}"
    );

    let response = project
        .send(&server.request("Count", r#"{"value": 1, "text": "no status"}"#))
        .await;
    let error = response.body_error.as_deref().unwrap();
    assert!(error.contains("without a status"), "{error}");
    assert_eq!(response.conversation().unwrap().grpc_status, None);

    let error = project
        .send_error(&server.request("Count", r#"{"text": "html"}"#))
        .await
        .to_string();
    assert!(error.contains("404 Not Found"), "{error}");

    // A server that only speaks HTTP/1.1.
    let web = Server::start(|_| ok("")).await;
    let error = project
        .send_error(&format!("GRPC {}/demo.Demo/Echo\n", web.address))
        .await;
    assert!(matches!(error, HttpError::Connection { .. }), "{error}");
}

#[tokio::test]
async fn a_deadline_ends_a_call() {
    let server = GrpcServer::start(None).await;
    let project = project();
    let request = server.request("Count", r#"{"value": 1, "text": "then wait"}"#);
    let response = project.send(&format!("# @timeout 700 ms\n{request}")).await;
    assert_eq!(status(&response).name(), "DEADLINE_EXCEEDED");
    let error = response.body_error.as_deref().unwrap();
    assert!(error.contains("700 ms"), "{error}");
    assert_eq!(texts(&response, StreamDirection::Received).len(), 1);
    assert_eq!(server.calls()[0].headers["grpc-timeout"], "700m");

    let error = project
        .send_error(&format!(
            "GRPC {}/demo.Demo/Count\ngrpc-timeout: 300m\n\n{{\"text\": \"never\"}}\n",
            server.address
        ))
        .await;
    assert!(matches!(error, HttpError::Timeout { .. }), "{error}");
    assert_eq!(server.calls()[1].headers["grpc-timeout"], "300m");
}

#[tokio::test]
async fn a_stream_can_be_cancelled_in_the_middle() {
    let server = GrpcServer::start(None).await;
    let project = project();
    let watcher = Watcher::keeping();
    let text = server.request("Count", r#"{"value": 2, "text": "then wait"}"#);
    let (report, ()) = tokio::join!(project.run_with(&text, &watcher), async {
        let handle = watcher.wait_for(2).await;
        assert!(!handle.can_send());
        handle.close();
    });
    let report = report.unwrap();
    let result = &report.results[0];
    assert!(!result.has_failed(), "{result:?}");
    let response = result.response.as_ref().unwrap();
    assert_eq!(status(response).name(), "CANCELLED");
    assert_eq!(texts(response, StreamDirection::Received).len(), 2);

    // A client that goes away in the middle of its messages has not finished them.
    let watcher = Watcher::keeping();
    let text = server.request("Sum", "{\"value\": 1}");
    tokio::select! {
        report = project.run_with(&text, &watcher) => panic!("{report:?}"),
        () = async {
            while server.calls().len() < 2 || server.calls()[1].messages.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {}
    }
    server.wait_for_given_up(2).await;
}

#[tokio::test]
async fn broken_answers_are_explained() {
    let server = GrpcServer::start(None).await;
    let project = project();
    for (kind, part) in [
        ("compressed", "compressed"),
        ("flag", "not a gRPC message"),
        ("long", "4294967295 bytes"),
        ("short", "not complete"),
        ("wrong", "demo.Item"),
    ] {
        let response = project
            .send(&server.request("Broken", &format!("{{\"text\": \"{kind}\"}}")))
            .await;
        let error = response.body_error.as_deref().unwrap();
        assert!(error.contains(part), "{kind}: {error}");
        assert_eq!(
            texts(&response, StreamDirection::Received).len(),
            1,
            "{kind}"
        );
    }
    let result = project
        .run_one(&server.request("Broken", r#"{"text": "unknown"}"#))
        .await;
    assert!(!result.has_failed());
    assert!(result.notes[0].contains("demo.Item"), "{result:?}");
    let response = result.response.unwrap();
    assert_eq!(texts(&response, StreamDirection::Received).len(), 2);
}

#[tokio::test]
async fn calls_follow_the_rules_for_certificates() {
    let other = tls_config(
        include_bytes!("../../test_data/other.pem"),
        include_bytes!("../../test_data/other.key"),
        false,
    );
    let refused = GrpcServer::start_with(None, Some(other)).await;
    let trusted = GrpcServer::start_with(None, Some(server_config())).await;
    let mut project = project();
    let request = |server: &GrpcServer| {
        format!(
            "GRPC grpcs://{}/demo.Demo/Sum\n\n{{\"value\": 1}}\n",
            server.address
        )
    };
    let response = project.send(&request(&trusted)).await;
    assert_eq!(response.certificate(), CertificateCheck::Accepted);
    let error = project.send_error(&request(&refused)).await;
    assert!(matches!(error, HttpError::Certificate { .. }), "{error}");
    assert!(refused.calls().is_empty());

    project
        .private_environment(r#"{"dev": {"SSLConfiguration": {"verifyHostCertificate": false}}}"#);
    let response = project.send(&request(&refused)).await;
    assert_eq!(response.certificate(), CertificateCheck::Skipped);
    assert_eq!(refused.calls().len(), 1);
}

#[tokio::test]
async fn one_answer_can_take_too_long() {
    // Takes every call and answers none.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = silent.local_addr().unwrap();
    let project = Project::with(
        ClientSettings {
            read_timeout: Duration::from_millis(300),
            ..settings()
        },
        None,
    );
    write_protos(&project.root());
    let task = tokio::spawn(async move {
        let (stream, _) = silent.accept().await.unwrap();
        let mut connection = h2::server::handshake(stream).await.unwrap();
        let mut open = Vec::new();
        while let Some(Ok(call)) = connection.accept().await {
            open.push(call);
        }
    });
    let error = project
        .send_error(&format!("GRPC {address}/demo.Demo/Echo\n\n{{}}\n"))
        .await;
    assert!(matches!(error, HttpError::Timeout { .. }), "{error}");
    task.abort();
}

#[tokio::test]
async fn the_history_of_calls_has_no_secrets() {
    let server = GrpcServer::start(None).await;
    let mut project = project();
    project.private_environment(r#"{"dev": {"token": "tok-123456"}}"#);
    let result = project
        .run_one(&format!(
            "GRPC {}/demo.Demo/Count\nX-Key: {{{{token}}}}\nAuthorization: Bearer written-out\n\n{{\"value\": 1, \"text\": \"{{{{token}}}}\"}}\n",
            server.address
        ))
        .await;
    assert!(!result.has_failed(), "{result:?}");
    let call = &server.calls()[0];
    assert_eq!(call.path, "/demo.Demo/Count");
    assert_eq!(call.headers["x-key"], "tok-123456");
    assert_eq!(call.headers["authorization"], "Bearer written-out");
    assert_eq!(call.messages[0]["text"], "tok-123456");
    assert!(result.history_file.is_some());
    assert_masked(&project, &["tok-123456", "written-out"]);
    let log = project.log();
    assert!(log.starts_with("GRPC 127.0.0.1:"), "{log}");
    assert!(log.contains("\"text\": \"{{token}}\""), "{log}");
}
