use std::time::Duration;

use http::HeaderMap;
use http::header::CONTENT_TYPE;

use crate::stream::{MAXIMUM_MESSAGE, StreamContent};

/// One event of a `text/event-stream`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerEvent {
    /// The last id that the server sent, which can come from an earlier event.
    pub id: Option<String>,
    /// The type from `event:`. Without one it is a plain message.
    pub name: Option<String>,
    /// The `data:` lines, joined with line breaks.
    pub data: String,
    /// How long a browser would wait before it connects again.
    pub retry: Option<Duration>,
}

impl ServerEvent {
    pub(crate) fn len(&self) -> usize {
        self.data.len()
            + self.id.as_ref().map_or(0, String::len)
            + self.name.as_ref().map_or(0, String::len)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    /// `text/event-stream`
    Events,
    /// Newline-delimited JSON.
    Lines,
}

/// Splits a body into events while it arrives, no matter where the pieces of it are cut.
pub(crate) struct EventReader {
    format: Format,
    line: Vec<u8>,
    /// The line ended with a carriage return, so a line feed after it is a part of that end.
    skips_line_feed: bool,
    is_first_line: bool,
    event: ServerEvent,
    has_data: bool,
    /// A line or an event was too long and lost its end.
    is_cut: bool,
}

impl EventReader {
    /// `None` when the response is not a stream of events.
    pub fn for_headers(headers: &HeaderMap) -> Option<Self> {
        let content_type = headers.get(CONTENT_TYPE)?.to_str().ok()?;
        let mime_type = content_type.split(';').next().unwrap_or_default().trim();
        let format = match mime_type.to_ascii_lowercase().as_str() {
            "text/event-stream" => Format::Events,
            "application/x-ndjson"
            | "application/ndjson"
            | "application/jsonl"
            | "application/x-jsonlines"
            | "application/stream+json" => Format::Lines,
            _ => return None,
        };
        Some(Self::new(format))
    }

    fn new(format: Format) -> Self {
        Self {
            format,
            line: Vec::new(),
            skips_line_feed: false,
            is_first_line: true,
            event: ServerEvent::default(),
            has_data: false,
            is_cut: false,
        }
    }

    pub fn read(&mut self, bytes: &[u8], emit: &mut dyn FnMut(StreamContent)) {
        for byte in bytes {
            if std::mem::take(&mut self.skips_line_feed) && *byte == b'\n' {
                continue;
            }
            match byte {
                b'\n' => self.end_line(emit),
                b'\r' if self.format == Format::Events => {
                    self.skips_line_feed = true;
                    self.end_line(emit);
                }
                _ if self.line.len() < MAXIMUM_MESSAGE => self.line.push(*byte),
                _ => self.is_cut = true,
            }
        }
    }

    /// Reads what came after the last line break, unless the body was cut off there. Returns a
    /// sentence for the user when a message was shortened.
    pub fn finish(
        mut self,
        is_complete: bool,
        emit: &mut dyn FnMut(StreamContent),
    ) -> Option<String> {
        // The last line of JSON needs no line break, but an event needs the empty line after it.
        if is_complete && self.format == Format::Lines {
            self.end_line(emit);
        }
        self.is_cut.then(|| {
            format!(
                "A message of the stream is shown without its end, because it is longer than {} MB. The body has all of it.",
                MAXIMUM_MESSAGE / (1024 * 1024)
            )
        })
    }

    fn end_line(&mut self, emit: &mut dyn FnMut(StreamContent)) {
        let line = std::mem::take(&mut self.line);
        let mut line = String::from_utf8_lossy(&line);
        if std::mem::take(&mut self.is_first_line)
            && let Some(rest) = line.strip_prefix('\u{feff}')
        {
            line = rest.to_string().into();
        }
        if self.format == Format::Lines {
            let line = line.trim();
            if !line.is_empty() {
                emit(StreamContent::Text(line.to_string()));
            }
            return;
        }
        if line.is_empty() {
            let name = self.event.name.take();
            let data = std::mem::take(&mut self.event.data);
            let retry = self.event.retry.take();
            if std::mem::take(&mut self.has_data) {
                emit(StreamContent::Event(ServerEvent {
                    id: self.event.id.clone(),
                    name,
                    data,
                    retry,
                }));
            }
            return;
        }
        let (field, value) = line.split_once(':').unwrap_or((&*line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event.name = (!value.is_empty()).then(|| value.to_string()),
            "data" => {
                if self.event.data.len() + value.len() > MAXIMUM_MESSAGE {
                    self.is_cut = true;
                    return;
                }
                if self.has_data {
                    self.event.data.push('\n');
                }
                self.event.data.push_str(value);
                self.has_data = true;
            }
            "id" if !value.contains('\0') => {
                self.event.id = (!value.is_empty()).then(|| value.to_string());
            }
            "retry" if value.bytes().all(|byte| byte.is_ascii_digit()) => {
                self.event.retry = value.parse().ok().map(Duration::from_millis);
            }
            // A line that starts with a colon is a comment, which keeps the connection alive.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(format: Format, parts: &[&[u8]]) -> Vec<StreamContent> {
        let mut reader = EventReader::new(format);
        let mut found = Vec::new();
        for part in parts {
            reader.read(part, &mut |content| found.push(content));
        }
        assert_eq!(
            reader.finish(true, &mut |content| found.push(content)),
            None
        );
        found
    }

    fn event(id: Option<&str>, name: Option<&str>, data: &str) -> StreamContent {
        StreamContent::Event(ServerEvent {
            id: id.map(str::to_string),
            name: name.map(str::to_string),
            data: data.to_string(),
            retry: None,
        })
    }

    #[test]
    fn events_are_the_same_wherever_they_are_cut() {
        let text = "\u{feff}data: first\r\n\r\n: a comment\r\nid: 7\nevent: update\ndata: ä\ndata:  two\rdata\n\n\
                    event: nothing\n\nid\ndata:{\"a\":1}\n\r\nother: x\ndata\n\nretry: 3x\ndata: not complete\n"
            .as_bytes();
        let expected = [
            event(None, None, "first"),
            event(Some("7"), Some("update"), "ä\n two\n"),
            event(None, None, "{\"a\":1}"),
            event(None, None, ""),
        ];
        assert_eq!(read(Format::Events, &[text]), expected);
        for cut in 0..=text.len() {
            let (start, end) = text.split_at(cut);
            assert_eq!(
                read(Format::Events, &[start, end]),
                expected,
                "cut at {cut}"
            );
        }
        let bytes: Vec<&[u8]> = text.chunks(1).collect();
        assert_eq!(read(Format::Events, &bytes), expected);
    }

    #[test]
    fn a_retry_time_belongs_to_its_event() {
        let found = read(
            Format::Events,
            &[b"retry: 1500\ndata: a\n\ndata: b\n\n".as_slice()],
        );
        let times: Vec<_> = found
            .iter()
            .map(|content| match content {
                StreamContent::Event(event) => event.retry,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(times, [Some(Duration::from_millis(1500)), None]);
    }

    #[test]
    fn lines_of_json_need_no_line_break_at_the_end() {
        let text = "{\"a\": \"ä\"}\r\n\r\n[1]\n2".as_bytes();
        let expected =
            ["{\"a\": \"ä\"}", "[1]", "2"].map(|text| StreamContent::Text(text.to_string()));
        for cut in 0..=text.len() {
            let (start, end) = text.split_at(cut);
            assert_eq!(read(Format::Lines, &[start, end]), expected, "cut at {cut}");
        }
    }

    #[test]
    fn only_streams_are_split() {
        for (content_type, is_stream) in [
            ("text/event-stream", true),
            ("Text/Event-Stream; charset=utf-8", true),
            ("application/x-ndjson", true),
            ("application/json", false),
            ("text/plain", false),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, http::HeaderValue::from_static(content_type));
            assert_eq!(
                EventReader::for_headers(&headers).is_some(),
                is_stream,
                "{content_type}"
            );
        }
        assert!(EventReader::for_headers(&HeaderMap::new()).is_none());
    }
}
