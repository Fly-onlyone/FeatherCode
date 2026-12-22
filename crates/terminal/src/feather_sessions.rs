//! Feather: what an agent session needs from the terminal it runs in.

use alacritty_terminal::term::TermMode;

use super::{Modes, Terminal};

impl Terminal {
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

    use crate::{TerminalBuilder, terminal_settings::AlternateScroll};
    use util::paths::PathStyle;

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
