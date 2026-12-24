//! Feather: programs announce that they need the user with the escape sequences `OSC 9` and
//! `OSC 777`. The terminal emulator drops both, so they are read from the output on its way there.
//! So are the marks of the shell.

use std::{io, sync::Arc};

use alacritty_terminal::{
    event::{OnResize, WindowSize},
    tty::{ChildEvent, EventedPty, EventedReadWrite},
};
use polling::{Event, PollMode, Poller};

use super::{AlacrittyPty, ZedListener};
use crate::{
    PtyEvent, TerminalBackendEvent,
    feather_shell_marks::{LONGEST_QUESTION, ShellMark, question},
};

/// Longer sequences carry something else, such as an image.
const MAX_SEQUENCE_LENGTH: usize = 4096;
/// The search path of a shell can be long, and it is encoded.
const MAX_MARK_LENGTH: usize = 64 * 1024;
const MARK_START: &[u8] = b"133;";
const MAX_MESSAGE_CHARACTERS: usize = 200;

const ESCAPE: u8 = 0x1b;
const BELL: u8 = 0x07;

#[derive(Default)]
enum ScannerState {
    #[default]
    Text,
    /// After an escape character.
    Escape,
    Sequence(Vec<u8>),
    /// After an escape character inside a sequence. A backslash ends the sequence.
    SequenceEscape(Vec<u8>),
}

/// Finds operating system commands in terminal output that arrives in pieces.
#[derive(Default)]
struct SequenceScanner {
    state: ScannerState,
}

impl SequenceScanner {
    /// Gives each command without its start and its end, and how many of the bytes it ends after.
    fn advance(&mut self, mut bytes: &[u8], mut found: impl FnMut(&[u8], usize)) {
        let length = bytes.len();
        while let Some((byte, rest)) = bytes.split_first() {
            match &mut self.state {
                ScannerState::Text => {
                    let Some(position) = bytes.iter().position(|byte| *byte == ESCAPE) else {
                        break;
                    };
                    self.state = ScannerState::Escape;
                    bytes = bytes.get(position + 1..).unwrap_or_default();
                    continue;
                }
                ScannerState::Escape => {
                    self.state = match *byte {
                        b']' => ScannerState::Sequence(Vec::new()),
                        ESCAPE => ScannerState::Escape,
                        _ => ScannerState::Text,
                    };
                }
                ScannerState::Sequence(sequence) => match *byte {
                    BELL => {
                        found(sequence, length - rest.len());
                        self.state = ScannerState::Text;
                    }
                    ESCAPE => {
                        self.state = ScannerState::SequenceEscape(std::mem::take(sequence));
                    }
                    _ if sequence.len() >= MAX_SEQUENCE_LENGTH
                        && (sequence.len() >= MAX_MARK_LENGTH
                            || !sequence.starts_with(MARK_START)) =>
                    {
                        self.state = ScannerState::Text;
                    }
                    byte => sequence.push(byte),
                },
                ScannerState::SequenceEscape(sequence) => {
                    if *byte == b'\\' {
                        found(sequence, length - rest.len());
                        self.state = ScannerState::Text;
                    } else {
                        // The sequence was cut off, and this byte belongs to the next one.
                        self.state = ScannerState::Escape;
                        continue;
                    }
                }
            }
            bytes = rest;
        }
    }
}

/// Looks at the output of a program on its way to the emulator.
pub(crate) struct OutputReader {
    scanner: SequenceScanner,
    /// What the marks of the shell carry, when Feather started it with the script for them.
    identifier: Option<String>,
    marks: u64,
}

impl OutputReader {
    pub(crate) fn new(identifier: Option<String>) -> Self {
        Self {
            scanner: SequenceScanner::default(),
            identifier,
            marks: 0,
        }
    }

    /// How much room `take` needs behind the output.
    fn room(&self) -> usize {
        if self.identifier.is_some() {
            LONGEST_QUESTION
        } else {
            0
        }
    }

    /// Looks at the first `length` bytes. When the prompt ends in them and nothing ran yet, a
    /// question for the emulator is put behind the prompt, so the output gets longer.
    pub(crate) fn take(
        &mut self,
        buffer: &mut [u8],
        length: usize,
    ) -> (usize, Vec<TerminalBackendEvent>) {
        let mut events = Vec::new();
        let mut prompt_end = None;
        let Self {
            scanner,
            identifier,
            marks,
        } = self;
        let output = buffer.get(..length).unwrap_or_default();
        scanner.advance(output, |sequence, end| {
            if let Some(mark) = identifier
                .as_deref()
                .and_then(|identifier| ShellMark::parse(sequence, identifier))
            {
                *marks += 1;
                prompt_end = (mark == ShellMark::PromptEnd).then_some(end);
                events.push(TerminalBackendEvent::ShellMark {
                    mark,
                    number: *marks,
                });
            } else if let Some(message) = parse_notification(sequence) {
                events.push(TerminalBackendEvent::Notification(message));
            }
        });
        if let Some(end) = prompt_end {
            let question = question(*marks);
            let longer = length + question.len();
            if longer <= buffer.len() {
                buffer.copy_within(end..length, end + question.len());
                if let Some(place) = buffer.get_mut(end..end + question.len()) {
                    place.copy_from_slice(question.as_bytes());
                }
                return (longer, events);
            }
        }
        (length, events)
    }
}

fn parse_notification(sequence: &[u8]) -> Option<String> {
    let sequence = String::from_utf8_lossy(sequence);
    let (code, content) = sequence.split_once(';')?;
    let message = match code {
        "9" => {
            // ConEmu uses the same code for commands such as the progress bar (`9;4;1;50`) and the
            // working directory (`9;9;path`), which are not messages.
            let first = content.split(';').next().unwrap_or_default();
            if !first.is_empty() && first.chars().all(|character| character.is_ascii_digit()) {
                return None;
            }
            content.to_string()
        }
        "777" => {
            let content = content.strip_prefix("notify;")?;
            match content.split_once(';') {
                Some((title, body)) if !title.is_empty() && !body.is_empty() => {
                    format!("{title}: {body}")
                }
                Some((title, body)) => format!("{title}{body}"),
                None => content.to_string(),
            }
        }
        _ => return None,
    };
    let message: String = message
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(MAX_MESSAGE_CHARACTERS)
        .collect();
    let message = message.trim();
    (!message.is_empty()).then(|| message.to_string())
}

/// A pseudoterminal that reports the notifications and the marks in its output.
pub(super) struct NotifyingPty {
    pty: AlacrittyPty,
    reader: OutputReader,
    listener: ZedListener,
}

impl NotifyingPty {
    pub(super) fn new(
        pty: AlacrittyPty,
        listener: ZedListener,
        shell_identifier: Option<String>,
    ) -> Self {
        Self {
            pty,
            reader: OutputReader::new(shell_identifier),
            listener,
        }
    }
}

impl io::Read for NotifyingPty {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // An almost full buffer is read to its end, and a prompt in it stays without completion.
        let room = Some(self.reader.room())
            .filter(|room| buffer.len() > room * 2)
            .unwrap_or_default();
        let readable = buffer.len() - room;
        let count = self
            .pty
            .reader()
            .read(buffer.get_mut(..readable).unwrap_or_default())?;
        let (count, events) = self.reader.take(buffer, count);
        for event in events {
            // The channel is closed only when the terminal is gone.
            self.listener
                .sender
                .unbounded_send(PtyEvent::Event(event, self.listener.generation))
                .ok();
        }
        Ok(count)
    }
}

impl EventedReadWrite for NotifyingPty {
    type Reader = Self;
    type Writer = <AlacrittyPty as EventedReadWrite>::Writer;

    unsafe fn register(
        &mut self,
        poller: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        // SAFETY: the caller keeps `self`, and with it the wrapped pseudoterminal, alive for as
        // long as it is registered.
        unsafe { self.pty.register(poller, interest, mode) }
    }

    fn reregister(
        &mut self,
        poller: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.pty.reregister(poller, interest, mode)
    }

    fn deregister(&mut self, poller: &Arc<Poller>) -> io::Result<()> {
        self.pty.deregister(poller)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        self
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.pty.writer()
    }
}

impl EventedPty for NotifyingPty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for NotifyingPty {
    fn on_resize(&mut self, window_size: WindowSize) {
        self.pty.on_resize(window_size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(pieces: &[&[u8]]) -> Vec<String> {
        let mut reader = OutputReader::new(None);
        pieces
            .iter()
            .flat_map(|piece| reader.take(&mut piece.to_vec(), piece.len()).1)
            .filter_map(|event| match event {
                TerminalBackendEvent::Notification(message) => Some(message),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn test_a_question_follows_the_last_prompt() {
        let read = |reader: &mut OutputReader, output: &str| {
            let mut buffer = output.as_bytes().to_vec();
            buffer.resize(output.len() + reader.room(), 0);
            let (length, events) = reader.take(&mut buffer, output.len());
            buffer.truncate(length);
            (String::from_utf8(buffer).unwrap(), events.len())
        };
        let mut reader = OutputReader::new(Some("test".to_string()));
        let prompt = "$ \x1b]133;B;aid=test\x07";
        assert_eq!(
            read(&mut reader, &format!("{prompt}ls")),
            (format!("{prompt}{}ls", question(1)), 1)
        );
        // The mark arrives in pieces.
        assert_eq!(
            read(&mut reader, "$ \x1b]133;B;ai"),
            ("$ \x1b]133;B;ai".to_string(), 0)
        );
        assert_eq!(
            read(&mut reader, "d=test\x1b\\ls"),
            (format!("d=test\x1b\\{}ls", question(2)), 1)
        );
        // A command ran already, or the mark is not of this shell.
        for (output, events) in [
            (format!("{prompt}ls\x1b]133;C;aid=test\x07"), 2),
            ("$ \x1b]133;B\x07".to_string(), 0),
        ] {
            assert_eq!(read(&mut reader, &output), (output.clone(), events));
        }
        let path = format!("\x1b]133;P;path={};aid=test\x07", "x".repeat(20_000));
        assert_eq!(read(&mut reader, &path).1, 1);
        assert_eq!(read(&mut OutputReader::new(None), prompt).1, 0);
    }

    #[test]
    fn test_finds_both_kinds_of_notifications() {
        assert_eq!(scan(&[b"text\x1b]9;Done\x07more"]), ["Done"]);
        assert_eq!(scan(&[b"\x1b]9;Done; really\x1b\\"]), ["Done; really"]);
        assert_eq!(
            scan(&[b"\x1b]777;notify;Agent;Needs a decision\x07"]),
            ["Agent: Needs a decision"]
        );
        assert_eq!(scan(&[b"\x1b]777;notify;Agent;\x07"]), ["Agent"]);
        assert_eq!(scan(&[b"\x1b]9;One\x07\x1b]9;Two\x07"]), ["One", "Two"]);
    }

    #[test]
    fn test_finds_a_notification_that_arrives_in_pieces() {
        assert_eq!(
            scan(&[b"a\x1b", b"]", b"9", b";Wait", b"ing\x1b", b"\\b"]),
            ["Waiting"]
        );
    }

    #[test]
    fn test_ignores_other_sequences() {
        // A title, a progress bar, a working directory, a hyperlink and another extension.
        for output in [
            b"\x1b]0;9;title\x07".as_slice(),
            b"\x1b]9;4;1;50\x07",
            b"\x1b]9;9;C:\\code\x07",
            b"\x1b]8;;https://example.com\x07",
            b"\x1b]777;precmd\x07",
            b"\x1b]9;\x07",
            b"9;no sequence\x07",
            b"\x1b[31m]9;color\x07",
        ] {
            assert_eq!(scan(&[output]), Vec::<String>::new());
        }
    }

    #[test]
    fn test_a_broken_sequence_does_not_hide_the_next_one() {
        assert_eq!(scan(&[b"\x1b]9;cut\x1b]9;whole\x07"]), ["whole"]);
        let mut long = b"\x1b]9;".to_vec();
        long.extend(std::iter::repeat_n(b'x', MAX_SEQUENCE_LENGTH * 2));
        long.extend(b"\x07\x1b]9;short\x07");
        assert_eq!(scan(&[&long]), ["short"]);
    }

    #[test]
    fn test_messages_are_short_and_without_control_characters() {
        let mut output = b"\x1b]9;a\nb".to_vec();
        output.extend(std::iter::repeat_n(b'x', 1000));
        output.push(BELL);
        let messages = scan(&[&output]);
        assert_eq!(messages.len(), 1);
        assert!(messages[0].starts_with("a bx"));
        assert_eq!(messages[0].chars().count(), MAX_MESSAGE_CHARACTERS);
    }
}
