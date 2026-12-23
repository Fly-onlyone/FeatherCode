//! "Compare Versions" and "Compare with Local" of the log window.

use super::{CommitView, CommitViewOptions};
use anyhow::Result;
use git::{
    Oid,
    feather_operations::{GitRequest, GitResponse},
    repository::{CommitDetails, RepoPath},
};
use gpui::{AnyElement, App, Context, Entity, SharedString, Task, WeakEntity, Window};
use project::git_store::{CommitDiff, CommitFile, Repository};
use ui::prelude::*;
use workspace::Workspace;

/// Seven letters, as many as a short hash has: the name of each file in the view begins with it.
const FILES_ON_DISK: &str = "on disk";

impl CommitView {
    /// Shows what changed from `from` to `to`, or to the files on disk without `to`.
    pub(crate) fn open_comparison(
        from: Oid,
        to: Option<Oid>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let (from, old_name) = (from.to_string(), from.display_short());
        Self::open_comparison_of(from, old_name, to, repository, workspace, window, cx)
    }

    /// Like `open_comparison`, from anything that names a commit, such as a branch.
    pub(crate) fn open_comparison_of(
        from: String,
        old_name: String,
        to: Option<Oid>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let request = GitRequest::Compare {
            from,
            to: to.map(|commit| commit.to_string()),
        };
        let response = repository.update(cx, |repository, cx| repository.ask_git(request, cx));
        let new_name = to.map_or_else(
            || FILES_ON_DISK.to_string(),
            |commit| commit.display_short(),
        );

        window.spawn(cx, async move |cx| {
            let GitResponse::Comparison(files) = response.await? else {
                anyhow::bail!("Git answered another question");
            };
            let files = files
                .into_iter()
                .map(|file| {
                    Ok(CommitFile {
                        path: RepoPath::new(&file.path)?,
                        old_text: file.old_text,
                        new_text: file.new_text,
                        is_binary: file.is_binary,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            anyhow::ensure!(
                !files.is_empty(),
                "{old_name} and {new_name} have the same content"
            );

            workspace.update_in(cx, |workspace, window, cx| {
                let title = SharedString::from(format!("{old_name} → {new_name}"));
                let details = CommitDetails {
                    sha: format!("{new_name} compared with {old_name}").into(),
                    ..CommitDetails::default()
                };
                let project = workspace.project().clone();
                let workspace_entity = cx.entity();
                let commit_view = cx.new(|cx| {
                    let mut commit_view = CommitView::new(
                        details,
                        CommitDiff {
                            files,
                            is_shallow_boundary: false,
                        },
                        repository,
                        project,
                        workspace_entity,
                        CommitViewOptions::default(),
                        window,
                        cx,
                    );
                    commit_view.comparison = Some(title);
                    commit_view
                });
                workspace.add_item_to_active_pane(Box::new(commit_view), None, true, window, cx);
            })
        })
    }

    pub(super) fn render_comparison_header(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let comparison = self.comparison.clone()?;
        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    Icon::new(IconName::Diff)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(Label::new(comparison))
                .child(
                    Label::new("Neither side can be edited here")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
        )
    }
}
