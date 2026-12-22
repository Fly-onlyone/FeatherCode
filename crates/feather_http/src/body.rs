use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use http_body::{Body, Frame, SizeHint};
use parking_lot::Mutex;
use tempfile::NamedTempFile;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::stream::Conversation;

const CHUNK_LENGTH: usize = 64 * 1024;

/// The body of a request: text that is ready and files that are read while they are sent. It can
/// be sent again after a redirect or a challenge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RequestBody {
    segments: Vec<BodySegment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BodySegment {
    Bytes(Bytes),
    File { path: PathBuf, length: u64 },
}

impl RequestBody {
    pub fn push(&mut self, bytes: impl Into<Bytes>) {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            self.segments.push(BodySegment::Bytes(bytes));
        }
    }

    pub fn push_file(&mut self, path: PathBuf, length: u64) {
        self.segments.push(BodySegment::File { path, length });
    }

    pub fn segments(&self) -> &[BodySegment] {
        &self.segments
    }

    pub fn len(&self) -> u64 {
        self.segments
            .iter()
            .map(|segment| match segment {
                BodySegment::Bytes(bytes) => bytes.len() as u64,
                BodySegment::File { length, .. } => *length,
            })
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn stream(self) -> BoxStream<'static, io::Result<Bytes>> {
        stream::iter(self.segments)
            .flat_map(|segment| match segment {
                BodySegment::Bytes(bytes) => stream::iter([Ok(bytes)]).boxed(),
                BodySegment::File { path, length } => file_stream(path, length),
            })
            .boxed()
    }
}

enum FileState {
    Closed(PathBuf),
    Open(tokio::fs::File),
}

/// Exactly `length` bytes, because the length was announced before the file is read.
fn file_stream(path: PathBuf, length: u64) -> BoxStream<'static, io::Result<Bytes>> {
    stream::try_unfold(
        (FileState::Closed(path), length),
        |(state, remaining)| async move {
            if remaining == 0 {
                return Ok(None);
            }
            let mut file = match state {
                FileState::Closed(path) => tokio::fs::File::open(path).await?,
                FileState::Open(file) => file,
            };
            let wanted = remaining.min(CHUNK_LENGTH as u64) as usize;
            let mut buffer = vec![0; wanted];
            let count = file.read(&mut buffer).await?;
            if count == 0 {
                return Err(io::Error::other(
                    "a file became shorter while it was being sent",
                ));
            }
            buffer.truncate(count);
            Ok(Some((
                Bytes::from(buffer),
                (FileState::Open(file), remaining - count as u64),
            )))
        },
    )
    .boxed()
}

/// When the connection last took a part of the request, so that a slow upload does not look like
/// a server that is silent.
#[derive(Debug)]
pub(crate) struct Activity {
    last: Mutex<Instant>,
    finished: Mutex<Option<Instant>>,
}

impl Activity {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            last: Mutex::new(Instant::now()),
            finished: Mutex::new(None),
        })
    }

    pub fn last(&self) -> Instant {
        *self.last.lock()
    }

    pub fn finished(&self) -> Option<Instant> {
        *self.finished.lock()
    }

    fn note(&self, is_finished: bool) {
        let now = Instant::now();
        *self.last.lock() = now;
        if is_finished {
            *self.finished.lock() = Some(now);
        }
    }
}

pub(crate) struct OutgoingBody {
    stream: BoxStream<'static, io::Result<Bytes>>,
    remaining: u64,
    activity: Arc<Activity>,
}

impl OutgoingBody {
    pub fn new(body: RequestBody, activity: Arc<Activity>) -> Self {
        let remaining = body.len();
        if remaining == 0 {
            activity.note(true);
        }
        Self {
            stream: body.stream(),
            remaining,
            activity,
        }
    }
}

impl Body for OutgoingBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        match self.stream.poll_next_unpin(context) {
            Poll::Ready(Some(Ok(bytes))) => {
                self.remaining = self.remaining.saturating_sub(bytes.len() as u64);
                self.activity.note(self.remaining == 0);
                Poll::Ready(Some(Ok(Frame::data(bytes))))
            }
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(error))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.remaining == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.remaining)
    }
}

/// The decoded body of a response. A large one lies in a temporary file that goes away with it.
#[derive(Clone, Debug)]
pub struct ResponseBody {
    store: Store,
    /// Where the body comes from, when it was put together from messages.
    conversation: Option<Arc<Conversation>>,
}

#[derive(Clone, Debug)]
enum Store {
    Memory(Bytes),
    File {
        file: Arc<NamedTempFile>,
        length: u64,
    },
}

impl ResponseBody {
    pub fn from_bytes(bytes: impl Into<Bytes>) -> Self {
        Self {
            store: Store::Memory(bytes.into()),
            conversation: None,
        }
    }

    pub(crate) fn with_conversation(mut self, conversation: Conversation) -> Self {
        self.conversation = Some(Arc::new(conversation));
        self
    }

    pub(crate) fn conversation(&self) -> Option<&Conversation> {
        self.conversation.as_deref()
    }

    pub fn len(&self) -> u64 {
        match &self.store {
            Store::Memory(bytes) => bytes.len() as u64,
            Store::File { length, .. } => *length,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The temporary file of a large body.
    pub fn file(&self) -> Option<&Path> {
        match &self.store {
            Store::Memory(_) => None,
            Store::File { file, .. } => Some(file.path()),
        }
    }

    /// The body when it is in memory.
    pub fn in_memory(&self) -> Option<&Bytes> {
        match &self.store {
            Store::Memory(bytes) => Some(bytes),
            Store::File { .. } => None,
        }
    }

    /// The first bytes, at most `limit`.
    pub async fn read(&self, limit: u64) -> io::Result<Bytes> {
        match &self.store {
            Store::Memory(bytes) => {
                let length = usize::try_from(limit)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                Ok(bytes.slice(..length))
            }
            Store::File { file, .. } => {
                let mut content = Vec::new();
                tokio::fs::File::open(file.path())
                    .await?
                    .take(limit)
                    .read_to_end(&mut content)
                    .await?;
                Ok(Bytes::from(content))
            }
        }
    }

    pub(crate) async fn write_to(&self, target: &mut tokio::fs::File) -> io::Result<()> {
        match &self.store {
            Store::Memory(bytes) => target.write_all(bytes).await?,
            Store::File { file, .. } => {
                let mut source = tokio::fs::File::open(file.path()).await?;
                tokio::io::copy(&mut source, target).await?;
            }
        }
        target.flush().await
    }
}

/// Collects a body in memory, and moves it to a file when it gets larger than the limit.
pub(crate) struct BodyWriter {
    limit: usize,
    memory: Vec<u8>,
    file: Option<(NamedTempFile, tokio::fs::File)>,
    length: u64,
}

impl BodyWriter {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            memory: Vec::new(),
            file: None,
            length: 0,
        }
    }

    pub async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.length += bytes.len() as u64;
        if let Some((_, file)) = &mut self.file {
            return file.write_all(bytes).await;
        }
        if self.memory.len() + bytes.len() <= self.limit {
            self.memory.extend_from_slice(bytes);
            return Ok(());
        }
        let temporary = NamedTempFile::new()?;
        let mut file = tokio::fs::File::from_std(temporary.reopen()?);
        file.write_all(&std::mem::take(&mut self.memory)).await?;
        file.write_all(bytes).await?;
        self.file = Some((temporary, file));
        Ok(())
    }

    pub async fn finish(self) -> io::Result<ResponseBody> {
        let store = match self.file {
            Some((temporary, mut file)) => {
                file.flush().await?;
                Store::File {
                    file: Arc::new(temporary),
                    length: self.length,
                }
            }
            None => Store::Memory(Bytes::from(self.memory)),
        };
        Ok(ResponseBody {
            store,
            conversation: None,
        })
    }
}
