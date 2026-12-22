//! Feather: review comments on a diff that go to an agent. A comment remembers the lines it is about,
//! so it is still understood after the agent has changed them, and it can be saved and shown again.

use std::ops::Range;

use collections::{HashMap, HashSet};
use gpui::{AnyElement, Context, Focusable as _, Window};
use language::Point;
use multi_buffer::{Anchor, MultiBufferRow, MultiBufferSnapshot, ToPoint as _};
use serde::{Deserialize, Serialize};
use text::BufferId;
use ui::{IconButton, IconName, IconSize, Label, LabelSize, Tooltip, prelude::*};

use crate::{
    DiffHunkKey, Editor, EditorEvent, RowExt as _, StoredReviewComment,
    actions::{DeleteReviewComment, EditReviewComment},
    display_map::ToDisplayPoint as _,
};

/// A review comment and the lines it is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub location: ReviewLocation,
    pub text: String,
    #[serde(default)]
    pub is_sent: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewLocation {
    /// The file, relative to the project folder, with forward slashes.
    pub path: String,
    /// The first and the last line, counted from one.
    pub first_line: u32,
    pub last_line: u32,
    /// Whether the lines were deleted. Their numbers are those of the old version then.
    pub is_deleted: bool,
    /// The lines as they were when the comment was written, marked as in a diff.
    pub quote: String,
}

/// A line of a diff.
struct DiffLine {
    row: u32,
    buffer_id: BufferId,
    /// Counted from one, in the version the line belongs to.
    number: u32,
    mark: char,
    text: String,
}

impl DiffLine {
    fn is_deleted(&self) -> bool {
        self.mark == '-'
    }
}

/// The buffer of a file and the buffer with its old version, which holds the deleted lines.
fn buffers_of_file(snapshot: &MultiBufferSnapshot, buffer_id: BufferId) -> [Option<BufferId>; 2] {
    [
        Some(buffer_id),
        snapshot
            .diff_for_buffer_id(buffer_id)
            .map(|diff| diff.base_text().remote_id()),
    ]
}

fn diff_lines(
    snapshot: &MultiBufferSnapshot,
    rows: Range<u32>,
) -> impl Iterator<Item = DiffLine> + '_ {
    let first_row = rows.start;
    rows.zip(snapshot.row_infos(MultiBufferRow(first_row)))
        .filter_map(move |(row, info)| {
            let mark = match info.diff_status {
                Some(status) if status.is_deleted() => '-',
                Some(_) => '+',
                None => ' ',
            };
            let end = Point::new(row, snapshot.line_len(MultiBufferRow(row)));
            Some(DiffLine {
                row,
                buffer_id: info.buffer_id?,
                number: info.buffer_row? + 1,
                mark,
                text: snapshot
                    .text_for_range(Point::new(row, 0)..end)
                    .collect::<String>(),
            })
        })
}

pub(crate) fn review_location(
    snapshot: &MultiBufferSnapshot,
    range: &Range<Anchor>,
) -> ReviewLocation {
    let Some((buffer_id, path)) =
        snapshot
            .anchor_to_buffer_anchor(range.start)
            .map(|(_, buffer)| {
                let path = buffer
                    .file()
                    .map(|file| file.path().as_unix_str().to_string())
                    .unwrap_or_default();
                (buffer.remote_id(), path)
            })
    else {
        return ReviewLocation::default();
    };
    let buffers = buffers_of_file(snapshot, buffer_id);
    let first_row = range.start.to_point(snapshot).row;
    let last_row = range.end.to_point(snapshot).row;

    let mut location = ReviewLocation {
        path,
        ..ReviewLocation::default()
    };
    let mut lines_now = None;
    let mut lines_before = None;
    // A selection may reach into the next file. The comment belongs to the first one.
    for line in diff_lines(snapshot, first_row..last_row + 1)
        .take_while(|line| buffers.contains(&Some(line.buffer_id)))
    {
        location.quote.push(line.mark);
        location.quote.push_str(&line.text);
        location.quote.push('\n');
        let lines = if line.is_deleted() {
            &mut lines_before
        } else {
            &mut lines_now
        };
        let (_, last) = lines.get_or_insert((line.number, line.number));
        *last = line.number;
    }
    if let Some((first, last)) = lines_now.or(lines_before) {
        location.first_line = first;
        location.last_line = last;
        location.is_deleted = lines_now.is_none();
    }
    location
}

impl StoredReviewComment {
    /// The comment with the line numbers its lines have now.
    fn to_review_comment(&self, snapshot: &MultiBufferSnapshot) -> ReviewComment {
        let mut location = self.location.clone();
        if self.range.start.is_valid(snapshot) && self.range.end.is_valid(snapshot) {
            let current = review_location(snapshot, &self.range);
            if current.is_deleted == location.is_deleted && current.first_line > 0 {
                location.first_line = current.first_line;
                location.last_line = current.last_line;
            }
        }
        ReviewComment {
            location,
            text: self.comment.clone(),
            is_sent: self.is_sent,
        }
    }
}

impl Editor {
    /// All review comments, those whose lines are not in the diff at the moment included.
    pub fn review_comments(&self, cx: &App) -> Vec<ReviewComment> {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let mut placed = self
            .stored_review_comments
            .iter()
            .flat_map(|(_, comments)| comments)
            .map(|comment| (comment.id, comment.to_review_comment(&snapshot)))
            .collect::<Vec<_>>();
        placed.sort_by_key(|(id, _)| *id);
        placed
            .into_iter()
            .map(|(_, comment)| comment)
            .chain(self.unplaced_review_comments.iter().cloned())
            .collect()
    }

    /// The comments whose lines are not in the diff at the moment.
    pub fn unplaced_review_comments(&self) -> &[ReviewComment] {
        &self.unplaced_review_comments
    }

    pub(crate) fn unsent_review_comment_count(&self) -> usize {
        let placed = self
            .stored_review_comments
            .iter()
            .flat_map(|(_, comments)| comments)
            .filter(|comment| !comment.is_sent)
            .count();
        let unplaced = self
            .unplaced_review_comments
            .iter()
            .filter(|comment| !comment.is_sent)
            .count();
        placed + unplaced
    }

    /// Takes over saved comments. [`Self::place_review_comments`] shows them at their lines.
    pub fn restore_review_comments(
        &mut self,
        comments: Vec<ReviewComment>,
        cx: &mut Context<Self>,
    ) {
        if comments.is_empty() {
            return;
        }
        self.unplaced_review_comments.extend(comments);
        self.review_comments_changed(cx);
    }

    pub fn clear_review_comments(&mut self, cx: &mut Context<Self>) {
        self.dismiss_all_diff_review_overlays(cx);
        self.stored_review_comments.clear();
        self.unplaced_review_comments.clear();
        self.review_comments_changed(cx);
    }

    pub fn discard_unplaced_review_comments(&mut self, cx: &mut Context<Self>) {
        self.unplaced_review_comments.clear();
        self.review_comments_changed(cx);
    }

    /// Shows comments at the lines they are about, as far as these lines are in the diff.
    pub fn place_review_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unplaced_review_comments.is_empty() {
            return;
        }
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let mut path_by_buffer = HashMap::default();
        for (buffer, _) in snapshot.buffers_with_paths() {
            let Some(path) = buffer
                .file()
                .map(|file| file.path().as_unix_str().to_string())
            else {
                continue;
            };
            if !self
                .unplaced_review_comments
                .iter()
                .any(|comment| comment.location.path == path)
            {
                continue;
            }
            for buffer_id in buffers_of_file(&snapshot, buffer.remote_id())
                .into_iter()
                .flatten()
            {
                path_by_buffer.insert(buffer_id, (path.clone(), buffer.remote_id()));
            }
        }
        if path_by_buffer.is_empty() {
            return;
        }

        let mut lines_by_path = HashMap::<String, Vec<DiffLine>>::default();
        for line in diff_lines(&snapshot, 0..snapshot.max_point().row + 1) {
            if let Some((path, _)) = path_by_buffer.get(&line.buffer_id) {
                lines_by_path.entry(path.clone()).or_default().push(line);
            }
        }

        let mut unplaced = Vec::new();
        for comment in std::mem::take(&mut self.unplaced_review_comments) {
            let rows = lines_by_path
                .get(&comment.location.path)
                .and_then(|lines| find_quote(lines, &comment.location));
            let Some((rows, buffer_id)) = rows else {
                unplaced.push(comment);
                continue;
            };
            if let Some((_, buffer_id)) = path_by_buffer.get(&buffer_id) {
                self.unfold_buffer(*buffer_id, cx);
            }
            self.place_review_comment(comment, rows, &snapshot, window, cx);
        }
        self.unplaced_review_comments = unplaced;
        self.review_comments_changed(cx);
    }

    fn place_review_comment(
        &mut self,
        comment: ReviewComment,
        rows: Range<u32>,
        snapshot: &MultiBufferSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let last_row = rows.end.saturating_sub(1);
        let start = Point::new(rows.start, 0);
        let end = Point::new(last_row, snapshot.line_len(MultiBufferRow(last_row)));
        let range = snapshot.anchor_after(start)..snapshot.anchor_before(end);
        // The same key as `open_diff_review_overlay` builds for these lines.
        let key = DiffHunkKey {
            file_path: snapshot
                .file_at(start)
                .map(|file| file.path().clone())
                .unwrap_or_else(|| std::sync::Arc::from(util::rel_path::RelPath::empty())),
            hunk_start_anchor: snapshot.anchor_before(start),
        };
        let id = self.add_review_comment(key.clone(), comment.text, range, cx);
        if let Some(stored) = self.stored_review_comment_mut(id) {
            stored.location = comment.location;
            stored.is_sent = comment.is_sent;
        }

        let display_snapshot = self.display_snapshot(cx);
        let display_rows = start.to_display_point(&display_snapshot).row()
            ..Point::new(last_row, 0)
                .to_display_point(&display_snapshot)
                .row();
        self.open_diff_review_overlay(display_rows, false, window, cx);
        self.refresh_diff_review_overlay_height(&key, window, cx);
    }

    fn stored_review_comment_mut(&mut self, id: usize) -> Option<&mut StoredReviewComment> {
        self.stored_review_comments
            .iter_mut()
            .flat_map(|(_, comments)| comments)
            .find(|comment| comment.id == id)
    }

    /// Marks comments as sent. They stay in view until the diff is closed.
    pub fn mark_review_comments_sent(&mut self, sent: &[ReviewComment], cx: &mut Context<Self>) {
        let is_among_sent = |text: &str, location: &ReviewLocation| {
            sent.iter().any(|comment| {
                comment.text == text
                    && comment.location.path == location.path
                    && comment.location.quote == location.quote
            })
        };
        for (_, comments) in &mut self.stored_review_comments {
            for comment in comments {
                if is_among_sent(&comment.comment, &comment.location) {
                    comment.is_sent = true;
                }
            }
        }
        // Without lines to show them at, the sent ones have no place left.
        self.unplaced_review_comments
            .retain(|comment| !is_among_sent(&comment.text, &comment.location));
        self.review_comments_changed(cx);
    }

    /// Opens a comment for the selected lines, or for the line with the cursor. Returns false
    /// where comments are not possible.
    pub fn add_review_comment_at_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.show_diff_review_button() {
            return false;
        }
        let snapshot = self.display_snapshot(cx);
        let selection = self.selections.newest_display(&snapshot);
        let start = selection.start.row();
        let mut end = selection.end.row();
        // Lines that are selected whole end at the start of the line after them.
        if end > start && selection.end.column() == 0 {
            end = end.previous_row();
        }
        self.show_diff_review_overlay(start..end, window, cx);
        true
    }

    /// Keeps the comments whose lines are gone, instead of dropping them with their position.
    pub(crate) fn keep_orphaned_review_comments(
        &mut self,
        snapshot: &MultiBufferSnapshot,
        cx: &mut Context<Self>,
    ) {
        let mut orphans = Vec::new();
        for (key, comments) in &mut self.stored_review_comments {
            let is_lost = !key.hunk_start_anchor.is_valid(snapshot);
            comments.retain(|comment| {
                let is_orphan = is_lost
                    || !comment.range.start.is_valid(snapshot)
                    || !comment.range.end.is_valid(snapshot);
                if is_orphan && !comment.is_sent {
                    orphans.push(comment.to_review_comment(snapshot));
                }
                !is_orphan
            });
        }
        if orphans.is_empty() {
            return;
        }
        self.unplaced_review_comments.extend(orphans);

        let lost_blocks = self
            .diff_review_overlays
            .iter()
            .filter(|overlay| !overlay.hunk_key.hunk_start_anchor.is_valid(snapshot))
            .map(|overlay| overlay.block_id)
            .collect::<HashSet<_>>();
        if !lost_blocks.is_empty() {
            self.diff_review_overlays
                .retain(|overlay| !lost_blocks.contains(&overlay.block_id));
            self.remove_blocks(lost_blocks, None, cx);
        }
        self.review_comments_changed(cx);
    }

    /// Closes the prompts without comments and leaves those with comments on screen, because the
    /// comments have no other place. Returns whether there was something to close or to leave.
    pub(crate) fn leave_review_prompts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let was_focused = self
            .diff_review_overlays
            .iter()
            .any(|overlay| overlay.prompt_editor.focus_handle(cx).is_focused(window));
        let count = self.diff_review_overlays.len();
        self.dismiss_overlays_without_comments(cx);
        if was_focused {
            self.focus_handle.focus(window, cx);
        }
        was_focused || self.diff_review_overlays.len() != count
    }

    fn review_comments_changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(EditorEvent::ReviewCommentsChanged {
            total_count: self.unsent_review_comment_count(),
        });
        cx.notify();
    }
}

/// The rows that show the quoted lines, the ones nearest to where the lines were first.
fn find_quote(lines: &[DiffLine], location: &ReviewLocation) -> Option<(Range<u32>, BufferId)> {
    let quote = location
        .quote
        .lines()
        .map(|line| {
            let mut characters = line.chars();
            let is_deleted = characters.next() == Some('-');
            (is_deleted, characters.as_str())
        })
        .collect::<Vec<_>>();
    if quote.is_empty() {
        return None;
    }
    lines
        .windows(quote.len())
        .filter(|window| {
            // Whether a line that is still there counts as added may change with its neighbors.
            window.iter().zip(&quote).all(|(line, (is_deleted, text))| {
                line.is_deleted() == *is_deleted && line.text == *text
            }) && window
                .windows(2)
                .all(|pair| matches!(pair, [first, second] if first.row + 1 == second.row))
        })
        .filter_map(|window| {
            let first = window.first()?;
            let last = window.last()?;
            let first_number = window
                .iter()
                .find(|line| line.is_deleted() == location.is_deleted)?
                .number;
            Some((
                first_number.abs_diff(location.first_line),
                first.row..last.row + 1,
                first.buffer_id,
            ))
        })
        .min_by_key(|(distance, _, _)| *distance)
        .map(|(_, rows, buffer_id)| (rows, buffer_id))
}

/// The buttons beside a comment that is not being edited.
pub(crate) fn render_comment_actions(
    comment_id: usize,
    is_sent: bool,
    icon_size: IconSize,
) -> AnyElement {
    h_flex()
        .flex_none()
        .gap_1()
        .when(is_sent, |this| {
            this.child(
                Label::new("Sent")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
        })
        .child(
            IconButton::new(("diff-review-edit", comment_id), IconName::Pencil)
                .icon_color(Color::Muted)
                .icon_size(icon_size)
                .tooltip(Tooltip::text("Edit"))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(EditReviewComment { id: comment_id }), cx);
                }),
        )
        .child(
            IconButton::new(("diff-review-delete", comment_id), IconName::Trash)
                .icon_color(Color::Muted)
                .icon_size(icon_size)
                .tooltip(Tooltip::text("Delete"))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(DeleteReviewComment { id: comment_id }), cx);
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::{
        DisplayRow, actions::ExpandAllDiffHunks, editor_tests::init_test,
        test::editor_test_context::EditorTestContext,
    };

    const TEXT: &str = "ˇone\nnew\nthree\nfour\n";

    /// Shows `one`, the deleted `old`, the added `new`, `three` and `four`.
    async fn open_diff(cx: &mut TestAppContext) -> EditorTestContext {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.set_state(TEXT);
        cx.set_head_text("one\nold\nthree\nfour\n");
        cx.run_until_parked();
        cx.update_editor(|editor, window, cx| {
            editor.set_show_diff_review_button(true, cx);
            editor.expand_all_diff_hunks(&ExpandAllDiffHunks, window, cx);
        });
        cx.run_until_parked();
        cx
    }

    fn comment_on(rows: Range<u32>, text: &str, cx: &mut EditorTestContext) {
        cx.update_editor(|editor, window, cx| {
            editor.show_diff_review_overlay(
                DisplayRow(rows.start)..DisplayRow(rows.end),
                window,
                cx,
            );
            let prompt = editor.diff_review_prompt_editor().unwrap().clone();
            prompt.update(cx, |prompt, cx| prompt.set_text(text, window, cx));
            editor.submit_diff_review_comment(window, cx);
        });
        cx.run_until_parked();
    }

    fn comments(cx: &mut EditorTestContext) -> Vec<ReviewComment> {
        cx.update_editor(|editor, _, cx| editor.review_comments(cx))
    }

    #[gpui::test]
    async fn test_a_comment_on_a_deleted_line_names_the_old_version(cx: &mut TestAppContext) {
        let mut cx = open_diff(cx).await;
        comment_on(1..1, "Why?", &mut cx);
        let comments = comments(&mut cx);
        let [comment] = comments.as_slice() else {
            panic!("expected one comment");
        };
        assert_eq!(comment.text, "Why?");
        assert!(!comment.location.path.is_empty());
        assert!(comment.location.is_deleted);
        assert_eq!(comment.location.first_line, 2);
        assert_eq!(comment.location.last_line, 2);
        assert_eq!(comment.location.quote, "-old\n");
    }

    #[gpui::test]
    async fn test_a_comment_on_several_lines_quotes_them_as_a_diff(cx: &mut TestAppContext) {
        let mut cx = open_diff(cx).await;
        comment_on(1..3, "All of this", &mut cx);
        let location = comments(&mut cx)[0].location.clone();
        assert!(!location.is_deleted);
        assert_eq!((location.first_line, location.last_line), (2, 3));
        assert_eq!(location.quote, "-old\n+new\n three\n");
    }

    #[gpui::test]
    async fn test_a_comment_outlives_its_lines_and_returns_with_them(cx: &mut TestAppContext) {
        let mut cx = open_diff(cx).await;
        comment_on(2..2, "Rename", &mut cx);

        cx.set_state("ˇentirely\ndifferent\n");
        cx.run_until_parked();
        cx.update_editor(|editor, window, cx| {
            editor.place_review_comments(window, cx);
            assert_eq!(editor.unplaced_review_comments().len(), 1);
            assert_eq!(editor.total_review_comment_count(), 1);
        });
        assert_eq!(comments(&mut cx)[0].location.quote, "+new\n");

        cx.set_state(TEXT);
        cx.run_until_parked();
        cx.update_editor(|editor, window, cx| {
            editor.place_review_comments(window, cx);
            assert!(editor.unplaced_review_comments().is_empty());
            assert_eq!(editor.total_review_comment_count(), 1);
        });
        assert_eq!(comments(&mut cx)[0].location.first_line, 2);
    }

    #[gpui::test]
    async fn test_saved_comments_come_back_without_taking_the_focus(cx: &mut TestAppContext) {
        let mut cx = open_diff(cx).await;
        comment_on(1..1, "Why?", &mut cx);
        let saved = comments(&mut cx);
        let saved: Vec<ReviewComment> =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();

        cx.update_editor(|editor, window, cx| {
            editor.clear_review_comments(cx);
            assert!(editor.review_comments(cx).is_empty());
            editor.focus_handle.focus(window, cx);
            editor.restore_review_comments(saved.clone(), cx);
            editor.place_review_comments(window, cx);
            assert!(editor.unplaced_review_comments().is_empty());
            assert_eq!(editor.diff_review_overlays.len(), 1);
            assert!(editor.focus_handle.is_focused(window));
        });
        assert_eq!(comments(&mut cx), saved);
    }

    #[gpui::test]
    async fn test_sent_comments_are_not_counted_until_they_change(cx: &mut TestAppContext) {
        let mut cx = open_diff(cx).await;
        comment_on(2..2, "Rename", &mut cx);
        let sent = comments(&mut cx);
        cx.update_editor(|editor, _, cx| {
            editor.mark_review_comments_sent(&sent, cx);
            assert_eq!(editor.total_review_comment_count(), 0);
            assert!(editor.review_comments(cx)[0].is_sent);

            let id = editor.stored_review_comments[0].1[0].id;
            editor.update_review_comment(id, "Rename both".into(), cx);
            assert_eq!(editor.total_review_comment_count(), 1);
        });
    }

    #[gpui::test]
    async fn test_escape_closes_an_empty_prompt_and_keeps_comments(cx: &mut TestAppContext) {
        let mut cx = open_diff(cx).await;
        comment_on(2..2, "Rename", &mut cx);
        cx.update_editor(|editor, window, cx| {
            editor.show_diff_review_overlay(DisplayRow(0)..DisplayRow(0), window, cx);
            assert_eq!(editor.diff_review_overlays.len(), 2);
            editor.dismiss_menus_and_popups(true, window, cx);
            assert_eq!(editor.diff_review_overlays.len(), 1);
            assert!(editor.focus_handle.is_focused(window));
        });
        assert_eq!(comments(&mut cx).len(), 1);
    }

    #[gpui::test]
    async fn test_the_selection_can_be_commented_with_the_keyboard(cx: &mut TestAppContext) {
        let mut cx = open_diff(cx).await;
        cx.update_editor(|editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([Point::new(2, 0)..Point::new(4, 0)]);
            });
            assert!(editor.add_review_comment_at_selection(window, cx));
            let prompt = editor.diff_review_prompt_editor().unwrap().clone();
            prompt.update(cx, |prompt, cx| prompt.set_text("Both", window, cx));
            editor.submit_diff_review_comment(window, cx);
        });
        assert_eq!(comments(&mut cx)[0].location.quote, "+new\n three\n");
    }
}
