//! The usages at the caret, to go to one of them or to hand them to the Find tool window.

use std::sync::Arc;

use editor::{Editor, Usages};
use gpui::{
    Action as _, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Pixels,
    Point, SharedString, Subscription, Task, WeakEntity, Window,
};
use picker::{Picker, PickerDelegate};
use ui::{HighlightedLabel, ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

use crate::{counted, open_in_editor, results::Usage, show_usages, title_of, usages_of};

pub(crate) struct UsagesPopup {
    pub(crate) picker: Entity<Picker<UsagesDelegate>>,
    /// Below the caret of the editor that asked.
    position: Option<Point<Pixels>>,
    _subscription: Subscription,
}

impl UsagesPopup {
    pub(crate) fn open(
        usages: Usages,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let mut items = usages_of(
            workspace.project().read(cx),
            usages
                .locations
                .iter()
                .map(|location| (location.buffer.clone(), location.range.clone())),
            cx,
        );
        items.sort_by(|left, right| {
            (&left.directory, &left.file_name, left.offset).cmp(&(
                &right.directory,
                &right.file_name,
                right.offset,
            ))
        });
        let weak_workspace = workspace.weak_handle();
        let position = workspace
            .active_item(cx)
            .and_then(|item| item.act_as::<Editor>(cx))
            .and_then(|editor| {
                editor.update(cx, |editor, cx| {
                    editor.feather_caret_popup_position(window, cx)
                })
            });
        workspace.toggle_modal(window, cx, |window, cx| {
            let delegate = UsagesDelegate {
                title: title_of(usages.kind, &usages.target).into(),
                usages: Some(usages),
                matches: (0..items.len()).collect(),
                items,
                selected_index: 0,
                workspace: weak_workspace,
            };
            let picker = cx.new(|cx| {
                Picker::uniform_list(delegate, window, cx)
                    .initial_width(rems(48.))
                    .show_scrollbar(true)
            });
            let subscription = cx.subscribe(&picker, |_, _, _: &DismissEvent, cx| {
                cx.emit(DismissEvent);
            });
            Self {
                picker,
                position,
                _subscription: subscription,
            }
        });
    }
}

impl ModalView for UsagesPopup {
    fn anchor_position(&self) -> Option<Point<Pixels>> {
        self.position
    }
}

impl EventEmitter<DismissEvent> for UsagesPopup {}

impl Focusable for UsagesPopup {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for UsagesPopup {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("UsagesPopup")
            .child(self.picker.clone())
    }
}

pub(crate) struct UsagesDelegate {
    title: SharedString,
    /// Taken when they are handed on.
    usages: Option<Usages>,
    pub(crate) items: Vec<Usage>,
    matches: Vec<usize>,
    selected_index: usize,
    workspace: WeakEntity<Workspace>,
}

impl UsagesDelegate {
    fn selected(&self) -> Option<&Usage> {
        self.items.get(*self.matches.get(self.selected_index)?)
    }

    fn open_in_find_window(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(mut usages) = self.usages.take() else {
            return;
        };
        usages.at_caret = false;
        cx.emit(DismissEvent);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    show_usages(usages, workspace, window, cx);
                })
                .log_err();
        });
    }

    fn open_in_editor_tab(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(usages) = self.usages.take() else {
            return;
        };
        cx.emit(DismissEvent);
        let title = self.title.to_string();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    Editor::open_usages_in_editor(workspace, usages.locations, title, window, cx);
                })
                .log_err();
        });
    }
}

impl PickerDelegate for UsagesDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "usages popup"
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Filter usages…".into()
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected_index = index;
    }

    fn update_matches(
        &mut self,
        query: String,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.trim().to_lowercase();
        self.matches = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, usage)| {
                let texts: [&str; 3] = [&usage.text, &usage.file_name, &usage.directory];
                query.is_empty()
                    || texts
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect();
        self.selected_index = 0;
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if secondary {
            self.open_in_find_window(window, cx);
            return;
        }
        let Some(usage) = self.selected() else {
            return;
        };
        let (buffer, range) = (usage.buffer.clone(), usage.range.clone());
        cx.emit(DismissEvent);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    open_in_editor(workspace, buffer, &range, true, window, cx);
                })
                .log_err();
        });
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        cx.emit(DismissEvent);
    }

    fn render_header(
        &self,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<gpui::AnyElement> {
        Some(
            h_flex()
                .px_2p5()
                .py_1()
                .gap_2()
                .child(Label::new(self.title.clone()).single_line())
                .child(
                    Label::new(counted(self.items.len(), "usage", "usages"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
        )
    }

    fn render_footer(
        &self,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<gpui::AnyElement> {
        Some(
            h_flex()
                .w_full()
                .p_1p5()
                .gap_1()
                .justify_end()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    Button::new("usages-open-in-editor", "Open Results in Editor")
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|picker, _, window, cx| {
                            picker.delegate.open_in_editor_tab(window, cx);
                        })),
                )
                .child(
                    Button::new("usages-open-in-find-window", "Open in Find Window")
                        .label_size(LabelSize::Small)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(menu::SecondaryConfirm.boxed_clone(), cx);
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let usage = self.items.get(*self.matches.get(index)?)?;
        Some(
            ListItem::new(index)
                .aria_label(format!(
                    "{}:{} {}",
                    usage.file_name,
                    usage.row + 1,
                    usage.text
                ))
                .spacing(ListItemSpacing::Sparse)
                .inset(true)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .child(
                            Label::new(format!("{}:{}", usage.file_name, usage.row + 1))
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .single_line(),
                        )
                        .child(
                            HighlightedLabel::from_ranges(
                                usage.text.clone(),
                                vec![usage.highlight.clone()],
                            )
                            .single_line()
                            .truncate(),
                        ),
                ),
        )
    }
}
