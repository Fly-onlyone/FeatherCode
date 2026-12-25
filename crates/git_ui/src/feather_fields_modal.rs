use crate::feather_history::tab_stops;
use anyhow::Result;
use editor::Editor;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, TaskExt as _,
    WeakEntity, Window,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use ui::{Metrics, field_shape, prelude::*};
use workspace::{ModalView, Workspace};

/// Opens a modal once the menu it was chosen in has closed and has given the focus back, so that the
/// focus returns there when the modal closes. It also works in an update of the workspace.
pub(crate) fn open_after_menu(
    workspace: WeakEntity<Workspace>,
    open: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            cx.update(|window, cx| {
                workspace.update(cx, |workspace, cx| open(workspace, window, cx))
            })?
        })
        .detach_and_log_err(cx);
}

pub(crate) struct ModalField {
    pub label: &'static str,
    pub placeholder: &'static str,
    pub initial_text: String,
}

/// Gets the texts of the fields and the index of the button. An error is shown and keeps the
/// modal open.
type Submit = Box<dyn Fn(&[String], usize, &mut Window, &mut App) -> Result<()>>;

/// A small form: a few lines of text and the buttons that use them. Enter is the first button.
pub(crate) struct FieldsModal {
    title: SharedString,
    fields: Vec<(&'static str, Entity<Editor>)>,
    buttons: Vec<&'static str>,
    /// What the buttons do, where their names do not say it.
    notes: Vec<&'static str>,
    error: Option<SharedString>,
    submit: Submit,
}

impl FieldsModal {
    pub(crate) fn new(
        title: impl Into<SharedString>,
        fields: Vec<ModalField>,
        buttons: Vec<&'static str>,
        submit: impl Fn(&[String], usize, &mut Window, &mut App) -> Result<()> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fields = fields
            .into_iter()
            .map(|field| {
                let editor = cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_placeholder_text(field.placeholder, window, cx);
                    if !field.initial_text.is_empty() {
                        editor.set_text(field.initial_text, window, cx);
                        editor.select_all(&Default::default(), window, cx);
                    }
                    editor
                });
                (field.label, editor)
            })
            .collect();
        Self {
            title: title.into(),
            fields,
            buttons,
            notes: Vec::new(),
            error: None,
            submit: Box::new(submit),
        }
    }

    pub(crate) fn with_notes(mut self, notes: Vec<&'static str>) -> Self {
        self.notes = notes;
        self
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        // Enter on a button presses that button and nothing else.
        if self
            .fields
            .iter()
            .any(|(_, editor)| editor.focus_handle(cx).is_focused(window))
        {
            self.press(0, window, cx);
        } else {
            cx.propagate();
        }
    }

    fn press(&mut self, button: usize, window: &mut Window, cx: &mut Context<Self>) {
        let texts = self
            .fields
            .iter()
            .map(|(_, editor)| editor.read(cx).text(cx).trim().to_string())
            .collect::<Vec<_>>();
        match (self.submit)(&texts, button, window, cx) {
            Ok(()) => cx.emit(DismissEvent),
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
            }
        }
    }

    fn focus_field(&self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.fields.len() as isize;
        let focused = self
            .fields
            .iter()
            .position(|(_, editor)| editor.focus_handle(cx).is_focused(window))
            .unwrap_or_default() as isize;
        if count > 0
            && let Some((_, editor)) = self.fields.get((focused + step).rem_euclid(count) as usize)
        {
            window.focus(&editor.focus_handle(cx), cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn field(&self, index: usize) -> &Entity<Editor> {
        &self.fields[index].1
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

impl EventEmitter<DismissEvent> for FieldsModal {}
impl ModalView for FieldsModal {}

impl Focusable for FieldsModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.fields.first() {
            Some((_, editor)) => editor.focus_handle(cx),
            None => cx.focus_handle(),
        }
    }
}

impl Render for FieldsModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("GitFieldsModal")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                this.focus_field(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                this.focus_field(-1, window, cx);
            }))
            .map(tab_stops)
            .elevation_2(cx)
            .w(rems(34.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall))
            .children(self.fields.iter().map(|(label, editor)| {
                let is_focused = editor.focus_handle(cx).is_focused(window);
                v_flex()
                    .gap(metrics.dialog_label_gap.rems())
                    .child(
                        Label::new(*label)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        h_flex()
                            // An editor is no tab stop by itself.
                            .track_focus(&editor.focus_handle(cx).tab_index(0).tab_stop(true))
                            .min_h(metrics.control_height.rems())
                            .px(metrics.control_inset.rems())
                            .map(|this| field_shape(this, is_focused, cx))
                            .child(editor.clone()),
                    )
            }))
            .when(!self.notes.is_empty(), |this| {
                this.child(
                    v_flex().children(
                        self.notes.iter().map(|note| {
                            Label::new(*note).size(LabelSize::Small).color(Color::Muted)
                        }),
                    ),
                )
            })
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .children(self.buttons.iter().enumerate().rev().map(|(index, label)| {
                        Button::new(("submit", index), *label)
                            .for_dialog()
                            .tab_index(0isize)
                            .style(if index == 0 {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Subtle
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.press(index, window, cx);
                            }))
                    })),
            )
    }
}
