//! Feather: keeps the review comments of a diff until they are sent, and opens the review of an agent
//! session, which is the diff of its worktree against the commit it began at.

use anyhow::Result;
use db::kvp::KeyValueStore;
use editor::{Editor, ReviewComment, SplittableEditor};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, Context, Entity, SharedString, Window};
use project::git_store::{Repository, diff_buffer_list::DiffBase};
use ui::{Divider, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

use crate::{branch_diff::BranchDiff, diff_multibuffer::DiffMultibuffer};

const NAMESPACE: &str = "feather_review_comments";

#[derive(Default)]
pub(crate) struct ReviewState {
    /// The diff whose saved comments the editor has.
    key: Option<String>,
    /// Saves run one after the other, and finish after the view is closed.
    saves: Option<mpsc::UnboundedSender<Save>>,
}

struct Save {
    key: String,
    comments: Vec<ReviewComment>,
}

impl Save {
    async fn run(self, store: &KeyValueStore) -> Result<()> {
        if self.comments.is_empty() {
            store.scoped(NAMESPACE).delete(self.key).await
        } else {
            let comments = serde_json::to_string(&self.comments)?;
            store.scoped(NAMESPACE).write(self.key, comments).await
        }
    }
}

/// Opens the changes of a session since it began.
pub fn open_session_review(
    workspace: &mut Workspace,
    repository: Entity<Repository>,
    base_sha: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    BranchDiff::deploy_branch_diff_with_base_ref(
        workspace,
        project,
        repository,
        base_sha.to_string().into(),
        None,
        None,
        window,
        cx,
    );
}

/// Only the review of a session compares with a commit. The other diffs compare with a branch.
pub(crate) fn is_commit(base_ref: &str) -> bool {
    matches!(base_ref.len(), 40 | 64)
        && base_ref
            .chars()
            .all(|character| character.is_ascii_hexdigit())
}

pub(crate) fn branch_diff_title(base_ref: &SharedString) -> SharedString {
    if is_commit(base_ref) {
        "Session Review".into()
    } else {
        format!("Changes since {base_ref}").into()
    }
}

pub(crate) fn base_label(base_ref: &SharedString) -> String {
    if is_commit(base_ref) {
        "Since the session began".to_string()
    } else {
        format!("Base: {base_ref}")
    }
}

pub(crate) fn configure_editor(
    editor: &mut SplittableEditor,
    diff_base: &DiffBase,
    window: &mut Window,
    cx: &mut Context<SplittableEditor>,
) {
    // The views of the index have no button that sends the comments.
    let takes_comments = matches!(diff_base, DiffBase::Head | DiffBase::Merge { .. });
    editor.rhs_editor().update(cx, |editor, cx| {
        editor.set_show_diff_review_button(takes_comments, cx);
    });
    if let DiffBase::Merge { base_ref } = diff_base
        && is_commit(base_ref)
    {
        editor.keep_unified(window, cx);
    }
}

pub(crate) fn render_unplaced_comments(editor: &Entity<Editor>, cx: &App) -> Option<AnyElement> {
    let comments = editor.read(cx).unplaced_review_comments();
    if comments.is_empty() {
        return None;
    }
    let label = match comments.len() {
        1 => "1 comment on changed lines".to_string(),
        count => format!("{count} comments on changed lines"),
    };
    let texts = comments
        .iter()
        .map(|comment| format!("{}: {}", comment.location.path, comment.text))
        .collect::<Vec<_>>()
        .join("\n");
    let editor = editor.clone();
    Some(
        h_flex()
            .gap_1p5()
            .child(Divider::vertical())
            .child(
                div()
                    .id("unplaced-review-comments")
                    .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
                    .tooltip(Tooltip::text(format!(
                        "The lines of these comments have changed. They are still sent, with the \
                         old lines.\n{texts}"
                    ))),
            )
            .child(
                IconButton::new("discard-unplaced-review-comments", IconName::Trash)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Discard These Comments"))
                    .on_click(move |_, _, cx| {
                        editor.update(cx, |editor, cx| editor.discard_unplaced_review_comments(cx));
                    }),
            )
            .into_any_element(),
    )
}

impl DiffMultibuffer {
    /// `None` for a diff that takes no comments.
    fn review_key(&self, cx: &App) -> Option<String> {
        let base = match self.diff_base(cx) {
            DiffBase::Merge { base_ref } => base_ref.to_string(),
            DiffBase::Head => "HEAD".to_string(),
            DiffBase::Index | DiffBase::Staged => return None,
        };
        let repository = self.repo(cx)?;
        let folder = repository.read(cx).work_directory_abs_path.clone();
        Some(format!("{}\n{base}", folder.display()))
    }

    fn review_editor(&self, cx: &App) -> Entity<Editor> {
        self.editor().read(cx).rhs_editor().clone()
    }

    /// Loads the saved comments of the diff that is shown, once.
    fn load_review_comments(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.review_key(cx) else {
            return;
        };
        if self.review_state().key.as_ref() == Some(&key) {
            return;
        }
        let saved = KeyValueStore::global(cx)
            .scoped(NAMESPACE)
            .read(&key)
            .log_err()
            .flatten()
            .and_then(|comments| serde_json::from_str::<Vec<ReviewComment>>(&comments).log_err())
            .unwrap_or_default();
        let showed_another_diff = self.review_state().key.replace(key).is_some();
        self.review_editor(cx).update(cx, |editor, cx| {
            if showed_another_diff {
                editor.clear_review_comments(cx);
            }
            editor.restore_review_comments(saved, cx);
        });
    }

    pub(crate) fn save_review_comments(&mut self, cx: &mut Context<Self>) {
        self.load_review_comments(cx);
        let Some(key) = self.review_state().key.clone() else {
            return;
        };
        let mut comments = self.review_editor(cx).read(cx).review_comments(cx);
        comments.retain(|comment| !comment.is_sent);

        let store = KeyValueStore::global(cx);
        let saves = self.review_state().saves.get_or_insert_with(|| {
            let (sender, mut receiver) = mpsc::unbounded::<Save>();
            cx.background_spawn(async move {
                while let Some(save) = receiver.next().await {
                    save.run(&store).await.log_err();
                }
            })
            .detach();
            sender
        });
        saves.unbounded_send(Save { key, comments }).log_err();
    }

    /// Shows saved comments, and comments whose lines came back, at their lines.
    pub(crate) fn place_review_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_review_comments(cx);
        self.review_editor(cx).update(cx, |editor, cx| {
            editor.place_review_comments(window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use editor::display_map::DisplayRow;
    use gpui::{TestAppContext, VisualTestContext};
    use project::{FakeFs, Project};
    use serde_json::json;
    use settings::{DiffViewStyle, SettingsStore};
    use util::path;
    use workspace::MultiWorkspace;

    use super::*;

    const BASE: &str = "0123456789012345678901234567890123456789";

    #[test]
    fn test_only_a_commit_makes_the_review_of_a_session() {
        assert!(is_commit(BASE));
        for name in ["main", "origin/main", "0123456", "feather/0123456"] {
            assert!(!is_commit(name));
        }
        assert_eq!(branch_diff_title(&BASE.into()), "Session Review");
        assert_eq!(branch_diff_title(&"main".into()), "Changes since main");
    }

    async fn open_review(
        project: &Entity<Project>,
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<BranchDiff> {
        workspace.update_in(cx, |workspace, window, cx| {
            let repository = project.read(cx).active_repository(cx).unwrap();
            open_session_review(workspace, repository, BASE, window, cx);
        });
        cx.run_until_parked();
        workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_item_as::<BranchDiff>(cx)
            })
            .unwrap()
    }

    fn review_editor(review: &Entity<BranchDiff>, cx: &mut VisualTestContext) -> Entity<Editor> {
        review.read_with(cx, |review, cx| {
            review.editor(cx).read(cx).rhs_editor().clone()
        })
    }

    #[gpui::test]
    async fn test_comments_survive_closing_the_review(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(db::AppDatabase::test_new());
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.editor.diff_view_style = Some(DiffViewStyle::Split);
                });
            });
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/project"), json!({ ".git": {}, "a.txt": "new\n" }))
            .await;
        fs.set_head_for_repo(
            Path::new(path!("/project/.git")),
            &[("a.txt", "old\n".into())],
            "sha",
        );
        fs.set_merge_base_content_for_repo(
            Path::new(path!("/project/.git")),
            &[("a.txt", "old\n".into())],
        );
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        cx.run_until_parked();

        let review = open_review(&project, &workspace, cx).await;
        review.read_with(cx, |review, cx| {
            // Deleted lines are between the others, whatever the setting says.
            assert!(!review.editor(cx).read(cx).is_split());
        });
        let editor = review_editor(&review, cx);
        editor.update_in(cx, |editor, window, cx| {
            let last_row = editor.max_point(cx).row();
            editor.show_diff_review_overlay(DisplayRow(0)..last_row, window, cx);
            let prompt = editor.diff_review_prompt_editor().unwrap().clone();
            prompt.update(cx, |prompt, cx| prompt.set_text("Why?", window, cx));
            editor.submit_diff_review_comment(window, cx);
        });
        cx.run_until_parked();
        let written = editor.read_with(cx, |editor, cx| editor.review_comments(cx));
        assert_eq!(written.len(), 1);
        assert!(written[0].location.quote.contains("-old\n"));

        let item_id = review.entity_id();
        drop((review, editor));
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.close_item_by_id(item_id, workspace::SaveIntent::Skip, window, cx)
                })
            })
            .await
            .unwrap();
        cx.run_until_parked();

        let review = open_review(&project, &workspace, cx).await;
        assert_ne!(review.entity_id(), item_id);
        let editor = review_editor(&review, cx);
        editor.read_with(cx, |editor, cx| {
            assert_eq!(editor.review_comments(cx), written);
            assert!(editor.unplaced_review_comments().is_empty());
        });
    }
}
