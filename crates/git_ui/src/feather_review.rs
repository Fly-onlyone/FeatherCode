//! Feather: keeps the review comments of a diff until they are sent, and opens the review of an agent
//! session, which is the diff of its files against the commit it began at.

use std::{path::Path, sync::Arc};

use anyhow::Result;
use db::kvp::KeyValueStore;
use editor::{Editor, ReviewComment, SplittableEditor};
use futures::{StreamExt as _, channel::mpsc};
use git_ui_core::feather_session_records::session_at;
use gpui::{App, Context, Entity, SharedString, TaskExt as _, Window};
use project::{
    Project,
    git_store::{Repository, diff_buffer_list::DiffBase},
};
use ui::{Divider, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

use crate::{branch_diff::BranchDiff, diff_multibuffer::DiffMultibuffer};

const NAMESPACE: &str = "feather_review_comments";
/// Which session a review was last opened for, so that one that is restored after a restart is
/// still that session's. The namespace and its keys are those of 1.0.0.
const SESSIONS_NAMESPACE: &str = "feather_session_reviews";

/// The base of a review that shows only what is in no commit.
pub const UNCOMMITTED: &str = "HEAD";

#[derive(Default)]
pub(crate) struct ReviewState {
    /// The session whose review the diff is. Its comments are kept apart from those of others.
    session: Option<SharedString>,
    /// The diff and session whose saved comments the editor has.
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

/// Opens the changes of a session since the commit `base`, or since the last commit for
/// [`UNCOMMITTED`]. `project` is that of the session, which can be another one than that of
/// `workspace`. `session` names it in any form that stays the same, and is `None` when nothing
/// names it.
pub fn open_session_review(
    workspace: &mut Workspace,
    project: Entity<Project>,
    repository: Entity<Repository>,
    base: SharedString,
    session: Option<SharedString>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let review = BranchDiff::deploy_branch_diff_with_base_ref(
        workspace, project, repository, base, None, None, window, cx,
    );
    if let Some(session) = session {
        let diff = review.read(cx).diff_multibuffer().clone();
        diff.update(cx, |diff, cx| diff.show_review_of(session, window, cx));
    }
}

/// The review of a session that is the active tab.
pub struct ShownReview {
    pub project: Entity<Project>,
    pub folder: Arc<Path>,
    pub base: SharedString,
    /// What [`open_session_review`] got.
    pub session: Option<SharedString>,
}

pub fn shown_review(workspace: &Workspace, cx: &App) -> Option<ShownReview> {
    let diff = workspace.active_item_as::<BranchDiff>(cx)?;
    let diff = diff.read(cx);
    let DiffBase::Merge { base_ref } = diff.diff_base(cx) else {
        return None;
    };
    if !is_review(base_ref) {
        return None;
    }
    Some(ShownReview {
        project: diff.project().clone(),
        folder: diff.repo(cx)?.read(cx).work_directory_abs_path.clone(),
        base: base_ref.clone(),
        session: diff.diff_multibuffer().read(cx).review_session(cx),
    })
}

/// Only the review of a session compares with a commit. The other diffs compare with a branch.
fn is_review(base_ref: &str) -> bool {
    base_ref == UNCOMMITTED || is_commit(base_ref)
}

/// Whether the diff shows the work of a session with a worktree of its own.
pub(crate) fn can_bring_back(
    base_ref: &str,
    repository: Option<&Entity<Repository>>,
    cx: &App,
) -> bool {
    is_review(base_ref)
        && repository.is_some_and(|repository| {
            session_at(&repository.read(cx).work_directory_abs_path, cx).is_some()
        })
}

pub(crate) fn is_commit(base_ref: &str) -> bool {
    matches!(base_ref.len(), 40 | 64)
        && base_ref
            .chars()
            .all(|character| character.is_ascii_hexdigit())
}

pub(crate) fn branch_diff_title(base_ref: &SharedString) -> SharedString {
    if base_ref == UNCOMMITTED {
        "Uncommitted Changes".into()
    } else if is_commit(base_ref) {
        "Session Review".into()
    } else {
        format!("Changes since {base_ref}").into()
    }
}

pub(crate) fn title_with_repository(
    title: SharedString,
    repository: Option<Entity<Repository>>,
    cx: &App,
) -> SharedString {
    let folder = repository
        .map(|repository| repository.read(cx).work_directory_abs_path.clone())
        .and_then(|folder| Some(folder.file_name()?.to_string_lossy().into_owned()));
    match folder {
        Some(folder) => format!("{title} ({folder})").into(),
        None => title,
    }
}

pub(crate) fn base_label(base_ref: &SharedString) -> String {
    if base_ref == UNCOMMITTED {
        "Since the last commit".to_string()
    } else if is_commit(base_ref) {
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
        && is_review(base_ref)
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

fn read_saved(namespace: &str, key: &str, cx: &App) -> Option<String> {
    KeyValueStore::global(cx)
        .scoped(namespace)
        .read(key)
        .log_err()
        .flatten()
}

fn comments_key(diff_key: &str, session: Option<&SharedString>) -> String {
    match session {
        Some(session) => format!("{diff_key}\n{session}"),
        None => diff_key.to_string(),
    }
}

fn parse_comments(comments: &str) -> Option<Vec<ReviewComment>> {
    serde_json::from_str(comments).log_err()
}

impl DiffMultibuffer {
    /// Names the folder and the base. `None` for a diff that takes no comments.
    fn diff_key(&self, cx: &App) -> Option<String> {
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

    /// The session whose review this is. `None` for every other diff.
    fn review_session(&self, cx: &App) -> Option<SharedString> {
        let DiffBase::Merge { base_ref } = self.diff_base(cx) else {
            return None;
        };
        if !is_review(base_ref) {
            return None;
        }
        self.review().session.clone().or_else(|| {
            read_saved(SESSIONS_NAMESPACE, &self.diff_key(cx)?, cx).map(SharedString::from)
        })
    }

    fn show_review_of(
        &mut self,
        session: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.review_state().session = Some(session.clone());
        self.place_review_comments(window, cx);
        // Only now: the comments of 1.0.0 are those of the session that was named before.
        if let Some(diff_key) = self.diff_key(cx) {
            let store = KeyValueStore::global(cx);
            cx.background_spawn(async move {
                store
                    .scoped(SESSIONS_NAMESPACE)
                    .write(diff_key, session.to_string())
                    .await
            })
            .detach_and_log_err(cx);
        }
    }

    /// 1.0.0 kept the comments of a session review under the diff alone. They move to the session
    /// that the review was last opened for, and are returned when that is `session`.
    fn move_old_comments(
        &mut self,
        diff_key: &str,
        session: &SharedString,
        cx: &mut Context<Self>,
    ) -> Option<Vec<ReviewComment>> {
        let comments = parse_comments(&read_saved(NAMESPACE, diff_key, cx)?)?;
        let owner = read_saved(SESSIONS_NAMESPACE, diff_key, cx)
            .map(SharedString::from)
            .unwrap_or_else(|| session.clone());
        let key = comments_key(diff_key, Some(&owner));
        if read_saved(NAMESPACE, &key, cx).is_some() {
            return None;
        }
        self.queue_save(
            Save {
                key,
                comments: comments.clone(),
            },
            cx,
        );
        self.queue_save(
            Save {
                key: diff_key.to_string(),
                comments: Vec::new(),
            },
            cx,
        );
        (owner == *session).then_some(comments)
    }

    /// Loads the saved comments of the diff that is shown, once.
    fn load_review_comments(&mut self, cx: &mut Context<Self>) {
        let Some(diff_key) = self.diff_key(cx) else {
            return;
        };
        // Without a session the key is that of the diff, and there is nothing to look up again.
        if self.review().session.is_none() && self.review().key.as_ref() == Some(&diff_key) {
            return;
        }
        let session = self.review_session(cx);
        let key = comments_key(&diff_key, session.as_ref());
        if self.review().key.as_ref() == Some(&key) {
            return;
        }
        let mut moved = None;
        if let Some(session) = &session {
            self.review_state().session = Some(session.clone());
            // The comments under `HEAD` are also those of the diff in the Git window.
            if matches!(self.diff_base(cx), DiffBase::Merge { base_ref } if is_commit(base_ref)) {
                moved = self.move_old_comments(&diff_key, session, cx);
            }
        }
        let saved = moved
            .or_else(|| parse_comments(&read_saved(NAMESPACE, &key, cx)?))
            .unwrap_or_default();
        let showed_another_diff = self.review_state().key.replace(key).is_some();
        self.review_editor(cx).update(cx, |editor, cx| {
            if showed_another_diff {
                editor.clear_review_comments(cx);
            }
            editor.restore_review_comments(saved, cx);
        });
    }

    fn queue_save(&mut self, save: Save, cx: &mut Context<Self>) {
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
        saves.unbounded_send(save).log_err();
    }

    pub(crate) fn save_review_comments(&mut self, cx: &mut Context<Self>) {
        self.load_review_comments(cx);
        let Some(key) = self.review_state().key.clone() else {
            return;
        };
        let mut comments = self.review_editor(cx).read(cx).review_comments(cx);
        comments.retain(|comment| !comment.is_sent);
        self.queue_save(Save { key, comments }, cx);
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
        assert_eq!(
            branch_diff_title(&UNCOMMITTED.into()),
            "Uncommitted Changes"
        );
    }

    async fn open_review(
        project: &Entity<Project>,
        workspace: &Entity<Workspace>,
        session: Option<&'static str>,
        cx: &mut VisualTestContext,
    ) -> Entity<BranchDiff> {
        workspace.update_in(cx, |workspace, window, cx| {
            let repository = project.read(cx).active_repository(cx).unwrap();
            open_session_review(
                workspace,
                project.clone(),
                repository,
                BASE.into(),
                session.map(SharedString::from),
                window,
                cx,
            );
            let review = shown_review(workspace, cx).unwrap();
            if let Some(session) = session {
                assert_eq!(review.session.as_deref(), Some(session));
            }
            assert_eq!(&review.project, project);
            assert_eq!(review.base, BASE);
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

    /// A project with one changed file, in a window.
    async fn open_project(
        cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<Workspace>, &mut VisualTestContext) {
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
        (project, workspace, cx)
    }

    fn write_comment(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<ReviewComment> {
        editor.update_in(cx, |editor, window, cx| {
            let last_row = editor.max_point(cx).row();
            editor.show_diff_review_overlay(DisplayRow(0)..last_row, window, cx);
            let prompt = editor.diff_review_prompt_editor().unwrap().clone();
            prompt.update(cx, |prompt, cx| prompt.set_text("Why?", window, cx));
            editor.submit_diff_review_comment(window, cx);
        });
        cx.run_until_parked();
        let written = comments(editor, cx);
        assert_eq!(written.len(), 1);
        written
    }

    fn comments(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<ReviewComment> {
        editor.read_with(cx, |editor, cx| editor.review_comments(cx))
    }

    async fn close_review(
        review: gpui::EntityId,
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) {
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.close_item_by_id(review, workspace::SaveIntent::Skip, window, cx)
                })
            })
            .await
            .unwrap();
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_each_session_has_its_own_comments(cx: &mut TestAppContext) {
        let (project, workspace, cx) = open_project(cx).await;
        let review = open_review(&project, &workspace, Some("first"), cx).await;
        let editor = review_editor(&review, cx);
        let written = write_comment(&editor, cx);

        let other = open_review(&project, &workspace, Some("second"), cx).await;
        assert_eq!(other.entity_id(), review.entity_id());
        assert_eq!(comments(&editor, cx), []);

        open_review(&project, &workspace, Some("first"), cx).await;
        assert_eq!(comments(&editor, cx), written);
    }

    #[gpui::test]
    async fn test_old_comments_go_to_the_session_they_were_written_for(cx: &mut TestAppContext) {
        let (project, workspace, cx) = open_project(cx).await;
        // 1.0.0 saved them as a diff without a session does, and named the session apart.
        let review = open_review(&project, &workspace, None, cx).await;
        let written = write_comment(&review_editor(&review, cx), cx);
        let item_id = review.entity_id();
        drop(review);
        close_review(item_id, &workspace, cx).await;
        let store = cx.update(|_, cx| KeyValueStore::global(cx));
        let diff_key = format!("{}\n{BASE}", Path::new(path!("/project")).display());
        store
            .scoped(SESSIONS_NAMESPACE)
            .write(diff_key, "first".to_string())
            .await
            .unwrap();

        let review = open_review(&project, &workspace, Some("second"), cx).await;
        let editor = review_editor(&review, cx);
        assert_eq!(comments(&editor, cx), []);
        open_review(&project, &workspace, Some("first"), cx).await;
        assert_eq!(comments(&editor, cx), written);
    }

    #[gpui::test]
    async fn test_comments_survive_closing_the_review(cx: &mut TestAppContext) {
        let (project, workspace, cx) = open_project(cx).await;
        let review = open_review(&project, &workspace, Some("first"), cx).await;
        review.read_with(cx, |review, cx| {
            // Deleted lines are between the others, whatever the setting says.
            assert!(!review.editor(cx).read(cx).is_split());
        });
        let editor = review_editor(&review, cx);
        let written = write_comment(&editor, cx);
        assert!(written[0].location.quote.contains("-old\n"));

        let item_id = review.entity_id();
        drop((review, editor));
        close_review(item_id, &workspace, cx).await;

        // As after a restart, when nothing but the saved name tells whose review it is.
        let review = open_review(&project, &workspace, None, cx).await;
        assert_ne!(review.entity_id(), item_id);
        let editor = review_editor(&review, cx);
        editor.read_with(cx, |editor, cx| {
            assert_eq!(editor.review_comments(cx), written);
            assert!(editor.unplaced_review_comments().is_empty());
        });
    }
}
