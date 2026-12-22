//! Backgrounds behind the indentation: a color for each level, and a mark for rows that are
//! indented wrongly.

use std::{mem, ops::Range};

use collections::{HashMap, HashSet};
use gpui::{App, Hsla, Pixels};
use language::{
    BufferSnapshot, IndentGuideSettings, Point, SyntaxLayer, language_settings::LanguageSettings,
};
use multi_buffer::{Anchor, MultiBufferRow, MultiBufferSnapshot, RowInfo, ToPoint as _};
use settings::IndentGuideBackgroundColoring;
use text::BufferId;
use theme::ActiveTheme as _;

use crate::{
    DisplayPoint, DisplayRow, DisplaySnapshot, Editor, RowExt as _,
    display_map::ToDisplayPoint as _,
};

const THEME_COLOR_COUNT: usize = 6;
const ACTIVE_OPACITY_FACTOR: f32 = 2.0;
const MAX_CHECKED_ROWS: usize = 10_000;

/// The background of one indentation level, or `None` when it has no visible background.
pub(crate) fn indent_background_color(
    settings: &IndentGuideSettings,
    depth: u32,
    is_active: bool,
    theme_accents: &[Hsla],
) -> Option<Hsla> {
    if settings.background_coloring == IndentGuideBackgroundColoring::Disabled {
        return None;
    }
    let colors = if settings.background_colors.is_empty() {
        &theme_accents[..theme_accents.len().min(THEME_COLOR_COUNT)]
    } else {
        &settings.background_colors[..]
    };
    let color = colors.get((depth as usize).checked_rem(colors.len())?)?;
    let opacity = if is_active {
        settings.background_opacity * ACTIVE_OPACITY_FACTOR
    } else {
        settings.background_opacity
    };
    Some(color.opacity(opacity)).filter(|color| !color.is_transparent())
}

/// The parts of `span` that none of the `marks` covers. The marks are sorted and do not overlap.
/// Without this, the color of a level would shine through the mark of a wrong row.
pub(crate) fn unmarked_spans(span: Range<Pixels>, marks: &[Range<Pixels>]) -> Vec<Range<Pixels>> {
    let mut spans = Vec::new();
    let mut start = span.start;
    for mark in marks {
        if mark.end <= start {
            continue;
        }
        if mark.start >= span.end {
            break;
        }
        if start < mark.start {
            spans.push(start..mark.start);
        }
        start = mark.end;
    }
    if start < span.end {
        spans.push(start..span.end);
    }
    spans
}

/// The mark behind the indentation of one wrongly indented buffer row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WrongIndent {
    pub(crate) rows: Range<DisplayRow>,
    pub(crate) columns: u32,
    pub(crate) color: Hsla,
}

#[derive(Default)]
pub(crate) struct WrongIndentState {
    /// The edit count and the count of other updates, such as a new syntax tree, that
    /// `checked_rows` belongs to.
    snapshot_version: (usize, usize),
    checked_rows: HashMap<MultiBufferRow, CheckedRow>,
    marked_rows: Vec<Anchor>,
    held_back_rows: Vec<Anchor>,
    edited: bool,
}

#[derive(Clone, Copy)]
struct CheckedRow {
    tab_size: u32,
    /// The bytes of indentation, for a wrong row only.
    wrong_indent_len: Option<u32>,
}

#[derive(Clone, Copy)]
struct WrongIndentStyle {
    tab_size: u32,
    color: Hsla,
}

impl WrongIndentStyle {
    fn new(buffer: &BufferSnapshot, ignore_disabled: bool, cx: &App) -> Option<Self> {
        let settings = LanguageSettings::for_buffer_snapshot(buffer, None, cx);
        let indent_guides = &settings.indent_guides;
        if !(indent_guides.enabled || ignore_disabled)
            || indent_guides.background_coloring == IndentGuideBackgroundColoring::Disabled
        {
            return None;
        }
        let color = indent_guides
            .wrong_indent_background
            .unwrap_or(cx.theme().status().error)
            .opacity(indent_guides.background_opacity);
        (!color.is_transparent()).then(|| Self {
            tab_size: settings.tab_size.get(),
            color,
        })
    }
}

impl Editor {
    pub(crate) fn wrong_indents_buffer_edited(&mut self) {
        self.wrong_indents.edited = true;
    }

    /// The marks for the display rows of `row_infos`, which start at `start_row`.
    ///
    /// Typing indentation passes through widths that are wrong. So a row with a cursor never gets
    /// a new mark after an edit until the cursor leaves the row; a mark it has already can go.
    pub(crate) fn wrong_indents(
        &mut self,
        row_infos: &[RowInfo],
        start_row: DisplayRow,
        visible_range: Range<Anchor>,
        snapshot: &DisplaySnapshot,
        cx: &App,
    ) -> Vec<WrongIndent> {
        let show_indent_guides = self.should_show_indent_guides();
        if !self.has_code_decorations() || show_indent_guides == Some(false) {
            self.wrong_indents = WrongIndentState::default();
            return Vec::new();
        }

        let buffer_snapshot = snapshot.buffer_snapshot();
        let held_back_rows = self.held_back_rows(visible_range, snapshot);
        let mut state = mem::take(&mut self.wrong_indents);

        let snapshot_version = (
            buffer_snapshot.edit_count(),
            buffer_snapshot.non_text_state_update_count(),
        );
        if state.snapshot_version != snapshot_version || state.checked_rows.len() > MAX_CHECKED_ROWS
        {
            state.snapshot_version = snapshot_version;
            state.checked_rows.clear();
        }
        state.marked_rows.clear();

        let mut wrong_indents = Vec::<WrongIndent>::new();
        let mut buffer_style: Option<(BufferId, Option<WrongIndentStyle>)> = None;
        let mut continues_wrong_row = false;
        for (index, row_info) in row_infos.iter().enumerate() {
            let display_row = DisplayRow(start_row.0 + index as u32);
            let is_wrapped = row_info.wrapped_buffer_row.is_some();
            let row = match row_info.multibuffer_row {
                Some(row) => row,
                None if is_wrapped && index == 0 => {
                    let start = DisplayPoint::new(display_row, 0).to_point(snapshot);
                    MultiBufferRow(start.row)
                }
                None => {
                    continues_wrong_row &= is_wrapped;
                    if continues_wrong_row && let Some(wrong_indent) = wrong_indents.last_mut() {
                        wrong_indent.rows.end = display_row.next_row();
                    }
                    continue;
                }
            };
            continues_wrong_row = false;

            let style = match buffer_style {
                Some((buffer_id, style)) if row_info.buffer_id == Some(buffer_id) => style,
                _ => {
                    let Some((buffer, _)) =
                        buffer_snapshot.point_to_buffer_offset(Point::new(row.0, 0))
                    else {
                        continue;
                    };
                    let style = WrongIndentStyle::new(buffer, show_indent_guides == Some(true), cx);
                    buffer_style = Some((buffer.remote_id(), style));
                    style
                }
            };
            let Some(style) = style else {
                continue;
            };

            let checked_row = state
                .checked_rows
                .get(&row)
                .copied()
                .filter(|checked_row| checked_row.tab_size == style.tab_size)
                .unwrap_or_else(|| {
                    let checked_row = CheckedRow {
                        tab_size: style.tab_size,
                        wrong_indent_len: wrong_indent_len(buffer_snapshot, row, style.tab_size),
                    };
                    state.checked_rows.insert(row, checked_row);
                    checked_row
                });
            let Some(indent_len) = checked_row.wrong_indent_len else {
                continue;
            };
            if held_back_rows.contains(&row) {
                continue;
            }

            let text_start = Point::new(row.0, indent_len);
            state
                .marked_rows
                .push(buffer_snapshot.anchor_after(text_start));
            wrong_indents.push(WrongIndent {
                rows: display_row..display_row.next_row(),
                // The display column has every tab expanded to its tab stop.
                columns: text_start.to_display_point(snapshot).column(),
                color: style.color,
            });
            continues_wrong_row = true;
        }

        state.edited = false;
        state.held_back_rows = held_back_rows
            .into_iter()
            .map(|row| {
                let indent_len = buffer_snapshot.line_indent_for_row(row).raw_len();
                buffer_snapshot.anchor_after(Point::new(row.0, indent_len))
            })
            .collect();
        self.wrong_indents = state;
        wrong_indents
    }

    fn held_back_rows(
        &self,
        visible_range: Range<Anchor>,
        snapshot: &DisplaySnapshot,
    ) -> HashSet<MultiBufferRow> {
        let state = &self.wrong_indents;
        if !state.edited && state.held_back_rows.is_empty() {
            return HashSet::default();
        }

        let resolve = |anchors: &[Anchor]| -> HashSet<MultiBufferRow> {
            anchors
                .iter()
                .map(|anchor| MultiBufferRow(anchor.to_point(snapshot.buffer_snapshot()).row))
                .collect()
        };
        let cursor_rows = self
            .selections
            .disjoint_in_range::<Point>(visible_range, snapshot)
            .into_iter()
            .chain(self.selections.pending::<Point>(snapshot))
            .map(|selection| MultiBufferRow(selection.head().row))
            .collect::<HashSet<_>>();

        let mut held_back_rows = resolve(&state.held_back_rows);
        held_back_rows.retain(|row| cursor_rows.contains(row));
        if state.edited {
            let marked_rows = resolve(&state.marked_rows);
            held_back_rows.extend(
                cursor_rows
                    .into_iter()
                    .filter(|row| !marked_rows.contains(row)),
            );
        }
        held_back_rows
    }

    #[cfg(test)]
    pub(crate) fn wrongly_indented_rows(&self, snapshot: &MultiBufferSnapshot) -> Vec<u32> {
        self.wrong_indents
            .marked_rows
            .iter()
            .map(|anchor| anchor.to_point(snapshot).row)
            .collect()
    }
}

fn wrong_indent_len(
    snapshot: &MultiBufferSnapshot,
    row: MultiBufferRow,
    tab_size: u32,
) -> Option<u32> {
    let indent = snapshot.line_indent_for_row(row);
    if indent.is_line_blank() {
        return None;
    }
    let mixes_tabs_and_spaces = indent.tabs > 0 && indent.spaces > 0;
    if !mixes_tabs_and_spaces && indent.len(tab_size).is_multiple_of(tab_size) {
        return None;
    }
    let text_start = Point::new(row.0, indent.raw_len());
    let (buffer, offset) = snapshot.point_to_buffer_offset(text_start)?;
    (!is_in_comment_or_string(buffer, offset.0)).then_some(indent.raw_len())
}

/// Whether the text at `offset` is a comment, or the inside of a string that began earlier.
fn is_in_comment_or_string(buffer: &BufferSnapshot, offset: usize) -> bool {
    let scope = buffer.language_scope_at(offset);
    if matches!(
        scope.as_ref().and_then(|scope| scope.override_name()),
        Some("comment" | "string")
    ) {
        return true;
    }
    // The scope has no name in a language without an overrides query, and where another language
    // is injected into the comment or the string.
    buffer
        .syntax_layers_for_range(offset..offset, false)
        .any(|layer| is_in_comment_or_string_node(&layer, offset))
}

fn is_in_comment_or_string_node(layer: &SyntaxLayer<'_>, offset: usize) -> bool {
    let mut cursor = layer.node().walk();
    loop {
        let node = cursor.node();
        if offset < node.start_byte() || node.end_byte() <= offset {
            return false;
        }
        let kind = node.kind();
        if kind.contains("comment") {
            return true;
        }
        if node.start_byte() < offset
            && ["string", "heredoc", "block_scalar"]
                .iter()
                .any(|name| kind.contains(name))
        {
            return true;
        }
        if cursor.goto_first_child_for_byte(offset).is_none() {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroU32, sync::Arc};

    use super::*;
    use crate::{
        MoveUp,
        editor_tests::{init_test, update_test_language_settings},
        test::{
            editor_lsp_test_context::EditorLspTestContext, editor_test_context::EditorTestContext,
        },
    };
    use gpui::{AppContext as _, TestAppContext, hsla, px, rgba};
    use language::{Buffer, Language, LanguageConfig, language_settings::AllLanguageSettings};
    use settings::Settings as _;

    fn wrong_rows(cx: &mut EditorTestContext) -> Vec<u32> {
        cx.run_until_parked();
        cx.update_editor(|editor, _, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            editor.wrongly_indented_rows(&snapshot)
        })
    }

    fn type_text(cx: &mut EditorTestContext, text: &str) {
        cx.update_editor(|editor, window, cx| editor.handle_input(text, window, cx));
    }

    fn move_up(cx: &mut EditorTestContext) {
        cx.update_editor(|editor, window, cx| editor.move_up(&MoveUp, window, cx));
    }

    #[gpui::test]
    async fn test_wrong_rows_in_code(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(
            Arc::into_inner(language::rust_lang()).unwrap(),
            lsp::ServerCapabilities::default(),
            cx,
        )
        .await;
        let rows = [
            "ˇfn main() {",
            "    let four_spaces = 1;",
            "   let three_spaces = 1;",
            "\tlet tab = 1;",
            "\t  let tab_and_spaces = 1;",
            "    \tlet spaces_and_tab = 1;",
            "   // comment",
            "    /* first",
            "     second */",
            "    let text = \"first",
            "   second\";",
            "   \"string\";",
            "   ",
            "}",
        ];

        cx.set_state(&rows.join("\n"));

        assert_eq!(wrong_rows(&mut cx), [2, 4, 5, 11]);
    }

    #[gpui::test]
    async fn test_wrong_rows_follow_the_tab_size(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.set_state("ˇa\n  b\n   c\n    d\n\t\te\n");
        assert_eq!(wrong_rows(&mut cx), [1, 2]);

        update_test_language_settings(&mut cx.cx.cx, &|settings| {
            settings.defaults.tab_size = NonZeroU32::new(2);
        });
        assert_eq!(wrong_rows(&mut cx), [2]);

        update_test_language_settings(&mut cx.cx.cx, &|settings| {
            settings
                .defaults
                .indent_guides
                .get_or_insert_default()
                .wrong_indent_background = Some("#00000000".into());
        });
        assert!(wrong_rows(&mut cx).is_empty());
    }

    #[gpui::test]
    async fn test_row_being_typed_gets_no_new_mark(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.set_state("a\nˇ");

        for text in [" ", " ", " ", "b"] {
            type_text(&mut cx, text);
            assert!(wrong_rows(&mut cx).is_empty());
        }

        move_up(&mut cx);
        assert_eq!(wrong_rows(&mut cx), [1]);

        cx.set_selections_state("a\nˇ   b");
        assert_eq!(wrong_rows(&mut cx), [1], "a cursor alone changes nothing");
        cx.set_selections_state("a\n   bˇ");
        type_text(&mut cx, "c");
        assert_eq!(wrong_rows(&mut cx), [1], "an existing mark stays");

        cx.set_selections_state("a\nˇ   bc");
        type_text(&mut cx, " ");
        assert!(wrong_rows(&mut cx).is_empty(), "the indentation is right");
        type_text(&mut cx, " ");
        assert!(
            wrong_rows(&mut cx).is_empty(),
            "the mark does not come back"
        );

        move_up(&mut cx);
        assert_eq!(wrong_rows(&mut cx), [1]);
    }

    #[gpui::test]
    async fn test_read_only_previews_have_no_marks(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.set_state("ˇa\n  b\n");
        assert_eq!(wrong_rows(&mut cx), [1]);

        cx.update_editor(|editor, _, cx| {
            editor.set_read_only(true);
            cx.notify();
        });
        assert!(wrong_rows(&mut cx).is_empty());
    }

    #[gpui::test]
    async fn test_mark_covers_all_lines_of_a_wrapped_row(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.set_state(&format!("ˇa\n  {}\nb", "word ".repeat(40)));

        cx.update_editor(|editor, window, cx| {
            editor.set_wrap_width(Some(px(140.)), cx);
            let snapshot = editor.snapshot(window, cx);
            let last_row = snapshot.max_point().row();
            assert!(last_row.0 > 3, "the row is wrapped");

            for start_row in [DisplayRow(0), DisplayRow(2)] {
                let row_infos = snapshot.row_infos(start_row).collect::<Vec<_>>();
                let marks = editor.wrong_indents(
                    &row_infos,
                    start_row,
                    Anchor::Min..Anchor::Max,
                    &snapshot,
                    cx,
                );
                assert_eq!(marks.len(), 1);
                assert_eq!(marks[0].rows, start_row.max(DisplayRow(1))..last_row);
                assert_eq!(marks[0].columns, 2);
            }
        });
    }

    #[gpui::test]
    fn test_comments_and_strings_without_an_overrides_query(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let language = Arc::new(Language::new(
            LanguageConfig::default(),
            Some(tree_sitter_rust::LANGUAGE.into()),
        ));
        let text = "// one\nfn two() { \"three\"; }\n";
        let buffer = cx.new(|cx| Buffer::local(text, cx).with_language(language, cx));
        cx.run_until_parked();

        buffer.read_with(cx, |buffer, _| {
            let snapshot = buffer.snapshot();
            let is_in_text = |needle: &str| {
                let offset = text.find(needle).expect("the text is in the buffer");
                is_in_comment_or_string(&snapshot, offset)
            };
            assert!(is_in_text("// one"));
            assert!(!is_in_text("fn two"));
            assert!(!is_in_text("\"three"), "a string that starts here");
            assert!(is_in_text("three"));
        });
    }

    fn settings_with_colors(background_colors: &[Hsla]) -> IndentGuideSettings {
        IndentGuideSettings {
            enabled: true,
            line_width: 1,
            active_line_width: 1,
            coloring: settings::IndentGuideColoring::Fixed,
            background_coloring: IndentGuideBackgroundColoring::IndentAware,
            background_opacity: 0.1,
            background_colors: background_colors.into(),
            wrong_indent_background: None,
        }
    }

    #[test]
    fn test_indent_background_colors() {
        let accents = (0..8)
            .map(|index| hsla(index as f32 / 8., 1., 0.5, 1.))
            .collect::<Vec<_>>();
        let color = |settings: &IndentGuideSettings, depth| {
            indent_background_color(settings, depth, false, &accents)
        };

        let theme_colors = settings_with_colors(&[]);
        assert_eq!(color(&theme_colors, 0), Some(accents[0].opacity(0.1)));
        assert_eq!(color(&theme_colors, 5), Some(accents[5].opacity(0.1)));
        assert_eq!(
            color(&theme_colors, 6),
            Some(accents[0].opacity(0.1)),
            "only the first six accents are used"
        );
        assert_eq!(
            indent_background_color(&theme_colors, 3, false, &accents[..2]),
            Some(accents[1].opacity(0.1))
        );
        assert_eq!(indent_background_color(&theme_colors, 0, false, &[]), None);
        assert_eq!(
            indent_background_color(&theme_colors, 0, true, &accents),
            Some(accents[0].opacity(0.2)),
            "the active block is stronger"
        );

        let red = hsla(0., 1., 0.5, 1.);
        let half_blue = hsla(0.6, 1., 0.5, 0.5);
        let own_colors = settings_with_colors(&[red, half_blue]);
        assert_eq!(color(&own_colors, 0), Some(red.opacity(0.1)));
        assert_eq!(color(&own_colors, 1), Some(half_blue.opacity(0.1)));
        assert_eq!(color(&own_colors, 2), Some(red.opacity(0.1)));

        let disabled = IndentGuideSettings {
            background_coloring: IndentGuideBackgroundColoring::Disabled,
            ..own_colors.clone()
        };
        assert_eq!(color(&disabled, 0), None);
        let invisible = IndentGuideSettings {
            background_opacity: 0.,
            ..own_colors
        };
        assert_eq!(color(&invisible, 0), None);
    }

    #[gpui::test]
    fn test_invalid_colors_are_skipped(cx: &mut TestAppContext) {
        init_test(cx, |settings| {
            let indent_guides = settings.defaults.indent_guides.get_or_insert_default();
            indent_guides.background_colors =
                Some(vec!["#ff0000".into(), "red".into(), "#00ff0080".into()]);
            indent_guides.wrong_indent_background = Some("#12".into());
            indent_guides.background_opacity = Some(settings::IndentBackgroundOpacity(3.0));
        });
        cx.update(|cx| {
            let settings = &AllLanguageSettings::get_global(cx).defaults.indent_guides;
            assert_eq!(
                &settings.background_colors[..],
                [Hsla::from(rgba(0xff0000ff)), Hsla::from(rgba(0x00ff0080))]
            );
            assert_eq!(settings.wrong_indent_background, None);
            assert_eq!(settings.background_opacity, 1.0);
        });
    }

    #[test]
    fn test_marks_cut_the_background_of_a_level() {
        let span = px(10.)..px(50.);
        assert_eq!(
            unmarked_spans(span.clone(), &[]),
            std::slice::from_ref(&span)
        );
        assert_eq!(
            unmarked_spans(
                span.clone(),
                &[
                    px(0.)..px(5.),
                    px(8.)..px(12.),
                    px(20.)..px(30.),
                    px(30.)..px(40.),
                    px(60.)..px(70.),
                ]
            ),
            [px(12.)..px(20.), px(40.)..px(50.)]
        );
        assert!(unmarked_spans(span, &[px(0.)..px(60.)]).is_empty());
    }
}
