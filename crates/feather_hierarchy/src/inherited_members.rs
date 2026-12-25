//! The inherited members of the classes of the file, which the Structure tool window has below
//! the symbols of the file.

use editor::Editor;
use gpui::{
    AnyView, App, Context, Entity, Render, SharedString, Subscription, Task, WeakEntity, Window,
    rems,
};
use language::{Buffer, BufferEvent, SymbolKind};
use outline::StructureOptions;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

use crate::{open_location, queries};

pub(crate) fn build(workspace: WeakEntity<Workspace>, cx: &mut App) -> AnyView {
    cx.new(|cx| InheritedMembers::new(workspace, cx)).into()
}

pub(crate) struct InheritedMembers {
    workspace: WeakEntity<Workspace>,
    /// The file that the list is of.
    buffer: Option<Entity<Buffer>>,
    groups: Vec<queries::Inherited>,
    /// Why there is nothing to show.
    notice: Option<SharedString>,
    task: Task<()>,
    buffer_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl InheritedMembers {
    fn new(workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![cx.observe_global::<StructureOptions>(|_, cx| cx.notify())];
        if let Some(workspace) = workspace.upgrade() {
            subscriptions.push(cx.subscribe(&workspace, |this, _, event, cx| {
                if matches!(event, workspace::Event::ActiveItemChanged) {
                    this.follow(cx);
                }
            }));
        }
        // Later, as the window that makes this view may be in the middle of an update.
        cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| this.follow(cx)).log_err();
        })
        .detach();
        Self {
            workspace,
            buffer: None,
            groups: Vec::new(),
            notice: None,
            task: Task::ready(()),
            buffer_subscription: None,
            _subscriptions: subscriptions,
        }
    }

    /// Looks up the members for the file of the active editor. A tool window that takes the focus
    /// leaves the list as it is.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(editor) = workspace.read(cx).active_item_as::<Editor>(cx) else {
            return;
        };
        let buffer = editor.read(cx).buffer().read(cx).as_singleton();
        if buffer == self.buffer {
            return;
        }
        self.buffer_subscription = buffer.as_ref().map(|buffer| {
            cx.subscribe(buffer, |this, _, event, cx| {
                if matches!(event, BufferEvent::Saved | BufferEvent::Reloaded) {
                    this.load(cx);
                }
            })
        });
        self.buffer = buffer;
        self.groups.clear();
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Some(buffer)) = (self.workspace.upgrade(), self.buffer.clone())
        else {
            self.task = Task::ready(());
            self.notice = None;
            cx.notify();
            return;
        };
        let project = workspace.read(cx).project().clone();
        self.notice = Some("Loading the inherited members…".into());
        self.task = cx.spawn(async move |this, cx| {
            let found = queries::inherited(&project, buffer, cx).await;
            this.update(cx, |this, cx| {
                match found {
                    Ok(groups) => {
                        this.notice = groups
                            .is_empty()
                            .then(|| "The classes of this file inherit no members.".into());
                        this.groups = groups;
                    }
                    Err(error) => {
                        this.groups.clear();
                        log::warn!("the inherited members are not known: {error:#}");
                        this.notice = Some(error.to_string().into());
                    }
                }
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }

    /// The rows that are shown: a heading for each class and supertype, and their members in the
    /// order of the options of the Structure window.
    fn rows(&self, options: StructureOptions) -> Vec<(SharedString, Vec<&queries::Member>)> {
        self.groups
            .iter()
            .filter_map(|group| {
                let mut members = group
                    .members
                    .iter()
                    .filter(|member| !options.hide_fields || !is_field(member.kind))
                    .collect::<Vec<_>>();
                if options.sort_by_name {
                    members.sort_by_key(|member| member.name.to_lowercase());
                }
                let heading = format!("{} from {}", group.class, group.from).into();
                (!members.is_empty()).then_some((heading, members))
            })
            .collect()
    }
}

fn is_field(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Field | SymbolKind::Property | SymbolKind::Variable | SymbolKind::Constant
    )
}

impl Render for InheritedMembers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows(StructureOptions::get(cx));
        let mut place = 0_usize;
        let mut children = Vec::new();
        for (heading, members) in rows {
            children.push(
                Label::new(heading)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            );
            for member in members {
                let location = member.location.clone();
                let workspace = self.workspace.clone();
                let icon = if is_field(member.kind) {
                    IconName::Box
                } else {
                    IconName::Code
                };
                children.push(
                    Button::new(("inherited-member", place), member.name.clone())
                        .start_icon(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .on_click(move |_, window, cx| {
                            workspace
                                .update(cx, |workspace, cx| {
                                    open_location(workspace, location.clone(), window, cx);
                                })
                                .log_err();
                        })
                        .into_any_element(),
                );
                place += 1;
            }
        }

        v_flex()
            .id("inherited-members")
            .flex_none()
            .max_h(rems(16.))
            .overflow_y_scroll()
            .px_2()
            .py_1()
            .gap_0p5()
            .items_start()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(Label::new("Inherited Members").size(LabelSize::Small))
                    .child(
                        IconButton::new("refresh-inherited-members", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .tab_index(0isize)
                            .aria_label("Refresh")
                            .tooltip(Tooltip::text("Refresh"))
                            .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                    ),
            )
            .when_some(self.notice.clone(), |this, notice| {
                this.child(
                    Label::new(notice)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .children(children)
    }
}
