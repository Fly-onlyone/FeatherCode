// Feather: the "Find in Files" header (title, match count, file mask) lives here so that the
// patches to the upstream text finder files stay small.
use std::sync::Arc;

use db::kvp::KeyValueStore;
use editor::Editor;
use gpui::{Action as _, App, Context, DismissEvent, Entity, Focusable as _};
use picker::{ErasedEditor, Picker, PickerDelegate as _, ToggleMultiSelect};
use project::search::SearchQuery;
use ui::{ContextMenu, Divider, PopoverMenu, PopoverMenuHandle, TintColor, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::WorkspaceId;

use super::{
    FindRequest, FindWindow, FocusNextField, ReplaceAllInFiles, ResultFilter, Scope,
    ScopeChangedFiles, ScopeContext, ScopeDirectory, ScopeKind, ScopeModule, ScopeOpenFiles,
    ScopeProject, ShowFilters, ShowHistory, TextContext, TextFinder, ToProjectSearch,
    delegate::Delegate,
};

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

/// What Feather adds to the state of the popup.
#[derive(Default)]
pub(crate) struct FindState {
    pub scope: ScopeKind,
    pub scope_context: ScopeContext,
    pub directory: Option<Entity<Editor>>,
    pub context: TextContext,
    /// Whether this is Replace in Files.
    pub replace: bool,
    pub replacement: Option<Entity<Editor>>,
    pub history: Vec<String>,
    pub history_menu: PopoverMenuHandle<ContextMenu>,
    pub filter_menu: PopoverMenuHandle<ContextMenu>,
    /// Belongs to the query that was built last.
    pub filter: ResultFilter,
    /// Whether the scope of that query holds no file.
    pub scope_is_empty: bool,
}

pub(super) fn new_field(
    text: String,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = Editor::single_line(window, cx);
        editor.set_placeholder_text(placeholder, window, cx);
        editor.set_text(text, window, cx);
        editor
    })
}

pub(super) fn directory_edited(
    picker: &mut Picker<Delegate>,
    window: &mut Window,
    cx: &mut Context<Picker<Delegate>>,
) {
    if picker.delegate.feather.scope == ScopeKind::Directory && !picker.query(cx).is_empty() {
        picker.refresh(window, cx);
    }
    cx.notify();
}

fn set_scope(
    picker: &mut Picker<Delegate>,
    scope: ScopeKind,
    window: &mut Window,
    cx: &mut Context<Picker<Delegate>>,
) {
    if scope == ScopeKind::Module && picker.delegate.feather.scope_context.module.is_none() {
        return;
    }
    picker.delegate.feather.scope = scope;
    if scope == ScopeKind::Directory
        && let Some(directory) = &picker.delegate.feather.directory
    {
        let focus_handle = directory.focus_handle(cx);
        window.focus(&focus_handle, cx);
    } else {
        let focus_handle = picker.focus_handle(cx);
        window.focus(&focus_handle, cx);
    }
    picker.refresh(window, cx);
    cx.notify();
}

fn set_context(
    picker: &mut Picker<Delegate>,
    context: TextContext,
    window: &mut Window,
    cx: &mut Context<Picker<Delegate>>,
) {
    picker.delegate.feather.context = context;
    picker.refresh(window, cx);
    cx.notify();
}

impl TextFinder {
    pub(super) fn show_replacement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.update(cx, |picker, cx| {
            if picker.delegate.feather.replace {
                return;
            }
            picker.delegate.feather.replace = true;
            picker.delegate.feather.replacement =
                Some(new_field(String::new(), "Replace with", window, cx));
            cx.notify();
        });
        cx.notify();
    }

    /// The keys of the popup's own parts.
    pub(super) fn feather_actions(element: Div, cx: &mut Context<Self>) -> Div {
        fn scope_action(
            scope: ScopeKind,
            this: &mut TextFinder,
            window: &mut Window,
            cx: &mut Context<TextFinder>,
        ) {
            this.picker.update(cx, |picker, cx| {
                set_scope(picker, scope, window, cx);
            });
        }

        element
            .on_action(cx.listener(|this, _: &ScopeProject, window, cx| {
                scope_action(ScopeKind::Project, this, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ScopeModule, window, cx| {
                scope_action(ScopeKind::Module, this, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ScopeDirectory, window, cx| {
                scope_action(ScopeKind::Directory, this, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ScopeOpenFiles, window, cx| {
                scope_action(ScopeKind::OpenFiles, this, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ScopeChangedFiles, window, cx| {
                scope_action(ScopeKind::ChangedFiles, this, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowHistory, window, cx| {
                let handle = this.picker.read(cx).delegate.feather.history_menu.clone();
                handle.show(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowFilters, window, cx| {
                let handle = this.picker.read(cx).delegate.feather.filter_menu.clone();
                handle.show(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ReplaceAllInFiles, window, cx| {
                this.picker.update(cx, |picker, cx| {
                    if picker.delegate.feather.replace {
                        picker.delegate.open_in_find_window(true, window, cx);
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &FocusNextField, window, cx| {
                let picker = this.picker.read(cx);
                let feather = &picker.delegate.feather;
                let mut fields = vec![picker.focus_handle(cx)];
                fields.extend(
                    feather
                        .replacement
                        .iter()
                        .map(|replacement| replacement.focus_handle(cx)),
                );
                if feather.scope == ScopeKind::Directory {
                    fields.extend(
                        feather
                            .directory
                            .iter()
                            .map(|directory| directory.focus_handle(cx)),
                    );
                }
                fields.extend(
                    picker
                        .delegate
                        .file_mask
                        .iter()
                        .map(|file_mask| file_mask.focus_handle(cx)),
                );
                let current = fields
                    .iter()
                    .position(|field| field.is_focused(window))
                    .unwrap_or(0);
                if let Some(next) = fields.get((current + 1) % fields.len()) {
                    window.focus(next, cx);
                }
            }))
    }
}

impl Delegate {
    /// Whether a project search tab could not show the same search.
    pub(super) fn is_narrowed(&self) -> bool {
        self.feather.scope != ScopeKind::Project || self.feather.context != TextContext::Anywhere
    }

    pub(super) fn has_open_field_or_menu(&self, window: &Window, cx: &App) -> bool {
        self.feather.history_menu.is_deployed()
            || self.feather.filter_menu.is_deployed()
            || [&self.feather.directory, &self.feather.replacement]
                .into_iter()
                .flatten()
                .any(|field| field.focus_handle(cx).is_focused(window))
    }

    fn find_request(&self, text: String, replace_all: bool, cx: &App) -> FindRequest {
        let view = self.project_search_view.read(cx);
        let scope = match self.feather.scope {
            ScopeKind::Project => Scope::Project,
            ScopeKind::Module => self
                .feather
                .scope_context
                .module
                .as_ref()
                .map_or(Scope::Project, |(module, _)| Scope::Module(module.clone())),
            ScopeKind::Directory => Scope::Directory(
                self.feather
                    .directory
                    .as_ref()
                    .map(|directory| directory.read(cx).text(cx))
                    .unwrap_or_default(),
            ),
            ScopeKind::OpenFiles => Scope::OpenFiles,
            ScopeKind::ChangedFiles => Scope::ChangedFiles,
        };
        FindRequest {
            text,
            options: self.search_options,
            file_mask: self
                .file_mask_text(cx)
                .unwrap_or_else(|| view.include_text(cx)),
            exclude: view.file_path_filters(cx).1,
            scope,
            context: self.feather.context,
            replacement: self
                .feather
                .replacement
                .as_ref()
                .map(|replacement| replacement.read(cx).text(cx)),
            replace_all,
        }
    }

    pub(super) fn prepare_feather_search(
        &mut self,
        query: &str,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<SearchQuery> {
        let mut request = self.find_request(query.to_string(), false, cx);
        // The popup only searches. Replacing is done in the Find tool window.
        request.replacement = None;
        let prepared = request
            .prepare(
                self.project(cx),
                &self.feather.scope_context.open_buffers,
                cx,
            )
            .log_err()?;
        self.feather.scope_is_empty = prepared.is_none();
        let prepared = prepared?;
        self.feather.filter = prepared.filter;
        Some(prepared.query)
    }

    pub(super) fn open_in_find_window(
        &mut self,
        replace_all: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let Some(find_window) = cx.try_global::<FindWindow>().copied() else {
            return;
        };
        let Some(text) = self
            .query_editor
            .as_ref()
            .map(|query_editor| query_editor.read(cx).text(cx))
            .filter(|text| !text.is_empty())
        else {
            return;
        };
        // An invalid mask runs no search, and the header says why.
        if self.file_mask_error.is_some() {
            return;
        }
        let request = self.find_request(text, replace_all, cx);
        let Some(workspace) = self.project_search_view.read(cx).workspace.upgrade() else {
            return;
        };
        cx.emit(DismissEvent);
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                (find_window.0)(request, workspace, window, cx);
            });
        });
    }

    fn render_scope_row(&self, cx: &mut Context<Picker<Self>>) -> Div {
        let scopes = [
            (ScopeKind::Project, &ScopeProject as &dyn gpui::Action),
            (ScopeKind::Module, &ScopeModule),
            (ScopeKind::Directory, &ScopeDirectory),
            (ScopeKind::OpenFiles, &ScopeOpenFiles),
            (ScopeKind::ChangedFiles, &ScopeChangedFiles),
        ];
        let module = self.feather.scope_context.module.as_ref();
        let buttons = scopes
            .into_iter()
            .filter(|(scope, _)| *scope != ScopeKind::Module || module.is_some())
            .enumerate()
            .map(|(index, (scope, action))| {
                let label: SharedString = match module {
                    Some((_, name)) if scope == ScopeKind::Module => {
                        format!("Module '{name}'").into()
                    }
                    _ => scope.label().into(),
                };
                let focus_handle = self.focus_handle.clone();
                let action = action.boxed_clone();
                Button::new(("text-finder-scope", index), label)
                    .label_size(LabelSize::Small)
                    .toggle_state(self.feather.scope == scope)
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .tooltip(move |_window, cx| {
                        Tooltip::for_action_in(scope.label(), &*action, &focus_handle, cx)
                    })
                    .on_click(cx.listener(move |picker, _, window, cx| {
                        set_scope(picker, scope, window, cx);
                    }))
            })
            .collect::<Vec<_>>();

        let context = self.feather.context;
        let picker = cx.weak_entity();
        let filter = PopoverMenu::new("text-finder-filter")
            .with_handle(self.feather.filter_menu.clone())
            .trigger(
                Button::new("text-finder-filter-button", context.label())
                    .label_size(LabelSize::Small)
                    .start_icon(Icon::new(IconName::Filter).size(IconSize::Small))
                    .toggle_state(context != TextContext::Anywhere),
            )
            .menu(move |window, cx| {
                let picker = picker.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for choice in TextContext::ALL {
                        let picker = picker.clone();
                        menu = menu.toggleable_entry(
                            choice.label(),
                            choice == context,
                            IconPosition::End,
                            None,
                            move |window, cx| {
                                picker
                                    .update(cx, |picker, cx| {
                                        set_context(picker, choice, window, cx);
                                    })
                                    .log_err();
                            },
                        );
                    }
                    menu
                }))
            });

        h_flex()
            .px_2p5()
            .py_1()
            .gap_1()
            .flex_none()
            .flex_wrap()
            .children(buttons)
            .when(self.feather.scope == ScopeKind::Directory, |this| {
                this.children(self.feather.directory.clone().map(|directory| {
                    div()
                        .flex_1()
                        .min_w_32()
                        .px_1()
                        .border_1()
                        .rounded_sm()
                        .border_color(cx.theme().colors().border)
                        .child(directory)
                }))
            })
            .child(div().flex_1())
            .child(filter)
    }

    fn render_replacement_row(&self) -> Option<Div> {
        let replacement = self.feather.replacement.clone()?;
        let focus_handle = self.focus_handle.clone();
        Some(
            h_flex()
                .h_9()
                .px_2p5()
                .gap_2()
                .flex_none()
                .overflow_hidden()
                .child(div().flex_1().child(replacement))
                .child(
                    Button::new("text-finder-replace-all", "Replace All")
                        .label_size(LabelSize::Small)
                        .tooltip(move |_window, cx| {
                            Tooltip::for_action_in(
                                "Replace All",
                                &ReplaceAllInFiles,
                                &focus_handle,
                                cx,
                            )
                        })
                        .on_click(|_, window, cx| {
                            window.dispatch_action(ReplaceAllInFiles.boxed_clone(), cx);
                        }),
                ),
        )
    }

    fn render_history_button(&self, cx: &mut Context<Picker<Self>>) -> impl IntoElement {
        let history = self.feather.history.clone();
        let picker = cx.weak_entity();
        PopoverMenu::new("text-finder-history")
            .with_handle(self.feather.history_menu.clone())
            .trigger(
                IconButton::new("text-finder-history-button", IconName::HistoryRerun)
                    .icon_size(IconSize::Small)
                    .disabled(history.is_empty()),
            )
            .menu(move |window, cx| {
                if history.is_empty() {
                    return None;
                }
                let history = history.clone();
                let picker = picker.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for query in history {
                        let picker = picker.clone();
                        menu = menu.entry(query.clone(), None, move |window, cx| {
                            picker
                                .update(cx, |picker, cx| picker.set_query(&query, window, cx))
                                .log_err();
                        });
                    }
                    menu
                }))
            })
    }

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

        let title = if self.feather.replace {
            "Replace in Files"
        } else {
            "Find in Files"
        };
        let find_window_focus_handle = self.focus_handle.clone();
        // Feather: the row wraps in a small window or at a large zoom. The mask and the buttons
        // move below the title, and the buttons below the mask.
        let mask = self.file_mask.clone().map(|file_mask| {
            h_flex()
                .debug_selector(|| "text-finder-mask".into())
                .min_w_0()
                .gap_1p5()
                .child(
                    div().flex_none().child(
                        Label::new("File mask")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
                .child(
                    div()
                        .debug_selector(|| "text-finder-mask-field".into())
                        .w_48()
                        .min_w(rems(6.))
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
        });
        let buttons = h_flex()
            .debug_selector(|| "text-finder-find-window".into())
            .flex_none()
            .gap_2()
            .child(
                Button::new("text-finder-open-in-find-window", "Open in Find Window")
                    .label_size(LabelSize::Small)
                    .tooltip(move |_window, cx| {
                        Tooltip::for_action_in(
                            "Open in Find Window",
                            &menu::SecondaryConfirm,
                            &find_window_focus_handle,
                            cx,
                        )
                    })
                    .on_click(cx.listener(|picker, _, window, cx| {
                        picker.delegate.open_in_find_window(false, window, cx);
                    })),
            )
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
        let header = h_flex()
            .debug_selector(|| "text-finder-title-row".into())
            .min_h_9()
            .px_2p5()
            .py_0p5()
            .gap_x_2()
            .gap_y_1()
            .flex_wrap()
            .flex_none()
            .overflow_hidden()
            .child(
                div()
                    .debug_selector(|| "text-finder-title".into())
                    .flex_none()
                    .child(Label::new(title)),
            )
            .children(self.match_summary().map(|summary| {
                div()
                    .debug_selector(|| "text-finder-summary".into())
                    .min_w_0()
                    .child(
                        Label::new(summary)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
            }))
            .child(
                h_flex()
                    .ml_auto()
                    .min_w_0()
                    .max_w_full()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .children(mask)
                    .child(buttons),
            );

        let query_row = h_flex()
            .h_9()
            .px_2p5()
            .flex_none()
            .overflow_hidden()
            .child(div().flex_1().child(query_editor.render(window, cx)))
            .child(self.render_history_button(cx))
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
            .child(self.render_scope_row(cx))
            .when(self.feather.scope_is_empty, |this| {
                this.child(
                    div().px_2p5().pb_1().child(
                        Label::new("No changed files")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
            })
            .child(Divider::horizontal())
            .child(query_row)
            .children(self.render_replacement_row())
            .child(Divider::horizontal())
    }
}
