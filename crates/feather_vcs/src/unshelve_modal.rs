//! The dialog that asks where shelved changes go.

use crate::shelf::{ShelvedFile, ShelvedList};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Window,
};
use menu::{Cancel, Confirm};
use std::path::PathBuf;
use ui::{Checkbox, ContextMenu, DropdownMenu, Metrics, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// What was chosen in the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnshelveRequest {
    /// The file that describes each list, and `None` for the whole list.
    pub parts: Vec<(PathBuf, Option<Vec<ShelvedFile>>)>,
    pub target: UnshelveTarget,
    pub is_removed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UnshelveTarget {
    /// The identifier of a changelist.
    Existing(String),
    /// A list with the name of the shelved one.
    New(String),
}

type OnConfirm = Box<dyn FnOnce(UnshelveRequest, &mut Window, &mut App)>;

pub(crate) struct UnshelveModal {
    /// Lists with their files when only a part of them is chosen.
    parts: Vec<(ShelvedList, Option<Vec<ShelvedFile>>)>,
    /// What the shelved lists are called, when all of them have the same name.
    description: Option<String>,
    /// Identifiers and names, the active one first.
    changelists: Vec<(String, String)>,
    target: UnshelveTarget,
    is_removed: bool,
    focus_handle: FocusHandle,
    on_confirm: Option<OnConfirm>,
}

impl UnshelveModal {
    pub fn open(
        workspace: &mut Workspace,
        parts: Vec<(ShelvedList, Option<Vec<ShelvedFile>>)>,
        changelists: Vec<(String, String)>,
        on_confirm: impl FnOnce(UnshelveRequest, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        workspace.toggle_modal(window, cx, |_, cx| {
            // Changes go back to the list that they came from when it is still there.
            let description = parts
                .first()
                .map(|(list, _)| list.description.clone())
                .filter(|name| parts.iter().all(|(list, _)| list.description == *name));
            let target = changelists
                .iter()
                .find(|(_, name)| Some(name) == description.as_ref())
                .or(changelists.first())
                .map_or_else(
                    || UnshelveTarget::New(description.clone().unwrap_or_default()),
                    |(id, _)| UnshelveTarget::Existing(id.clone()),
                );
            Self {
                is_removed: true,
                parts,
                description,
                changelists,
                target,
                focus_handle: cx.focus_handle(),
                on_confirm: Some(Box::new(on_confirm)),
            }
        });
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        if let Some(on_confirm) = self.on_confirm.take() {
            let request = UnshelveRequest {
                parts: self
                    .parts
                    .iter()
                    .map(|(list, files)| (list.file.clone(), files.clone()))
                    .collect(),
                target: self.target.clone(),
                is_removed: self.is_removed,
            };
            on_confirm(request, window, cx);
        }
    }

    fn target_name(&self) -> SharedString {
        match &self.target {
            UnshelveTarget::New(name) => format!("New: {name}").into(),
            UnshelveTarget::Existing(id) => self
                .changelists
                .iter()
                .find(|(other, _)| other == id)
                .map(|(_, name)| name.clone().into())
                .unwrap_or_default(),
        }
    }

    fn target_menu(&self, window: &mut Window, cx: &mut Context<Self>) -> Entity<ContextMenu> {
        let this = cx.weak_entity();
        let new = self.description.clone().unwrap_or_default();
        let has_name = self.changelists.iter().any(|(_, name)| *name == new);
        let targets: Vec<(SharedString, UnshelveTarget)> = self
            .changelists
            .iter()
            .map(|(id, name)| {
                (
                    SharedString::from(name.clone()),
                    UnshelveTarget::Existing(id.clone()),
                )
            })
            .chain((!has_name && !new.trim().is_empty()).then(|| {
                (
                    SharedString::from(format!("New: {new}")),
                    UnshelveTarget::New(new.clone()),
                )
            }))
            .collect();
        ContextMenu::build(window, cx, move |menu, _, _| {
            targets.into_iter().fold(menu, |menu, (name, target)| {
                let this = this.clone();
                menu.entry(name, None, move |_, cx| {
                    this.update(cx, |this, cx| {
                        this.target = target.clone();
                        cx.notify();
                    })
                    .log_err();
                })
            })
        })
    }
}

impl EventEmitter<DismissEvent> for UnshelveModal {}
impl ModalView for UnshelveModal {}

impl Focusable for UnshelveModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for UnshelveModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let menu = self.target_menu(window, cx);
        let count: usize = self
            .parts
            .iter()
            .map(|(list, files)| files.as_ref().unwrap_or(&list.files).len())
            .sum();
        let files = match count {
            1 => "1 file".to_string(),
            count => format!("{count} files"),
        };
        let what = match self.parts.as_slice() {
            [(list, _)] => format!("{files} of \"{}\"", list.description),
            parts => format!("{files} of {} shelved lists", parts.len()),
        };
        v_flex()
            .key_context("FeatherUnshelveModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_3(cx)
            .w(rems(30.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .child(Headline::new("Unshelve Changes").size(HeadlineSize::XSmall))
            .child(Label::new(what).color(Color::Muted))
            .child(
                v_flex()
                    .gap(metrics.dialog_label_gap.rems())
                    .child(
                        Label::new("Changelist")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        DropdownMenu::new("unshelve-target", self.target_name(), menu)
                            .full_width(true)
                            .tab_index(0isize),
                    ),
            )
            .child(
                Checkbox::new("unshelve-remove", self.is_removed.into())
                    .label("Remove successfully applied files from the shelf")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.is_removed = !this.is_removed;
                        cx.notify();
                    })),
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
                    .child(
                        Button::new("unshelve", "Unshelve Changes")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&Confirm, window, cx)
                            })),
                    ),
            )
    }
}
