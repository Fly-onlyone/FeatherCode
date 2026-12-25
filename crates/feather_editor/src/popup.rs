//! The filterable list that the editor actions pick from.

use std::{rc::Rc, sync::Arc};

use fuzzy_nucleo::{StringMatchCandidate, StringMatchOptions};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, Task,
    WeakEntity, Window, rems,
};
use picker::{Picker, PickerDelegate};
use ui::{ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

const WIDTH_REMS: f32 = 36.;

pub(crate) struct Choice {
    pub label: SharedString,
    pub detail: SharedString,
}

/// Called with the index of the picked choice, after the popup has closed.
type OnConfirm = Rc<dyn Fn(usize, &mut Window, &mut App)>;

pub(crate) struct ChoicePopup {
    pub picker: Entity<Picker<ChoiceDelegate>>,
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
        on_confirm: impl Fn(usize, &mut Window, &mut App) + 'static,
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
                on_confirm: Rc::new(on_confirm),
            };
            let picker = cx.new(|cx| {
                Picker::uniform_list(delegate, window, cx)
                    .embedded()
                    .initial_width(rems(WIDTH_REMS))
                    .reopenable(false, cx)
                    .show_scrollbar(true)
            });
            ChoicePopup { picker }
        });
    }
}

impl Render for ChoicePopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("FeatherChoicePopup")
            .w(rems(WIDTH_REMS))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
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
    on_confirm: OnConfirm,
}

impl ChoiceDelegate {
    fn dismiss(&self, cx: &mut Context<Picker<Self>>) {
        self.popup
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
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
        "feather editor choices"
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
        let Some(index) = self.matches.get(self.selected_index).copied() else {
            return;
        };
        self.dismiss(cx);
        let on_confirm = self.on_confirm.clone();
        // Deferred so that the popup has given the focus back first.
        window.defer(cx, move |window, cx| on_confirm(index, window, cx));
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.dismiss(cx);
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let choice = self.choices.get(*self.matches.get(index)?)?;
        Some(
            ListItem::new(index)
                .inset(true)
                .aria_label(choice.label.clone())
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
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
