//! The sessions that Claude Code keeps on this computer, whoever started them. Only the beginning
//! and the end of a file are read, and only for the title, the folder, the branch and the times.
//!
//! Where the files are: https://code.claude.com/docs/en/sessions#where-transcripts-are-stored.
//! Their lines are not documented. What is read here is what Anthropic's own `list_sessions` reads
//! (https://github.com/anthropics/claude-agent-sdk-python, `_internal/sessions.py`), together with
//! the session index of https://github.com/agentclientprotocol/claude-agent-acp. A line that looks
//! different counts as not there.

use std::{
    ffi::OsString,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::is_conversation_id;

/// How much is read at the beginning and at the end of a file.
pub const WINDOW: u64 = 64 * 1024;
const LONGEST_FOLDER_NAME: usize = 200;
const LONGEST_TITLE: usize = 200;
/// Seconds. Claude Code writes the file of a running session a moment after its process began.
const START_TOLERANCE: i64 = 60;
/// How `claude -p` marks each line of its sessions. The SDKs have `sdk-ts` and `sdk-py`, and the
/// chats of other editors are among theirs. It is not documented. `claude-agent-acp` names it in
/// `src/v1/session-writers.ts`.
const WITHOUT_TERMINAL: &str = "sdk-cli";

/// What a session file says about its session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedSession {
    pub title: Option<String>,
    /// Where the session began, or where it was moved.
    pub folder: Option<PathBuf>,
    pub branch: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub last_message_at: Option<DateTime<Utc>>,
    /// Only `claude -p` wrote it. Claude Code leaves such a session out of its own list, and a
    /// script can make very many.
    pub is_print_run: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Line {
    #[serde(rename = "type")]
    kind: Option<String>,
    is_sidechain: Option<bool>,
    is_meta: Option<bool>,
    is_compact_summary: Option<bool>,
    entrypoint: Option<String>,
    timestamp: Option<DateTime<Utc>>,
    git_branch: Option<String>,
    cwd: Option<String>,
    relocated_cwd: Option<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    last_prompt: Option<String>,
    summary: Option<String>,
    message: Option<Message>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Message {
    content: Value,
}

/// The folder in which Claude Code keeps its data. `config_folder` is the value of
/// `CLAUDE_CONFIG_DIR`.
pub fn claude_folder(config_folder: Option<OsString>, home: &Path) -> PathBuf {
    config_folder
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute())
        .unwrap_or_else(|| home.join(".claude"))
}

/// Whether the sessions of `folder` are in a folder with this name. Several folders can have the
/// same name there, because everything but ASCII letters and digits becomes a hyphen.
pub fn is_sessions_folder_of(name: &str, folder: &Path) -> bool {
    let expected = plain_name(&folder.to_string_lossy());
    let is_same = |name: &str, expected: &str| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(expected)
        } else {
            name == expected
        }
    };
    if expected.len() <= LONGEST_FOLDER_NAME {
        return is_same(name, &expected);
    }
    // A long name is cut and ends with a hash, which is not the same in every version.
    let Some((start, end)) = name.split_at_checked(LONGEST_FOLDER_NAME) else {
        return false;
    };
    end.starts_with('-')
        && expected
            .get(..LONGEST_FOLDER_NAME)
            .is_some_and(|expected| is_same(start, expected))
}

fn plain_name(path: &str) -> String {
    // Claude Code replaces the units of UTF-16 text.
    path.encode_utf16()
        .map(|unit| {
            u8::try_from(unit)
                .ok()
                .filter(u8::is_ascii_alphanumeric)
                .map_or('-', char::from)
        })
        .collect()
}

/// Whether two texts name the same folder.
pub fn is_same_folder(first: &Path, second: &Path) -> bool {
    let plain = |path: &Path| {
        let path = path.to_string_lossy();
        if cfg!(windows) {
            let path = path.replace('/', "\\").to_lowercase();
            path.trim_end_matches('\\').to_string()
        } else {
            path.trim_end_matches('/').to_string()
        }
    };
    plain(first) == plain(second)
}

/// The id of the session in this file. `None` for the other files that Claude Code keeps there.
pub fn session_id_of(file: &Path) -> Option<String> {
    if file.extension()? != "jsonl" {
        return None;
    }
    let id = file.file_stem()?.to_str()?;
    let is_uuid = id.len() == 36
        && id.char_indices().all(|(index, character)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                character == '-'
            } else {
                character.is_ascii_hexdigit()
            }
        });
    is_uuid.then(|| id.to_string())
}

/// Reads a session file. `None` for one without a conversation, for the work of a subagent, and for
/// content that is not known.
pub fn read_session(file: &mut (impl Read + Seek + ?Sized)) -> io::Result<Option<SavedSession>> {
    let length = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    let head = read_window(file)?;
    let tail = if length > WINDOW {
        file.seek(SeekFrom::Start(length - WINDOW))?;
        read_window(file)?
    } else {
        head.clone()
    };
    Ok(session_of(&head, &tail))
}

fn read_window(file: &mut (impl Read + ?Sized)) -> io::Result<String> {
    let mut bytes = Vec::new();
    // The file can grow meanwhile.
    file.take(WINDOW).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The lines at the cuts, and one that is being written, are no complete JSON and do not count.
fn session_of(head: &str, tail: &str) -> Option<SavedSession> {
    let first_message = head
        .lines()
        .filter(|line| line.contains("\"isSidechain\""))
        .find_map(parse);
    if first_message.is_some_and(|line| line.is_sidechain == Some(true)) {
        return None;
    }

    let prompt = first_prompt(head);
    let has_answer = [head, tail].iter().any(|text| {
        text.contains("\"type\":\"assistant\"") || text.contains("\"type\": \"assistant\"")
    });
    // A first message with a picture is longer than what is read.
    let has_long_prompt = || {
        head.lines()
            .next_back()
            .is_some_and(|line| line.contains("\"type\":\"user\"") && parse(line).is_none())
    };
    if !has_answer && !matches!(prompt, Some(Prompt::Text(_))) && !has_long_prompt() {
        return None;
    }

    let title = title_in(tail, "\"customTitle\"", |line| line.custom_title)
        .or_else(|| title_in(head, "\"customTitle\"", |line| line.custom_title))
        .or_else(|| title_in(tail, "\"aiTitle\"", |line| line.ai_title))
        .or_else(|| title_in(head, "\"aiTitle\"", |line| line.ai_title))
        .or_else(|| title_in(tail, "\"lastPrompt\"", |line| line.last_prompt))
        .or_else(|| title_in(tail, "\"summary\"", |line| line.summary))
        .or_else(|| {
            prompt.and_then(|prompt| match prompt {
                Prompt::Text(text) | Prompt::Command(text) => title_from(&text),
            })
        });
    let folder = last_in(tail, "\"relocatedCwd\"", |line| line.relocated_cwd)
        .or_else(|| {
            head.lines()
                .filter(|line| line.contains("\"cwd\""))
                .find_map(|line| parse(line)?.cwd)
        })
        // The line can be cut after it.
        .or_else(|| text_after(head, "\"cwd\":"))
        .or_else(|| last_in(tail, "\"cwd\"", |line| line.cwd));
    let branch = last_in(tail, "\"gitBranch\"", |line| line.git_branch)
        .or_else(|| last_in(head, "\"gitBranch\"", |line| line.git_branch))
        // This stands for a commit without a branch.
        .filter(|branch| branch != "HEAD");
    let created_at = head
        .lines()
        .filter(|line| line.contains("\"timestamp\""))
        .find_map(|line| parse(line)?.timestamp);
    let last_message_at = tail
        .lines()
        .rev()
        .filter(|line| line.contains("\"timestamp\""))
        .find_map(|line| parse(line)?.timestamp);

    Some(SavedSession {
        title,
        folder: folder.map(PathBuf::from),
        branch,
        created_at,
        last_message_at,
        is_print_run: ran_without_terminal(head, tail),
    })
}

/// A session that the user went on with in a terminal, or began there, is theirs.
fn ran_without_terminal(head: &str, tail: &str) -> bool {
    let first = head
        .lines()
        .filter(|line| line.contains("\"entrypoint\""))
        .find_map(|line| parse(line)?.entrypoint)
        // The last line can be cut after it.
        .or_else(|| text_after(head.lines().next_back()?, "\"entrypoint\":"));
    let last = last_in(tail, "\"entrypoint\"", |line| line.entrypoint);
    let mut found = first.iter().chain(&last).peekable();
    found.peek().is_some() && found.all(|entrypoint| entrypoint == WITHOUT_TERMINAL)
}

fn parse(line: &str) -> Option<Line> {
    serde_json::from_str(line).ok()
}

/// The last text that is not empty.
fn last_in(text: &str, name: &str, field: fn(Line) -> Option<String>) -> Option<String> {
    text.lines()
        .rev()
        .filter(|line| line.contains(name))
        .filter_map(|line| field(parse(line)?))
        .find(|value| !value.trim().is_empty())
}

fn title_in(text: &str, name: &str, field: fn(Line) -> Option<String>) -> Option<String> {
    title_from(&last_in(text, name, field)?)
}

/// The JSON text that follows a name, in a line that need not be complete.
fn text_after(text: &str, name: &str) -> Option<String> {
    let (_, rest) = text.split_once(name)?;
    serde_json::Deserializer::from_str(rest)
        .into_iter::<String>()
        .next()?
        .ok()
}

enum Prompt {
    Text(String),
    /// A command such as `/init`, which counts only when nothing else was written.
    Command(String),
}

fn first_prompt(head: &str) -> Option<Prompt> {
    let mut command = None;
    for line in head.lines().filter(|line| line.contains("\"user\"")) {
        let Some(line) = parse(line) else {
            continue;
        };
        if line.kind.as_deref() != Some("user")
            || line.is_meta == Some(true)
            || line.is_compact_summary == Some(true)
        {
            continue;
        }
        for text in line.message.iter().flat_map(texts_of) {
            let text = text.trim();
            if let Some(name) = between(text, "<command-name>", "</command-name>") {
                command.get_or_insert_with(|| Prompt::Command(name.to_string()));
            } else if let Some(input) = between(text, "<bash-input>", "</bash-input>") {
                return Some(Prompt::Text(format!("! {}", input.trim())));
            } else if !text.is_empty()
                && !starts_with_tag(text)
                && !text.starts_with("[Request interrupted by user")
            {
                return Some(Prompt::Text(text.to_string()));
            }
        }
    }
    command
}

/// The result of a tool is a message of the user too, and has no text of theirs.
fn texts_of(message: &Message) -> Vec<&str> {
    match &message.content {
        Value::String(text) => vec![text],
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect(),
        _ => Vec::new(),
    }
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(start)?;
    Some(rest.split_once(end)?.0)
}

/// What Claude Code and its hooks add to a conversation stands in tags.
fn starts_with_tag(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    rest.starts_with(|character: char| character.is_ascii_lowercase())
        && rest
            .trim_start_matches(|character: char| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
            })
            .starts_with(|character: char| character == '>' || character.is_whitespace())
}

/// One line of limited length. `None` when nothing is left to show.
fn title_from(text: &str) -> Option<String> {
    let mut title = String::new();
    let mut length = 0;
    // A prompt can be very long.
    for word in text.split(|character: char| character.is_whitespace() || character.is_control()) {
        if word.is_empty() {
            continue;
        }
        if !title.is_empty() {
            title.push(' ');
            length += 1;
        }
        for character in word.chars() {
            if length == LONGEST_TITLE {
                title.push('…');
                return Some(title);
            }
            title.push(character);
            length += 1;
        }
    }
    (!title.is_empty()).then_some(title)
}

/// What a running Claude Code says about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunningState {
    Working,
    /// It goes on when the user permits or answers something.
    Waiting,
    Idle,
    Unknown,
}

/// An entry of the folder `sessions`, where each running Claude Code has a file. Only the folder is
/// documented (https://code.claude.com/docs/en/claude-directory). The names are read as
/// `claude-agent-acp` reads them, and as `claude agents --json` prints them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningSession {
    pub session_id: String,
    pub process_id: u32,
    pub started_at: Option<DateTime<Utc>>,
    pub state: RunningState,
    /// Another program runs Claude Code through its SDK.
    pub is_driven: bool,
    /// Claude Code runs it in the background under this id, and a terminal can join it.
    pub job_id: Option<String>,
}

impl RunningSession {
    /// Whether the process that began at this time, in seconds since 1970, is the one that wrote the
    /// file. The system can give the id of a process that has ended to another program.
    pub fn is_of_process(&self, process_started_at: u64) -> bool {
        self.started_at.is_none_or(|started_at| {
            process_started_at as i64 <= started_at.timestamp() + START_TOLERANCE
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunningFile {
    pid: u32,
    session_id: String,
    #[serde(default)]
    started_at: Option<i64>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    entrypoint: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    job_id: Option<String>,
}

/// The process that a file of the folder `sessions` is about. `None` for other files.
pub fn process_id_of(file: &Path) -> Option<u32> {
    if file.extension()? != "json" {
        return None;
    }
    file.file_stem()?.to_str()?.parse().ok()
}

pub fn running_session(process_id: u32, content: &str) -> Option<RunningSession> {
    let file = serde_json::from_str::<RunningFile>(content).ok()?;
    if file.pid != process_id {
        return None;
    }
    let is_driven = file
        .entrypoint
        .is_some_and(|entrypoint| entrypoint.starts_with("sdk-"));
    let state = match file.status.as_deref() {
        // Under an SDK, Claude Code says that it is busy long after its turn.
        _ if is_driven => RunningState::Unknown,
        Some("busy" | "shell") => RunningState::Working,
        Some("waiting") => RunningState::Waiting,
        Some("idle") => RunningState::Idle,
        _ => RunningState::Unknown,
    };
    let job_id = file
        .job_id
        .filter(|id| file.kind.as_deref() == Some("bg") && is_conversation_id(id));
    Some(RunningSession {
        session_id: file.session_id,
        process_id,
        started_at: file.started_at.and_then(DateTime::from_timestamp_millis),
        state,
        is_driven,
        job_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    fn lines(values: &[Value]) -> String {
        values
            .iter()
            .map(|value| format!("{value}\n"))
            .collect::<String>()
    }

    fn message(kind: &str, text: &str, time: &str) -> Value {
        json!({
            "parentUuid": null,
            "isSidechain": false,
            "cwd": "/code/my shop",
            "gitBranch": "main",
            "type": kind,
            "message": { "role": kind, "content": text },
            "timestamp": time,
        })
    }

    fn conversation() -> Vec<Value> {
        vec![
            message("user", "Fix the cart", "2026-03-01T10:00:00.000Z"),
            message("assistant", "Done.", "2026-03-01T10:05:00.000Z"),
        ]
    }

    fn read(content: &str) -> Option<SavedSession> {
        read_session(&mut Cursor::new(content.as_bytes())).unwrap()
    }

    fn title(values: &[Value]) -> Option<String> {
        read(&lines(values))?.title
    }

    #[test]
    fn test_a_session_has_its_title_folder_branch_and_times() {
        let mut values = conversation();
        values[1]["gitBranch"] = json!("cart");
        let session = read(&lines(&values)).unwrap();
        assert_eq!(session.title.as_deref(), Some("Fix the cart"));
        assert_eq!(session.folder, Some(PathBuf::from("/code/my shop")));
        assert_eq!(session.branch.as_deref(), Some("cart"));
        assert_eq!(
            session.created_at.unwrap().to_rfc3339(),
            "2026-03-01T10:00:00+00:00"
        );
        assert_eq!(
            session.last_message_at.unwrap().to_rfc3339(),
            "2026-03-01T10:05:00+00:00"
        );
    }

    #[test]
    fn test_the_title_of_the_user_wins_over_the_others() {
        let mut values = conversation();
        values.push(json!({ "type": "last-prompt", "lastPrompt": "And\nthe  basket" }));
        assert_eq!(title(&values).as_deref(), Some("And the basket"));
        values.push(json!({ "type": "ai-title", "aiTitle": "Cart fixes" }));
        assert_eq!(title(&values).as_deref(), Some("Cart fixes"));
        values.push(json!({ "type": "custom-title", "customTitle": "My cart" }));
        values.push(json!({ "type": "ai-title", "aiTitle": "Later" }));
        assert_eq!(title(&values).as_deref(), Some("My cart"));
        values.push(json!({ "type": "custom-title", "customTitle": "My second cart" }));
        assert_eq!(title(&values).as_deref(), Some("My second cart"));
    }

    #[test]
    fn test_a_title_inside_a_message_is_none() {
        let mut values = conversation();
        let quoted = json!({ "type": "custom-title", "customTitle": "Quoted" }).to_string();
        values.push(message("user", &quoted, "2026-03-01T10:06:00.000Z"));
        values[2]["toolUseResult"] = json!({ "customTitle": "Nested" });
        assert_eq!(title(&values).as_deref(), Some("Fix the cart"));
    }

    #[test]
    fn test_what_the_program_adds_is_no_title() {
        let time = "2026-03-01T10:00:00.000Z";
        let mut meta = message("user", "Caveat: the messages below", time);
        meta["isMeta"] = json!(true);
        let command = "<command-name>/model</command-name><command-args></command-args>";
        let mut blocks = message("user", "", time);
        blocks["message"]["content"] = json!([
            { "type": "text", "text": "<ide_opened_file>cart.rs</ide_opened_file>" },
            { "type": "text", "text": "x < y in the cart" },
        ]);
        let values = [
            json!({ "type": "permission-mode", "permissionMode": "default" }),
            meta,
            message("user", command, time),
            message(
                "user",
                "<local-command-stdout>ok</local-command-stdout>",
                time,
            ),
            message("user", "[Request interrupted by user]", time),
            blocks,
        ];
        assert_eq!(title(&values).as_deref(), Some("x < y in the cart"));
        // Nobody talked to the agent.
        assert_eq!(read(&lines(&values[..5])), None);

        let mut answered = values[..3].to_vec();
        answered.push(message("assistant", "Done.", time));
        assert_eq!(title(&answered).as_deref(), Some("/model"));
    }

    #[test]
    fn test_empty_strange_and_subagent_files_show_nothing() {
        for content in [
            "",
            "\n\n",
            "not a session",
            "[]\n7\nnull\n",
            "{\"type\":\"user\"}\n",
            "{\"type\":7,\"message\":\"?\"}\n",
            "{\"type\":\"summary\",\"summary\":\"Alone\"}\n",
            "\u{0}\u{0}\u{0}",
        ] {
            assert_eq!(read(content), None, "{content:?}");
        }
        let mut values = conversation();
        values[0]["isSidechain"] = json!(true);
        values.insert(0, json!({ "type": "mode" }));
        assert_eq!(read(&lines(&values)), None);
    }

    #[test]
    fn test_a_run_of_claude_without_a_terminal_is_marked() {
        let is_print_run = |marks: [Option<&str>; 2]| {
            let mut values = conversation();
            for (value, mark) in values.iter_mut().zip(marks) {
                if let Some(mark) = mark {
                    value["entrypoint"] = json!(mark);
                }
            }
            // Such a run begins with a line that has no mark.
            values.insert(
                0,
                json!({ "type": "queue-operation", "operation": "enqueue" }),
            );
            read(&lines(&values)).unwrap().is_print_run
        };
        assert!(is_print_run([Some("sdk-cli"), Some("sdk-cli")]));
        assert!(is_print_run([Some("sdk-cli"), None]));
        for mark in ["cli", "claude-vscode", "sdk-ts", "sdk-py", "new"] {
            assert!(!is_print_run([Some(mark), Some(mark)]), "{mark}");
        }
        assert!(!is_print_run([None, None]));
        // A script asked something in a session of the user, and the user went on with one of a
        // script.
        assert!(!is_print_run([Some("cli"), Some("sdk-cli")]));
        assert!(!is_print_run([Some("sdk-cli"), Some("cli")]));

        // The mark counts where it stands in the line, and not in a text.
        let mut values = conversation();
        values[0]["message"]["content"] = json!("What is \"entrypoint\":\"sdk-cli\"?");
        assert!(!read(&lines(&values)).unwrap().is_print_run);
    }

    #[test]
    fn test_a_long_run_without_a_terminal_is_marked() {
        let mut first = message("user", "", "2026-03-01T10:00:00.000Z");
        first["message"]["content"] = json!("A".repeat(2 * WINDOW as usize));
        let first = first
            .to_string()
            .replacen('{', "{\"entrypoint\":\"sdk-cli\",", 1);
        assert!(read(&format!("{first}\n")).unwrap().is_print_run);
    }

    #[test]
    fn test_a_last_line_that_is_being_written_does_not_count() {
        let whole = lines(&conversation());
        let expected = read(&whole);
        let next = message("user", "And the basket", "2026-03-01T11:00:00.000Z").to_string();
        for length in [1, next.len() / 2, next.len() - 1] {
            assert_eq!(read(&format!("{whole}{}", &next[..length])), expected);
        }
    }

    #[test]
    fn test_a_moved_session_belongs_to_its_new_folder() {
        let mut values = conversation();
        values.push(json!({ "type": "relocated", "relocatedCwd": "/code/other" }));
        let session = read(&lines(&values)).unwrap();
        assert_eq!(session.folder, Some(PathBuf::from("/code/other")));
    }

    #[test]
    fn test_long_titles_are_cut_between_characters() {
        let title = title_from(&"ä b\n".repeat(1000)).unwrap();
        assert_eq!(title.chars().count(), LONGEST_TITLE + 1);
        assert!(title.starts_with("ä b ä"));
        assert!(title.ends_with('…'));
        assert_eq!(title_from(" \u{1b}\t\n"), None);
    }

    /// A file that is not in memory, and that counts what is read of it.
    struct HugeFile {
        head: Vec<u8>,
        tail: Vec<u8>,
        length: u64,
        position: u64,
        read: u64,
    }

    impl Read for HugeFile {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let tail_start = self.length - self.tail.len() as u64;
            let count = buffer.len().min((self.length - self.position) as usize);
            for (offset, byte) in buffer[..count].iter_mut().enumerate() {
                let position = self.position + offset as u64;
                *byte = if position >= tail_start {
                    self.tail[(position - tail_start) as usize]
                } else {
                    self.head.get(position as usize).copied().unwrap_or(b'x')
                };
            }
            self.position += count as u64;
            self.read += count as u64;
            Ok(count)
        }
    }

    impl Seek for HugeFile {
        fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
            self.position = match target {
                SeekFrom::Start(position) => position,
                SeekFrom::End(offset) => self.length.saturating_add_signed(offset),
                SeekFrom::Current(offset) => self.position.saturating_add_signed(offset),
            };
            Ok(self.position)
        }
    }

    #[test]
    fn test_of_a_huge_file_only_the_ends_are_read() {
        let values = conversation();
        let mut file = HugeFile {
            head: lines(&values[..1]).into_bytes(),
            tail: format!("\n{}", lines(&values[1..])).into_bytes(),
            length: 100 * 1024 * 1024,
            position: 0,
            read: 0,
        };
        let session = read_session(&mut file).unwrap().unwrap();
        assert_eq!(session.title.as_deref(), Some("Fix the cart"));
        assert!(session.last_message_at > session.created_at);
        assert!(file.read <= 2 * WINDOW, "{} bytes were read", file.read);
    }

    #[test]
    fn test_a_first_message_with_a_picture_is_longer_than_what_is_read() {
        let mut first = message("user", "", "2026-03-01T10:00:00.000Z");
        first["message"]["content"] = json!([
            { "type": "image", "source": { "data": "A".repeat(2 * WINDOW as usize) } },
            { "type": "text", "text": "What is this?" },
        ]);
        // As Claude Code writes it: the folder comes before the message.
        let first = first.to_string();
        assert!(first.find("\"cwd\"") < first.find("\"message\""));
        let session = read(&format!("{first}\n")).unwrap();
        assert_eq!(session.title, None);
        assert_eq!(session.folder, Some(PathBuf::from("/code/my shop")));
    }

    #[test]
    fn test_the_folder_of_a_project_is_found_by_its_name() {
        let folder = Path::new("/code/my shop/v1.2_ä");
        assert!(is_sessions_folder_of("-code-my-shop-v1-2--", folder));
        assert!(!is_sessions_folder_of("-code-my-shop-v1-2-", folder));
        assert!(is_sessions_folder_of(
            "C--code-shop",
            Path::new(r"C:\code\shop")
        ));
        assert_eq!(
            is_sessions_folder_of("c--CODE-shop", Path::new(r"C:\code\shop")),
            cfg!(windows)
        );

        let long = format!("/{}", "a".repeat(300));
        let start = format!("-{}", "a".repeat(199));
        assert!(is_sessions_folder_of(
            &format!("{start}-1x2y"),
            Path::new(&long)
        ));
        assert!(!is_sessions_folder_of(&start, Path::new(&long)));
        assert!(!is_sessions_folder_of(
            &format!("{start}a-1x2y"),
            Path::new(&long)
        ));
    }

    #[test]
    fn test_the_same_folder_in_other_words() {
        assert!(is_same_folder(
            Path::new("/code/shop/"),
            Path::new("/code/shop")
        ));
        assert!(!is_same_folder(
            Path::new("/code/shop"),
            Path::new("/code-shop")
        ));
        assert_eq!(
            is_same_folder(Path::new("c:/Code/shop"), Path::new(r"C:\code\shop")),
            cfg!(windows)
        );
    }

    #[test]
    fn test_only_session_files_count() {
        let id = "0b7f1c5e-3a52-4d0e-9d0a-2f6f1f8f6a11";
        let id_of = |name: String| session_id_of(&Path::new("/projects/-code").join(name));
        assert_eq!(id_of(format!("{id}.jsonl")).as_deref(), Some(id));
        for name in [
            format!("{id}.jsonl.superseded-1"),
            format!("{id}.orphaned-1-a.jsonl"),
            format!("{id}.json"),
            "agent-a1b2c3.jsonl".to_string(),
            "memory".to_string(),
        ] {
            assert_eq!(id_of(name.clone()), None, "{name}");
        }
    }

    #[test]
    fn test_the_folder_of_claude_code_follows_its_variable() {
        let home = Path::new("/home/ann");
        assert_eq!(claude_folder(None, home), home.join(".claude"));
        assert_eq!(claude_folder(Some("".into()), home), home.join(".claude"));
        let chosen = if cfg!(windows) {
            r"D:\claude data"
        } else {
            "/srv/claude data"
        };
        assert_eq!(
            claude_folder(Some(chosen.into()), home),
            PathBuf::from(chosen)
        );
    }

    #[test]
    fn test_a_running_session_says_what_it_does() {
        let running = |changes: Value| {
            let mut file = json!({
                "pid": 42,
                "sessionId": "one",
                "startedAt": 1_772_000_000_000_i64,
                "kind": "interactive",
            });
            file.as_object_mut()
                .unwrap()
                .extend(changes.as_object().unwrap().clone());
            running_session(42, &file.to_string())
        };
        let state = |changes| running(changes).unwrap().state;
        assert_eq!(state(json!({ "status": "busy" })), RunningState::Working);
        assert_eq!(state(json!({ "status": "waiting" })), RunningState::Waiting);
        assert_eq!(state(json!({ "status": "idle" })), RunningState::Idle);
        assert_eq!(state(json!({ "status": "new" })), RunningState::Unknown);
        assert_eq!(state(json!({})), RunningState::Unknown);
        let driven = running(json!({ "status": "busy", "entrypoint": "sdk-ts" })).unwrap();
        assert!(driven.is_driven);
        assert_eq!(driven.state, RunningState::Unknown);

        let job = |changes| running(changes).unwrap().job_id;
        let in_background = json!({ "kind": "bg", "jobId": "671f77ee" });
        assert_eq!(job(in_background).as_deref(), Some("671f77ee"));
        assert_eq!(job(json!({ "jobId": "671f77ee" })), None);
        assert_eq!(job(json!({ "kind": "bg" })), None);
        // It goes onto a command line.
        assert_eq!(job(json!({ "kind": "bg", "jobId": "--help" })), None);

        let started = running(json!({})).unwrap();
        assert!(started.is_of_process(1_772_000_000));
        assert!(!started.is_of_process(1_772_000_000 + 3600));

        assert_eq!(running(json!({ "pid": 43 })), None);
        assert_eq!(running_session(42, "{\"pid\":42"), None);
        assert_eq!(process_id_of(Path::new("/sessions/42.json")), Some(42));
        assert_eq!(process_id_of(Path::new("/sessions/42.key")), None);
        assert_eq!(process_id_of(Path::new("/sessions/a.json")), None);
    }
}
