use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime};

use bytes::Bytes;
use http::HeaderMap;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::body::{BodyWriter, ResponseBody};
use crate::client::{ClientEvent, SendContext};
use crate::error::HttpError;
use crate::events::ServerEvent;
use crate::grpc::GrpcStatus;

/// The largest single message, so that a broken length does not fill the memory.
pub(crate) const MAXIMUM_MESSAGE: usize = 64 * 1024 * 1024;
/// What a message in the list needs besides its content, so that empty ones count, too.
const MESSAGE_OVERHEAD: usize = 128;
/// The space a close frame has for the reason.
const MAXIMUM_REASON: usize = 123;
pub(crate) const NORMAL_CLOSE: u16 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamDirection {
    Sent,
    Received,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamContent {
    /// Text of a WebSocket, a line of newline-delimited JSON, or a message of gRPC or GraphQL
    /// as JSON.
    Text(String),
    Binary(Bytes),
    /// One event of `text/event-stream`.
    Event(ServerEvent),
    /// Answered already.
    Ping(Bytes),
    Pong(Bytes),
    /// The end of a WebSocket. A side can leave out the code.
    Closed {
        code: Option<u16>,
        reason: String,
    },
}

impl StreamContent {
    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) | Self::Ping(bytes) | Self::Pong(bytes) => bytes.len(),
            Self::Event(event) => event.len(),
            Self::Closed { reason, .. } => reason.len(),
        }
    }
}

/// One message of a stream, in the order of the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamMessage {
    pub direction: StreamDirection,
    pub time: SystemTime,
    pub content: StreamContent,
}

/// What went over a stream until it ended. It is there for a stream that broke off, too.
#[derive(Clone, Debug, Default)]
pub struct Conversation {
    /// The first messages, up to the memory limit of the settings.
    pub messages: Vec<StreamMessage>,
    /// How many more there were. The text of the received ones is in the body.
    pub messages_left_out: usize,
    /// The headers that gRPC sends at the end.
    pub trailers: HeaderMap,
    /// The result of a gRPC call.
    pub grpc_status: Option<GrpcStatus>,
    /// Sentences for the user.
    pub(crate) notes: Vec<String>,
}

/// Something the user sends while a stream is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutgoingMessage {
    /// JSON for gRPC.
    Text(String),
    Binary(Bytes),
}

impl From<&str> for OutgoingMessage {
    fn from(text: &str) -> Self {
        Self::Text(text.to_string())
    }
}

impl From<String> for OutgoingMessage {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

pub(crate) enum StreamCommand {
    /// A message, and its bytes when the protocol does not send it as it is.
    Send(OutgoingMessage, Bytes),
    Finish,
    Close(Option<(u16, String)>),
}

/// Checks a message and turns it into what is sent.
type Encoder = dyn Fn(&OutgoingMessage) -> Result<Bytes, HttpError> + Send + Sync;

/// Controls a stream while `HttpSession::run` waits for its end.
///
/// A stream that can take messages stays open for them as long as a clone of its handle exists.
/// Without one, it ends after the messages of the file: a gRPC call at once, a WebSocket when
/// the server is silent for the read timeout.
#[derive(Clone)]
pub struct StreamHandle {
    commands: mpsc::UnboundedSender<StreamCommand>,
    encoder: Option<Arc<Encoder>>,
    is_finished: Arc<AtomicBool>,
}

impl fmt::Debug for StreamHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StreamHandle")
            .field("can_send", &self.can_send())
            .field("is_open", &self.is_open())
            .finish()
    }
}

impl StreamHandle {
    pub(crate) fn new(encoder: Arc<Encoder>) -> (Self, CommandQueue) {
        Self::with(Some(encoder))
    }

    pub(crate) fn receive_only() -> (Self, CommandQueue) {
        Self::with(None)
    }

    fn with(encoder: Option<Arc<Encoder>>) -> (Self, CommandQueue) {
        let (commands, receiver) = mpsc::unbounded_channel();
        let handle = Self {
            commands,
            encoder,
            is_finished: Arc::default(),
        };
        let queue = CommandQueue {
            receiver: Some(receiver),
        };
        (handle, queue)
    }

    /// Whether the stream did not end yet.
    pub fn is_open(&self) -> bool {
        !self.commands.is_closed()
    }

    /// Whether [`StreamHandle::send`] is possible: for a WebSocket, and for a gRPC method that
    /// takes a stream.
    pub fn can_send(&self) -> bool {
        self.encoder.is_some() && !self.is_finished.load(Ordering::SeqCst) && self.is_open()
    }

    /// Sends a message after those that wait already. The error says what is wrong with it.
    pub fn send(&self, message: impl Into<OutgoingMessage>) -> Result<(), HttpError> {
        let ended = || HttpError::Request("The stream has ended.".to_string());
        let Some(encoder) = &self.encoder else {
            return Err(HttpError::Request(
                "This stream can only be read.".to_string(),
            ));
        };
        if !self.can_send() {
            return Err(ended());
        }
        let message = message.into();
        let length = match &message {
            OutgoingMessage::Text(text) => text.len(),
            OutgoingMessage::Binary(bytes) => bytes.len(),
        };
        if length > MAXIMUM_MESSAGE {
            return Err(too_large());
        }
        let bytes = encoder(&message)?;
        self.commands
            .send(StreamCommand::Send(message, bytes))
            .map_err(|_| ended())
    }

    /// Tells a gRPC method that no more messages come, and still waits for its answers. Any
    /// other stream is closed.
    pub fn finish(&self) {
        self.is_finished.store(true, Ordering::SeqCst);
        self.command(StreamCommand::Finish);
    }

    /// Ends the stream. The result has everything that arrived until then.
    pub fn close(&self) {
        self.is_finished.store(true, Ordering::SeqCst);
        self.command(StreamCommand::Close(None));
    }

    /// Closes a WebSocket with a code of its own, 1000 or one from 3000 to 4999.
    pub fn close_with(&self, code: u16, reason: &str) -> Result<(), HttpError> {
        if !CloseCode::from(code).is_allowed() {
            return Err(HttpError::Request(format!(
                "A WebSocket can't be closed with the code {code}."
            )));
        }
        if reason.len() > MAXIMUM_REASON {
            return Err(HttpError::Request(format!(
                "The reason for closing can have at most {MAXIMUM_REASON} bytes."
            )));
        }
        self.is_finished.store(true, Ordering::SeqCst);
        self.command(StreamCommand::Close(Some((code, reason.to_string()))));
        Ok(())
    }

    fn command(&self, command: StreamCommand) {
        if self.commands.send(command).is_err() {
            log::debug!("the stream had ended already");
        }
    }
}

pub(crate) fn too_large() -> HttpError {
    HttpError::Request(format!(
        "A message can have at most {} MB.",
        MAXIMUM_MESSAGE / (1024 * 1024)
    ))
}

/// The other end of the handles.
pub(crate) struct CommandQueue {
    receiver: Option<mpsc::UnboundedReceiver<StreamCommand>>,
}

impl CommandQueue {
    /// `None` once, when the last handle is gone. After that it never ends.
    pub async fn next(&mut self) -> Option<StreamCommand> {
        let Some(receiver) = &mut self.receiver else {
            return std::future::pending().await;
        };
        let command = receiver.recv().await;
        if command.is_none() {
            self.receiver = None;
        }
        command
    }

    /// Whether somebody can still send.
    pub fn is_open(&self) -> bool {
        self.receiver.is_some()
    }
}

/// Reports the messages and keeps them for the result.
pub(crate) struct MessageLog<'a> {
    observer: &'a (dyn Fn(ClientEvent) + Send + Sync),
    limit: usize,
    used: usize,
    conversation: Conversation,
}

impl<'a> MessageLog<'a> {
    pub fn new(context: &SendContext<'a>) -> Self {
        Self {
            observer: context.observer,
            limit: context.settings.memory_limit,
            used: 0,
            conversation: Conversation::default(),
        }
    }

    pub fn add(&mut self, direction: StreamDirection, content: StreamContent) {
        let message = StreamMessage {
            direction,
            time: SystemTime::now(),
            content,
        };
        let length = message.content.len() + MESSAGE_OVERHEAD;
        if self.conversation.messages_left_out == 0 && self.used + length <= self.limit {
            self.used += length;
            self.conversation.messages.push(message.clone());
        } else {
            self.conversation.messages_left_out += 1;
        }
        (self.observer)(ClientEvent::Message(message));
    }

    pub fn finish(self) -> Conversation {
        let mut conversation = self.conversation;
        if conversation.messages_left_out > 0 {
            conversation.notes.push(format!(
                "The list of messages ends after the first {}. {} more came or went.",
                conversation.messages.len(),
                conversation.messages_left_out
            ));
        }
        conversation
    }
}

/// The received messages as one text, for the response view, the history and `>>`.
pub(crate) struct Transcript {
    writer: BodyWriter,
    separator: &'static str,
    is_empty: bool,
}

impl Transcript {
    pub fn new(memory_limit: usize, separator: &'static str) -> Self {
        Self {
            writer: BodyWriter::new(memory_limit),
            separator,
            is_empty: true,
        }
    }

    pub async fn add(&mut self, text: &str) -> Result<(), HttpError> {
        if !self.is_empty {
            self.writer
                .write(self.separator.as_bytes())
                .await
                .map_err(not_stored)?;
        }
        self.is_empty = false;
        self.writer.write(text.as_bytes()).await.map_err(not_stored)
    }

    pub async fn finish(self, conversation: Conversation) -> Result<ResponseBody, HttpError> {
        let body = self.writer.finish().await.map_err(not_stored)?;
        Ok(body.with_conversation(conversation))
    }
}

fn not_stored(error: std::io::Error) -> HttpError {
    HttpError::Protocol(format!("The messages can't be stored ({error})."))
}

/// The messages of a request file and the places where the next one waits for the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StreamStep<T> {
    Send(T),
    /// `=== wait-for-server`
    WaitForServer,
}

pub(crate) struct Outbox<T> {
    steps: VecDeque<StreamStep<T>>,
    /// Received messages that no step has waited for yet. An answer can be faster than the step
    /// that waits for it.
    unclaimed: usize,
}

impl<T> Outbox<T> {
    pub fn new(steps: impl IntoIterator<Item = StreamStep<T>>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            unclaimed: 0,
        }
    }

    /// The next message that waits for nothing.
    pub fn next_ready(&mut self) -> Option<T> {
        loop {
            match self.steps.pop_front()? {
                StreamStep::Send(message) => return Some(message),
                StreamStep::WaitForServer if self.unclaimed > 0 => self.unclaimed -= 1,
                StreamStep::WaitForServer => {
                    self.steps.push_front(StreamStep::WaitForServer);
                    return None;
                }
            }
        }
    }

    pub fn note_received(&mut self) {
        self.unclaimed += 1;
    }

    pub fn is_done(&self) -> bool {
        self.steps.is_empty()
    }
}

/// Ends at the given time, and never without one.
pub(crate) async fn wait_until(time: Option<Instant>) {
    match time {
        Some(time) => tokio::time::sleep_until(time.into()).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_waits_for_as_many_answers_as_are_written() {
        use StreamStep::{Send, WaitForServer};
        let mut outbox = Outbox::new([
            Send("a"),
            Send("b"),
            WaitForServer,
            WaitForServer,
            Send("c"),
            WaitForServer,
        ]);
        assert_eq!(outbox.next_ready(), Some("a"));
        // Faster than the second message.
        outbox.note_received();
        assert_eq!(outbox.next_ready(), Some("b"));
        assert_eq!(outbox.next_ready(), None);
        outbox.note_received();
        assert_eq!(outbox.next_ready(), Some("c"));
        assert_eq!(outbox.next_ready(), None);
        assert!(!outbox.is_done());
        outbox.note_received();
        assert_eq!(outbox.next_ready(), None);
        assert!(outbox.is_done());
    }

    #[test]
    fn a_close_code_must_be_possible() {
        let (handle, queue) = StreamHandle::receive_only();
        for code in [0, 999, 1005, 1006, 2000, 5000] {
            assert!(handle.close_with(code, "").is_err(), "{code}");
        }
        assert!(handle.close_with(4000, &"x".repeat(124)).is_err());
        assert!(handle.close_with(4000, "done").is_ok());
        assert!(handle.is_open());
        drop(queue);
        assert!(!handle.is_open());
    }
}
