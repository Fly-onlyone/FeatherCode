//! Feather: what an agent session needs from the terminal it runs in.

use alacritty_terminal::term::TermMode;
use util::shell::Shell;

use super::{Modes, Terminal};

/// How often the user pressed a key that answers a question of a program, or stops its work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UserInput {
    pub answers: u64,
    pub interruptions: u64,
}

impl UserInput {
    pub(super) fn note(&mut self, input: &[u8]) {
        match input {
            b"\x1b" | b"\x03" => {
                self.answers += 1;
                self.interruptions += 1;
            }
            b"\r" | [b'1'..=b'9'] | b"a" | b"n" | b"y" => self.answers += 1,
            _ => {}
        }
    }
}

impl Terminal {
    /// The shell or program the terminal was started with, which a split of its tab gets too.
    pub fn shell(&self) -> &Shell {
        &self.template.shell
    }

    pub fn user_input(&self) -> UserInput {
        self.user_input
    }

    /// The process that the terminal started. A program in it can be in the foreground instead.
    pub fn shell_process_id(&self) -> Option<u32> {
        let process_id = self.pid_getter()?.fallback_pid().as_u32();
        (process_id != 0).then_some(process_id)
    }

    /// Whether the terminal's program ended.
    pub fn has_exited(&self) -> bool {
        self.child_exited.is_some() || (self.is_pty() && !self.has_active_pty_resources())
    }

    /// Whether the program in the terminal takes several lines as one paste.
    pub fn accepts_bracketed_paste(&self) -> bool {
        // `last_content` is refreshed only while the terminal is on screen.
        self.term
            .lock_unfair()
            .mode()
            .contains(TermMode::BRACKETED_PASTE)
    }

    /// Puts text into the program's input and leaves pressing Enter to the user.
    pub fn insert_without_running(&mut self, text: &str) {
        if self.accepts_bracketed_paste() {
            self.last_content.mode.insert(Modes::BRACKETED_PASTE);
            self.paste(text);
        } else {
            // Without bracketed paste each line break would run what stands before it.
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let line: String = line
                .chars()
                .filter(|character| !character.is_control())
                .collect();
            self.input(line.into_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};

    use super::UserInput;
    use crate::{TerminalBuilder, terminal_settings::AlternateScroll};
    use util::paths::PathStyle;

    #[test]
    fn test_only_keys_that_answer_are_counted() {
        let mut input = UserInput::default();
        for typed in ["f", "\x1b[A", "\x1b[200~1\r\x1b[201~", "12"] {
            input.note(typed.as_bytes());
        }
        assert_eq!(input, UserInput::default());
        for typed in ["1", "\r", "\x1b"] {
            input.note(typed.as_bytes());
        }
        assert_eq!(
            input,
            UserInput {
                answers: 3,
                interruptions: 1
            }
        );
    }

    #[gpui::test]
    fn test_inserted_text_never_runs(cx: &mut TestAppContext) {
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                Default::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .subscribe(cx)
        });

        terminal.update(cx, |terminal, cx| {
            terminal.insert_without_running("first\r\nsecond\nthird\x1b");
            assert_eq!(terminal.take_input_log(), [b"first second third".to_vec()]);

            terminal.write_output(b"\x1b[?2004h", cx);
            terminal.insert_without_running("first\nsecond");
            assert_eq!(
                terminal.take_input_log(),
                [b"\x1b[200~first\nsecond\x1b[201~".to_vec()]
            );
        });
    }
}
