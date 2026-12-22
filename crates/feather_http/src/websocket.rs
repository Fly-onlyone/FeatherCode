use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::SplitStream;
use futures::{SinkExt as _, StreamExt as _};
use http::header::{
    CONNECTION, CONTENT_TYPE, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_EXTENSIONS, SEC_WEBSOCKET_KEY,
    SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Version};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::error::{CapacityError, ProtocolError};
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{Message, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as SocketError, Utf8Bytes};

use crate::client::{
    ClientEvent, Exchange, PreparedRequest, Response, SendContext, finish_response, header_value,
    open_response,
};
use crate::error::{HttpError, describe_chain, describe_duration};
use crate::stream::{
    Conversation, MAXIMUM_MESSAGE, MessageLog, NORMAL_CLOSE, Outbox, OutgoingMessage,
    StreamCommand, StreamContent, StreamDirection, StreamHandle, StreamStep, Transcript,
    wait_until,
};

/// How long the server has to answer when the connection is being closed.
const CLOSE_WAIT: Duration = Duration::from_secs(3);

/// Turns the headers of the file into those of a request for a WebSocket.
pub(crate) fn add_handshake_headers(
    headers: &mut Vec<(HeaderName, HeaderValue)>,
    protocols: Option<&'static str>,
    notes: &mut Vec<String>,
) -> Result<(), HttpError> {
    if headers
        .iter()
        .any(|(name, _)| *name == SEC_WEBSOCKET_EXTENSIONS)
    {
        notes.push(
            "Sec-WebSocket-Extensions was left out, because the extensions of WebSocket are not supported."
                .to_string(),
        );
    }
    // The content type only tells the editor how to show the messages.
    headers.retain(|(name, _)| *name != SEC_WEBSOCKET_EXTENSIONS && *name != CONTENT_TYPE);
    let mut usual = vec![
        (CONNECTION, HeaderValue::from_static("Upgrade")),
        (UPGRADE, HeaderValue::from_static("websocket")),
        (SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13")),
        (SEC_WEBSOCKET_KEY, header_value(&generate_key())?),
    ];
    if let Some(protocols) = protocols {
        usual.push((SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(protocols)));
    }
    for (name, value) in usual {
        if !headers.iter().any(|(known, _)| *known == name) {
            headers.push((name, value));
        }
    }
    Ok(())
}

pub(crate) enum Opening {
    Open(Box<Socket>),
    /// The server answered like an ordinary web server. The answer says why.
    Refused(Box<Response>),
}

/// An open WebSocket. It reads while it writes, so that neither side can block the other.
pub(crate) struct Socket {
    queue: mpsc::UnboundedSender<Message>,
    writer: BoxFuture<'static, Result<(), SocketError>>,
    has_written_all: bool,
    incoming: SplitStream<WebSocketStream<TokioIo<Upgraded>>>,
    /// The subprotocol that the server chose.
    pub protocol: Option<String>,
    status: StatusCode,
    headers: HeaderMap,
    exchanges: Vec<Exchange>,
    started: Instant,
}

/// Asks the server to change the connection to a WebSocket, with the same redirects, cookies and
/// sign-ins as for any other request.
pub(crate) async fn open_socket(
    request: &PreparedRequest,
    context: &SendContext<'_>,
) -> Result<Opening, HttpError> {
    let mut opened = open_response(request, context).await?;
    let status = opened.open.status;
    if status != StatusCode::SWITCHING_PROTOCOLS {
        let mut response = finish_response(opened, request, context).await?;
        let refusal = format!("The server answered {status} and did not open a WebSocket.");
        response.body_error = Some(match response.body_error {
            Some(error) => format!("{refusal} {error}"),
            None => refusal,
        });
        return Ok(Opening::Refused(Box::new(response)));
    }
    let host = opened.target.authority();
    let protocol =
        check_handshake(&opened.request_headers, &opened.open.headers).map_err(|reason| {
            HttpError::Protocol(format!(
                "{host} did not open a WebSocket, because {reason}."
            ))
        })?;
    let broken = |message: String| HttpError::Connection {
        host: host.clone(),
        message,
    };
    let upgrade = opened
        .open
        .upgrade
        .take()
        .ok_or_else(|| broken("it did not change to a WebSocket".to_string()))?;
    let upgraded = upgrade
        .await
        .map_err(|error| broken(describe_chain(&error)))?;
    let headers = opened.open.headers.clone();
    (context.observer)(ClientEvent::Head {
        status,
        headers: headers.clone(),
    });
    let mut exchanges = opened.exchanges;
    exchanges.push(opened.open.into_exchange(
        &opened.method,
        &opened.target,
        opened.request_headers,
    ));
    for exchange in &mut exchanges {
        exchange.url = exchange.url.replacen("http", "ws", 1);
    }

    let config = WebSocketConfig::default()
        .max_message_size(Some(MAXIMUM_MESSAGE))
        .max_frame_size(Some(MAXIMUM_MESSAGE));
    let stream =
        WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Client, Some(config)).await;
    let (mut sink, incoming) = stream.split();
    let (queue, mut queued) = mpsc::unbounded_channel();
    let writer = async move {
        while let Some(message) = queued.recv().await {
            sink.send(message).await?;
        }
        Ok::<(), SocketError>(())
    };
    Ok(Opening::Open(Box::new(Socket {
        queue,
        writer: Box::pin(writer),
        has_written_all: false,
        incoming,
        protocol,
        status,
        headers,
        exchanges,
        started: Instant::now(),
    })))
}

/// Returns the subprotocol, or what is wrong with the answer.
fn check_handshake(
    sent: &[(HeaderName, HeaderValue)],
    received: &HeaderMap,
) -> Result<Option<String>, &'static str> {
    let is_websocket = received
        .get(UPGRADE)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"));
    if !is_websocket {
        return Err("it changed to another protocol");
    }
    let key = sent
        .iter()
        .find(|(name, _)| *name == SEC_WEBSOCKET_KEY)
        .map(|(_, value)| value.as_bytes())
        .unwrap_or_default();
    let accepts = received
        .get(SEC_WEBSOCKET_ACCEPT)
        .is_some_and(|value| value.as_bytes() == derive_accept_key(key).as_bytes());
    if !accepts {
        return Err("its answer does not belong to this request (Sec-WebSocket-Accept is wrong)");
    }
    if received.contains_key(SEC_WEBSOCKET_EXTENSIONS) {
        return Err("it uses an extension that was not offered");
    }
    let Some(protocol) = received.get(SEC_WEBSOCKET_PROTOCOL) else {
        return Ok(None);
    };
    let protocol = protocol.to_str().unwrap_or_default().trim();
    let is_offered = sent
        .iter()
        .filter(|(name, _)| *name == SEC_WEBSOCKET_PROTOCOL)
        .filter_map(|(_, value)| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|offered| offered.trim() == protocol);
    if is_offered {
        Ok(Some(protocol.to_string()))
    } else {
        Err("it uses a subprotocol that was not offered")
    }
}

impl Socket {
    pub fn send(&self, message: Message) {
        // The writer is only gone after an error that `next` reports.
        if self.queue.send(message).is_err() {
            log::debug!("a WebSocket message was not sent, because the connection is broken");
        }
    }

    pub fn close(&self, log: &mut MessageLog<'_>, code: u16, reason: &str) {
        self.send(Message::Close(Some(CloseFrame {
            code: CloseCode::from(code),
            reason: Utf8Bytes::from(reason),
        })));
        log.add(
            StreamDirection::Sent,
            StreamContent::Closed {
                code: Some(code),
                reason: reason.to_string(),
            },
        );
    }

    /// The next message, after everything that waits was sent as far as the server takes it.
    pub async fn next(&mut self) -> Option<Result<Message, SocketError>> {
        loop {
            tokio::select! {
                written = &mut self.writer, if !self.has_written_all => {
                    self.has_written_all = true;
                    match written {
                        // The other side closed the connection, which is read next.
                        Ok(())
                        | Err(
                            SocketError::ConnectionClosed
                            | SocketError::AlreadyClosed
                            | SocketError::Protocol(ProtocolError::SendAfterClosing),
                        ) => {}
                        Err(error) => return Some(Err(error)),
                    }
                }
                message = self.incoming.next() => return message,
            }
        }
    }

    pub async fn finish(
        mut self,
        content_type: &'static str,
        transcript: Transcript,
        conversation: Conversation,
        body_error: Option<String>,
    ) -> Result<Response, HttpError> {
        if let Some(exchange) = self.exchanges.last_mut() {
            let elapsed = self.started.elapsed();
            exchange.timing.download = Some(elapsed);
            exchange.timing.total += elapsed;
        }
        self.headers
            .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
        Ok(Response {
            status: self.status,
            version: Version::HTTP_11,
            headers: self.headers,
            body: transcript.finish(conversation).await?,
            body_error,
            exchanges: self.exchanges,
        })
    }
}

pub(crate) fn describe_error(error: &SocketError) -> String {
    match error {
        SocketError::ConnectionClosed
        | SocketError::AlreadyClosed
        | SocketError::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
            "The server ended the connection without closing the WebSocket.".to_string()
        }
        SocketError::Capacity(CapacityError::MessageTooLong { size, .. }) => format!(
            "The server sent a message of {size} bytes. At most {} MB are read.",
            MAXIMUM_MESSAGE / (1024 * 1024)
        ),
        SocketError::Utf8(_) => "The server sent a text message that is not UTF-8.".to_string(),
        SocketError::Protocol(error) => {
            format!("The server broke the rules of WebSocket: {error}.")
        }
        SocketError::Io(error) => format!("The connection broke: {}.", describe_chain(error)),
        error => format!("The connection broke: {error}."),
    }
}

/// Sends the messages of the file and of the user, and collects the answers until one side
/// closes the connection.
pub(crate) async fn run(
    request: &PreparedRequest,
    context: &SendContext<'_>,
    steps: &[StreamStep<OutgoingMessage>],
) -> Result<Response, HttpError> {
    let mut socket = match open_socket(request, context).await? {
        Opening::Refused(response) => return Ok(*response),
        Opening::Open(socket) => *socket,
    };
    let (handle, mut commands) =
        StreamHandle::new(Arc::new(|_: &OutgoingMessage| Ok(Bytes::new())));
    (context.observer)(ClientEvent::Opened(handle));
    let mut log = MessageLog::new(context);
    let mut transcript = Transcript::new(context.settings.memory_limit, "\n===\n");
    let mut outbox = Outbox::new(steps.iter().cloned());
    let mut is_closing = false;
    let mut last_activity = Instant::now();
    let mut failure = None;

    enum Next {
        Received(Option<Result<Message, SocketError>>),
        Command(Option<StreamCommand>),
        Silence,
    }

    loop {
        while !is_closing && let Some(message) = outbox.next_ready() {
            send_message(&socket, &mut log, message);
            last_activity = Instant::now();
        }
        let limit = if is_closing {
            Some(CLOSE_WAIT)
        } else if commands.is_open() {
            request.stream_timeout
        } else {
            Some(request.stream_timeout.unwrap_or(request.read_timeout))
        };
        let limit = limit.filter(|limit| !limit.is_zero());
        let next = tokio::select! {
            message = socket.next() => Next::Received(message),
            command = commands.next(), if !is_closing => Next::Command(command),
            () = wait_until(limit.map(|limit| last_activity + limit)) => Next::Silence,
        };
        match next {
            Next::Received(None) => break,
            Next::Received(Some(Err(error))) => {
                if !is_closing {
                    failure = Some(describe_error(&error));
                }
                break;
            }
            Next::Received(Some(Ok(message))) => {
                let content = match message {
                    Message::Text(text) => {
                        transcript.add(text.as_str()).await?;
                        StreamContent::Text(text.as_str().to_string())
                    }
                    Message::Binary(bytes) => {
                        transcript
                            .add(&format!("<binary message, {} bytes>", bytes.len()))
                            .await?;
                        StreamContent::Binary(bytes)
                    }
                    Message::Ping(bytes) => StreamContent::Ping(bytes),
                    Message::Pong(bytes) => StreamContent::Pong(bytes),
                    Message::Close(frame) => closed(frame),
                    Message::Frame(_) => continue,
                };
                match &content {
                    StreamContent::Text(_) | StreamContent::Binary(_) => {
                        outbox.note_received();
                        if !is_closing {
                            last_activity = Instant::now();
                        }
                    }
                    StreamContent::Closed { .. } if !is_closing => {
                        is_closing = true;
                        last_activity = Instant::now();
                    }
                    _ => {}
                }
                log.add(StreamDirection::Received, content);
            }
            Next::Command(Some(StreamCommand::Send(message, _))) => {
                send_message(&socket, &mut log, message);
                last_activity = Instant::now();
            }
            Next::Command(Some(command)) => {
                let (code, reason) = match command {
                    StreamCommand::Close(Some(frame)) => frame,
                    _ => (NORMAL_CLOSE, String::new()),
                };
                socket.close(&mut log, code, &reason);
                is_closing = true;
                last_activity = Instant::now();
            }
            // From now on only the server can keep the connection open.
            Next::Command(None) => last_activity = Instant::now(),
            Next::Silence if is_closing => break,
            Next::Silence => {
                if !outbox.is_done() {
                    failure = Some(format!(
                        "The server sent nothing for {}, so what follows \"=== wait-for-server\" was not sent.",
                        describe_duration(&limit.unwrap_or_default())
                    ));
                }
                socket.close(&mut log, NORMAL_CLOSE, "");
                is_closing = true;
                last_activity = Instant::now();
            }
        }
    }
    drop(commands);
    socket
        .finish(
            "text/plain; charset=utf-8",
            transcript,
            log.finish(),
            failure,
        )
        .await
}

fn send_message(socket: &Socket, log: &mut MessageLog<'_>, message: OutgoingMessage) {
    let content = match message {
        OutgoingMessage::Text(text) => {
            socket.send(Message::text(text.clone()));
            StreamContent::Text(text)
        }
        OutgoingMessage::Binary(bytes) => {
            socket.send(Message::binary(bytes.clone()));
            StreamContent::Binary(bytes)
        }
    };
    log.add(StreamDirection::Sent, content);
}

pub(crate) fn closed(frame: Option<CloseFrame>) -> StreamContent {
    match frame {
        Some(frame) => StreamContent::Closed {
            code: Some(frame.code.into()),
            reason: frame.reason.as_str().to_string(),
        },
        None => StreamContent::Closed {
            code: None,
            reason: String::new(),
        },
    }
}
