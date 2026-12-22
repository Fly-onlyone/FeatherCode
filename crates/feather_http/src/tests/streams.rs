use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt as _, SinkExt as _, StreamExt as _};
use parking_lot::Mutex;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response as Answer};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use super::server::{Reply, Server, ok, reply, server_config, tls_config};
use super::{Project, Watcher, assert_masked, body_text, settings, texts};
use crate::{
    CertificateCheck, ClientSettings, HttpError, NoInteraction, OutgoingMessage, ServerEvent,
    StreamContent, StreamDirection,
};

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

type ServerSocket = WebSocketStream<Box<dyn Stream>>;
type Behavior = Arc<dyn Fn(ServerSocket, Heard) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone, Default)]
struct Heard {
    messages: Arc<Mutex<Vec<Message>>>,
    heads: Arc<Mutex<Vec<Request>>>,
}

impl Heard {
    fn texts(&self) -> Vec<String> {
        self.messages
            .lock()
            .iter()
            .filter(|message| message.is_text())
            .map(ToString::to_string)
            .collect()
    }

    fn header(&self, name: &str) -> Option<String> {
        let heads = self.heads.lock();
        let value = heads.first()?.headers().get(name)?;
        Some(value.to_str().unwrap().to_string())
    }

    /// The close frame of the client, once it has come.
    async fn close(&self) -> Option<CloseFrame> {
        for _ in 0..1000 {
            let last = self.messages.lock().last().cloned();
            if let Some(Message::Close(frame)) = last {
                return frame;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the client did not close: {:?}", self.messages.lock());
    }
}

struct SocketServer {
    address: SocketAddr,
    heard: Heard,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for SocketServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SocketServer {
    async fn start<F>(behavior: impl Fn(ServerSocket, Heard) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        Self::start_with(
            None,
            "",
            Arc::new(move |socket: ServerSocket, heard: Heard| behavior(socket, heard).boxed()),
        )
        .await
    }

    /// Answers with the subprotocol, unless it is empty.
    #[expect(clippy::result_large_err, reason = "tungstenite wants this type")]
    async fn start_with(
        tls: Option<rustls::ServerConfig>,
        protocol: &'static str,
        behavior: Behavior,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let heard = Heard::default();
        let acceptor = tls.map(|config| TlsAcceptor::from(Arc::new(config)));
        let task = tokio::spawn({
            let heard = heard.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let stream: Box<dyn Stream> = match &acceptor {
                        Some(acceptor) => match acceptor.accept(stream).await {
                            Ok(stream) => Box::new(stream),
                            Err(_) => continue,
                        },
                        None => Box::new(stream),
                    };
                    let heads = heard.heads.clone();
                    let socket = tokio_tungstenite::accept_hdr_async(
                        stream,
                        move |request: &Request, mut answer: Answer| {
                            heads.lock().push(request.clone());
                            if !protocol.is_empty() {
                                answer.headers_mut().insert(
                                    "sec-websocket-protocol",
                                    http::HeaderValue::from_static(protocol),
                                );
                            }
                            Ok(answer)
                        },
                    )
                    .await
                    .unwrap();
                    tokio::spawn(behavior(socket, heard.clone()));
                }
            }
        });
        Self {
            address,
            heard,
            task,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("ws://{}{path}", self.address)
    }
}

/// Answers every message with the same one, until the client closes.
async fn echo(mut socket: ServerSocket, heard: Heard) {
    while let Some(Ok(message)) = socket.next().await {
        heard.messages.lock().push(message.clone());
        if (message.is_text() || message.is_binary()) && socket.send(message).await.is_err() {
            return;
        }
    }
}

/// Closes after the given number of messages.
async fn echo_and_close(mut socket: ServerSocket, heard: Heard, count: usize) {
    for _ in 0..count {
        let message = socket.next().await.unwrap().unwrap();
        heard.messages.lock().push(message.clone());
        socket.send(message).await.unwrap();
    }
    socket
        .close(Some(CloseFrame {
            code: CloseCode::Library(4001),
            reason: "enough".into(),
        }))
        .await
        .unwrap();
    while let Some(Ok(message)) = socket.next().await {
        heard.messages.lock().push(message);
    }
}

fn text(content: &str) -> StreamContent {
    StreamContent::Text(content.to_string())
}

fn closed(code: Option<u16>, reason: &str) -> StreamContent {
    StreamContent::Closed {
        code,
        reason: reason.to_string(),
    }
}

#[tokio::test]
async fn sends_the_messages_of_the_file_in_their_order() {
    let server = SocketServer::start(|socket, heard| echo_and_close(socket, heard, 4)).await;
    let project = Project::new();
    project.write("picture.bin", [0u8, 159, 146, 150]);
    project.write("message.txt", "from {{who}}\n===\nstill the same");
    let watcher = Watcher::default();
    let report = project
        .run_with(
            &format!(
                "@who = Ada\nWEBSOCKET {}\nContent-Type: application/json\nAuthorization: Basic me secret\nSec-WebSocket-Protocol: one, two\nSec-WebSocket-Extensions: permessage-deflate\n\n\
                 {{\n  \"name\": \"{{{{who}}}}\"\n}}\n===  // message separator\n\n===\n< message.txt\n=== wait-for-server\n=== wait-for-server  // twice\n< picture.bin\n===\n====\nlast\n",
                server.url("/chat?x=a b")
            ),
            &watcher,
        )
        .await
        .unwrap();
    let result = &report.results[0];
    let response = result.response.as_ref().unwrap();
    assert_eq!(response.status, 101);
    assert_eq!(response.body_error, None);
    assert!(!result.has_failed());
    let from_file = "from Ada\n===\nstill the same";
    let expected = [
        text("{\n  \"name\": \"Ada\"\n}"),
        text(from_file),
        StreamContent::Binary(Bytes::from_static(&[0, 159, 146, 150])),
        text("====\nlast"),
        closed(Some(4001), "enough"),
    ];
    assert_eq!(watcher.received(), expected);
    assert_eq!(
        body_text(response).await,
        format!(
            "{{\n  \"name\": \"Ada\"\n}}\n===\n{from_file}\n===\n<binary message, 4 bytes>\n===\n====\nlast"
        )
    );
    assert_eq!(response.mime_type().as_deref(), Some("text/plain"));
    assert_eq!(
        *watcher.messages.lock(),
        response.conversation().unwrap().messages
    );
    assert_eq!(
        server.heard.header("sec-websocket-protocol").as_deref(),
        Some("one, two")
    );
    assert_eq!(
        server.heard.header("authorization").as_deref(),
        Some("Basic bWU6c2VjcmV0")
    );
    assert_eq!(server.heard.header("sec-websocket-extensions"), None);
    assert_eq!(server.heard.header("content-type"), None);
    assert_eq!(
        server.heard.heads.lock()[0].uri().to_string(),
        "/chat?x=a%20b"
    );
    assert!(result.notes[0].contains("Sec-WebSocket-Extensions"));
    assert!(response.exchanges[0].url.starts_with("ws://"));
    // The client answers the end with the same code.
    let close = server.heard.close().await.unwrap();
    assert_eq!(u16::from(close.code), 4001);
}

#[tokio::test]
async fn the_next_message_waits_for_the_answers() {
    // Answers the first two messages together.
    let server = SocketServer::start(|mut socket, heard| async move {
        for _ in 0..2 {
            let message = socket.next().await.unwrap().unwrap();
            heard.messages.lock().push(message);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), socket.next())
                .await
                .is_err()
        );
        socket.send(Message::text("one")).await.unwrap();
        socket
            .send(Message::Ping(Bytes::from_static(b"p")))
            .await
            .unwrap();
        // The answer to the ping is not the third message.
        let pong = socket.next().await.unwrap().unwrap();
        assert_eq!(pong, Message::Pong(Bytes::from_static(b"p")));
        socket.send(Message::text("two")).await.unwrap();
        let message = socket.next().await.unwrap().unwrap();
        heard.messages.lock().push(message);
        socket.close(None).await.unwrap();
        while socket.next().await.is_some() {}
    })
    .await;
    let project = Project::new();
    let response = project
        .send(&format!(
            "WEBSOCKET {}\n\na\n===\nb\n=== wait-for-server\n=== wait-for-server\nc\n",
            server.url("/")
        ))
        .await;
    assert_eq!(server.heard.texts(), ["a", "b", "c"]);
    assert_eq!(response.body_error, None);
    let contents: Vec<_> = response
        .conversation()
        .unwrap()
        .messages
        .iter()
        .filter(|message| message.direction == StreamDirection::Received)
        .map(|message| message.content.clone())
        .collect();
    assert_eq!(
        contents,
        [
            text("one"),
            StreamContent::Ping(Bytes::from_static(b"p")),
            text("two"),
            closed(None, "")
        ]
    );
}

#[tokio::test]
async fn the_user_sends_messages_and_closes_with_a_code() {
    let server = SocketServer::start(echo).await;
    let project = Project::with(
        ClientSettings {
            read_timeout: Duration::from_millis(500),
            ..settings()
        },
        None,
    );
    let watcher = Watcher::keeping();
    let text = format!("WEBSOCKET {}\n\nfrom the file\n", server.url("/"));
    let (report, handle) = tokio::join!(project.run_with(&text, &watcher), async {
        let handle = watcher.wait_for(1).await;
        // Longer than the read timeout, which does not count while somebody can send.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(handle.can_send());
        handle.send("typed").unwrap();
        handle
            .send(OutgoingMessage::Binary(Bytes::from_static(&[1, 255])))
            .unwrap();
        watcher.wait_for(3).await;
        assert!(handle.close_with(1005, "").is_err());
        handle.close_with(3000, "goodbye").unwrap();
        assert!(handle.send("too late").is_err());
        handle
    });
    let report = report.unwrap();
    let response = report.results[0].response.as_ref().unwrap();
    assert_eq!(response.body_error, None);
    assert_eq!(
        texts(response, StreamDirection::Received),
        ["from the file", "typed"]
    );
    assert_eq!(
        body_text(response).await,
        "from the file\n===\ntyped\n===\n<binary message, 2 bytes>"
    );
    let close = server.heard.close().await.unwrap();
    assert_eq!(
        (u16::from(close.code), close.reason.as_str()),
        (3000, "goodbye")
    );
    assert!(!handle.is_open());
}

#[tokio::test]
async fn a_silent_socket_is_closed_when_nobody_can_send() {
    let server = SocketServer::start(echo).await;
    let project = Project::new();
    let result = project
        .run_one(&format!(
            "# @timeout 500 ms\nWEBSOCKET {}\n\nhello\n",
            server.url("/")
        ))
        .await;
    assert!(!result.has_failed(), "{result:?}");
    let close = server.heard.close().await.unwrap();
    assert_eq!(u16::from(close.code), 1000);

    let quiet = SocketServer::start(|mut socket, _| async move {
        while let Some(Ok(_)) = socket.next().await {}
    })
    .await;
    let result = project
        .run_one(&format!(
            "# @timeout 500 ms\nWEBSOCKET {}\n\nhello\n=== wait-for-server\nmore\n",
            quiet.url("/")
        ))
        .await;
    let response = result.response.as_ref().unwrap();
    let error = response.body_error.as_deref().unwrap();
    assert!(
        error.contains("500 ms") && error.contains("wait-for-server"),
        "{error}"
    );
    assert!(result.has_failed());
}

#[tokio::test]
async fn a_server_that_does_not_open_a_socket_is_shown() {
    let accept = |received: &super::server::Received| {
        derive_accept_key(received.header("sec-websocket-key").unwrap().as_bytes())
    };
    let server = Server::start(move |received| {
        let accepted = |key: &str, more: &str| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {key}\r\n{more}\r\n"
            )
            .into_bytes()
        };
        let key = accept(received);
        let with = |frame: &[u8]| [accepted(&key, ""), frame.to_vec()].concat();
        Reply::Bytes(match received.path() {
            "/moved" => reply("302 Found", "Location: /denied\r\nSet-Cookie: a=1\r\n", "")
                .into_bytes(),
            "/denied" => reply("403 Forbidden", "", "not you").into_bytes(),
            "/other" => {
                b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n"
                    .to_vec()
            }
            "/key" => accepted("wrong", ""),
            "/protocol" => accepted(&key, "Sec-WebSocket-Protocol: other\r\n"),
            "/lost" => with(b"\x81\x02hi"),
            "/masked" => with(b"\x81\x82\x01\x02\x03\x04ab"),
            "/reserved" => with(b"\xc1\x02hi"),
            "/text" => with(b"\x81\x01\xff"),
            "/long" => with(b"\x82\x7f\x00\x00\x00\x01\x00\x00\x00\x00"),
            path => panic!("{path}"),
        })
    })
    .await;
    let url = format!("ws://{}", server.address);
    let project = Project::new();

    let response = project.send(&format!("WEBSOCKET {url}/moved\n")).await;
    assert_eq!(response.status, 403);
    assert_eq!(body_text(&response).await, "not you");
    let error = response.body_error.as_deref().unwrap();
    assert!(error.contains("403 Forbidden"), "{error}");
    assert_eq!(server.paths(), ["/moved", "/denied"]);
    assert_eq!(server.received()[1].header("cookie"), Some("a=1"));

    for (path, part) in [
        ("other", "another protocol"),
        ("key", "Sec-WebSocket-Accept"),
        ("protocol", "subprotocol"),
    ] {
        let error = project
            .send_error(&format!("WEBSOCKET {url}/{path}\n"))
            .await;
        assert!(matches!(error, HttpError::Protocol(_)), "{error}");
        assert!(error.to_string().contains(part), "{error}");
    }

    let response = project.send(&format!("WEBSOCKET {url}/lost\n")).await;
    assert_eq!(body_text(&response).await, "hi");
    let error = response.body_error.as_deref().unwrap();
    assert!(error.contains("without closing"), "{error}");
    for (path, part) in [
        ("masked", "rules"),
        ("reserved", "rules"),
        ("text", "UTF-8"),
        ("long", "64 MB"),
    ] {
        let response = project.send(&format!("WEBSOCKET {url}/{path}\n")).await;
        let error = response.body_error.as_deref().unwrap();
        assert!(error.contains(part), "{path}: {error}");
    }
}

#[tokio::test]
async fn a_mistake_in_the_messages_is_found_before_anything_is_sent() {
    let server = SocketServer::start(echo).await;
    let project = Project::new();
    for (body, part) in [
        ("a\n=== wait-for-sever\nb", "wait-for-sever"),
        ("< missing.txt", "missing.txt"),
        ("{{nothing}}", "nothing"),
    ] {
        let error = project
            .send_error(&format!("WEBSOCKET {}\n\n{body}\n", server.url("/")))
            .await
            .to_string();
        assert!(error.contains(part), "{error}");
    }
    assert!(server.heard.heads.lock().is_empty());

    // A line that comes from a variable is data.
    let mut project = Project::new();
    project.private_environment(r#"{"dev": {"value": "a\n===\nb"}}"#);
    let response = project
        .send(&format!(
            "# @timeout 500 ms\nWEBSOCKET {}\n\n{{{{value}}}}\n",
            server.url("/")
        ))
        .await;
    assert_eq!(texts(&response, StreamDirection::Sent), ["a\n===\nb"]);
}

#[tokio::test]
async fn sockets_follow_the_rules_for_certificates() {
    let config = tls_config(
        include_bytes!("../../test_data/other.pem"),
        include_bytes!("../../test_data/other.key"),
        false,
    );
    let refused = SocketServer::start_with(
        Some(config),
        "",
        Arc::new(|socket: ServerSocket, heard: Heard| echo_and_close(socket, heard, 1).boxed()),
    )
    .await;
    let trusted = SocketServer::start_with(
        Some(server_config()),
        "",
        Arc::new(|socket: ServerSocket, heard: Heard| echo_and_close(socket, heard, 1).boxed()),
    )
    .await;
    let mut project = Project::new();
    let request = |server: &SocketServer| format!("WEBSOCKET wss://{}/\n\nhello\n", server.address);
    let response = project.send(&request(&trusted)).await;
    assert_eq!(response.certificate(), CertificateCheck::Accepted);
    let error = project.send_error(&request(&refused)).await;
    assert!(matches!(error, HttpError::Certificate { .. }), "{error}");
    assert!(refused.heard.heads.lock().is_empty());

    project
        .private_environment(r#"{"dev": {"SSLConfiguration": {"verifyHostCertificate": false}}}"#);
    let response = project.send(&request(&refused)).await;
    assert_eq!(response.certificate(), CertificateCheck::Skipped);
    assert_eq!(body_text(&response).await, "hello");
}

#[tokio::test]
async fn an_event_stream_may_be_quiet_for_long() {
    let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n".to_vec();
    let server = Server::start(move |_| {
        Reply::Slowly(
            Duration::from_millis(200),
            vec![
                head.clone(),
                b"id: 1\ndata: fir".to_vec(),
                // Quiet for longer than the read timeout.
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                b"st\n\nevent: up".to_vec(),
                b"date\ndata: second\n\n".to_vec(),
            ],
        )
    })
    .await;
    let project = Project::with(
        ClientSettings {
            read_timeout: Duration::from_millis(1000),
            ..settings()
        },
        None,
    );
    let watcher = Watcher::default();
    let text = format!("GET {}\n", server.url("/"));
    let report = project.run_with(&text, &watcher).await.unwrap();
    let response = report.results[0].response.as_ref().unwrap();
    assert_eq!(response.body_error, None);
    let event = |id: &str, name: Option<&str>, data: &str| {
        StreamContent::Event(ServerEvent {
            id: Some(id.to_string()),
            name: name.map(str::to_string),
            data: data.to_string(),
            retry: None,
        })
    };
    assert_eq!(
        watcher.received(),
        [
            event("1", None, "first"),
            event("1", Some("update"), "second")
        ]
    );
    assert_eq!(
        body_text(response).await,
        "id: 1\ndata: first\n\nevent: update\ndata: second\n\n"
    );
}

#[tokio::test]
async fn an_endless_stream_ends_when_the_user_wants() {
    let server = Server::start(|_| {
        let mut parts = vec![
            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n{\"n\":0}\n{\"n\""
                .to_vec(),
        ];
        parts.extend((1..500).map(|number| format!(":{number}}}\n{{\"n\"").into_bytes()));
        Reply::Slowly(Duration::from_millis(20), parts)
    })
    .await;
    let project = Project::new();
    let watcher = Watcher::keeping();
    let text = format!("GET {}\n", server.url("/"));
    let (report, ()) = tokio::join!(project.run_with(&text, &watcher), async {
        let handle = watcher.wait_for(3).await;
        assert!(!handle.can_send());
        assert!(handle.send("x").is_err());
        handle.close();
    });
    let report = report.unwrap();
    let result = &report.results[0];
    let response = result.response.as_ref().unwrap();
    assert_eq!(response.body_error, None);
    let body = body_text(response).await;
    assert!(
        body.starts_with("{\"n\":0}\n{\"n\":1}\n{\"n\":2}\n"),
        "{body}"
    );
    // The piece of a line at the end is no message.
    for message in texts(response, StreamDirection::Received) {
        assert!(message.ends_with('}'), "{message}");
    }
    assert!(result.history_file.is_some());
    server.wait_for_given_up().await;

    // `@timeout` counts for a stream, too.
    let quiet = Server::start(|_| {
        Reply::Slowly(
            Duration::from_millis(400),
            vec![
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: a\n\n".to_vec(),
                b"data: b\n\n".to_vec(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                b"data: c\n\n".to_vec(),
            ],
        )
    })
    .await;
    let response = project
        .send(&format!("# @timeout 1000 ms\nGET {}\n", quiet.url("/")))
        .await;
    assert_eq!(body_text(&response).await, "data: a\n\ndata: b\n\n");
    let error = response.body_error.as_deref().unwrap();
    assert!(error.contains("1 s"), "{error}");
}

#[tokio::test]
async fn only_the_first_messages_are_listed_when_there_are_many() {
    let server = Server::start(|_| {
        let body: String = (0..100).map(|number| format!("{number}\n")).collect();
        reply("200 OK", "Content-Type: application/x-ndjson\r\n", &body)
    })
    .await;
    let project = Project::with(
        ClientSettings {
            memory_limit: 1500,
            ..settings()
        },
        None,
    );
    let watcher = Watcher::default();
    let text = format!("GET {}\n", server.url("/"));
    let report = project.run_with(&text, &watcher).await.unwrap();
    let result = &report.results[0];
    let response = result.response.as_ref().unwrap();
    assert_eq!(watcher.received().len(), 100);
    let conversation = response.conversation().unwrap();
    assert!(!conversation.messages.is_empty());
    assert_eq!(
        conversation.messages.len() + conversation.messages_left_out,
        100
    );
    assert!(result.notes[0].contains("list of messages"), "{result:?}");
    assert_eq!(body_text(response).await.lines().count(), 100);
}

#[tokio::test]
async fn graphql_goes_over_http() {
    let server = Server::start(|_| {
        reply(
            "200 OK",
            "Content-Type: application/json\r\n",
            "{\"data\":{\"token\":\"tok-123456\"}}",
        )
    })
    .await;
    let project = Project::new();
    let result = project
        .run_one(&format!(
            "GRAPHQL {}\n\nquery Find($name: String) {{\n  find(name: $name) {{ id }}\n}}\n\n{{\n  \"name\": \"tok-123456\", \"n\": [1]\n}}\n",
            server.url("/graphql")
        ))
        .await;
    assert!(!result.has_failed(), "{result:?}");
    let received = &server.received()[0];
    assert_eq!(received.method(), "POST");
    assert_eq!(received.header("content-type"), Some("application/json"));
    assert_eq!(
        serde_json::from_str::<Value>(&received.text()).unwrap(),
        json!({
            "query": "query Find($name: String) {\n  find(name: $name) { id }\n}",
            "variables": {"name": "tok-123456", "n": [1]},
            "operationName": "Find"
        })
    );
    assert!(
        project.log().starts_with("GRAPHQL http://"),
        "{}",
        project.log()
    );
    assert!(project.log().contains("query Find"));

    // It can become a cURL command, a WebSocket can't.
    let command = project
        .session
        .to_curl(project.request("test.http"))
        .unwrap();
    assert!(command.contains("operationName"), "{command}");
    project.write("socket.http", "WEBSOCKET ws://x.test/\n");
    assert!(
        project
            .session
            .to_curl(project.request("socket.http"))
            .is_err()
    );
}

/// Plays the server of a subscription. `script` answers the operation.
async fn graphql_server(
    protocol: &'static str,
    script: impl Fn(Value) -> Vec<Message> + Clone + Send + Sync + 'static,
) -> SocketServer {
    SocketServer::start_with(
        None,
        protocol,
        Arc::new(move |mut socket: ServerSocket, heard: Heard| {
            let script = script.clone();
            async move {
                while let Some(Ok(message)) = socket.next().await {
                    heard.messages.lock().push(message.clone());
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let value: Value = serde_json::from_str(&text).unwrap();
                    let answers = match value["type"].as_str().unwrap() {
                        "connection_init" => vec![
                            Message::text(json!({"type": "connection_ack"}).to_string()),
                            Message::text(json!({"type": "ping"}).to_string()),
                        ],
                        "subscribe" | "start" => script(value),
                        _ => Vec::new(),
                    };
                    for answer in answers {
                        socket.send(answer).await.unwrap();
                    }
                }
            }
            .boxed()
        }),
    )
    .await
}

fn answer(kind: &str, payload: Value) -> Message {
    Message::text(json!({"id": "1", "type": kind, "payload": payload}).to_string())
}

#[tokio::test]
async fn a_subscription_goes_over_a_socket() {
    for (protocol, start, next) in [
        ("graphql-transport-ws", "subscribe", "next"),
        ("graphql-ws", "start", "data"),
    ] {
        let server = graphql_server(protocol, move |_| {
            vec![
                answer(next, json!({"data": {"n": 1}})),
                answer(next, json!({"data": {"n": 2}})),
                Message::text(json!({"id": "1", "type": "complete"}).to_string()),
            ]
        })
        .await;
        let project = Project::new();
        let watcher = Watcher::default();
        let text = format!(
            "GRAPHQL {}\n\nsubscription Numbers($to: Int) {{ n(to: $to) }}\n\n{{\"to\": 2}}\n",
            server.url("/")
        );
        let report = project.run_with(&text, &watcher).await.unwrap();
        let result = &report.results[0];
        assert!(!result.has_failed(), "{result:?}");
        let response = result.response.as_ref().unwrap();
        assert_eq!(
            texts(response, StreamDirection::Received),
            [r#"{"data":{"n":1}}"#, r#"{"data":{"n":2}}"#]
        );
        assert_eq!(
            body_text(response).await,
            "{\"data\":{\"n\":1}}\n{\"data\":{\"n\":2}}"
        );
        assert_eq!(
            server.heard.header("sec-websocket-protocol").as_deref(),
            Some("graphql-transport-ws, graphql-ws")
        );
        let started: Vec<Value> = server
            .heard
            .texts()
            .iter()
            .map(|text| serde_json::from_str(text).unwrap())
            .filter(|message: &Value| message["type"] == start)
            .collect();
        assert_eq!(
            started,
            [json!({
                "id": "1",
                "type": start,
                "payload": {
                    "query": "subscription Numbers($to: Int) { n(to: $to) }",
                    "variables": {"to": 2},
                    "operationName": "Numbers"
                }
            })]
        );
        let close = server.heard.close().await.unwrap();
        assert_eq!(u16::from(close.code), 1000);
        assert!(
            server
                .heard
                .texts()
                .iter()
                .any(|text| text.contains("pong"))
        );
    }
}

#[tokio::test]
async fn a_subscription_can_fail_or_be_ended() {
    let project = Project::new();
    let request =
        |server: &SocketServer| format!("GRAPHQL {}\n\nsubscription {{ n }}\n", server.url("/"));
    let refusing = graphql_server("graphql-transport-ws", |_| {
        vec![answer("error", json!([{"message": "no field n"}]))]
    })
    .await;
    let response = project.send(&request(&refusing)).await;
    let error = response.body_error.as_deref().unwrap();
    assert!(error.contains("no field n"), "{error}");

    let closing = graphql_server("graphql-transport-ws", |_| {
        vec![
            answer("next", json!({"data": 1})),
            Message::Close(Some(CloseFrame {
                code: CloseCode::Library(4403),
                reason: "Forbidden".into(),
            })),
        ]
    })
    .await;
    let response = project.send(&request(&closing)).await;
    let error = response.body_error.as_deref().unwrap();
    assert!(
        error.contains("4403") && error.contains("Forbidden"),
        "{error}"
    );
    assert_eq!(body_text(&response).await, "{\"data\":1}");

    let endless = graphql_server("graphql-transport-ws", |_| {
        vec![answer("next", json!({"data": 1}))]
    })
    .await;
    let watcher = Watcher::keeping();
    let text = request(&endless);
    let (report, ()) = tokio::join!(project.run_with(&text, &watcher), async {
        watcher.wait_for(1).await.close();
    });
    let report = report.unwrap();
    assert!(!report.results[0].has_failed(), "{report:?}");
    endless.heard.close().await;
    let last_text = endless.heard.texts().pop().unwrap();
    assert!(last_text.contains("complete"), "{last_text}");
}

#[tokio::test]
async fn streams_of_an_untrusted_project_are_not_opened() {
    let sockets = SocketServer::start(echo).await;
    let server = Server::start(|_| ok("")).await;
    let project = Project::new();
    project.write(
        "test.http",
        format!(
            "WEBSOCKET {}\n\nhello\n###\nGRAPHQL {}\n\n{{ a }}\n###\nGRAPHQL {}\n\nsubscription {{ a }}\n###\nGRPC {}/a.B/C\n",
            sockets.url("/"),
            server.url("/"),
            sockets.url("/"),
            server.address,
        ),
    );
    let mut request = project.request("test.http");
    request.is_trusted = false;
    let error = project
        .session
        .run(request.clone(), &NoInteraction)
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::NotTrusted), "{error}");
    for error in [
        project
            .session
            .proto_services(request.clone())
            .await
            .unwrap_err(),
        project
            .session
            .server_services(request, &NoInteraction)
            .await
            .unwrap_err(),
    ] {
        assert!(matches!(error, HttpError::NotTrusted), "{error}");
    }
    assert!(sockets.heard.heads.lock().is_empty());
    assert!(server.received().is_empty());
    assert!(project.history().is_empty());
}

#[tokio::test]
async fn the_history_of_streams_has_no_secrets() {
    let sockets = SocketServer::start(|socket, heard| echo_and_close(socket, heard, 2)).await;
    let subscriptions = graphql_server("graphql-transport-ws", |_| {
        vec![
            answer("next", json!({"data": "tok-123456"})),
            Message::text(json!({"id": "1", "type": "complete"}).to_string()),
        ]
    })
    .await;
    let events = Server::start(|_| {
        reply(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            "data: tok-123456\n\n",
        )
    })
    .await;
    let mut project = Project::new();
    project.private_environment(r#"{"dev": {"token": "tok-123456"}}"#);
    let report = project
        .run(&format!(
            "WEBSOCKET {}\nAuthorization: Bearer {{{{token}}}}\n\n{{{{token}}}}\n===\ntok-123456\n\
             ###\nGRAPHQL {}\n\nsubscription {{ a(b: \"{{{{token}}}}\") }}\n\
             ###\nGET {}\nX-Token: {{{{token}}}}\n",
            sockets.url("/?key={{token}}"),
            subscriptions.url("/"),
            events.url("/"),
        ))
        .await;
    assert_eq!(report.results.len(), 3);
    for result in &report.results {
        assert!(!result.has_failed(), "{result:?}");
        assert!(result.history_file.is_some());
    }
    assert_eq!(sockets.heard.texts(), ["tok-123456", "tok-123456"]);
    assert_masked(&project, &["tok-123456"]);
    let log = project.log();
    assert!(log.contains("WEBSOCKET ws://"), "{log}");
    assert!(log.contains("\n\n{{token}}\n===\n***\n"), "{log}");
    let history = project.history();
    let socket_file = history
        .iter()
        .find(|(name, _)| name.contains(".101.") && name.ends_with(".txt"))
        .unwrap();
    assert_eq!(socket_file.1, b"***\n===\n***");
}
