//! The dialogs for a label and for deleted files, and the questions before history is deleted.

use std::{path::PathBuf, sync::Arc};

use editor::{
    Editor, EditorEvent,
    actions::{Backtab, Tab},
};
use file_icons::FileIcons;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PromptLevel, Render, ScrollHandle, SharedString, Subscription, Task, WeakEntity, Window,
};
use project::{Project, feather_local_history::is_available};
use ui::{Divider, KeyBinding, ListItem, ListItemSpacing, Metrics, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};
use zed_actions::{
    editor::{MoveDown, MoveUp},
    local_history::{DeleteAllHistory, DeleteProjectHistory, PutLabel, RecentlyDeleted},
};

use crate::{
    LocalHistory, format_time, project_folders, project_keys,
    revert::{self, FileRevert},
    show_notice,
    store::{DeletedFile, HistoryStore, Scope},
};

const LABEL_WIDTH_REMS: f32 = 28.;
const DELETED_WIDTH_REMS: f32 = 44.;
const LIST_MAX_HEIGHT_REMS: f32 = 24.;
/// The filter reaches the ones that are not shown.
const SHOWN_DELETED_FILES: usize = 200;

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &PutLabel, window, cx| {
        let project = workspace.project().clone();
        if !is_available(project.read(cx), cx) {
            show_notice("Labels are for projects on this computer.", cx);
            return;
        }
        workspace.toggle_modal(window, cx, |window, cx| {
            PutLabelDialog::new(project, window, cx)
        });
    });
    workspace.register_action(|workspace, _: &RecentlyDeleted, window, cx| {
        let project = workspace.project().clone();
        let history = LocalHistory::global(cx).filter(|_| is_available(project.read(cx), cx));
        let Some(history) = history else {
            show_notice(
                "Deleted files are kept for projects on this computer only.",
                cx,
            );
            return;
        };
        let store = history.read(cx).store.clone();
        let workspace_handle = workspace.weak_handle();
        workspace.toggle_modal(window, cx, |window, cx| {
            RecentlyDeletedDialog::new(project, store, workspace_handle, window, cx)
        });
    });
    workspace.register_action(|workspace, _: &DeleteProjectHistory, window, cx| {
        let project = workspace.project().clone();
        let folders = project_folders(&project, cx);
        if folders.is_empty() || !is_available(project.read(cx), cx) {
            show_notice(
                "Open the project whose local history you want to delete.",
                cx,
            );
            return;
        }
        let names = folders
            .iter()
            .map(|folder| folder.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        delete_after_question(
            "Delete the local history of this project?",
            &format!("All versions, labels and deleted files of these folders are lost:\n{names}"),
            Some(project),
            window,
            cx,
        );
    });
    workspace.register_action(|_, _: &DeleteAllHistory, window, cx| {
        delete_after_question(
            "Delete the local history of all projects?",
            "All versions, labels and deleted files on this computer are lost.",
            None,
            window,
            cx,
        );
    });
}

fn delete_after_question(
    question: &str,
    detail: &str,
    project: Option<Entity<Project>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let answer = window.prompt(
        PromptLevel::Warning,
        question,
        Some(detail),
        &["Delete", "Cancel"],
        cx,
    );
    cx.spawn_in(window, async move |_, cx| {
        if answer.await != Ok(0) {
            return;
        }
        let Some(deletion) = cx
            .update(|_, cx| {
                let history = LocalHistory::global(cx)?;
                Some(history.update(cx, |history, cx| history.delete(project.as_ref(), cx)))
            })
            .log_err()
            .flatten()
        else {
            return;
        };
        let message = match deletion.await {
            Ok(()) => "The local history is deleted.".to_string(),
            Err(error) => format!("The local history could not be deleted: {error:#}"),
        };
        cx.update(|_, cx| show_notice(message, cx)).log_err();
    })
    .detach();
}

pub(crate) struct PutLabelDialog {
    project: Entity<Project>,
    editor: Entity<Editor>,
}

impl PutLabelDialog {
    fn new(project: Entity<Project>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Label name", window, cx);
            editor
        });
        Self { project, editor }
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text(cx).trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Some(history) = LocalHistory::global(cx) {
            let result =
                history.update(cx, |history, cx| history.put_label(&self.project, text, cx));
            if let Err(error) = result {
                show_notice(format!("{error:#}"), cx);
            }
        }
        cx.emit(DismissEvent);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl ModalView for PutLabelDialog {}

impl EventEmitter<DismissEvent> for PutLabelDialog {}

impl Focusable for PutLabelDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for PutLabelDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let focus_handle = self.editor.focus_handle(cx);
        v_flex()
            .key_context("LocalHistoryLabel")
            .w(rems(LABEL_WIDTH_REMS))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .elevation_3(cx)
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                // Enter on a button presses that button and nothing else.
                if this.editor.focus_handle(cx).is_focused(window) {
                    this.confirm(&menu::Confirm, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            // Captured, as the field would otherwise take Tab for indentation.
            .capture_action(cx.listener(|_, _: &Tab, window, cx| {
                cx.stop_propagation();
                window.focus_next(cx);
            }))
            .capture_action(cx.listener(|_, _: &Backtab, window, cx| {
                cx.stop_propagation();
                window.focus_prev(cx);
            }))
            .child(Headline::new("Put Label").size(HeadlineSize::Small))
            .child(
                ui::field_shape(h_flex(), focus_handle.is_focused(window), cx)
                    // An editor is no tab stop by itself.
                    .track_focus(&focus_handle.tab_index(0).tab_stop(true))
                    .w_full()
                    .min_h(metrics.control_height.rems())
                    .px(metrics.control_inset.rems())
                    .child(self.editor.clone()),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("local-history-label-cancel", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel(&menu::Cancel, window, cx)
                            })),
                    )
                    .child(
                        Button::new("local-history-label-put", "Put Label")
                            .for_dialog()
                            .tab_index(0isize)
                            .style(ButtonStyle::Filled)
                            .key_binding(KeyBinding::for_action(&menu::Confirm, cx))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&menu::Confirm, window, cx)
                            })),
                    ),
            )
    }
}

pub(crate) struct RecentlyDeletedDialog {
    project: Entity<Project>,
    store: Arc<HistoryStore>,
    workspace: WeakEntity<Workspace>,
    folders: Vec<PathBuf>,
    query_editor: Entity<Editor>,
    /// `None` while they are read.
    files: Option<Vec<DeletedFile>>,
    problem: Option<SharedString>,
    /// Positions in `files`.
    visible: Vec<usize>,
    selected: usize,
    scroll_handle: ScrollHandle,
    _load: Task<()>,
    _query_subscription: Subscription,
}

impl RecentlyDeletedDialog {
    pub(crate) fn new(
        project: Entity<Project>,
        store: Arc<HistoryStore>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search deleted files", window, cx);
            editor
        });
        let query_subscription = cx.subscribe(
            &query_editor,
            |this: &mut Self, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.filter(cx);
                }
            },
        );
        let folders = project_folders(&project, cx);
        let scope = Scope {
            keys: project_keys(&project, cx),
            is_file: false,
        };
        let load = cx.spawn({
            let store = store.clone();
            async move |this, cx| {
                let files = cx
                    .background_spawn(async move { store.deleted_files(&scope) })
                    .await;
                this.update(cx, |this, cx| {
                    match files {
                        Ok(files) => this.files = Some(files),
                        Err(error) => {
                            this.files = Some(Vec::new());
                            this.problem =
                                Some(format!("The local history cannot be read: {error:#}").into());
                        }
                    }
                    this.filter(cx);
                })
                .log_err();
            }
        });
        Self {
            project,
            store,
            workspace,
            folders,
            query_editor,
            files: None,
            problem: None,
            visible: Vec::new(),
            selected: 0,
            scroll_handle: ScrollHandle::new(),
            _load: load,
            _query_subscription: query_subscription,
        }
    }

    /// The path below the folder of the project.
    fn shown_path(&self, file: &DeletedFile) -> String {
        self.folders
            .iter()
            .find_map(|folder| file.path.strip_prefix(folder).ok())
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(&file.path)
            .display()
            .to_string()
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let query = self.query_editor.read(cx).text(cx).to_lowercase();
        self.visible = self
            .files
            .iter()
            .flatten()
            .enumerate()
            .filter(|(_, file)| self.shown_path(file).to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .take(SHOWN_DELETED_FILES)
            .collect();
        self.select(0, cx);
    }

    fn select(&mut self, position: usize, cx: &mut Context<Self>) {
        self.selected = position;
        self.scroll_handle.scroll_to_item(position);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.visible.len();
        if count > 0 {
            let step = if forward { 1 } else { count - 1 };
            self.select((self.selected + step) % count, cx);
        }
    }

    pub(crate) fn restore_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = self
            .visible
            .get(self.selected)
            .and_then(|index| self.files.as_ref()?.get(*index))
            .cloned();
        let Some(file) = file else {
            return;
        };
        restore(
            self.project.clone(),
            self.store.clone(),
            self.workspace.clone(),
            file,
            window,
            cx,
        );
        cx.emit(DismissEvent);
    }

    #[cfg(test)]
    pub(crate) fn shown_files(&self) -> Vec<PathBuf> {
        self.visible
            .iter()
            .filter_map(|index| self.files.as_ref()?.get(*index))
            .map(|file| file.path.clone())
            .collect()
    }
}

/// Brings the file back to its place. Asks when something is there now.
fn restore(
    project: Entity<Project>,
    store: Arc<HistoryStore>,
    workspace: WeakEntity<Workspace>,
    file: DeletedFile,
    window: &mut Window,
    cx: &mut App,
) {
    let fs = project.read(cx).fs().clone();
    window
        .spawn(cx, async move |cx| {
            let metadata = fs.metadata(&file.path).await;
            match metadata {
                Ok(None) => {}
                Ok(Some(metadata)) if metadata.is_dir => {
                    let message = format!(
                        "{} was not brought back: a folder with this name is there now.",
                        file.path.display()
                    );
                    cx.update(|_, cx| show_notice(message, cx)).log_err();
                    return;
                }
                Ok(Some(_)) => {
                    let Some(answer) = cx
                        .update(|window, cx| {
                            window.prompt(
                                PromptLevel::Warning,
                                &format!("Replace {}?", file.path.display()),
                                Some(
                                    "Another file with this name is there now. It is kept in the \
                                    local history before it is replaced.",
                                ),
                                &["Replace", "Cancel"],
                                cx,
                            )
                        })
                        .log_err()
                    else {
                        return;
                    };
                    if answer.await != Ok(0) {
                        return;
                    }
                }
                Err(error) => {
                    let message =
                        format!("{} was not brought back: {error:#}", file.path.display());
                    cx.update(|_, cx| show_notice(message, cx)).log_err();
                    return;
                }
            }

            let content = cx
                .background_spawn({
                    let content = file.content;
                    async move { store.content(content) }
                })
                .await;
            let problems = match content {
                Ok(content) => {
                    let files = vec![FileRevert {
                        path: file.path.clone(),
                        content: Some(content),
                    }];
                    let Ok(restored) = cx.update(|_, cx| {
                        let label = "Bring Back a Deleted File".to_string();
                        revert::revert(project.clone(), files, label, cx)
                    }) else {
                        return;
                    };
                    restored.await
                }
                Err(error) => vec![format!("{error:#}")],
            };
            if !problems.is_empty() {
                cx.update(|_, cx| show_notice(problems.join("\n"), cx))
                    .log_err();
                return;
            }
            let opened = workspace.update_in(cx, |workspace, window, cx| {
                let project_path = project.read(cx).find_project_path(&file.path, cx)?;
                Some(workspace.open_path(project_path, None, true, window, cx))
            });
            // A binary file has no editor, which is no problem of bringing it back.
            if let Some(opened) = opened.log_err().flatten() {
                opened.await.log_err();
            }
        })
        .detach();
}

impl ModalView for RecentlyDeletedDialog {}

impl EventEmitter<DismissEvent> for RecentlyDeletedDialog {}

impl Focusable for RecentlyDeletedDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query_editor.focus_handle(cx)
    }
}

impl Render for RecentlyDeletedDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty_text: SharedString = match (&self.problem, &self.files) {
            (Some(problem), _) => problem.clone(),
            (None, None) => "Reading the local history\u{2026}".into(),
            (None, Some(files)) if files.is_empty() => {
                "No file of the project was deleted recently.".into()
            }
            (None, Some(_)) => "No file has this name.".into(),
        };
        let mut rows = Vec::with_capacity(self.visible.len());
        for (position, index) in self.visible.iter().enumerate() {
            let Some(file) = self.files.as_ref().and_then(|files| files.get(*index)) else {
                continue;
            };
            let icon = FileIcons::get_icon(&file.path, cx)
                .map(Icon::from_path)
                .unwrap_or_else(|| Icon::new(IconName::File));
            rows.push(
                ListItem::new(("local-history-deleted-file", position))
                    .aria_label(self.shown_path(file))
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(position == self.selected)
                    .start_slot(icon.color(Color::Muted))
                    .child(Label::new(self.shown_path(file)).single_line().truncate())
                    .end_slot(
                        Label::new(format!(
                            "{}, {}",
                            util::size::format_file_size(file.size, false),
                            format_time(file.time)
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(position, cx);
                        this.restore_selected(window, cx);
                    })),
            );
        }
        let is_empty = rows.is_empty();

        v_flex()
            .key_context("LocalHistoryDeletedFiles")
            .w(rems(DELETED_WIDTH_REMS))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| {
                    this.restore_selected(window, cx)
                }),
            )
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.step(false, cx)))
            // A single-line editor passes these on, and keymaps bind the arrows to them.
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(false, cx)))
            .child(
                h_flex()
                    .h_9()
                    .px(Metrics::get(cx).header_inset.rems())
                    .child(div().flex_1().child(self.query_editor.clone())),
            )
            .child(Divider::horizontal())
            .child(
                v_flex()
                    .id("local-history-deleted-files")
                    .px(Metrics::get(cx).popup_inset.rems())
                    .py_1()
                    // Inside a small window, with room for the query over the list.
                    .max_h(
                        (window.rem_size() * LIST_MAX_HEIGHT_REMS)
                            .min(modal_room_height(window) - window.rem_size() * 3.),
                    )
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(rows)
                    .when(is_empty, |list| {
                        list.child(
                            div()
                                .px_2()
                                .py_1p5()
                                .child(Label::new(empty_text).color(Color::Muted)),
                        )
                    }),
            )
    }
}
