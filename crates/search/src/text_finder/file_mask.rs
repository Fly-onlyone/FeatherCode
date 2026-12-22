// Feather: the "Find in Files" header (title, match count, file mask) lives here so that the
// patches to the upstream text finder files stay small.
use std::sync::Arc;

use db::kvp::KeyValueStore;
use editor::Editor;
use gpui::{Action as _, App, Context, Entity, Focusable as _};
use picker::{ErasedEditor, Picker, PickerDelegate as _, ToggleMultiSelect};
use ui::{Divider, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::WorkspaceId;

use super::{ToProjectSearch, delegate::Delegate};

const FILE_MASK_NAMESPACE: &str = "text_finder_file_mask";

pub(super) fn new_editor(
    initial_mask: String,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = Editor::single_line(window, cx);
        editor.set_placeholder_text("*.rs, *.toml", window, cx);
        editor.set_text(initial_mask, window, cx);
        editor
    })
}

// Feather: the mask is kept in the key-value store, because a new column in the upstream
// `TextFinderDb` table would collide with the migrations that upstream adds later.
pub(super) fn load(workspace_id: Option<WorkspaceId>, cx: &App) -> String {
    let Some(workspace_id) = workspace_id else {
        return String::new();
    };
    KeyValueStore::global(cx)
        .scoped(FILE_MASK_NAMESPACE)
        .read(&i64::from(workspace_id).to_string())
        .log_err()
        .flatten()
        .unwrap_or_default()
}

pub(super) fn store(workspace_id: Option<WorkspaceId>, file_mask: String, cx: &App) {
    let Some(workspace_id) = workspace_id else {
        return;
    };
    let store = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        store
            .scoped(FILE_MASK_NAMESPACE)
            .write(i64::from(workspace_id).to_string(), file_mask)
            .await
    });
}

pub(super) fn mask_edited(
    picker: &mut Picker<Delegate>,
    window: &mut Window,
    cx: &mut Context<Picker<Delegate>>,
) {
    picker.delegate.update_file_mask_error(cx);
    // An invalid mask keeps the results on screen next to its error. An empty query has
    // nothing to restart, and would drop the results imported from a project search.
    if picker.delegate.file_mask_error.is_none() && !picker.query(cx).is_empty() {
        picker.refresh(window, cx);
    }
    cx.notify();
}

impl Delegate {
    pub(super) fn file_mask_text(&self, cx: &App) -> Option<String> {
        self.file_mask
            .as_ref()
            .map(|file_mask| file_mask.read(cx).text(cx))
    }

    pub(super) fn update_file_mask_error(&mut self, cx: &App) {
        self.file_mask_error = self.file_mask_text(cx).and_then(|text| {
            self.project_search_view
                .read(cx)
                .parse_path_matches(text, cx)
                .err()
                .map(|error| SharedString::from(error.to_string()))
        });
    }

    pub(super) fn is_file_mask_focused(&self, window: &Window, cx: &App) -> bool {
        self.file_mask
            .as_ref()
            .is_some_and(|file_mask| file_mask.focus_handle(cx).is_focused(window))
    }

    fn match_summary(&self) -> Option<String> {
        if self.active_query.is_none() && self.matches.is_empty() {
            return None;
        }
        let match_count = self.matches.len();
        let file_count = self.unique_files.len();
        let capped = if self.limit_reached { "+" } else { "" };
        let match_noun = if match_count == 1 && !self.limit_reached {
            "match"
        } else {
            "matches"
        };
        let file_noun = if file_count == 1 { "file" } else { "files" };
        Some(format!(
            "{match_count}{capped} {match_noun} in {file_count} {file_noun}"
        ))
    }

    pub(super) fn render_search_bar(
        &self,
        query_editor: &Arc<dyn ErasedEditor>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Div {
        let open_focus_handle = self.focus_handle.clone();
        let multi_select_focus_handle = self.focus_handle.clone();

        let header = h_flex()
            .h_9()
            .px_2p5()
            .gap_2()
            .flex_none()
            .overflow_hidden()
            .child(Label::new("Find in Files"))
            .children(self.match_summary().map(|summary| {
                Label::new(summary)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }))
            .child(div().flex_1())
            .children(self.file_mask.clone().map(|file_mask| {
                h_flex()
                    .gap_1p5()
                    .child(
                        Label::new("File mask")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .w_48()
                            .px_1()
                            .border_1()
                            .rounded_sm()
                            .border_color(if self.file_mask_error.is_some() {
                                Color::Error.color(cx)
                            } else {
                                cx.theme().colors().border
                            })
                            .child(file_mask),
                    )
            }))
            .child(
                IconButton::new("text-finder-open-as-tab", IconName::ArrowUpRight)
                    .icon_size(IconSize::Small)
                    .tooltip(move |_window, cx| {
                        Tooltip::for_action_in(
                            "Open as Tab",
                            &ToProjectSearch,
                            &open_focus_handle,
                            cx,
                        )
                    })
                    .on_click(|_, window, cx| {
                        window.dispatch_action(ToProjectSearch.boxed_clone(), cx);
                    }),
            );

        let query_row = h_flex()
            .h_9()
            .px_2p5()
            .flex_none()
            .overflow_hidden()
            .child(div().flex_1().child(query_editor.render(window, cx)))
            .children(self.searchbar_trailer(window, cx))
            // The picker's own multi-select toggle is private to it.
            .child(
                IconButton::new("text-finder-multi-select-toggle", IconName::FileMultiple)
                    .icon_size(IconSize::Small)
                    .toggle_state(!self.selected_matches.is_empty())
                    .tooltip(move |_window, cx| {
                        Tooltip::for_action_in(
                            "Toggle Multi Select",
                            &ToggleMultiSelect,
                            &multi_select_focus_handle,
                            cx,
                        )
                    })
                    .on_click(|_, window, cx| {
                        window.dispatch_action(ToggleMultiSelect.boxed_clone(), cx);
                    }),
            );

        v_flex()
            .child(header)
            .children(self.file_mask_error.clone().map(|error| {
                div()
                    .px_2p5()
                    .pb_1()
                    .child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            }))
            .child(Divider::horizontal())
            .child(query_row)
            .child(Divider::horizontal())
    }
}
