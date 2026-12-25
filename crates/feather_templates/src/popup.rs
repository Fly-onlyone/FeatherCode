//! The two modals of this crate: a filterable list, and a short form.

use std::{rc::Rc, sync::Arc};

use anyhow::Result;
use editor::actions::{Backtab, Tab};
use fuzzy_nucleo::{StringMatchCandidate, StringMatchOptions};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, Task,
    WeakEntity, Window, rems,
};
use picker::{Picker, PickerDelegate};
use ui::{
    ListItem, ListItemSpacing, Metrics, Modal, ModalFooter, ModalHeader, Section, Tooltip,
    prelude::*,
};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

use crate::{DeleteScratch, RenameScratch};

const LIST_WIDTH_REMS: f32 = 36.;
const FORM_WIDTH_REMS: f32 = 32.;

pub(crate) struct Choice {
    pub label: SharedString,
    pub detail: SharedString,
    /// The path of the icon that the tree shows for what the choice makes.
    pub icon: Option<SharedString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chosen {
    Open,
    Rename,
    Delete,
}

/// Called with the index of the picked choice, after the popup has closed.
type OnChoice = Rc<dyn Fn(usize, Chosen, &mut Window, &mut App)>;

pub(crate) struct ChoicePopup {
    pub picker: Entity<Picker<ChoiceDelegate>>,
    /// Whether the choices can be renamed and deleted.
    editable: bool,
}

impl ModalView for ChoicePopup {}

impl EventEmitter<DismissEvent> for ChoicePopup {}

impl Focusable for ChoicePopup {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl ChoicePopup {
    /// Opens the popup, or closes it when it is already open with the same `placeholder`.
    pub fn toggle(
        workspace: &mut Workspace,
        placeholder: &'static str,
        choices: Vec<Choice>,
        editable: bool,
        on_choice: impl Fn(usize, Chosen, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if let Some(popup) = workspace.active_modal::<Self>(cx)
            && popup.read(cx).picker.read(cx).delegate.placeholder == placeholder
        {
            workspace.hide_modal(window, cx);
            return;
        }
        if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
            return;
        }
        workspace.toggle_modal(window, cx, move |window, cx| {
            let delegate = ChoiceDelegate {
                popup: cx.entity().downgrade(),
                placeholder,
                matches: (0..choices.len()).collect(),
                choices,
                selected_index: 0,
                editable,
                on_choice: Rc::new(on_choice),
            };
            let picker = cx.new(|cx| {
                Picker::uniform_list(delegate, window, cx)
                    .embedded()
                    .initial_width(rems(LIST_WIDTH_REMS))
                    .reopenable(false, cx)
                    .show_scrollbar(true)
            });
            ChoicePopup { picker, editable }
        });
    }

    fn choose(&mut self, chosen: Chosen, window: &mut Window, cx: &mut Context<Self>) {
        let picker = self.picker.clone();
        // Deferred because the choice closes this popup, which is being updated now.
        window.defer(cx, move |window, cx| {
            picker.update(cx, |picker, cx| picker.delegate.choose(chosen, window, cx));
        });
    }
}

impl Render for ChoicePopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context(if self.editable {
                "FeatherScratchFiles"
            } else {
                "FeatherTemplateChoices"
            })
            .w(rems(LIST_WIDTH_REMS))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .when(self.editable, |this| {
                this.on_action(cx.listener(|this, _: &RenameScratch, window, cx| {
                    this.choose(Chosen::Rename, window, cx)
                }))
                .on_action(cx.listener(|this, _: &DeleteScratch, window, cx| {
                    this.choose(Chosen::Delete, window, cx)
                }))
            })
            .child(self.picker.clone())
    }
}

pub(crate) struct ChoiceDelegate {
    popup: WeakEntity<ChoicePopup>,
    placeholder: &'static str,
    pub choices: Vec<Choice>,
    /// Indices into `choices` of those that pass the filter, in the order shown.
    pub matches: Vec<usize>,
    selected_index: usize,
    editable: bool,
    on_choice: OnChoice,
}

impl ChoiceDelegate {
    fn dismiss(&self, cx: &mut Context<Picker<Self>>) {
        self.popup
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    fn choose(&mut self, chosen: Chosen, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(index) = self.matches.get(self.selected_index).copied() else {
            return;
        };
        self.dismiss(cx);
        let on_choice = self.on_choice.clone();
        // Deferred so that the popup has given the focus back first.
        window.defer(cx, move |window, cx| on_choice(index, chosen, window, cx));
    }

    #[cfg(test)]
    pub fn visible_labels(&self) -> Vec<String> {
        self.matches
            .iter()
            .filter_map(|index| self.choices.get(*index))
            .map(|choice| choice.label.to_string())
            .collect()
    }
}

impl PickerDelegate for ChoiceDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "feather template choices"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        self.placeholder.into()
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.matches = if query.is_empty() {
            (0..self.choices.len()).collect()
        } else {
            let candidates = self
                .choices
                .iter()
                .enumerate()
                .map(|(id, choice)| {
                    StringMatchCandidate::new(id, format!("{} {}", choice.label, choice.detail))
                })
                .collect::<Vec<_>>();
            fuzzy_nucleo::match_strings(&candidates, &query, StringMatchOptions::default())
                .into_iter()
                .map(|string_match| string_match.candidate_id)
                .collect()
        };
        self.selected_index = 0;
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.choose(Chosen::Open, window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.dismiss(cx);
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let choice = self.choices.get(*self.matches.get(index)?)?;
        let button = |id: &'static str, icon: IconName, tooltip: &'static str, chosen: Chosen| {
            IconButton::new((id, index), icon)
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(tooltip))
                .on_click(cx.listener(move |picker, _, window, cx| {
                    cx.stop_propagation();
                    picker.delegate.selected_index = index;
                    picker.delegate.choose(chosen, window, cx);
                }))
        };
        let buttons = self.editable.then(|| {
            h_flex()
                .gap_1()
                .child(button(
                    "rename-scratch",
                    IconName::Pencil,
                    "Rename",
                    Chosen::Rename,
                ))
                .child(button(
                    "delete-scratch",
                    IconName::Trash,
                    "Delete",
                    Chosen::Delete,
                ))
        });
        Some(
            ListItem::new(index)
                .inset(true)
                .aria_label(choice.label.clone())
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .start_slot::<Icon>(
                    choice
                        .icon
                        .clone()
                        .map(|path| Icon::from_path(path).color(Color::Muted)),
                )
                .end_slot::<gpui::Div>(buttons)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_between()
                        .overflow_hidden()
                        .child(Label::new(choice.label.clone()).single_line())
                        .child(
                            Label::new(choice.detail.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                ),
        )
    }
}

pub(crate) struct FormField {
    pub label: SharedString,
    pub value: String,
}

/// What to do once the form has closed.
pub(crate) type AfterForm = Box<dyn FnOnce(&mut Window, &mut App)>;

/// Called with the values of the fields and whether the second button was used. An error keeps the
/// form open and is shown in it.
type OnSubmit = Rc<dyn Fn(Vec<String>, bool, &mut Window, &mut App) -> Task<Result<AfterForm>>>;

pub(crate) struct Form {
    title: SharedString,
    confirm_label: SharedString,
    second_label: Option<SharedString>,
    fields: Vec<Entity<InputField>>,
    focus_handle: FocusHandle,
    pub error: Option<SharedString>,
    on_submit: OnSubmit,
    submitting: Option<Task<()>>,
}

impl ModalView for Form {}

impl EventEmitter<DismissEvent> for Form {}

impl Focusable for Form {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.fields
            .first()
            .map_or_else(|| self.focus_handle.clone(), |field| field.focus_handle(cx))
    }
}

pub(crate) struct FormOptions {
    pub title: SharedString,
    pub fields: Vec<FormField>,
    pub confirm_label: SharedString,
    pub second_label: Option<SharedString>,
}

impl Form {
    pub fn open(
        workspace: &mut Workspace,
        options: FormOptions,
        on_submit: impl Fn(Vec<String>, bool, &mut Window, &mut App) -> Task<Result<AfterForm>>
        + 'static,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
            return;
        }
        workspace.toggle_modal(window, cx, move |window, cx| {
            let fields = options
                .fields
                .into_iter()
                .map(|field| {
                    cx.new(|cx| {
                        let input = InputField::new(window, cx, &field.label)
                            .label(field.label)
                            .tab_index(0);
                        input.set_text(&field.value, window, cx);
                        input
                    })
                })
                .collect();
            Self {
                title: options.title,
                confirm_label: options.confirm_label,
                second_label: options.second_label,
                fields,
                focus_handle: cx.focus_handle(),
                error: None,
                on_submit: Rc::new(on_submit),
                submitting: None,
            }
        });
    }

    #[cfg(test)]
    pub fn set_value(&self, index: usize, value: &str, window: &mut Window, cx: &mut App) {
        if let Some(field) = self.fields.get(index) {
            let editor = field.read(cx).editor().clone();
            editor.set_text(value, window, cx);
        }
    }

    pub fn values(&self, cx: &App) -> Vec<String> {
        self.fields
            .iter()
            .map(|field| field.read(cx).text(cx))
            .collect()
    }

    pub fn submit(&mut self, second: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting.is_some() {
            return;
        }
        let second = second && self.second_label.is_some();
        let result = (self.on_submit)(self.values(cx), second, window, cx);
        self.submitting = Some(cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            this.update_in(cx, |this, window, cx| {
                this.submitting = None;
                match result {
                    Ok(after) => {
                        cx.emit(DismissEvent);
                        window.defer(cx, after);
                    }
                    Err(error) => this.error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    fn is_on_form(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.is_focused(window)
            || self
                .fields
                .iter()
                .any(|field| field.focus_handle(cx).contains_focused(window, cx))
    }
}

impl Render for Form {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fields = v_flex()
            .gap_3()
            .children(self.fields.iter().cloned())
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            );
        let busy = self.submitting.is_some();
        v_flex()
            .key_context("FeatherTemplateForm")
            .w(rems(FORM_WIDTH_REMS))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                // Enter on a button presses that button and nothing else.
                if this.is_on_form(window, cx) {
                    this.submit(false, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.submit(true, window, cx)
            }))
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
            .child(
                Modal::new("feather-template-form", None)
                    .header(
                        ModalHeader::new()
                            .headline(self.title.clone())
                            .show_dismiss_button(true),
                    )
                    .section(Section::new().child(fields))
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap(Metrics::get(cx).dialog_button_gap.rems())
                                .child(
                                    Button::new("form-cancel", "Cancel")
                                        .for_dialog()
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                                )
                                .children(self.second_label.clone().map(|label| {
                                    Button::new("form-second", label)
                                        .for_dialog()
                                        .tab_index(0isize)
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit(true, window, cx)
                                        }))
                                }))
                                .child(
                                    Button::new("form-confirm", self.confirm_label.clone())
                                        .for_dialog()
                                        .tab_index(0isize)
                                        .style(ButtonStyle::Filled)
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit(false, window, cx)
                                        })),
                                ),
                        ),
                    ),
            )
    }
}
