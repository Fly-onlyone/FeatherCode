//! Feather: programs announce that they need the user with the escape sequences `OSC 9` and
//! `OSC 777`. The terminal emulator drops both, so they are read from the output on its way there.

use std::{io, sync::Arc};

use alacritty_terminal::{
    event::{OnResize, WindowSize},
    tty::{ChildEvent, EventedPty, EventedReadWrite},
};
use polling::{Event, PollMode, Poller};

use super::{AlacrittyPty, ZedListener};
use crate::{PtyEvent, TerminalBackendEvent};

/// Longer sequences carry something else, such as an image.
const MAX_SEQUENCE_LENGTH: usize = 4096;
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

/// Finds notifications in terminal output that arrives in pieces.
#[derive(Default)]
pub(crate) struct NotificationScanner {
    state: ScannerState,
}

impl NotificationScanner {
    pub(crate) fn advance(&mut self, mut bytes: &[u8]) -> Vec<String> {
        let mut notifications = Vec::new();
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
                        notifications.extend(parse_notification(sequence));
                        self.state = ScannerState::Text;
                    }
                    ESCAPE => {
                        self.state = ScannerState::SequenceEscape(std::mem::take(sequence));
                    }
                    _ if sequence.len() >= MAX_SEQUENCE_LENGTH => self.state = ScannerState::Text,
                    byte => sequence.push(byte),
                },
                ScannerState::SequenceEscape(sequence) => {
                    if *byte == b'\\' {
                        notifications.extend(parse_notification(sequence));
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
        notifications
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

/// A pseudoterminal that reports the notifications in its output.
pub(super) struct NotifyingPty {
    pty: AlacrittyPty,
    scanner: NotificationScanner,
    listener: ZedListener,
}

impl NotifyingPty {
    pub(super) fn new(pty: AlacrittyPty, listener: ZedListener) -> Self {
        Self {
            pty,
            scanner: NotificationScanner::default(),
            listener,
        }
    }
}

impl io::Read for NotifyingPty {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.pty.reader().read(buffer)?;
        let output = buffer.get(..count).unwrap_or_default();
        for message in self.scanner.advance(output) {
            // The channel is closed only when the terminal is gone.
            self.listener
                .sender
                .unbounded_send(PtyEvent::Event(
                    TerminalBackendEvent::Notification(message),
                    self.listener.generation,
                ))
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
        let mut scanner = NotificationScanner::default();
        pieces
            .iter()
            .flat_map(|piece| scanner.advance(piece))
            .collect()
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
