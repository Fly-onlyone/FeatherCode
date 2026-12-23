//! Feather: the submenu "Git" of a file, for the menus of the editor and of the project panel. The
//! crate `feather_vcs` handles its actions.

use git::status::FileStatus;
use gpui::App;
use project::{Project, ProjectPath};
use ui::ContextMenu;
use zed_actions::feather_vcs::{
    AddFile, AnnotateFile, CommitFile, CompareWithBranch, CompareWithLastCommit,
    CompareWithRevision, RollbackFile, ShowFileHistory, ShowHistoryForSelection,
};

/// The file or folder that a Git menu is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitMenuTarget {
    /// `None` for the file of the active tab.
    pub entry_id: Option<u64>,
    pub is_folder: bool,
    pub has_changes: bool,
    pub is_unversioned: bool,
    pub has_selection: bool,
}

impl GitMenuTarget {
    /// `None` for a file that is in no repository on this computer.
    pub fn for_path(project: &Project, path: &ProjectPath, cx: &App) -> Option<Self> {
        if !project.is_local() {
            return None;
        }
        let git_store = project.git_store().read(cx);
        let (repository, repo_path) = git_store.repository_and_path_for_project_path(path, cx)?;
        let is_folder = project
            .entry_for_path(path, cx)
            .is_some_and(|entry| entry.is_dir());
        let repository = repository.read(cx);
        let status = repository
            .status_for_path(&repo_path)
            .map(|entry| entry.status);
        let has_changes = if is_folder {
            repository
                .cached_status()
                .any(|entry| entry.repo_path.starts_with(&repo_path))
        } else {
            status.is_some_and(|status| status != FileStatus::Ignored)
        };
        Some(Self {
            entry_id: None,
            is_folder,
            has_changes,
            is_unversioned: status.is_some_and(|status| status.is_untracked()),
            has_selection: false,
        })
    }
}

/// Adds the entries of the submenu, in the order of a JetBrains IDE.
pub fn add_git_entries(menu: ContextMenu, target: GitMenuTarget) -> ContextMenu {
    let GitMenuTarget {
        entry_id,
        is_folder,
        has_changes,
        is_unversioned,
        has_selection,
    } = target;
    let menu = menu
        .action_disabled_when(
            !has_changes,
            if is_folder {
                "Commit Directory\u{2026}"
            } else {
                "Commit File\u{2026}"
            },
            Box::new(CommitFile { entry_id }),
        )
        .action_disabled_when(!is_unversioned, "Add", Box::new(AddFile { entry_id }))
        .separator();
    let menu = if is_folder {
        menu.action("Show History", Box::new(ShowFileHistory { entry_id }))
    } else {
        menu.action_disabled_when(
            is_unversioned,
            "Annotate",
            Box::new(AnnotateFile { entry_id }),
        )
        .action_disabled_when(
            !has_changes || is_unversioned,
            "Compare with Same Repository Version",
            Box::new(CompareWithLastCommit { entry_id }),
        )
        .action_disabled_when(
            is_unversioned,
            "Compare with Revision\u{2026}",
            Box::new(CompareWithRevision { entry_id }),
        )
        .action(
            "Compare with Branch or Tag\u{2026}",
            Box::new(CompareWithBranch { entry_id }),
        )
        .action_disabled_when(
            is_unversioned,
            "Show History",
            Box::new(ShowFileHistory { entry_id }),
        )
    };
    let menu = if has_selection {
        menu.action_disabled_when(
            is_unversioned,
            "Show History for Selection\u{2026}",
            Box::new(ShowHistoryForSelection),
        )
    } else {
        menu
    };
    menu.separator().action_disabled_when(
        !has_changes || is_unversioned,
        "Rollback\u{2026}",
        Box::new(RollbackFile { entry_id }),
    )
}
