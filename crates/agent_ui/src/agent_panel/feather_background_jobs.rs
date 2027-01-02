//! Feather: the sessions that Claude Code itself runs in the background, as `claude --bg` starts
//! them. A terminal of Feather joins such a session and leaves it again, and the session goes on
//! without it. So what its agent does is known only from the file of Claude Code.

use crate::ThreadWork;
use feather_terminal_agents::claude_sessions::{
    RunningSession, RunningState, process_id_of, running_session,
};
use fs::Fs;
use futures::StreamExt as _;
use std::path::{Path, PathBuf};
use util::ResultExt as _;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BackgroundJob {
    pub id: String,
    pub has_ended: bool,
    state: RunningState,
    file: PathBuf,
}

impl BackgroundJob {
    /// The job that has this conversation open right now.
    pub async fn find(fs: &dyn Fs, claude_folder: &Path, conversation: &str) -> Option<Self> {
        let folder = claude_folder.join("sessions");
        // Claude Code makes it with its first session.
        if !fs.is_dir(&folder).await {
            return None;
        }
        let mut files = fs.read_dir(&folder).await.log_err()?;
        let mut jobs = Vec::new();
        while let Some(file) = files.next().await {
            let Some(file) = file.log_err() else {
                continue;
            };
            if let Some(session) = read(fs, &file).await
                && session.session_id == conversation
                && let Some(id) = session.job_id.clone()
            {
                let job = Self {
                    id,
                    has_ended: false,
                    state: session.state,
                    file,
                };
                jobs.push((session, job));
            }
        }
        let process_ids = jobs
            .iter()
            .map(|(session, _)| session.process_id)
            .collect::<Vec<_>>();
        let processes = feather_efficiency::running_processes(&process_ids);
        // The file of a process that was ended stays.
        jobs.into_iter()
            .find(|(session, _)| {
                processes
                    .get(&session.process_id)
                    .is_some_and(|process| session.is_of_process(process.started_at))
            })
            .map(|(_, job)| job)
    }

    /// The same job as its file says it now. Without the file, it has ended.
    pub async fn look_again(mut self, fs: &dyn Fs) -> Self {
        let session = read(fs, &self.file)
            .await
            .filter(|session| session.job_id.as_ref() == Some(&self.id));
        self.has_ended = session.is_none();
        self.state = session.map_or(RunningState::Unknown, |session| session.state);
        self
    }

    pub fn work(&self) -> ThreadWork {
        match self.state {
            RunningState::Working => ThreadWork::Working,
            RunningState::Waiting => ThreadWork::WaitingForAnswer,
            RunningState::Idle | RunningState::Unknown => ThreadWork::Idle,
        }
    }
}

async fn read(fs: &dyn Fs, file: &Path) -> Option<RunningSession> {
    let process_id = process_id_of(file)?;
    // It goes away with its process, also between two looks.
    let content = fs.load(file).await.ok()?;
    running_session(process_id, &content)
}
