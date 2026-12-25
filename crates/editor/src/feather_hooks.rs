//! Feather: what `feather_editor` needs from the editor and cannot reach from outside, and the
//! parts of the editor's own popups and mouse handling that Feather adds to.

use std::path::Path;

use anyhow::{Context as _, Result};
use gpui::{ClickEvent, Entity, Global, Modifiers, Task, TaskExt as _, WeakEntity};
use language::{Buffer, Point};
use markdown::{Markdown, MarkdownStyle};
use multi_buffer::{Anchor, ToPoint as _};
use project::{
    CodeAction, Project, bookmark_store::BookmarkStore, project_settings::DiagnosticSeverity,
};
use settings::{BaseKeymap, ScrollbarDiagnostics, Settings as _};
use text::Bias;
use ui::{ButtonLike, Tooltip, prelude::*};

use crate::{
    ColumnarMode, ColumnarSelectionState, DisplayPoint, DisplayRow, Editor, EditorSettings,
    EditorSnapshot, RowExt as _, SelectMode, SelectionEffects, ToDisplayPoint as _,
    actions::{GoToDefinition, ToggleBookmark},
    code_lens,
    scroll::Autoscroll,
};

/// The digit or letter of the bookmark at a line of a file, counted from zero. The bookmarks tool
/// window knows them.
#[derive(Clone, Copy)]
pub struct FeatherBookmarkMnemonic(pub fn(&Entity<Project>, &Path, u32, &App) -> Option<char>);

impl Global for FeatherBookmarkMnemonic {}

/// Builds the right-click menu of a file in place of the one the editor has.
#[derive(Clone, Copy)]
pub struct FeatherContextMenu(
    pub fn(&mut Editor, &mut Window, &mut Context<Editor>) -> Entity<ui::ContextMenu>,
);

impl Global for FeatherContextMenu {}

/// The toolbar of the documentation popup. The popup has one when the application sets this.
#[derive(Clone, Copy)]
pub struct FeatherDocumentation {
    /// Shows the text in a place that stays when the popup closes.
    pub keep: fn(Entity<Markdown>, &mut Editor, &mut Window, &mut Context<Editor>),
}

impl Global for FeatherDocumentation {}

/// The font size of the documentation popup, when the user changed it there.
pub struct DocumentationFontSize(pub Pixels);

impl Global for DocumentationFontSize {}

const DOCUMENTATION_FONT_SIZES: (f32, f32) = (9., 28.);

/// How many of the texts shown before "Back" can return to.
const DOCUMENTATION_HISTORY: usize = 20;

/// How far from a mark of the error stripe the pointer still hits it.
const STRIPE_MARK_REACH: f32 = 2.;
const STRIPE_MARK_MINIMUM_HEIGHT: f32 = 5.;
const STRIPE_TOOLTIP_PROBLEMS: usize = 5;

/// What the pointer hits on the error stripe.
pub(crate) struct StripeProblem {
    pub position: Point,
    pub text: SharedString,
}

impl Editor {
    /// Where a popup about the caret goes: just below it, in the window. `None` while the caret
    /// is not in sight.
    pub fn feather_caret_popup_position(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<gpui::Point<Pixels>> {
        let caret = self.pixel_position_of_newest_cursor?;
        if !self.last_bounds?.contains(&caret) {
            return None;
        }
        let line_height = self.style(cx).text.line_height_in_pixels(window.rem_size());
        Some(gpui::point(caret.x, caret.y + line_height / 2.))
    }

    /// The mnemonic of the bookmark that the gutter shows at a row.
    pub fn feather_bookmark_mnemonic(
        &self,
        row: DisplayRow,
        cx: &mut Context<Self>,
    ) -> Option<char> {
        let FeatherBookmarkMnemonic(mnemonic_of) = *cx.try_global::<FeatherBookmarkMnemonic>()?;
        let point = self
            .display_snapshot(cx)
            .display_point_to_point(DisplayPoint::new(row, 0), Bias::Left);
        let multi_buffer = self.buffer.read(cx);
        let snapshot = multi_buffer.snapshot(cx);
        let (anchor, _) = snapshot.anchor_to_buffer_anchor(snapshot.anchor_before(point))?;
        let buffer = multi_buffer.buffer(anchor.buffer_id)?;
        let path = BookmarkStore::abs_path_from_buffer(&buffer, cx)?;
        let row = buffer
            .read(cx)
            .text_snapshot()
            .summary_for_anchor::<Point>(&anchor)
            .row;
        mnemonic_of(self.project.as_ref()?, &path, row, cx)
    }

    /// The gutter mark of a bookmark with a mnemonic: the digit or letter in a frame. It does what
    /// the plain mark does.
    pub(crate) fn render_mnemonic_bookmark(
        &self,
        row: DisplayRow,
        mnemonic: char,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus_handle = self.focus_handle.clone();
        ButtonLike::new(("bookmark indicator", row.0 as usize))
            .size(ButtonSize::None)
            .style(ButtonStyle::Transparent)
            .on_click(cx.listener(move |editor, _, _, cx| {
                editor.toggle_bookmark_at_row(row, cx);
            }))
            .on_right_click(cx.listener(move |editor, event: &ClickEvent, window, cx| {
                editor.set_gutter_context_menu(row, None, event.position(), window, cx);
            }))
            .tooltip(move |_, cx| {
                Tooltip::with_meta_in(
                    "Remove Bookmark",
                    Some(&ToggleBookmark),
                    SharedString::from("Right-click for more options"),
                    &focus_handle,
                    cx,
                )
            })
            .child(
                div()
                    .px_0p5()
                    .border_1()
                    .rounded_sm()
                    .border_color(Color::Info.color(cx))
                    .child(
                        Label::new(mnemonic.to_string())
                            .size(LabelSize::XSmall)
                            .color(Color::Info),
                    ),
            )
            .into_any_element()
    }

    /// Limits the problems shown in this editor, whatever the setting says. `None` follows it.
    pub fn set_feather_highlight_limit(
        &mut self,
        limit: Option<DiagnosticSeverity>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.feather_highlight_limit = limit;
        let severity = self.feather_shown_severity(cx);
        self.set_max_diagnostics_severity(severity, cx);
        self.scrollbar_marker_state.dirty = true;
        if severity == DiagnosticSeverity::Off {
            self.dismiss_diagnostics(cx);
        }
        self.refresh_inline_diagnostics(false, window, cx);
        cx.notify();
    }

    pub fn feather_highlight_limit(&self) -> Option<DiagnosticSeverity> {
        self.feather_highlight_limit
    }

    pub(crate) fn feather_shown_severity(&self, cx: &App) -> DiagnosticSeverity {
        self.feather_highlight_limit.unwrap_or_else(|| {
            EditorSettings::get_global(cx)
                .diagnostics_max_severity
                .unwrap_or(DiagnosticSeverity::Hint)
        })
    }

    /// Whether a drag selects a rectangle, without a key held.
    pub fn feather_column_mode(&self) -> bool {
        self.feather_column_mode
    }

    pub fn set_feather_column_mode(&mut self, column_mode: bool, cx: &mut Context<Self>) {
        self.feather_column_mode = column_mode;
        cx.notify();
    }

    /// With the JetBrains keymap, Alt+Shift+click adds a caret, as in those IDEs. A column is
    /// selected with the middle button, or with Ctrl+Shift held.
    pub(crate) fn adds_caret_with_shift(modifiers: &Modifiers, cx: &App) -> bool {
        *BaseKeymap::get_global(cx) == BaseKeymap::JetBrains
            && modifiers.alt
            && modifiers.shift
            && modifiers.number_of_modifiers() == 2
    }

    /// What a press of the left button with these modifiers starts.
    pub(crate) fn feather_columnar_mode(
        &self,
        modifiers: &Modifiers,
        cx: &mut Context<Self>,
    ) -> Option<ColumnarMode> {
        if self.feather_column_mode && !modifiers.modified() {
            return Some(ColumnarMode::FromMouse);
        }
        if Self::adds_caret_with_shift(modifiers, cx) {
            return None;
        }
        Self::columnar_selection_mode(modifiers, cx)
    }

    /// Turns a drag with Alt into a rectangle. It starts as an ordinary press, so that Alt+click
    /// without a drag still adds a caret.
    pub(crate) fn feather_drag_rectangle(
        &mut self,
        modifiers: Modifiers,
        position: DisplayPoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !modifiers.alt
            || modifiers.shift
            || modifiers.control
            || modifiers.platform
            || self.columnar_selection_state.is_some()
        {
            return;
        }
        let Some(tail) = self
            .selections
            .pending_anchor()
            .map(|pending| pending.tail())
        else {
            return;
        };
        let display_snapshot = self.display_snapshot(cx);
        if tail.to_display_point(&display_snapshot) == position {
            return;
        }
        self.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
            selections.clear_disjoint();
            selections.set_pending_anchor_range(tail..tail, SelectMode::Character);
        });
        self.columnar_selection_state = Some(ColumnarSelectionState::FromMouse {
            selection_tail: tail,
            display_point: None,
        });
    }

    /// Applies an action of a language server that did not come from the menu of actions, such as
    /// a refactoring picked by name.
    pub fn feather_apply_code_action(
        &mut self,
        buffer: Entity<Buffer>,
        action: CodeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let Some(workspace) = self.workspace() else {
            return Task::ready(Err(anyhow::anyhow!("the editor is not in a window")));
        };
        if code_lens::try_handle_client_command(&action, self, &workspace, window, cx) {
            return Task::ready(Ok(()));
        }
        let Some(project) = self.project.clone() else {
            return Task::ready(Err(anyhow::anyhow!("the file is not in a project")));
        };
        let title = action.lsp_action.title().to_string();
        let applied = project.update(cx, |project, cx| {
            project.apply_code_action(buffer, action, true, cx)
        });
        let workspace = workspace.downgrade();
        cx.spawn_in(window, async move |editor, cx| {
            let transaction = applied
                .await
                .context("the language server could not apply the change")?;
            Self::open_project_transaction(&editor, workspace, transaction, title, cx).await
        })
    }

    /// Follows the pointer over the error stripe, for the tooltip. `None` when it is elsewhere.
    pub(crate) fn feather_stripe_moved(
        &mut self,
        pointer: Option<(Pixels, Pixels)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match pointer {
            Some((offset, row_height)) if self.buffer.read(cx).is_singleton() => {
                let snapshot = self.snapshot(window, cx);
                let problems = self.feather_stripe_problems(&snapshot, offset, row_height, cx);
                stripe_text(&problems)
            }
            _ => None,
        };
        if self.feather_stripe_tooltip != text {
            self.feather_stripe_tooltip = text;
            cx.notify();
        }
    }

    /// Goes to the problem whose mark is at `offset`, and says whether there is one.
    pub(crate) fn feather_stripe_clicked(
        &mut self,
        offset: Pixels,
        row_height: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.buffer.read(cx).is_singleton() {
            return false;
        }
        let snapshot = self.snapshot(window, cx);
        let Some(problem) = self
            .feather_stripe_problems(&snapshot, offset, row_height, cx)
            .into_iter()
            .next()
        else {
            return false;
        };
        let position = problem.position;
        self.unfold_ranges(&[position..position], false, false, cx);
        self.change_selections(
            SelectionEffects::scroll(Autoscroll::center()),
            window,
            cx,
            |selections| selections.select_ranges([position..position]),
        );
        window.focus(&self.focus_handle, cx);
        true
    }

    /// The problems whose marks on the error stripe are at `offset` from its top, the worst first.
    pub(crate) fn feather_stripe_problems(
        &self,
        snapshot: &EditorSnapshot,
        offset: Pixels,
        row_height: Pixels,
        cx: &App,
    ) -> Vec<StripeProblem> {
        // The same filter as the marks: the setting, and the level chosen for the file.
        let shown = match EditorSettings::get_global(cx).scrollbar.diagnostics {
            ScrollbarDiagnostics::None => return Vec::new(),
            ScrollbarDiagnostics::Error => lsp::DiagnosticSeverity::ERROR,
            ScrollbarDiagnostics::Warning => lsp::DiagnosticSeverity::WARNING,
            ScrollbarDiagnostics::Information => lsp::DiagnosticSeverity::INFORMATION,
            ScrollbarDiagnostics::All => lsp::DiagnosticSeverity::HINT,
        };
        let limit = match self.feather_highlight_limit {
            Some(limit) => match limit.into_lsp() {
                Some(limit) => shown.min(limit),
                None => return Vec::new(),
            },
            None => shown,
        };
        let offset = f32::from(offset);
        let row_height = f32::from(row_height);
        let mark_height = row_height.max(STRIPE_MARK_MINIMUM_HEIGHT);
        let buffer = snapshot.buffer_snapshot();
        let mut hits = buffer
            .diagnostics_in_range::<Point>(Point::zero()..buffer.max_point())
            .filter(|entry| entry.diagnostic.severity <= limit)
            .filter(|entry| {
                let start = entry.range.start.to_display_point(snapshot).row();
                let end = entry.range.end.to_display_point(snapshot).row();
                let top = start.as_f64() as f32 * row_height;
                let bottom = end.as_f64() as f32 * row_height + mark_height;
                offset >= top - STRIPE_MARK_REACH && offset <= bottom + STRIPE_MARK_REACH
            })
            .map(|entry| {
                let message = entry.diagnostic.message.as_str();
                let message = message.lines().next().unwrap_or_default();
                (
                    entry.diagnostic.severity,
                    entry.range.start,
                    message.to_string(),
                )
            })
            .collect::<Vec<_>>();
        hits.sort_by_key(|(severity, position, _)| (*severity, position.row, position.column));
        hits.into_iter()
            .map(|(_, position, text)| StripeProblem {
                position,
                text: text.into(),
            })
            .collect()
    }

    fn feather_go_to_source(
        &mut self,
        anchor: Anchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = anchor.to_point(&self.buffer.read(cx).snapshot(cx));
        window.focus(&self.focus_handle, cx);
        self.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([position..position])
        });
        self.go_to_definition(&GoToDefinition::default(), window, cx)
            .detach_and_log_err(cx);
    }
}

/// One line per problem, as many as a tooltip can hold.
fn stripe_text(problems: &[StripeProblem]) -> Option<SharedString> {
    let mut lines = problems
        .iter()
        .take(STRIPE_TOOLTIP_PROBLEMS)
        .map(|problem| problem.text.to_string())
        .collect::<Vec<_>>();
    if lines.is_empty() {
        return None;
    }
    let more = problems.len().saturating_sub(STRIPE_TOOLTIP_PROBLEMS);
    if more > 0 {
        lines.push(format!("and {more} more"));
    }
    Some(lines.join("\n").into())
}

/// The documentation font size of the popup, applied to its text and its code.
pub(crate) fn apply_documentation_font_size(style: &mut MarkdownStyle, cx: &App) {
    if let Some(size) = cx.try_global::<DocumentationFontSize>() {
        // The size is kept without the zoom of the window, so that it follows a later zoom.
        let size = size.0 * theme_settings::ThemeSettings::get_global(cx).ide_zoom();
        style.base_text_style.font_size = size.into();
        style.code_block.text.font_size = Some(size.into());
    }
}

/// The first web address in a documentation text.
pub(crate) fn first_web_link(source: &str) -> Option<&str> {
    let start = ["https://", "http://"]
        .iter()
        .filter_map(|scheme| source.find(scheme))
        .min()?;
    let rest = source.get(start..)?;
    let end = rest
        .find(|character: char| {
            character.is_whitespace() || matches!(character, ')' | ']' | '>' | '"' | '\'' | '`')
        })
        .unwrap_or(rest.len());
    rest.get(..end)
        .map(|link| link.trim_end_matches(['.', ',', ';']))
}

/// Adds the text a popup shows to what "Back" can return to.
pub(crate) fn remember_documentation(
    history: &mut Vec<Entity<Markdown>>,
    shown: Entity<Markdown>,
    cx: &App,
) {
    let source = shown.read(cx).source().to_string();
    history.retain(|markdown| markdown.read(cx).source().as_str() != source.as_str());
    history.push(shown);
    if history.len() > DOCUMENTATION_HISTORY {
        history.remove(0);
    }
}

fn change_font_size(step: f32, cx: &mut App) {
    let current = cx
        .try_global::<DocumentationFontSize>()
        .map(|size| f32::from(size.0))
        .unwrap_or_else(|| {
            f32::from(theme_settings::ThemeSettings::get_global(cx).unzoomed_ui_font_size(cx))
        });
    let (smallest, largest) = DOCUMENTATION_FONT_SIZES;
    cx.set_global(DocumentationFontSize(gpui::px(
        (current + step).clamp(smallest, largest),
    )));
    cx.refresh_windows();
}

/// The buttons under the documentation popup, when the application has asked for them.
pub(crate) fn documentation_toolbar(
    markdown: Entity<Markdown>,
    history: &[Entity<Markdown>],
    anchor: Option<Anchor>,
    editor: WeakEntity<Editor>,
    cx: &App,
) -> Option<AnyElement> {
    let documentation = *cx.try_global::<FeatherDocumentation>()?;
    let source = markdown.read(cx).source().to_string();
    let position = history
        .iter()
        .position(|earlier| earlier.read(cx).source().as_str() == source.as_str());
    let previous = position
        .and_then(|position| position.checked_sub(1))
        .and_then(|position| history.get(position))
        .cloned();
    let link = first_web_link(&source).map(|link| SharedString::from(link.to_string()));
    let button = |id: &'static str, icon: IconName, label: &'static str| {
        IconButton::new(id, icon)
            .icon_size(IconSize::Small)
            .aria_label(label)
            .tooltip(Tooltip::text(label))
    };
    let text_button = |id: &'static str, text: &'static str, label: &'static str| {
        Button::new(id, text)
            .size(ButtonSize::Compact)
            .label_size(LabelSize::Small)
            .aria_label(label)
            .tooltip(Tooltip::text(label))
    };
    Some(
        h_flex()
            .id("documentation_toolbar")
            .debug_selector(|| "documentation_toolbar".into())
            .w_full()
            .px_1()
            .py_0p5()
            .gap_0p5()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                button("documentation_back", IconName::ArrowLeft, "Back")
                    .disabled(previous.is_none())
                    .on_click({
                        let editor = editor.clone();
                        move |_: &ClickEvent, _, cx| {
                            let Some(previous) = previous.clone() else {
                                return;
                            };
                            editor
                                .update(cx, |editor, cx| {
                                    if let Some(popover) =
                                        editor.hover_state.info_popovers.first_mut()
                                    {
                                        popover.parsed_content = Some(previous);
                                        cx.notify();
                                    }
                                })
                                .ok();
                        }
                    }),
            )
            .when_some(anchor, |this, anchor| {
                this.child(
                    button(
                        "documentation_source",
                        IconName::ArrowUpRight,
                        "Jump to Source",
                    )
                    .on_click({
                        let editor = editor.clone();
                        move |_: &ClickEvent, window, cx| {
                            editor
                                .update(cx, |editor, cx| {
                                    editor.feather_go_to_source(anchor, window, cx)
                                })
                                .ok();
                        }
                    }),
                )
            })
            .when_some(link, |this, link| {
                this.child(
                    button("documentation_link", IconName::Public, "Open in Browser")
                        .on_click(move |_: &ClickEvent, _, cx| cx.open_url(&link)),
                )
            })
            .child(div().flex_1())
            .child(
                text_button("documentation_smaller", "A-", "Decrease Font Size")
                    .on_click(|_: &ClickEvent, _, cx| change_font_size(-1., cx)),
            )
            .child(
                text_button("documentation_larger", "A+", "Increase Font Size")
                    .on_click(|_: &ClickEvent, _, cx| change_font_size(1., cx)),
            )
            .child(
                button(
                    "documentation_keep",
                    IconName::Pin,
                    "Open in Documentation Tab",
                )
                .on_click(move |_: &ClickEvent, window, cx| {
                    let markdown = markdown.clone();
                    editor
                        .update(cx, |editor, cx| {
                            (documentation.keep)(markdown, editor, window, cx);
                            crate::hover_popover::hide_hover(editor, cx);
                        })
                        .ok();
                }),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::first_web_link;

    #[test]
    fn test_the_first_web_address_of_a_documentation_text() {
        assert_eq!(
            first_web_link("See [the guide](https://example.com/guide). Or http://second"),
            Some("https://example.com/guide")
        );
        assert_eq!(
            first_web_link("Read <http://example.com/a>, then stop."),
            Some("http://example.com/a")
        );
        assert_eq!(first_web_link("file:///tmp/a has no web address"), None);
    }
}
