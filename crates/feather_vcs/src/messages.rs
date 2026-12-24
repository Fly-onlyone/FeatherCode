//! The commit messages of a project: the last ones, and what is written for each changelist but not
//! committed yet. They are in Feather's own database.

use anyhow::Result;
use db::kvp::KeyValueStore;
use gpui::App;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, future::Future, path::Path};
use util::ResultExt as _;

const NAMESPACE: &str = "feather_vcs_messages";
const HISTORY_LENGTH: usize = 25;

/// How the changed files are grouped below their changelist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grouping {
    pub by_folder: bool,
    pub by_module: bool,
    pub by_repository: bool,
}

impl Default for Grouping {
    /// What a JetBrains IDE starts with.
    fn default() -> Self {
        Self {
            by_folder: true,
            by_module: true,
            by_repository: true,
        }
    }
}

/// What happens to the ticked files before a commit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitChecks {
    pub reformats: bool,
    pub organizes_imports: bool,
    pub looks_for_todos: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitMessages {
    /// The newest first.
    #[serde(default)]
    history: Vec<String>,
    /// By the name of the changelist, which is what the user knows it by.
    #[serde(default)]
    drafts: BTreeMap<String, String>,
    #[serde(default)]
    signs_off: bool,
    #[serde(default)]
    checks: CommitChecks,
    #[serde(default)]
    grouping: Grouping,
    #[serde(default)]
    shelf_grouping: Grouping,
    #[serde(default)]
    shows_unshelved: bool,
}

impl CommitMessages {
    pub fn load(project_root: &Path, cx: &App) -> Self {
        KeyValueStore::global(cx)
            .scoped(NAMESPACE)
            .read(&project_root.to_string_lossy())
            .log_err()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).log_err())
            .unwrap_or_default()
    }

    pub fn save(&self, project_root: &Path, cx: &App) -> impl Future<Output = Result<()>> + use<> {
        let store = KeyValueStore::global(cx);
        let key = project_root.to_string_lossy().into_owned();
        let text = serde_json::to_string(self);
        async move { store.scoped(NAMESPACE).write(key, text?).await }
    }

    pub fn history(&self) -> &[String] {
        &self.history
    }

    pub fn remember(&mut self, message: &str) {
        let message = message.trim();
        if message.is_empty() {
            return;
        }
        self.history.retain(|known| known != message);
        self.history.insert(0, message.to_string());
        self.history.truncate(HISTORY_LENGTH);
    }

    pub fn draft(&self, list: &str) -> Option<&str> {
        self.drafts.get(list).map(String::as_str)
    }

    /// Gives whether that is something new.
    pub fn set_draft(&mut self, list: &str, text: &str) -> bool {
        if self.draft(list) == Some(text) {
            return false;
        }
        self.drafts.insert(list.to_string(), text.to_string());
        true
    }

    pub fn rename_draft(&mut self, list: &str, new_name: &str) {
        if let Some(text) = self.drafts.remove(list) {
            self.drafts.insert(new_name.to_string(), text);
        }
    }

    pub fn forget_draft(&mut self, list: &str) {
        self.drafts.remove(list);
    }

    pub fn signs_off(&self) -> bool {
        self.signs_off
    }

    pub fn set_signs_off(&mut self, signs_off: bool) {
        self.signs_off = signs_off;
    }

    pub fn checks(&self) -> CommitChecks {
        self.checks
    }

    pub fn set_checks(&mut self, checks: CommitChecks) {
        self.checks = checks;
    }

    pub fn grouping(&self) -> Grouping {
        self.grouping
    }

    pub fn set_grouping(&mut self, grouping: Grouping) {
        self.grouping = grouping;
    }

    pub fn shelf_grouping(&self) -> Grouping {
        self.shelf_grouping
    }

    pub fn set_shelf_grouping(&mut self, grouping: Grouping) {
        self.shelf_grouping = grouping;
    }

    pub fn shows_unshelved(&self) -> bool {
        self.shows_unshelved
    }

    pub fn set_shows_unshelved(&mut self, shows_unshelved: bool) {
        self.shows_unshelved = shows_unshelved;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[test]
    fn the_history_has_each_message_once() {
        let mut messages = CommitMessages::default();
        for number in 0..30 {
            messages.remember(&format!("message {number}\n"));
        }
        messages.remember("  ");
        messages.remember("message 20");
        assert_eq!(messages.history().len(), HISTORY_LENGTH);
        assert_eq!(messages.history()[0], "message 20");
        assert_eq!(messages.history()[1], "message 29");
        assert_eq!(
            messages
                .history()
                .iter()
                .filter(|message| *message == "message 20")
                .count(),
            1
        );
    }

    #[gpui::test]
    async fn messages_are_kept_for_each_project(cx: &mut TestAppContext) {
        let root = Path::new("/messages_are_kept_for_each_project");
        let mut messages = CommitMessages::default();
        messages.remember("first");
        assert!(messages.set_draft("Changes", "draft"));
        assert!(!messages.set_draft("Changes", "draft"));
        messages.rename_draft("Changes", "Mine");
        cx.update(|cx| messages.save(root, cx)).await.unwrap();

        let loaded = cx.update(|cx| CommitMessages::load(root, cx));
        assert_eq!(loaded, messages);
        assert_eq!(loaded.draft("Mine"), Some("draft"));
        assert_eq!(loaded.draft("Changes"), None);
        let other = cx.update(|cx| CommitMessages::load(Path::new("/other"), cx));
        assert_eq!(other, CommitMessages::default());
    }
}
