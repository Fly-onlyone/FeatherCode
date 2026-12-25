//! Feather: which trailing whitespace a save takes away.

use std::{ops::Range, time::Duration};

use gpui::{AppContext as _, AsyncApp, Entity, FutureExt as _, WeakEntity};
use language::{Anchor, Buffer, Diff, Point, ToPoint as _, line_diff};
use settings::TrailingWhitespaceOnSave;
use util::ResultExt as _;

use super::{FormatTrigger, LspStore};
use crate::git_store::GitStore;

/// A question to Git waits behind a push that runs, and a save must not.
const COMMITTED_TEXT_TIMEOUT: Duration = Duration::from_millis(500);

impl LspStore {
    pub(crate) fn feather_set_git_store(&mut self, git_store: WeakEntity<GitStore>) {
        self.feather_git_store = Some(git_store);
    }
}

/// The edits that remove trailing whitespace. Formatting on command takes all of it from the rows
/// it formats. A save leaves the line with the caret alone and, when the setting says so, the
/// lines that were not changed.
pub(super) async fn trailing_whitespace_diff(
    lsp_store: &WeakEntity<LspStore>,
    buffer: &Entity<Buffer>,
    setting: TrailingWhitespaceOnSave,
    trigger: FormatTrigger,
    selection_rows: Option<&[Range<u32>]>,
    cx: &mut AsyncApp,
) -> Diff {
    let is_save = trigger == FormatTrigger::Save;
    let only_modified = is_save && setting == TrailingWhitespaceOnSave::ModifiedLines;
    let committed = if only_modified {
        committed_text(lsp_store, buffer, cx).await
    } else {
        None
    };

    // All of this is about one version of the text.
    let (diff, text, caret_rows, edited_rows) = buffer.read_with(cx, |buffer, cx| {
        (
            buffer.remove_trailing_whitespace(selection_rows, cx),
            buffer.as_rope().clone(),
            if is_save {
                caret_rows(buffer)
            } else {
                Vec::new()
            },
            if only_modified && committed.is_none() {
                Some(rows_edited_since_save(buffer))
            } else {
                None
            },
        )
    });
    let mut diff = diff.await;
    if !is_save {
        return diff;
    }

    let changed_rows = match committed {
        Some(committed) => {
            let current = text.clone();
            Some(
                cx.background_spawn(async move {
                    line_diff(&committed, &current.to_string())
                        .into_iter()
                        .map(|(_, rows)| rows)
                        .collect::<Vec<_>>()
                })
                .await,
            )
        }
        None => edited_rows,
    };
    diff.edits.retain(|(range, _)| {
        let row = text.offset_to_point(range.start).row;
        !caret_rows.contains(&row)
            && changed_rows
                .as_ref()
                .is_none_or(|changed| changed.iter().any(|rows| rows.contains(&row)))
    });
    diff
}

/// The text of the file in the last commit, if Git has it.
async fn committed_text(
    lsp_store: &WeakEntity<LspStore>,
    buffer: &Entity<Buffer>,
    cx: &mut AsyncApp,
) -> Option<String> {
    let git_store = lsp_store
        .read_with(cx, |lsp_store, _| lsp_store.feather_git_store.clone())
        .log_err()??
        .upgrade()?;
    let diff = git_store.update(cx, |git_store, cx| {
        git_store.repository_and_path_for_buffer_id(buffer.read(cx).remote_id(), cx)?;
        Some(git_store.open_uncommitted_diff(buffer.clone(), cx))
    })?;
    let diff = diff
        .with_timeout(COMMITTED_TEXT_TIMEOUT, cx.background_executor())
        .await
        .ok()?
        .log_err()?;
    diff.read_with(cx, |diff, cx| diff.base_text_string(cx))
}

/// The rows where the carets of the focused editor stand, as that editor tells the buffer.
fn caret_rows(buffer: &Buffer) -> Vec<u32> {
    let replica = buffer.replica_id();
    let snapshot = buffer.snapshot();
    snapshot
        .selections_in_range(Anchor::min_max_range_for_buffer(buffer.remote_id()), true)
        .filter(|(replica_id, ..)| *replica_id == replica)
        .flat_map(|(_, _, _, selections)| selections)
        .map(|selection| selection.head().to_point(&snapshot).row)
        .collect()
}

/// The rows of the text that was not there when the file was opened or last saved.
fn rows_edited_since_save(buffer: &Buffer) -> Vec<Range<u32>> {
    buffer
        .edits_since::<Point>(buffer.saved_version())
        .filter_map(|edit| {
            let removed_whole_lines = edit.new.start == edit.new.end
                && edit.old.start.column == 0
                && edit.old.end.column == 0;
            if removed_whole_lines {
                return None;
            }
            let added_whole_lines = edit.new.start.column == 0
                && edit.new.end.column == 0
                && edit.new.end.row > edit.new.start.row;
            let end = if added_whole_lines {
                edit.new.end.row
            } else {
                edit.new.end.row + 1
            };
            Some(edit.new.start.row..end)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use collections::HashSet;
    use fs::FakeFs;
    use git::repository::repo_path;
    use gpui::{Entity, TestAppContext, UpdateGlobal as _};
    use language::{Buffer, CursorShape, Point, Selection, SelectionGoal};
    use serde_json::json;
    use settings::{SettingsStore, TrailingWhitespaceOnSave};
    use util::path;

    use super::FormatTrigger;
    use crate::{Project, lsp_store::LspFormatTarget};

    async fn open(
        fs: Arc<FakeFs>,
        directory: &str,
        cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<Buffer>) {
        let project = Project::test(fs, [std::path::Path::new(directory)], cx).await;
        cx.run_until_parked();
        let path = std::path::Path::new(directory).join("notes.txt");
        let buffer = project
            .update(cx, |project, cx| project.open_local_buffer(&path, cx))
            .await
            .unwrap();
        (project, buffer)
    }

    async fn format(
        project: &Entity<Project>,
        buffer: &Entity<Buffer>,
        trigger: FormatTrigger,
        cx: &mut TestAppContext,
    ) -> String {
        project
            .update(cx, |project, cx| {
                let buffers = HashSet::from_iter([buffer.clone()]);
                project.format(buffers, LspFormatTarget::Buffers, true, trigger, cx)
            })
            .await
            .unwrap();
        buffer.read_with(cx, |buffer, _| buffer.text())
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
    }

    fn insert(buffer: &Entity<Buffer>, row: u32, column: u32, text: &str, cx: &mut TestAppContext) {
        buffer.update(cx, |buffer, cx| {
            let point = Point::new(row, column);
            buffer.edit([(point..point, text)], None, cx);
        });
    }

    #[gpui::test]
    async fn test_a_save_trims_what_git_counts_as_changed(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/repository"),
            json!({ ".git": {}, "notes.txt": "old  \nchanged  \nsame\n" }),
        )
        .await;
        fs.with_git_state(path!("/repository/.git").as_ref(), true, |state| {
            let committed = b"old  \nfirst\nsame\n".to_vec();
            state
                .head_contents
                .insert(repo_path("notes.txt"), committed.clone());
            state
                .index_contents
                .insert(repo_path("notes.txt"), committed);
            state.refs.insert("HEAD".into(), "deadbeef".into());
        })
        .unwrap();
        let (project, buffer) = open(fs, path!("/repository"), cx).await;

        assert_eq!(
            format(&project, &buffer, FormatTrigger::Save, cx).await,
            "old  \nchanged\nsame\n"
        );
    }

    #[gpui::test]
    async fn test_without_git_a_save_trims_what_was_typed(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/plain"),
            json!({ "notes.txt": "old  \nnew\nlast\n" }),
        )
        .await;
        let (project, buffer) = open(fs, path!("/plain"), cx).await;
        insert(&buffer, 1, 3, " line  ", cx);

        assert_eq!(
            format(&project, &buffer, FormatTrigger::Save, cx).await,
            "old  \nnew line\nlast\n"
        );
    }

    #[gpui::test]
    async fn test_the_end_of_the_file_keeps_what_was_not_changed(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/plain"),
            json!({ "notes.txt": "one\nlast  ", "blank.txt": "one\n\n  \n" }),
        )
        .await;
        let (project, last_line) = open(fs, path!("/plain"), cx).await;
        assert_eq!(
            format(&project, &last_line, FormatTrigger::Save, cx).await,
            "one\nlast  \n"
        );

        let blank_lines = project
            .update(cx, |project, cx| {
                project.open_local_buffer(path!("/plain/blank.txt"), cx)
            })
            .await
            .unwrap();
        assert_eq!(
            format(&project, &blank_lines, FormatTrigger::Save, cx).await,
            "one\n\n  \n"
        );
        assert_eq!(
            format(&project, &blank_lines, FormatTrigger::Manual, cx).await,
            "one\n"
        );
    }

    #[gpui::test]
    async fn test_the_line_with_the_caret_keeps_its_spaces(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/plain"), json!({ "notes.txt": "one\ntwo\n" }))
            .await;
        let (project, buffer) = open(fs, path!("/plain"), cx).await;
        insert(&buffer, 0, 3, "  ", cx);
        insert(&buffer, 1, 3, "  ", cx);
        buffer.update(cx, |buffer, cx| {
            let caret = buffer.anchor_after(Point::new(0, 5));
            let selection = Selection {
                id: 0,
                start: caret,
                end: caret,
                reversed: false,
                goal: SelectionGoal::None,
            };
            buffer.set_active_selections(Arc::from([selection]), false, CursorShape::Bar, cx);
        });

        assert_eq!(
            format(&project, &buffer, FormatTrigger::Save, cx).await,
            "one  \ntwo\n"
        );
    }

    #[gpui::test]
    async fn test_all_lines_on_command_and_when_the_setting_says_so(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/plain"), json!({ "notes.txt": "old  \nnew\n" }))
            .await;
        let (project, buffer) = open(fs, path!("/plain"), cx).await;

        assert_eq!(
            format(&project, &buffer, FormatTrigger::Save, cx).await,
            "old  \nnew\n"
        );
        assert_eq!(
            format(&project, &buffer, FormatTrigger::Manual, cx).await,
            "old\nnew\n"
        );

        insert(&buffer, 0, 3, "  ", cx);
        buffer.update(cx, |buffer, cx| {
            buffer.did_save(buffer.version(), None, cx);
        });
        cx.update(|cx| {
            SettingsStore::update_global(cx, |settings, cx| {
                settings.update_user_settings(cx, |settings| {
                    settings
                        .project
                        .all_languages
                        .defaults
                        .remove_trailing_whitespace_on_save = Some(TrailingWhitespaceOnSave::On);
                });
            });
        });
        assert_eq!(
            format(&project, &buffer, FormatTrigger::Save, cx).await,
            "old\nnew\n"
        );
    }
}
