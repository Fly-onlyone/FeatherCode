//! Feather: what is remembered about each agent session that has a worktree: where it began, which
//! conversation belongs to it, and what was copied into it.

use std::{
    future::Future,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use db::kvp::KeyValueStore;
use gpui::App;
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

const NAMESPACE: &str = "feather_sessions";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// A short name for the session.
    pub title: String,
    /// The text the user gave the agent.
    pub task: String,
    /// The conversation, as the agent panel writes it. `None` until it has started.
    #[serde(default)]
    pub conversation: Option<String>,
    /// Whether the uncommitted changes of the checkout came along.
    #[serde(default)]
    pub took_changes: bool,
    /// One for each repository of the project.
    pub repositories: Vec<SessionRepository>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRepository {
    pub worktree_path: PathBuf,
    /// The checkout the session was started from.
    pub source_path: PathBuf,
    pub branch: String,
    /// The commit the branch began at.
    pub base_sha: String,
    /// The branch it began at, if it was one.
    #[serde(default)]
    pub base_branch: Option<String>,
    /// Ignored files that were copied into the worktree, relative to it.
    #[serde(default)]
    pub copied_files: Vec<String>,
    /// Whether the changes were squashed or applied, which leaves no trace of the branch.
    #[serde(default)]
    pub brought_back: bool,
}

impl SessionRecord {
    pub fn repository_at(&self, worktree_path: &Path) -> Option<&SessionRepository> {
        self.repositories
            .iter()
            .find(|repository| repository.worktree_path == worktree_path)
    }
}

/// The session whose worktree is at `worktree_path`.
pub fn session_at(worktree_path: &Path, cx: &App) -> Option<SessionRecord> {
    let store = KeyValueStore::global(cx);
    let value = store
        .scoped(NAMESPACE)
        .read(&worktree_path.to_string_lossy())
        .log_err()??;
    serde_json::from_str(&value).log_err()
}

/// Saves the session under each of its worktrees.
pub fn save_session(record: &SessionRecord, cx: &App) -> impl Future<Output = Result<()>> + use<> {
    let store = KeyValueStore::global(cx);
    let keys = keys(record);
    let value = serde_json::to_string(record).context("failed to serialize a session");
    async move {
        let value = value?;
        for key in keys {
            store.scoped(NAMESPACE).write(key, value.clone()).await?;
        }
        Ok(())
    }
}

/// Forgets a worktree of the session, and the session with its last one.
pub fn forget_worktree(
    record: &SessionRecord,
    worktree_path: &Path,
    cx: &App,
) -> impl Future<Output = Result<()>> + use<> {
    let store = KeyValueStore::global(cx);
    let key = worktree_path.to_string_lossy().into_owned();
    let mut rest = record.clone();
    rest.repositories
        .retain(|repository| repository.worktree_path != worktree_path);
    let save_rest = save_session(&rest, cx);
    async move {
        store.scoped(NAMESPACE).delete(key).await?;
        save_rest.await
    }
}

fn keys(record: &SessionRecord) -> Vec<String> {
    record
        .repositories
        .iter()
        .map(|repository| repository.worktree_path.to_string_lossy().into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    fn repository(name: &str) -> SessionRepository {
        SessionRepository {
            worktree_path: PathBuf::from(format!("/worktrees/{name}")),
            source_path: PathBuf::from(format!("/code/{name}")),
            branch: "feather/task".into(),
            base_sha: "0123".into(),
            base_branch: Some("main".into()),
            copied_files: vec![".env".into()],
            brought_back: false,
        }
    }

    #[gpui::test]
    async fn test_a_session_is_found_at_each_of_its_worktrees(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
        let record = SessionRecord {
            title: "Task".into(),
            task: "Do the task".into(),
            conversation: None,
            took_changes: true,
            repositories: vec![repository("one"), repository("two")],
        };
        cx.update(|cx| save_session(&record, cx)).await.unwrap();

        let one = Path::new("/worktrees/one");
        let two = Path::new("/worktrees/two");
        cx.update(|cx| {
            assert_eq!(session_at(one, cx).as_ref(), Some(&record));
            assert_eq!(session_at(two, cx).as_ref(), Some(&record));
            assert_eq!(session_at(Path::new("/code/one"), cx), None);
        });

        cx.update(|cx| forget_worktree(&record, one, cx))
            .await
            .unwrap();
        cx.update(|cx| {
            assert_eq!(session_at(one, cx), None);
            let rest = session_at(two, cx).unwrap();
            assert!(rest.repository_at(one).is_none());
            assert!(rest.repository_at(two).is_some());
        });
    }
}
