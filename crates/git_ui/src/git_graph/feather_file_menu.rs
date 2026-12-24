//! Feather: the menu of a changed file in the details of a commit. The crate `feather_vcs` handles
//! its actions, except the first one.

use super::{ChangedFileEntry, GitGraph};
use crate::feather_history::HistoryEntries;
use git::Oid;
use gpui::{App, Context, Pixels, Point, SharedString, WeakEntity, Window};
use ui::ContextMenu;
use zed_actions::feather_vcs::{CommittedFileCommand, OnCommittedFile};

pub(super) fn open_file_menu(
    git_graph: &WeakEntity<GitGraph>,
    entry: ChangedFileEntry,
    commit: SharedString,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    git_graph
        .update(cx, |git_graph, cx| {
            git_graph.open_file_menu(entry, commit, position, window, cx)
        })
        .ok();
}

impl GitGraph {
    fn open_file_menu(
        &mut self,
        entry: ChangedFileEntry,
        commit: SharedString,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let workspace = self.workspace.clone();
        let is_local = workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).project().read(cx).is_local());
        let is_deleted = entry.status.is_deleted();
        let is_new = entry.status.is_created();
        let file = entry.repo_path.clone();
        let history_entries = self
            .feather
            .actions
            .as_ref()
            .zip(commit.parse::<Oid>().ok())
            .map(|(actions, commit)| HistoryEntries::new(vec![commit], actions, &repository, cx));
        let action = {
            let repository_id = repository.read(cx).id.to_proto();
            let commit = commit.to_string();
            let path = entry.repo_path.as_unix_str().to_string();
            move |command| {
                Box::new(OnCommittedFile {
                    repository_id,
                    commit: commit.clone(),
                    path: path.clone(),
                    command,
                })
            }
        };
        let repository = repository.downgrade();
        let focus_handle = self.focus_handle.clone();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            use CommittedFileCommand::*;
            // With several selected commits, the user has to see which one this is about.
            let menu = menu
                .context(focus_handle)
                .header(format!("In {}", commit.get(..8).unwrap_or(&commit)))
                .entry("Show Diff", None, move |window, cx| {
                    entry.open_in_commit_view(&commit, &repository, &workspace, window, cx);
                });
            if !is_local {
                return menu;
            }
            let menu = menu
                .action_disabled_when(is_deleted, "Compare with Local", action(CompareWithLocal))
                .action_disabled_when(
                    is_new,
                    "Compare Before with Local",
                    action(CompareBeforeWithLocal),
                )
                .action("Edit Source", action(EditSource))
                .action_disabled_when(
                    is_deleted,
                    "Open Repository Version",
                    action(OpenRepositoryVersion),
                )
                .separator()
                .action("Revert Selected Changes\u{2026}", action(RevertChanges))
                .action(
                    "Cherry-Pick Selected Changes\u{2026}",
                    action(CherryPickChanges),
                );
            let menu = match history_entries {
                Some(history_entries) => history_entries.add_extract_file(menu, file),
                None => menu,
            };
            menu.action("Create Patch\u{2026}", action(CreatePatch))
                .action("Copy as Patch to Clipboard", action(CopyAsPatch))
                .action_disabled_when(is_deleted, "Get from Revision\u{2026}", action(Get))
                .action("History Up to Here", action(HistoryUpToHere))
        });
        self.set_context_menu(menu, position, None, window, cx);
    }
}
