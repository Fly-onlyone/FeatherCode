//! Marks the scope of a bracket pair: Ctrl+right-click tints it, Alt+right-click fades the rest.

use std::ops::Range;

use collections::HashSet;
use gpui::{AppContext as _, Context, HighlightStyle, Hsla, Modifiers, Task, Window};
use itertools::Itertools as _;
use multi_buffer::{
    Anchor, BufferOffset, IndentGuide, MultiBufferOffset, MultiBufferRow, MultiBufferSnapshot,
    ToOffset as _, ToPoint as _,
};
use settings::Settings as _;
use text::Bias;

use crate::{
    DisplayPoint, DisplayRow, DisplaySnapshot, Editor, EditorSettings, HighlightKey,
    display_map::ToDisplayPoint as _,
};

const TINT_OPACITY: f32 = 0.15;
const FADE_OUT: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BracketScopeKind {
    Tint,
    FadeOutside,
}

impl BracketScopeKind {
    fn for_modifiers(modifiers: Modifiers) -> Option<Self> {
        if modifiers == Modifiers::control() {
            Some(Self::Tint)
        } else if modifiers == Modifiers::alt() {
            Some(Self::FadeOutside)
        } else {
            None
        }
    }
}

pub(crate) struct BracketScope {
    kind: BracketScopeKind,
    color_index: usize,
    open: ScopeBracket,
    close: ScopeBracket,
    _color_task: Option<Task<()>>,
}

struct ScopeBracket {
    range: Range<Anchor>,
    text: String,
}

impl ScopeBracket {
    fn new(range: Range<MultiBufferOffset>, snapshot: &MultiBufferSnapshot) -> Self {
        Self {
            text: snapshot.text_for_range(range.clone()).collect(),
            range: snapshot.anchor_after(range.start)..snapshot.anchor_before(range.end),
        }
    }

    fn is_intact(&self, snapshot: &MultiBufferSnapshot) -> bool {
        self.range.start.is_valid(snapshot)
            && self.range.end.is_valid(snapshot)
            && snapshot
                .text_for_range(self.range.clone())
                .collect::<String>()
                == self.text
    }
}

struct BracketPair {
    open: Range<MultiBufferOffset>,
    close: Range<MultiBufferOffset>,
    color_index: usize,
}

/// The colored bracket pairs of all syntax layers that enclose or touch `offset`, inside its
/// excerpt. Pairs without a color, such as quotes, are no scopes.
fn enclosing_bracket_pairs(
    snapshot: &MultiBufferSnapshot,
    offset: MultiBufferOffset,
) -> Vec<BracketPair> {
    snapshot
        .map_excerpt_ranges(offset..offset, |buffer, excerpt_range, position| {
            let excerpt = excerpt_range.context.start.0..excerpt_range.context.end.0;
            let position = position.start.0..position.end.0;
            buffer
                .bracket_ranges(position.clone())
                .filter(|pair| {
                    pair.open_range.start <= position.start
                        && position.end <= pair.close_range.end
                        && excerpt.start <= pair.open_range.start
                        && pair.close_range.end <= excerpt.end
                })
                .filter_map(|pair| Some((pair.color_index?, pair)))
                .flat_map(|(color_index, pair)| {
                    [pair.open_range, pair.close_range].map(|range| {
                        (
                            BufferOffset(range.start)..BufferOffset(range.end),
                            color_index,
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default()
        .into_iter()
        .tuples()
        .map(|((open, color_index), (close, _))| BracketPair {
            open,
            close,
            color_index,
        })
        .collect()
}

fn innermost_bracket_pair(
    snapshot: &MultiBufferSnapshot,
    offset: MultiBufferOffset,
) -> Option<BracketPair> {
    enclosing_bracket_pairs(snapshot, offset)
        .into_iter()
        .min_by_key(|pair| pair.close.end - pair.open.start)
}

impl Editor {
    /// Whether this editor shows bracket scopes and indent backgrounds: a full editor that is not
    /// a read-only preview. A read-only file in a normal tab still counts.
    pub(crate) fn has_code_decorations(&self) -> bool {
        self.mode.is_full() && !self.read_only
    }

    /// Handles a right-click with Ctrl or Alt. Returns `false` for a click that is not one of
    /// these two, which then opens the context menu.
    pub(crate) fn mark_bracket_scope_on_click(
        &mut self,
        modifiers: Modifiers,
        position: DisplayPoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(kind) = BracketScopeKind::for_modifiers(modifiers) else {
            return false;
        };
        if !self.has_code_decorations() || !EditorSettings::get_global(cx).bracket_scope_highlight {
            return false;
        }
        // Esc has to reach this editor.
        if !self.is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }

        let display_snapshot = self.display_snapshot(cx);
        let offset = position.to_offset(&display_snapshot, Bias::Left);
        let snapshot = display_snapshot.buffer_snapshot().clone();
        // A pair that reaches far beyond the screen makes the bracket query slow.
        let pair = cx.background_spawn({
            let snapshot = snapshot.clone();
            async move { innermost_bracket_pair(&snapshot, offset) }
        });
        self.bracket_scope_task = cx.spawn(async move |editor, cx| {
            let pair = pair.await;
            editor
                .update(cx, |editor, cx| {
                    editor.set_bracket_scope(kind, pair, &snapshot, cx);
                })
                .ok();
        });
        true
    }

    fn set_bracket_scope(
        &mut self,
        kind: BracketScopeKind,
        pair: Option<BracketPair>,
        snapshot: &MultiBufferSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.clear_bracket_scope(cx);
        let Some(pair) = pair else {
            return;
        };
        let scope = BracketScope {
            kind,
            color_index: pair.color_index,
            open: ScopeBracket::new(pair.open, snapshot),
            close: ScopeBracket::new(pair.close, snapshot),
            _color_task: None,
        };
        // The buffer can have changed since the click.
        if !scope.is_intact(&self.buffer.read(cx).snapshot(cx)) {
            return;
        }
        if kind == BracketScopeKind::FadeOutside {
            self.highlight_text(
                HighlightKey::BracketScope,
                vec![
                    Anchor::Min..scope.open.range.start,
                    scope.close.range.end..Anchor::Max,
                ],
                HighlightStyle {
                    fade_out: Some(FADE_OUT),
                    ..HighlightStyle::default()
                },
                cx,
            );
        }
        self.bracket_scope = Some(scope);
        cx.notify();
    }

    fn clear_bracket_scope(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(scope) = self.bracket_scope.take() else {
            return false;
        };
        if scope.kind == BracketScopeKind::FadeOutside {
            self.clear_highlights(HighlightKey::BracketScope, cx);
        }
        cx.notify();
        true
    }

    /// Ends the marked scope and a search for one. Returns whether a scope was marked.
    pub(crate) fn cancel_bracket_scope(&mut self, cx: &mut Context<Self>) -> bool {
        self.bracket_scope_task = Task::ready(());
        self.clear_bracket_scope(cx)
    }

    pub(crate) fn bracket_scope_buffer_changed(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = &self.bracket_scope else {
            return;
        };
        if !scope.is_intact(&self.buffer.read(cx).snapshot(cx)) {
            self.clear_bracket_scope(cx);
        }
    }

    pub(crate) fn bracket_scope_settings_changed(&mut self, cx: &mut Context<Self>) {
        if !EditorSettings::get_global(cx).bracket_scope_highlight {
            self.cancel_bracket_scope(cx);
        }
    }

    /// An edit outside the scope can change its nesting depth, and with it the color of its
    /// brackets.
    pub(crate) fn refresh_bracket_scope_color(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self
            .bracket_scope
            .as_mut()
            .filter(|scope| scope.kind == BracketScopeKind::Tint)
        else {
            return;
        };
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let open_start = scope.open.range.start.to_offset(&snapshot);
        let close_end = scope.close.range.end.to_offset(&snapshot);
        let color_index = cx.background_spawn(async move {
            enclosing_bracket_pairs(&snapshot, open_start)
                .into_iter()
                .find(|pair| pair.open.start == open_start && pair.close.end == close_end)
                .map(|pair| pair.color_index)
        });
        scope._color_task = Some(cx.spawn(async move |editor, cx| {
            // Broken syntax can hide the pair for a while: the color then stays as it is.
            let Some(color_index) = color_index.await else {
                return;
            };
            editor
                .update(cx, |editor, cx| {
                    if let Some(scope) = &mut editor.bracket_scope
                        && scope.color_index != color_index
                    {
                        scope.color_index = color_index;
                        cx.notify();
                    }
                })
                .ok();
        }));
    }

    pub(crate) fn bracket_scope_tint(
        &self,
        visible_rows: Range<DisplayRow>,
        snapshot: &DisplaySnapshot,
    ) -> Option<(Range<DisplayPoint>, Hsla)> {
        let scope = self
            .bracket_scope
            .as_ref()
            .filter(|scope| scope.kind == BracketScopeKind::Tint)?;
        let accents = &self.accent_data.as_ref()?.colors.0;
        let color = accents.get(scope.color_index.checked_rem(accents.len())?)?;
        let range = scope.open.range.start.to_display_point(snapshot)
            ..scope.close.range.end.to_display_point(snapshot);
        let is_visible =
            range.start.row() < visible_rows.end && visible_rows.start <= range.end.row();
        is_visible.then(|| (range, color.opacity(TINT_OPACITY)))
    }

    /// The guides of the marked scope, which are active in place of the ones around the cursor.
    /// `None` without a scope, or when the scope is too short to have a guide.
    pub(crate) fn bracket_scope_indent_guides(
        &self,
        indent_guides: &[IndentGuide],
        snapshot: &DisplaySnapshot,
    ) -> Option<HashSet<usize>> {
        let scope = self.bracket_scope.as_ref()?;
        let buffer_snapshot = snapshot.buffer_snapshot();
        let open = scope.open.range.start.to_point(buffer_snapshot);
        let close = scope.close.range.start.to_point(buffer_snapshot);
        let open_indent = buffer_snapshot.line_indent_for_row(MultiBufferRow(open.row));
        let close_indent = buffer_snapshot.line_indent_for_row(MultiBufferRow(close.row));

        let closes_on_own_row = close.column <= close_indent.raw_len();
        let (indent, end_row) = if closes_on_own_row {
            (close_indent, close.row)
        } else {
            (open_indent, close.row + 1)
        };
        let rows = open.row + 1..end_row;
        if rows.is_empty() {
            return None;
        }

        Some(
            indent_guides
                .iter()
                .enumerate()
                .filter(|(_, guide)| {
                    guide.depth == indent.len(guide.tab_size) / guide.tab_size
                        && guide.start_row.0 < rows.end
                        && rows.start <= guide.end_row.0
                })
                .map(|(index, _)| index)
                .collect(),
        )
    }
}

impl BracketScope {
    fn is_intact(&self, snapshot: &MultiBufferSnapshot) -> bool {
        self.open.is_intact(snapshot) && self.close.is_intact(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use super::*;
    use crate::{
        Cancel,
        editor_tests::{init_test, update_test_editor_settings},
        test::editor_lsp_test_context::EditorLspTestContext,
    };
    use gpui::{MouseButton, TestAppContext};
    use indoc::indoc;
    use language::rust_lang;

    async fn rust_editor(text: &str, cx: &mut TestAppContext) -> EditorLspTestContext {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(
            Arc::into_inner(rust_lang()).unwrap(),
            lsp::ServerCapabilities::default(),
            cx,
        )
        .await;
        cx.set_state(text);
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx
    }

    fn right_click(cx: &mut EditorLspTestContext, marked_text: &str, modifiers: Modifiers) {
        let position = cx.pixel_position(marked_text);
        cx.simulate_mouse_down(position, MouseButton::Right, modifiers);
        cx.run_until_parked();
    }

    fn scope(cx: &mut EditorLspTestContext) -> Option<(BracketScopeKind, String)> {
        cx.update_editor(|editor, _, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let scope = editor.bracket_scope.as_ref()?;
            let range = scope.open.range.start..scope.close.range.end;
            Some((scope.kind, snapshot.text_for_range(range).collect()))
        })
    }

    fn tint(
        cx: &mut EditorLspTestContext,
        rows: Range<u32>,
    ) -> Option<(Range<DisplayPoint>, Hsla)> {
        cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            editor.bracket_scope_tint(DisplayRow(rows.start)..DisplayRow(rows.end), &snapshot)
        })
    }

    fn has_context_menu(cx: &mut EditorLspTestContext) -> bool {
        cx.update_editor(|editor, _, _| editor.mouse_context_menu.is_some())
    }

    fn close_context_menu(cx: &mut EditorLspTestContext) {
        cx.update_editor(|editor, _, cx| {
            editor.mouse_context_menu = None;
            cx.notify();
        });
        cx.run_until_parked();
    }

    fn escape(cx: &mut EditorLspTestContext) {
        cx.update_editor(|editor, window, cx| editor.cancel(&Cancel, window, cx));
        cx.run_until_parked();
    }

    fn replace_text(cx: &mut EditorLspTestContext, old: &str, new: &str) {
        let start = cx
            .buffer_text()
            .find(old)
            .expect("the text is in the buffer");
        cx.update_editor(|editor, _, cx| {
            let range = MultiBufferOffset(start)..MultiBufferOffset(start + old.len());
            editor.edit([(range, new)], cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_control_right_click_tints_the_innermost_scope(cx: &mut TestAppContext) {
        let text = "ˇfn main() {\n    one(two(1), 3);\n}\n";
        let mut cx = rust_editor(text, cx).await;
        assert_eq!(tint(&mut cx, 0..3), None);

        right_click(
            &mut cx,
            "fn main() {\n    one(two(ˇ1), 3);\n}\n",
            Modifiers::control(),
        );

        assert_eq!(
            scope(&mut cx),
            Some((BracketScopeKind::Tint, "(1)".to_string()))
        );
        let bracket_color = cx.update_editor(|editor, _, cx| {
            let (style, _) = editor
                .text_highlights(HighlightKey::ColorizeBracket(2), cx)
                .expect("brackets are colored by default");
            style.color.expect("a colored bracket has a color")
        });
        assert_eq!(
            tint(&mut cx, 0..3),
            Some((
                DisplayPoint::new(DisplayRow(1), 11)..DisplayPoint::new(DisplayRow(1), 14),
                bracket_color.opacity(TINT_OPACITY),
            )),
            "the tint has the color of the pair"
        );
        assert_eq!(tint(&mut cx, 2..3), None, "the scope is out of view");
        cx.assert_editor_state(text);
        cx.assert_editor_text_highlights(HighlightKey::BracketScope, &text.replace('ˇ', ""));
        assert!(!has_context_menu(&mut cx));
    }

    #[gpui::test]
    async fn test_alt_right_click_fades_everything_outside(cx: &mut TestAppContext) {
        let text = "ˇfn main() {\n    one(two(1), 3);\n}\n";
        let mut cx = rust_editor(text, cx).await;

        right_click(
            &mut cx,
            "fn main() {\n    one(two(1)ˇ, 3);\n}\n",
            Modifiers::alt(),
        );
        assert_eq!(
            scope(&mut cx),
            Some((BracketScopeKind::FadeOutside, "(1)".to_string())),
            "a bracket that the click touches belongs to the scope"
        );

        right_click(
            &mut cx,
            "fn main() {\n    one(two(1), ˇ3);\n}\n",
            Modifiers::alt(),
        );
        cx.assert_editor_text_highlights(
            HighlightKey::BracketScope,
            "«fn main() {\n    one»(two(1), 3)«;\n}\n»",
        );
        cx.update_editor(|editor, _, cx| {
            let (style, _) = editor
                .text_highlights(HighlightKey::BracketScope, cx)
                .expect("the rest is faded");
            assert_eq!(style.fade_out, Some(FADE_OUT));
        });
        assert_eq!(tint(&mut cx, 0..3), None);
        cx.assert_editor_state(text);
        assert!(!has_context_menu(&mut cx));

        // The other click replaces the scope, and leaves nothing faded.
        right_click(
            &mut cx,
            "fn main() {\n    one(two(1), ˇ3);\n}\n",
            Modifiers::control(),
        );
        assert_eq!(
            scope(&mut cx),
            Some((BracketScopeKind::Tint, "(two(1), 3)".to_string()))
        );
        cx.assert_editor_text_highlights(HighlightKey::BracketScope, &text.replace('ˇ', ""));
    }

    #[gpui::test]
    async fn test_other_right_clicks_open_the_context_menu(cx: &mut TestAppContext) {
        let mut cx = rust_editor("ˇfn main() { one(1); }\n", cx).await;
        let clicked_text = "fn main() { one(ˇ1); }\n";

        for modifiers in [
            Modifiers::none(),
            Modifiers::shift(),
            Modifiers {
                control: true,
                alt: true,
                ..Modifiers::default()
            },
        ] {
            right_click(&mut cx, clicked_text, modifiers);
            assert_eq!(scope(&mut cx), None, "{modifiers:?}");
            assert!(has_context_menu(&mut cx), "{modifiers:?}");
            close_context_menu(&mut cx);
        }
    }

    #[gpui::test]
    async fn test_setting_turns_the_clicks_back_into_plain_ones(cx: &mut TestAppContext) {
        let mut cx = rust_editor("ˇfn main() { one(1); }\n", cx).await;
        let clicked_text = "fn main() { one(ˇ1); }\n";
        right_click(&mut cx, clicked_text, Modifiers::alt());
        assert!(scope(&mut cx).is_some());

        update_test_editor_settings(&mut cx.cx.cx, &|settings| {
            settings.bracket_scope_highlight = Some(false);
        });
        cx.run_until_parked();
        assert_eq!(scope(&mut cx), None, "turning the setting off ends a scope");
        cx.assert_editor_text_highlights(HighlightKey::BracketScope, "fn main() { one(1); }\n");

        for modifiers in [Modifiers::control(), Modifiers::alt()] {
            right_click(&mut cx, clicked_text, modifiers);
            assert_eq!(scope(&mut cx), None);
            assert!(has_context_menu(&mut cx));
            close_context_menu(&mut cx);
        }
    }

    #[gpui::test]
    async fn test_read_only_previews_have_no_scopes(cx: &mut TestAppContext) {
        let mut cx = rust_editor("ˇfn main() { one(1); }\n", cx).await;
        cx.update_editor(|editor, _, _| editor.set_read_only(true));

        right_click(&mut cx, "fn main() { one(ˇ1); }\n", Modifiers::control());

        assert_eq!(scope(&mut cx), None);
        assert!(has_context_menu(&mut cx));
    }

    #[gpui::test]
    async fn test_escape_ends_the_scope_before_the_selections(cx: &mut TestAppContext) {
        let two_cursors = "ˇfn main() { one(1); }\nˇ";
        let mut cx = rust_editor(two_cursors, cx).await;
        right_click(&mut cx, "fn main() { one(ˇ1); }\n", Modifiers::control());
        assert!(scope(&mut cx).is_some());

        escape(&mut cx);
        assert_eq!(scope(&mut cx), None);
        cx.assert_editor_state(two_cursors);

        escape(&mut cx);
        assert_eq!(
            cx.update_editor(|editor, _, _| editor.selections.disjoint_anchors().len()),
            1
        );
    }

    #[gpui::test]
    async fn test_click_outside_all_brackets_ends_the_scope(cx: &mut TestAppContext) {
        let mut cx = rust_editor("ˇfn main() { one(\"text\"); }\n", cx).await;

        right_click(
            &mut cx,
            "fn main() { one(\"teˇxt\"); }\n",
            Modifiers::control(),
        );
        assert_eq!(
            scope(&mut cx),
            Some((BracketScopeKind::Tint, "(\"text\")".to_string())),
            "quotes have no color and are no scope"
        );

        right_click(
            &mut cx,
            "fnˇ main() { one(\"text\"); }\n",
            Modifiers::control(),
        );
        assert_eq!(scope(&mut cx), None);
        assert!(!has_context_menu(&mut cx));
    }

    #[gpui::test]
    async fn test_scope_follows_edits(cx: &mut TestAppContext) {
        let mut cx = rust_editor("ˇfn main() { one(1); }\n", cx).await;
        right_click(&mut cx, "fn main() { one(ˇ1); }\n", Modifiers::control());
        let color_index = |cx: &mut EditorLspTestContext| {
            cx.update_editor(|editor, _, _| {
                editor.bracket_scope.as_ref().map(|scope| scope.color_index)
            })
        };
        assert_eq!(color_index(&mut cx), Some(1));

        replace_text(&mut cx, "1", "2, (3)");
        assert_eq!(
            scope(&mut cx),
            Some((BracketScopeKind::Tint, "(2, (3))".to_string()))
        );

        replace_text(&mut cx, "one", "{ outer; one");
        replace_text(&mut cx, "; }", "; } }");
        assert_eq!(
            scope(&mut cx),
            Some((BracketScopeKind::Tint, "(2, (3))".to_string()))
        );
        assert_eq!(
            color_index(&mut cx),
            Some(2),
            "the tint follows the color of the brackets"
        );

        replace_text(&mut cx, "one(", "one");
        assert_eq!(scope(&mut cx), None);
        assert_eq!(tint(&mut cx, 0..1), None);
    }

    #[gpui::test]
    async fn test_deleting_the_closing_bracket_ends_the_fading(cx: &mut TestAppContext) {
        let mut cx = rust_editor("ˇfn main() { one(1); }\n", cx).await;
        right_click(&mut cx, "fn main() { one(ˇ1); }\n", Modifiers::alt());

        replace_text(&mut cx, "main", "changed");
        cx.assert_editor_text_highlights(
            HighlightKey::BracketScope,
            "«fn changed() { one»(1)«; }\n»",
        );

        replace_text(&mut cx, ");", ";");
        assert_eq!(scope(&mut cx), None);
        cx.assert_editor_text_highlights(HighlightKey::BracketScope, "fn changed() { one(1; }\n");
    }

    #[gpui::test]
    async fn test_scope_larger_than_the_screen(cx: &mut TestAppContext) {
        let body = "    one();\n".repeat(300);
        let mut cx = rust_editor(&format!("ˇfn main() {{\n{body}}}\n"), cx).await;

        right_click(
            &mut cx,
            &format!("fn main() {{\n ˇ{}}}\n", &body[1..]),
            Modifiers::control(),
        );

        let (range, _) = tint(&mut cx, 100..120).expect("the middle of the scope is tinted");
        assert_eq!(range.start.row(), DisplayRow(0));
        assert_eq!(range.end.row(), DisplayRow(301));
    }

    #[gpui::test]
    async fn test_indent_guide_of_the_scope_is_the_active_one(cx: &mut TestAppContext) {
        let mut cx = rust_editor(
            indoc! {"
                fn main() {
                    if a {
                        one();
                    }
                    twoˇ();
                }
            "},
            cx,
        )
        .await;
        let active_depths = |cx: &mut EditorLspTestContext| {
            cx.update_editor(|editor, window, cx| {
                let snapshot = editor.snapshot(window, cx).display_snapshot;
                let guides = crate::indent_guides::indent_guides_in_range(
                    editor,
                    MultiBufferRow(0)..MultiBufferRow(6),
                    true,
                    &snapshot,
                    cx,
                );
                editor
                    .find_active_indent_guide_indices(&guides, &snapshot, window, cx)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|index| guides[index].depth)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(active_depths(&mut cx), [0]);

        right_click(
            &mut cx,
            indoc! {"
                fn main() {
                    if a {
                        ˇone();
                    }
                    two();
                }
            "},
            Modifiers::control(),
        );
        assert_eq!(active_depths(&mut cx), [1]);

        escape(&mut cx);
        assert_eq!(active_depths(&mut cx), [0]);
    }
}
