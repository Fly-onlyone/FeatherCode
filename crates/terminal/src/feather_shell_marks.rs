//! Feather: what the marks of a shell say (`OSC 133`): where the command line starts, which
//! commands ran, and where the shell is. The scripts beside this file make the marks.

use crate::{
    Point, Terminal, TerminalBackendEvent, alacritty::AlacrittyTerm,
    feather_shell_integration::CommandShell,
};
use alacritty_terminal::{
    grid::Dimensions as _,
    index::{Column, Line},
    term::{TermMode, cell::Flags},
};
use gpui::Context;
use parking_lot::Mutex;
use percent_encoding::percent_decode_str;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const MOST_HISTORY: usize = 200;
const LONGEST_COMMAND: usize = 1000;
/// A command line over more rows than this is not completed.
const MOST_ROWS: i32 = 20;
const MOST_CHARACTERS: usize = 2000;

/// The emulator says where its cursor is when a program asks. This question is put behind the end
/// of a prompt, with a mode nobody has in front of it, so that the answer can be told from the
/// one to a program.
const FIRST_MODE: u16 = 40_000;
const MODES: u64 = 20_000;
pub(crate) const LONGEST_QUESTION: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShellMark {
    PromptStart {
        /// Missing where PowerShell is not in a folder but, for example, in the registry.
        folder: Option<String>,
    },
    PromptEnd,
    Started {
        command: Option<String>,
    },
    Finished {
        command: Option<String>,
    },
    SearchPath(String),
}

impl ShellMark {
    /// Reads a sequence without its start and its end. Marks that are not of the shell which
    /// Feather started are none.
    pub(crate) fn parse(sequence: &[u8], identifier: &str) -> Option<Self> {
        let sequence = std::str::from_utf8(sequence).ok()?;
        let mut parts = sequence.strip_prefix("133;")?.split(';');
        let kind = parts.next()?;
        let mut is_ours = false;
        let mut value = None;
        for part in parts {
            match part.split_once('=') {
                Some(("aid", found)) => is_ours = found == identifier,
                Some(("cwd" | "path" | "cmdline_url", encoded)) => {
                    value = percent_decode_str(encoded)
                        .decode_utf8()
                        .ok()
                        .map(|value| value.into_owned());
                }
                _ => {}
            }
        }
        if !is_ours {
            return None;
        }
        Some(match kind {
            "A" => Self::PromptStart { folder: value },
            "B" => Self::PromptEnd,
            "C" => Self::Started { command: value },
            "D" => Self::Finished { command: value },
            "P" => Self::SearchPath(value?),
            _ => return None,
        })
    }
}

/// Asks the emulator for the place at which the prompt with this number ends.
pub(crate) fn question(number: u64) -> String {
    format!("\x1b[?{}$p\x1b[6n", mode_of(number))
}

fn mode_of(number: u64) -> u16 {
    FIRST_MODE + u16::try_from(number % MODES).unwrap_or_default()
}

/// Takes the answers to [`question`] out of what the emulator writes to the program.
#[derive(Clone, Default)]
pub(crate) struct PromptAnswers {
    /// The mode of the question whose second answer comes next.
    asked: Arc<Mutex<Option<u16>>>,
}

impl PromptAnswers {
    pub(crate) fn take(&self, answer: String) -> Option<TerminalBackendEvent> {
        let mut asked = self.asked.lock();
        if let Some(mode) = asked.take()
            && let Some(point) = position_in(&answer)
        {
            return Some(TerminalBackendEvent::PromptPosition { mode, point });
        }
        let mode = answer
            .strip_prefix("\x1b[?")
            .and_then(|answer| answer.strip_suffix(";0$y"))
            .and_then(|mode| mode.parse::<u16>().ok())
            .filter(|mode| (FIRST_MODE..mode_of(MODES - 1) + 1).contains(mode));
        if mode.is_some() {
            *asked = mode;
            return None;
        }
        Some(TerminalBackendEvent::PtyWrite(answer))
    }
}

fn position_in(answer: &str) -> Option<Point> {
    let (line, column) = answer
        .strip_prefix("\x1b[")?
        .strip_suffix('R')?
        .split_once(';')?;
    Some(Point::new(
        line.parse::<i32>().ok()? - 1,
        column.parse::<usize>().ok()?.checked_sub(1)?,
    ))
}

/// The row of the prompt that holds the command line, up to the command line. The row is found
/// again by its text, because the screen moves and gets cleared under it.
struct Prompt(Vec<char>);

enum Phase {
    /// A command runs, or no prompt was there yet.
    Busy,
    /// The prompt ended, and the emulator was asked where.
    Asked(u64),
    Ready(Prompt),
}

/// A shell that gives marks.
pub struct ShellSession {
    shell: CommandShell,
    root: Option<PathBuf>,
    phase: Phase,
    folder: Option<PathBuf>,
    search_path: Arc<Vec<PathBuf>>,
    /// The latest one first.
    history: Arc<Vec<String>>,
    pastes: u64,
    #[cfg(any(test, feature = "test-support"))]
    reader: crate::alacritty::OutputReader,
}

/// What stands between the prompt and the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandLine {
    pub text: String,
    /// The place of each character of the text.
    places: Vec<Point>,
    pub cursor: Point,
    /// The character at the cursor. It can belong to a prediction of the shell.
    pub next: char,
}

impl CommandLine {
    /// The cell at which the text behind this many bytes starts.
    pub fn place_of(&self, offset: usize) -> Point {
        let index = self
            .text
            .get(..offset)
            .map_or(self.places.len(), |before| before.chars().count());
        self.places.get(index).copied().unwrap_or(self.cursor)
    }
}

impl ShellSession {
    pub(crate) fn new(shell: CommandShell, root: Option<PathBuf>) -> Self {
        Self {
            shell,
            root,
            phase: Phase::Busy,
            folder: None,
            search_path: Arc::default(),
            history: Arc::default(),
            pastes: 0,
            #[cfg(any(test, feature = "test-support"))]
            reader: crate::alacritty::OutputReader::new(Some("test".to_string())),
        }
    }

    pub fn shell(&self) -> CommandShell {
        self.shell
    }

    /// How often something was pasted into the shell.
    pub fn pastes(&self) -> u64 {
        self.pastes
    }

    pub(crate) fn note_paste(&mut self) {
        self.pastes += 1;
    }

    /// The folder of Git for Windows, when this is its Bash.
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    pub fn search_path(&self) -> Arc<Vec<PathBuf>> {
        self.search_path.clone()
    }

    /// The commands that ran in this shell, the latest one first, without those that may hold a
    /// secret.
    pub fn history(&self) -> Arc<Vec<String>> {
        self.history.clone()
    }

    fn take(&mut self, mark: ShellMark, number: u64) {
        match mark {
            ShellMark::PromptStart { folder } => {
                self.phase = Phase::Busy;
                self.folder =
                    folder.and_then(|folder| to_windows_path(&folder, self.root.as_deref()));
            }
            ShellMark::PromptEnd => self.phase = Phase::Asked(number),
            ShellMark::Started { command } | ShellMark::Finished { command } => {
                self.phase = Phase::Busy;
                if let Some(command) = command {
                    self.remember(&command);
                }
            }
            ShellMark::SearchPath(path) => {
                let separator = if self.root.is_some() { ':' } else { ';' };
                let folders = path
                    .split(separator)
                    .filter(|folder| !folder.is_empty())
                    .filter_map(|folder| to_windows_path(folder, self.root.as_deref()))
                    .collect();
                self.search_path = Arc::new(folders);
            }
        }
    }

    fn remember(&mut self, command: &str) {
        // A space in front keeps a command out of the history of most shells.
        if command.is_empty()
            || command.starts_with(char::is_whitespace)
            || command.contains(char::is_control)
            || command.len() > LONGEST_COMMAND
            || may_hold_secret(command)
        {
            return;
        }
        let command = command.trim_end();
        let history = Arc::make_mut(&mut self.history);
        history.retain(|known| known != command);
        history.insert(0, command.to_string());
        history.truncate(MOST_HISTORY);
    }
}

/// Whether a password, a token or the like can be part of a command. It is right to be wrong in
/// one direction only.
fn may_hold_secret(command: &str) -> bool {
    let command = command.to_lowercase();
    let has_word = [
        "password",
        "passwd",
        "passphrase",
        "sshpass",
        "secret",
        "token",
        "api-key",
        "api_key",
        "apikey",
        "access-key",
        "access_key",
        "accesskey",
        "private-key",
        "private_key",
        "credential",
        "authorization",
        "bearer",
        "cookie",
        "securestring",
        "pwd=",
        "pass=",
        "ghp_",
        "gho_",
        "github_pat_",
        "glpat-",
        "npm_",
        " sk-",
        "=sk-",
        "xox",
        "akia",
        "eyj",
    ]
    .iter()
    .any(|word| command.contains(word));
    if has_word {
        return true;
    }
    // `https://name:password@host`
    let has_user = command.split("://").skip(1).any(|rest| {
        rest.split(['/', ' ', '"', '\''])
            .next()
            .is_some_and(|host| host.contains('@'))
    });
    // `curl -u name:password`, `mysql -ppassword` and `docker login -p password`
    let words: Vec<&str> = command.split_whitespace().collect();
    let has_option = words.windows(2).any(|pair| match pair {
        [option, value] => {
            matches!(*option, "-u" | "--user" | "--proxy-user") && value.contains(':')
        }
        _ => false,
    });
    let is_login = words
        .iter()
        .any(|word| *word == "login" || word.starts_with("mysql") || word.starts_with("mariadb"));
    let has_short_option = is_login && words.iter().any(|word| word.starts_with("-p"));
    has_user || has_option || has_short_option
}

/// The path that Windows knows for one of Git Bash, whose `/` is `root`. PowerShell, without a
/// root, has the paths of Windows already.
pub fn to_windows_path(path: &str, root: Option<&Path>) -> Option<PathBuf> {
    let Some(root) = root else {
        return Some(PathBuf::from(path));
    };
    let Some(rest) = path.strip_prefix('/') else {
        return Some(PathBuf::from(path));
    };
    // A computer in the network, which would be asked for the folder.
    if rest.starts_with('/') {
        return None;
    }
    let (first, others) = rest.split_once('/').unwrap_or((rest, ""));
    let mut characters = first.chars();
    if let (Some(drive), None) = (characters.next(), characters.next())
        && drive.is_ascii_alphabetic()
    {
        return Some(PathBuf::from(format!(
            "{}:/{others}",
            drive.to_ascii_uppercase()
        )));
    }
    Some(match first {
        "tmp" => std::env::temp_dir().join(others),
        "bin" => root.join("usr").join(rest),
        _ => root.join(rest),
    })
}

fn prompt_before(term: &AlacrittyTerm, point: Point) -> Option<Prompt> {
    let grid = term.grid();
    if point.line < 0 || point.line > grid.bottommost_line().0 || point.column > grid.columns() {
        return None;
    }
    let row = &grid[Line(point.line)];
    let text: Vec<char> = (0..point.column)
        .map(|column| row[Column(column)].c)
        .collect();
    // An empty prompt could not be told from any other row.
    text.iter()
        .any(|character| !character.is_whitespace())
        .then_some(Prompt(text))
}

fn command_line_in(
    term: &AlacrittyTerm,
    Prompt(prompt): &Prompt,
    shell: CommandShell,
) -> Option<CommandLine> {
    let grid = term.grid();
    let columns = grid.columns();
    if term.mode().contains(TermMode::ALT_SCREEN) || prompt.len() > columns {
        return None;
    }
    let cursor = grid.cursor.point;
    // Behind the last column the cursor stays on it until the next character comes.
    let end = cursor.column.0 + usize::from(grid.cursor.input_needs_wrap);
    let starts_with = |line: i32, text: &[char]| {
        let row = &grid[Line(line)];
        text.iter()
            .enumerate()
            .all(|(column, character)| row[Column(column)].c == *character)
    };
    let top = grid.topmost_line().0.max(cursor.line.0 - MOST_ROWS);
    let first = (top..=cursor.line.0)
        .rev()
        .find(|line| starts_with(*line, prompt))?;
    if first == cursor.line.0 && end < prompt.len() {
        return None;
    }
    let continuation: &[char] = match shell {
        CommandShell::PowerShell => &['>', '>', ' '],
        CommandShell::Bash => &['>', ' '],
    };
    let mut text = String::new();
    let mut places = Vec::new();
    let mut start = prompt.len();
    for line in first..=cursor.line.0 {
        let row = &grid[Line(line)];
        let is_last = line == cursor.line.0;
        let stop = if is_last { end } else { columns };
        for column in start..stop {
            let cell = &row[Column(column)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let joined = cell.zerowidth().unwrap_or_default();
            for character in std::iter::once(&cell.c).chain(joined) {
                text.push(*character);
                places.push(Point::new(line, column));
            }
        }
        start = 0;
        let is_wrapped = row[Column(columns - 1)].flags.contains(Flags::WRAPLINE);
        if !is_last && !is_wrapped {
            text.truncate(text.trim_end().len());
            places.truncate(text.chars().count());
            text.push('\n');
            places.push(Point::new(line + 1, 0));
            if starts_with(line + 1, continuation) {
                start = continuation.len();
            }
        }
        if places.len() > MOST_CHARACTERS {
            return None;
        }
    }
    Some(CommandLine {
        text,
        places,
        cursor: Point::new(cursor.line.0, cursor.column.0),
        next: grid[cursor.line][cursor.column].c,
    })
}

impl Terminal {
    /// The shell of this terminal, when it gives marks.
    pub fn shell_session(&self) -> Option<&ShellSession> {
        self.shell_session.as_ref()
    }

    /// What is typed at the prompt. `None` while a command runs, and in a shell without marks.
    pub fn command_line(&self) -> Option<CommandLine> {
        let session = self.shell_session.as_ref()?;
        let Phase::Ready(prompt) = &session.phase else {
            return None;
        };
        command_line_in(&self.term.lock_unfair(), prompt, session.shell)
    }

    pub(crate) fn take_shell_mark(&mut self, mark: ShellMark, number: u64, cx: &mut Context<Self>) {
        if let Some(session) = &mut self.shell_session {
            session.take(mark, number);
            cx.emit(crate::Event::Wakeup);
        }
    }

    pub(crate) fn take_prompt_position(&mut self, mode: u16, point: Point, cx: &mut Context<Self>) {
        let Some(session) = &mut self.shell_session else {
            return;
        };
        // The answer for a prompt after which a command started already comes too late.
        if matches!(session.phase, Phase::Asked(number) if mode_of(number) == mode)
            && let Some(prompt) = prompt_before(&self.term.lock_unfair(), point)
        {
            session.phase = Phase::Ready(prompt);
            cx.emit(crate::Event::Wakeup);
        }
    }

    /// Makes a display-only terminal one with a shell that gives marks.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_shell(&mut self, shell: CommandShell) {
        self.shell_session = Some(ShellSession::new(shell, None));
    }

    /// Takes output on the way that the output of a shell takes. The marks in it carry the
    /// identifier `test`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn write_shell_output(&mut self, output: &str, cx: &mut Context<Self>) {
        let (Some(session), Some(events)) = (&mut self.shell_session, &self.output_events_tx)
        else {
            panic!("the terminal has no simulated shell");
        };
        let mut buffer = output.as_bytes().to_vec();
        buffer.resize(output.len() + LONGEST_QUESTION, 0);
        let (length, found) = session.reader.take(&mut buffer, output.len());
        for event in found {
            events
                .unbounded_send(crate::PtyEvent::Event(event, self.output_generation))
                .unwrap();
        }
        self.write_output(&buffer[..length], cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TerminalBuilder, terminal_settings::AlternateScroll};
    use gpui::{AppContext as _, Entity, TestAppContext};
    use util::paths::PathStyle;

    const PROMPT: &str = "\x1b]133;D;aid=test\x07\x1b]133;A;cwd=C%3A%5Ccode;aid=test\x07\
                          PS C:\\code> \x1b]133;B;aid=test\x07";

    fn terminal(shell: CommandShell, cx: &mut TestAppContext) -> Entity<Terminal> {
        cx.new(|cx| {
            let mut terminal = TerminalBuilder::new_display_only(
                Default::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .subscribe(cx);
            terminal.simulate_shell(shell);
            terminal
        })
    }

    fn write(terminal: &Entity<Terminal>, output: &str, cx: &mut TestAppContext) {
        terminal.update(cx, |terminal, cx| terminal.write_shell_output(output, cx));
        cx.run_until_parked();
    }

    fn line(terminal: &Entity<Terminal>, cx: &mut TestAppContext) -> Option<String> {
        terminal.read_with(cx, |terminal, _| {
            terminal.command_line().map(|line| line.text)
        })
    }

    #[test]
    fn only_the_marks_of_the_own_shell_count() {
        let parse = |sequence: &str| ShellMark::parse(sequence.as_bytes(), "feather-1");
        assert_eq!(parse("133;B;aid=feather-1"), Some(ShellMark::PromptEnd));
        assert_eq!(
            parse("133;C;cmdline_url=a%3Bb=c %C3%BC;aid=feather-1"),
            Some(ShellMark::Started {
                command: Some("a;b=c ü".to_string())
            })
        );
        assert_eq!(
            parse("133;A;aid=feather-1"),
            Some(ShellMark::PromptStart { folder: None })
        );
        for other in [
            "133;B",
            "133;B;aid=other",
            "133;P;aid=feather-1",
            "133;Z;aid=feather-1",
            "9;133;B;aid=feather-1",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }

    #[test]
    fn an_answer_for_a_program_reaches_it() {
        let answers = PromptAnswers::default();
        let write = |answer: &str| match answers.take(answer.to_string()) {
            Some(TerminalBackendEvent::PtyWrite(answer)) => format!("program {answer:?}"),
            Some(TerminalBackendEvent::PromptPosition { mode, point }) => {
                format!("{mode} {} {}", point.line, point.column)
            }
            Some(_) => "other".to_string(),
            None => "nothing".to_string(),
        };
        assert_eq!(write("\x1b[2;5R"), "program \"\\u{1b}[2;5R\"");
        assert_eq!(write("\x1b[?2004;0$y"), "program \"\\u{1b}[?2004;0$y\"");
        assert_eq!(write("\x1b[?40007;0$y"), "nothing");
        assert_eq!(write("\x1b[2;5R"), "40007 1 4");
        assert_eq!(write("\x1b[2;5R"), "program \"\\u{1b}[2;5R\"");
        assert!(question(u64::MAX).len() <= LONGEST_QUESTION);
    }

    #[gpui::test]
    fn the_line_is_what_stands_between_the_prompt_and_the_cursor(cx: &mut TestAppContext) {
        let terminal = terminal(CommandShell::PowerShell, cx);
        write(&terminal, "welcome\r\n", cx);
        assert_eq!(line(&terminal, cx), None);
        // The letters typed while the shell was still busy come with its prompt.
        write(&terminal, &format!("{PROMPT}gi"), cx);
        assert_eq!(line(&terminal, cx).as_deref(), Some("gi"));
        // A prediction stands behind the cursor.
        write(&terminal, "t chec\x1b[2mkout main\x1b[0m\x1b[9D", cx);
        assert_eq!(line(&terminal, cx).as_deref(), Some("git chec"));
        terminal.read_with(cx, |terminal, _| {
            let line = terminal.command_line().unwrap();
            assert_eq!(line.next, 'k');
            assert_eq!(line.place_of(4), Point::new(1, 16));
            assert_eq!(line.place_of(8), line.cursor);
            let session = terminal.shell_session().unwrap();
            assert_eq!(session.folder(), Some(Path::new("C:\\code")));
        });
        // The screen is cleared and the prompt drawn again, without marks.
        write(&terminal, "\x1b[2J\x1b[HPS C:\\code> git", cx);
        assert_eq!(line(&terminal, cx).as_deref(), Some("git"));

        write(
            &terminal,
            "\r\n\x1b]133;C;cmdline_url=git;aid=test\x07output",
            cx,
        );
        assert_eq!(line(&terminal, cx), None, "a command runs");
    }

    #[gpui::test]
    fn a_long_line_and_one_of_several_rows(cx: &mut TestAppContext) {
        let terminal = terminal(CommandShell::Bash, cx);
        let long = "x".repeat(150);
        write(&terminal, &format!("{PROMPT}{long} ü界 end"), cx);
        assert_eq!(line(&terminal, cx), Some(format!("{long} ü界 end")));
        write(&terminal, &format!("\r\n{PROMPT}for a in b\r\n> do ls"), cx);
        assert_eq!(line(&terminal, cx).as_deref(), Some("for a in b\ndo ls"));
    }

    #[gpui::test]
    fn no_line_without_a_known_prompt(cx: &mut TestAppContext) {
        let terminal = terminal(CommandShell::Bash, cx);
        write(&terminal, "$ \x1b]133;B\x07ls", cx);
        assert_eq!(line(&terminal, cx), None, "the marks of another shell");
        write(&terminal, "\r\n   \x1b]133;B;aid=test\x07ls", cx);
        assert_eq!(line(&terminal, cx), None, "a prompt without text");
        write(&terminal, &format!("\r\n{PROMPT}ls"), cx);
        write(&terminal, "\x1b[?1049h", cx);
        assert_eq!(line(&terminal, cx), None, "a program has the full screen");
        write(&terminal, "\x1b[?1049l", cx);
        assert_eq!(line(&terminal, cx).as_deref(), Some("ls"));
        // Both marks at once: the place of the prompt comes when the command runs already.
        write(
            &terminal,
            "\r\n$ \x1b]133;B;aid=test\x07ls\r\n\x1b]133;C;aid=test\x07$ ls",
            cx,
        );
        assert_eq!(line(&terminal, cx), None);
    }

    #[gpui::test]
    fn the_history_has_no_secrets(cx: &mut TestAppContext) {
        let terminal = terminal(CommandShell::PowerShell, cx);
        for command in [
            "git status",
            "cargo test",
            "git status",
            "%20git log",
            "curl -u me:hunter2 https://example.test",
            "git clone https://me:hunter2@example.test/a.git",
            "mysql -uroot -phunter2",
            "docker login -p hunter2",
            "$env:GITHUB_TOKEN = 'hunter2'",
            "tool --password hunter2",
            "two%0Alines",
        ] {
            write(
                &terminal,
                &format!("\x1b]133;C;cmdline_url={command};aid=test\x07"),
                cx,
            );
        }
        terminal.read_with(cx, |terminal, _| {
            let session = terminal.shell_session().unwrap();
            assert_eq!(*session.history(), ["git status", "cargo test"]);
        });
        assert!(!may_hold_secret("ssh me@example.test"));
        assert!(!may_hold_secret("mkdir -p a/b"));
    }

    #[test]
    fn the_paths_of_git_bash_become_those_of_windows() {
        let root = Path::new("C:/Git");
        let path = |path: &str| to_windows_path(path, Some(root));
        assert_eq!(path("/c/Users/me"), Some(PathBuf::from("C:/Users/me")));
        assert_eq!(path("/d"), Some(PathBuf::from("D:/")));
        assert_eq!(path("/usr/bin"), Some(root.join("usr/bin")));
        assert_eq!(path("/bin"), Some(root.join("usr").join("bin")));
        assert_eq!(path("src/main.rs"), Some(PathBuf::from("src/main.rs")));
        assert_eq!(path("//server/share"), None);
        assert_eq!(to_windows_path("C:\\a", None), Some(PathBuf::from("C:\\a")));
    }
}
