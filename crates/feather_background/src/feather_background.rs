//! What the IDE and the tray app tell each other about the sessions whose agents work, in closed
//! windows and in open ones. The IDE writes a small file, and the tray sends a message through the
//! pipe that the IDE has for its second instance.

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

/// The IDE puts this property on a window that shows tabs of another window. The tray closes only
/// the others, which take such a window along.
pub const SIDE_WINDOW_PROPERTY: &str = "FeatherSideWindow";

/// The tray program, in the folder `tools` of an installation.
pub const TRAY_PROGRAM: &str = "feathercode-tray.exe";
/// The IDE starts the tray program with this each time it has started itself. The tray program
/// decides whether the icon comes back.
pub const TRAY_WITH_IDE: &str = "--with-ide";
/// The user wants the icon now.
pub const TRAY_SHOW_ICON: &str = "--show-icon";

const STATUS_FILE: &str = "background_agents.json";
/// Windows knows no program for this kind of link, so a web page cannot send it.
const REQUEST_PREFIX: &str = "feathercode-background://";
/// The pipe reads this many bytes, and the last one ends the text.
const LONGEST_MESSAGE: usize = 127;
const READ_ATTEMPTS: usize = 5;
const READ_PAUSE: Duration = Duration::from_millis(40);

/// Stands among the jobs of a session that may have jobs which are not known. An older tray shows it
/// as it is, and a newer one knows it from an older IDE, so the text does not change.
pub const UNKNOWN_JOBS: &str = "Scheduled jobs that are not known yet";

/// How the pause of an agent at its usage limit begins, with the time after it. It stands among the
/// jobs, where an older tray shows it as it is.
const LIMIT_PAUSE: &str = "Goes on when the usage limit resets";

pub fn is_limit_pause(job: &str) -> bool {
    job.starts_with(LIMIT_PAUSE)
}

/// The sessions that work, wait for an answer, or left something running. The IDE and the tray are
/// not always of the same version, so what a field means does not change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundStatus {
    /// The IDE that wrote this. The file can outlive it after a crash.
    pub process_id: u32,
    /// Those of the windows that were closed while they worked. Only these keep a closing IDE alive.
    pub agents: Vec<BackgroundAgent>,
    /// Those of the windows that are open.
    #[serde(default)]
    pub open_agents: Vec<BackgroundAgent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundAgent {
    /// Counts up while the IDE runs.
    pub id: u64,
    pub agent: String,
    pub session: String,
    pub project: String,
    pub state: BackgroundAgentState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackgroundAgentState {
    Working,
    WaitingForAnswer,
    /// The agent is done, and these commands that it started still run, or it waits for these jobs
    /// that it has planned.
    CommandsLeft {
        commands: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        jobs: Vec<String>,
        /// Who keeps the session running, and why. Each text stands among the jobs as well, where
        /// an older tray shows it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        kept: Vec<String>,
    },
}

/// What the tray can ask of the IDE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundRequest {
    /// Shows the window of this agent again, at its session.
    Open(u64),
    /// Ends this agent and the commands it started.
    Stop(u64),
    /// Closes all windows, and asks about working agents and unsaved files as the menu does.
    Exit,
    /// Saves the sessions, ends every agent and exits. For windows that are still open, the
    /// questions about unsaved files stay.
    ExitNow,
}

impl BackgroundRequest {
    pub fn to_message(self) -> String {
        match self {
            Self::Open(id) => format!("{REQUEST_PREFIX}open/{id}"),
            Self::Stop(id) => format!("{REQUEST_PREFIX}stop/{id}"),
            Self::Exit => format!("{REQUEST_PREFIX}exit"),
            Self::ExitNow => format!("{REQUEST_PREFIX}exit-now"),
        }
    }

    /// `None` when the message is of another kind.
    pub fn from_message(message: &str) -> Option<Result<Self>> {
        let request = message.strip_prefix(REQUEST_PREFIX)?;
        Some(Self::parse(request))
    }

    fn parse(request: &str) -> Result<Self> {
        let (name, id) = match request.split_once('/') {
            Some((name, id)) => {
                let id = id
                    .parse::<u64>()
                    .with_context(|| format!("{id:?} is not the number of an agent"))?;
                (name, Some(id))
            }
            None => (request, None),
        };
        match (name, id) {
            ("open", Some(id)) => Ok(Self::Open(id)),
            ("stop", Some(id)) => Ok(Self::Stop(id)),
            ("exit", None) => Ok(Self::Exit),
            ("exit-now", None) => Ok(Self::ExitNow),
            _ => bail!("unknown request {request:?}"),
        }
    }

    /// Sends the request to the running IDE. It fails when no IDE runs.
    pub fn send(self) -> Result<()> {
        let message = self.to_message();
        ensure!(message.len() <= LONGEST_MESSAGE, "the message is too long");
        let pipe = format!(r"\\.\pipe\{}-Named-Pipe", release_channel::app_identifier());
        let mut pipe = fs::OpenOptions::new()
            .write(true)
            .open(pipe)
            .context("Feather does not answer")?;
        io::Write::write_all(&mut pipe, message.as_bytes()).context("Feather does not answer")
    }
}

pub fn status_path() -> PathBuf {
    paths::data_dir().join(STATUS_FILE)
}

/// Replaces the file at once, so that a reader never sees half of it.
pub fn write_status(path: &Path, status: &BackgroundStatus) -> Result<()> {
    let new_path = path.with_extension("json.new");
    fs::write(&new_path, serde_json::to_vec(status)?)
        .with_context(|| format!("failed to write {}", new_path.display()))?;
    fs::rename(&new_path, path).with_context(|| format!("failed to replace {}", path.display()))
}

/// `None` when no session runs. The caller checks that the IDE of the file still runs.
pub fn read_status(path: &Path) -> Result<Option<BackgroundStatus>> {
    let mut attempt = 1;
    loop {
        match fs::read(path) {
            Ok(content) => {
                return serde_json::from_slice(&content)
                    .map(Some)
                    .with_context(|| format!("failed to read {}", path.display()));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            // Windows refuses while the IDE puts a new file in its place.
            Err(_) if attempt < READ_ATTEMPTS => {
                attempt += 1;
                thread::sleep(READ_PAUSE);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        }
    }
}

pub fn remove_status(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("failed to delete {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_requests_survive_the_pipe() {
        for request in [
            BackgroundRequest::Open(7),
            BackgroundRequest::Stop(u64::MAX),
            BackgroundRequest::Exit,
            BackgroundRequest::ExitNow,
        ] {
            let message = request.to_message();
            assert!(message.len() <= LONGEST_MESSAGE);
            let parsed = BackgroundRequest::from_message(&message);
            assert_eq!(parsed.map(|parsed| parsed.ok()), Some(Some(request)));
        }
    }

    #[test]
    fn test_other_messages_are_left_alone() {
        assert!(BackgroundRequest::from_message("feathercode-cli://server").is_none());
        for broken in [
            "", "stop", "stop/", "stop/-1", "stop/1/2", "exit/3", "run/1",
        ] {
            let message = format!("{REQUEST_PREFIX}{broken}");
            let parsed = BackgroundRequest::from_message(&message);
            assert!(parsed.is_some_and(|parsed| parsed.is_err()), "{broken}");
        }
    }

    #[test]
    fn test_the_status_is_replaced_and_removed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(STATUS_FILE);
        assert_eq!(read_status(&path).unwrap(), None);
        remove_status(&path).unwrap();

        let mut status = BackgroundStatus {
            process_id: 42,
            agents: vec![BackgroundAgent {
                id: 1,
                agent: "Claude Code".into(),
                session: "Fix the build".into(),
                project: "shop".into(),
                state: BackgroundAgentState::Working,
            }],
            open_agents: Vec::new(),
        };
        write_status(&path, &status).unwrap();
        status.agents[0].state = BackgroundAgentState::CommandsLeft {
            commands: vec!["npm run dev".into()],
            jobs: vec!["Check the build, every hour at :23".into()],
            kept: Vec::new(),
        };
        write_status(&path, &status).unwrap();
        assert_eq!(read_status(&path).unwrap(), Some(status));

        // The IDE and the tray are not always of the same version.
        let without_jobs = r#"{"kind":"commands_left","commands":["npm run dev"]}"#;
        assert_eq!(
            serde_json::from_str::<BackgroundAgentState>(without_jobs).unwrap(),
            BackgroundAgentState::CommandsLeft {
                commands: vec!["npm run dev".into()],
                jobs: Vec::new(),
                kept: Vec::new(),
            }
        );

        remove_status(&path).unwrap();
        assert_eq!(read_status(&path).unwrap(), None);
    }

    #[test]
    fn test_an_older_tray_reads_a_kept_session_and_shows_who_keeps_it() {
        /// What an older tray reads.
        #[derive(Debug, PartialEq, Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum OlderState {
            CommandsLeft {
                commands: Vec<String>,
                #[serde(default)]
                jobs: Vec<String>,
            },
        }
        let state = BackgroundAgentState::CommandsLeft {
            commands: Vec::new(),
            jobs: vec!["Kept running by you".into()],
            kept: vec!["Kept running by you".into()],
        };
        let written = serde_json::to_string(&state).unwrap();
        assert_eq!(
            serde_json::from_str::<OlderState>(&written).unwrap(),
            OlderState::CommandsLeft {
                commands: Vec::new(),
                jobs: vec!["Kept running by you".into()],
            }
        );
        assert_eq!(
            serde_json::from_str::<BackgroundAgentState>(&written).unwrap(),
            state
        );
        // Without a keep, the file is the one that it was before.
        let not_kept = BackgroundAgentState::CommandsLeft {
            commands: vec!["npm run dev".into()],
            jobs: Vec::new(),
            kept: Vec::new(),
        };
        assert_eq!(
            serde_json::to_string(&not_kept).unwrap(),
            r#"{"kind":"commands_left","commands":["npm run dev"]}"#
        );
    }

    #[test]
    fn test_the_status_of_another_version_is_read() {
        // An older IDE writes nothing about open windows.
        let written_by_older_ide = r#"{"process_id":42,"agents":[]}"#;
        assert_eq!(
            serde_json::from_str::<BackgroundStatus>(written_by_older_ide).unwrap(),
            BackgroundStatus {
                process_id: 42,
                ..BackgroundStatus::default()
            }
        );

        /// What an older tray reads.
        #[derive(Deserialize)]
        struct OlderStatus {
            process_id: u32,
            agents: Vec<BackgroundAgent>,
        }
        let status = BackgroundStatus {
            process_id: 42,
            agents: Vec::new(),
            open_agents: vec![BackgroundAgent {
                id: 1,
                agent: "Claude Code".into(),
                session: "Fix the build".into(),
                project: "shop".into(),
                state: BackgroundAgentState::Working,
            }],
        };
        let written = serde_json::to_vec(&status).unwrap();
        let read = serde_json::from_slice::<OlderStatus>(&written).unwrap();
        assert_eq!(read.process_id, 42);
        assert!(read.agents.is_empty(), "no agent of a closed window");
    }
    #[cfg(windows)]
    #[test]
    fn a_file_that_is_in_use_is_read_a_moment_later() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("agents.json");
        let status = BackgroundStatus {
            process_id: 7,
            ..BackgroundStatus::default()
        };
        write_status(&path, &status).unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let release = thread::spawn(move || {
            thread::sleep(READ_PAUSE);
            drop(held);
        });
        assert_eq!(read_status(&path).unwrap(), Some(status));
        release.join().unwrap();
    }
}
