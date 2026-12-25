//! Quick Definition: the source of the declaration of a symbol in a popup, without leaving the
//! file.

use std::ops::Range;

use editor::{Editor, hover_links::HoverLink};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, HighlightStyle,
    Pixels, SharedString, StyledText, TaskExt as _, Window,
};
use language::{Buffer, BufferSnapshot, LanguageAwareStyling, Point, ToPoint as _};
use project::LocationLink;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

use crate::notice;

const MAXIMUM_LINES: u32 = 40;
/// The lines around a declaration that has no body of its own, such as a variable.
const CONTEXT_LINES: u32 = 3;
const WIDTH_REMS: f32 = 48.;

pub(crate) struct QuickDefinition {
    /// The file and line of the declaration.
    pub title: SharedString,
    pub source: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    link: LocationLink,
    editor: Entity<Editor>,
    focus_handle: FocusHandle,
    /// Below the caret.
    position: Option<gpui::Point<Pixels>>,
}

impl ModalView for QuickDefinition {
    fn anchor_position(&self) -> Option<gpui::Point<Pixels>> {
        self.position
    }
}

impl EventEmitter<DismissEvent> for QuickDefinition {}

impl Focusable for QuickDefinition {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The rows to show for a declaration whose name is at `name`: all of the declaration when the
/// syntax tree knows it, and otherwise the lines around the name.
fn rows_of_declaration(snapshot: &BufferSnapshot, name: Point) -> Range<u32> {
    let last_row = snapshot.max_point().row;
    let item = snapshot
        .outline_items_containing(name..name, true, None)
        .into_iter()
        .rev()
        .find(|item| item.selection_range.start.to_point(snapshot).row == name.row);
    let rows = match item {
        Some(item) => {
            let start = item.range.start.to_point(snapshot).row;
            let end = item.range.end.to_point(snapshot);
            let end = if end.column == 0 && end.row > start {
                end.row
            } else {
                end.row + 1
            };
            start..end
        }
        None => name.row.saturating_sub(1)..name.row + CONTEXT_LINES + 1,
    };
    rows.start..rows.end.min(rows.start + MAXIMUM_LINES).min(last_row + 1)
}

/// The text of the rows without the indentation they share, with the colours of its syntax.
fn source_of(
    buffer: &BufferSnapshot,
    rows: Range<u32>,
    cx: &App,
) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    let indent = rows
        .clone()
        .filter(|row| !buffer.is_line_blank(*row))
        .map(|row| buffer.indent_size_for_line(row).len)
        .min()
        .unwrap_or(0);
    let syntax = cx.theme().syntax();
    let mut source = String::new();
    let mut highlights = Vec::new();
    for row in rows {
        if !source.is_empty() {
            source.push('\n');
        }
        let start = Point::new(row, indent.min(buffer.line_len(row)));
        let end = Point::new(row, buffer.line_len(row));
        let style = LanguageAwareStyling {
            tree_sitter: true,
            diagnostics: false,
        };
        for chunk in buffer.chunks(start..end, style) {
            let from = source.len();
            source.push_str(chunk.text);
            if let Some(highlight) = chunk
                .syntax_highlight_id
                .and_then(|id| syntax.get(id).cloned())
            {
                highlights.push((from..source.len(), highlight));
            }
        }
    }
    (source, highlights)
}

fn title_of(buffer: &Entity<Buffer>, row: u32, cx: &App) -> SharedString {
    let file = buffer
        .read(cx)
        .file()
        .map(|file| file.full_path(cx).to_string_lossy().into_owned())
        .unwrap_or_else(|| "untitled".to_string());
    format!("{file}:{}", row + 1).into()
}

pub(crate) fn quick_definition(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    let Some(project) = editor.project().cloned() else {
        return;
    };
    let display_snapshot = editor.display_snapshot(cx);
    let head = editor.selections.newest::<Point>(&display_snapshot).head();
    let Some((buffer, position)) = editor.buffer().read(cx).text_anchor_for_position(head, cx)
    else {
        return;
    };
    let definitions = project.update(cx, |project, cx| project.definitions(&buffer, position, cx));
    cx.spawn_in(window, async move |editor, cx| {
        let definitions = definitions.await;
        editor.update_in(cx, |editor, window, cx| {
            let link = match definitions {
                Ok(definitions) => definitions.into_iter().flatten().next(),
                Err(error) => {
                    let message = format!("The language server did not answer: {error:#}");
                    notice(editor, message, window, cx);
                    return;
                }
            };
            let Some(link) = link else {
                notice(editor, "No definition found", window, cx);
                return;
            };
            open(editor, link, window, cx);
        })
    })
    .detach_and_log_err(cx);
}

fn open(editor: &mut Editor, link: LocationLink, window: &mut Window, cx: &mut Context<Editor>) {
    let Some(workspace) = editor.workspace().map(|workspace| workspace.downgrade()) else {
        return;
    };
    let target = link.target.buffer.clone();
    let snapshot = target.read(cx).snapshot();
    let name = link.target.range.start.to_point(&snapshot);
    let title = title_of(&target, name.row, cx);
    let (source, highlights) = source_of(&snapshot, rows_of_declaration(&snapshot, name), cx);
    let position = editor.feather_caret_popup_position(window, cx);
    let editor = cx.entity();
    // Deferred because the workspace may not be updated while one of its items is.
    window.defer(cx, move |window, cx| {
        workspace
            .update(cx, |workspace: &mut Workspace, cx| {
                workspace.toggle_modal(window, cx, |_, cx| QuickDefinition {
                    title,
                    source: source.into(),
                    highlights,
                    link,
                    editor,
                    focus_handle: cx.focus_handle(),
                    position,
                });
            })
            .log_err();
    });
}

impl QuickDefinition {
    fn jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.clone();
        let link = self.link.clone();
        cx.emit(DismissEvent);
        // Deferred so that the popup has given the focus back first.
        window.defer(cx, move |window, cx| {
            editor.update(cx, |editor, cx| {
                editor
                    .navigate_to_hover_links(
                        None,
                        vec![HoverLink::Text(link)],
                        None,
                        false,
                        window,
                        cx,
                    )
                    .detach_and_log_err(cx);
            });
        });
    }
}

impl Render for QuickDefinition {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let source = StyledText::new(self.source.clone()).with_highlights(self.highlights.clone());
        v_flex()
            .id("quick_definition")
            .key_context("FeatherQuickDefinition")
            .track_focus(&self.focus_handle)
            .w(rems(WIDTH_REMS))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.jump(window, cx)))
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        Label::new(self.title.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .child(
                        Button::new("edit_source", "Edit Source")
                            .size(ButtonSize::Compact)
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _, window, cx| this.jump(window, cx))),
                    ),
            )
            .child(
                div()
                    .id("quick_definition_source")
                    .max_h(rems(30.))
                    .overflow_scroll()
                    .p_2()
                    .font_buffer(cx)
                    .text_ui(cx)
                    .text_color(cx.theme().colors().editor_foreground)
                    .child(source),
            )
    }
}
