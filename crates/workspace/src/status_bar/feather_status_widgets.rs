//! The widgets of the status bar as the user arranges them: a right click lists all of them, and
//! one can be dragged to another place on its side.

use db::kvp::KeyValueStore;
use gpui::{DismissEvent, EventEmitter, Global, actions};
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

use super::*;
use crate::{ModalView, Workspace, dock::PanelButtons, feather_tool_window::write_in_order};

actions!(
    feather_status_bar,
    [
        /// Choose which widgets the status bar shows.
        ChooseWidgets
    ]
);

const WIDGETS_KEY: &str = "feather_status_widgets";

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StatusWidgets {
    hidden: Vec<String>,
    left_order: Vec<String>,
    right_order: Vec<String>,
}

impl Global for StatusWidgets {}

impl StatusWidgets {
    fn is_hidden(name: &str, cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|widgets| widgets.hidden.iter().any(|hidden| hidden == name))
    }

    fn order(is_right: bool, cx: &App) -> &[String] {
        match cx.try_global::<Self>() {
            Some(widgets) if is_right => &widgets.right_order,
            Some(widgets) => &widgets.left_order,
            None => &[],
        }
    }

    fn set_hidden(name: &str, is_hidden: bool, cx: &mut App) {
        Self::update(cx, |widgets| {
            widgets.hidden.retain(|hidden| hidden != name);
            if is_hidden {
                widgets.hidden.push(name.to_string());
            }
        });
    }

    fn update(cx: &mut App, change: impl FnOnce(&mut Self)) {
        let widgets = cx.default_global::<Self>();
        change(widgets);
        let Some(json) = serde_json::to_string(widgets).log_err() else {
            return;
        };
        write_in_order(WIDGETS_KEY.to_string(), json, cx);
    }
}

/// Whether the user took the widget of this type off the status bar.
pub fn is_status_widget_hidden<Widget>(cx: &App) -> bool {
    StatusWidgets::is_hidden(std::any::type_name::<Widget>(), cx)
}

/// Takes the widget of this type off the status bar, or puts it back.
pub fn set_status_widget_hidden<Widget>(is_hidden: bool, cx: &mut App) {
    StatusWidgets::set_hidden(std::any::type_name::<Widget>(), is_hidden, cx);
}

/// Tells when a widget was hidden, shown or moved.
pub fn observe_status_widgets(cx: &mut App, on_change: fn(&mut App)) -> gpui::Subscription {
    cx.observe_global::<StatusWidgets>(on_change)
}

pub(crate) fn init_widgets(cx: &mut App) {
    let widgets = KeyValueStore::global(cx)
        .read_kvp(WIDGETS_KEY)
        .log_err()
        .flatten()
        .and_then(|json| serde_json::from_str::<StatusWidgets>(&json).log_err());
    cx.set_global(widgets.unwrap_or_default());

    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ChooseWidgets, window, cx| {
            let names = workspace.status_bar().read(cx).widget_names(cx);
            workspace.toggle_modal(window, cx, |window, cx| {
                WidgetsModal::new(names, window, cx)
            });
        });
    })
    .detach();
}

fn widget_label(type_name: &'static str) -> &'static str {
    let name = type_name.rsplit("::").next().unwrap_or(type_name);
    match name {
        "NavigationBar" => "Navigation Bar",
        "SearchButton" => "Search",
        "ActiveFileName" => "File Name",
        "PendingKeystrokesIndicator" => "Pending Keys",
        "ModeIndicator" => "Vim Mode",
        "EditPredictionButton" => "Edit Predictions",
        "ActiveToolchain" => "Toolchain",
        "ActiveBufferLanguage" => "Language",
        "IndentIndicator" => "Indent",
        "ActiveBufferEncoding" => "File Encoding",
        "LineEndingIndicator" => "Line Separator",
        "CursorPosition" => "Line:Column",
        "ImageInfo" => "Image Info",
        "LspButton" => "Language Servers",
        "DiagnosticIndicator" => "Problems",
        "ActivityIndicator" => "Background Tasks",
        "MergeConflictIndicator" => "Merge Conflicts",
        "GitBlameStatus" => "Git Blame",
        "ReadOnlyIndicator" => "Read-Only Lock",
        "PanelButtons" => "Tool Windows",
        _ => name,
    }
}

#[derive(Clone)]
struct DraggedWidget {
    name: &'static str,
    is_right: bool,
}

impl Render for DraggedWidget {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(cx.theme().colors().elevated_surface_background)
            .child(Label::new(widget_label(self.name)))
    }
}

pub(super) fn widgets_menu(
    names: Vec<&'static str>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, move |mut menu, _, cx| {
        for name in names {
            let is_hidden = StatusWidgets::is_hidden(name, cx);
            menu = menu.toggleable_entry(
                widget_label(name),
                !is_hidden,
                IconPosition::Start,
                None,
                move |_, cx| StatusWidgets::set_hidden(name, !is_hidden, cx),
            );
        }
        menu
    })
}

impl StatusBar {
    /// The widgets of one side, from left to right.
    fn ordered_widgets(&self, is_right: bool, cx: &App) -> Vec<(&'static str, AnyView)> {
        let mut widgets: Vec<_> = if is_right {
            self.right_items
                .iter()
                .rev()
                .map(|item| (item.feather_name(), item.to_any()))
                .collect()
        } else {
            self.left_items
                .iter()
                .map(|item| (item.feather_name(), item.to_any()))
                .collect()
        };
        let order = StatusWidgets::order(is_right, cx);
        widgets.sort_by_key(|(name, _)| {
            order
                .iter()
                .position(|ordered| ordered == name)
                .unwrap_or(usize::MAX)
        });
        widgets
    }

    /// The widgets that can be chosen, each once: every dock has its own buttons under one name.
    pub(super) fn widget_names(&self, cx: &App) -> Vec<&'static str> {
        let has_stripes = WorkspaceSettings::get_global(cx).tool_window_stripes;
        let mut names = Vec::new();
        for is_right in [false, true] {
            for (name, _) in self.ordered_widgets(is_right, cx) {
                let is_empty = has_stripes && name == std::any::type_name::<PanelButtons>();
                if !is_empty && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }

    pub(super) fn render_widgets(&self, is_right: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let giving_way = self
            .left_items
            .iter()
            .chain(&self.right_items)
            .filter(|item| item.gives_way(cx))
            .map(|item| item.feather_name())
            .collect::<Vec<_>>();
        self.ordered_widgets(is_right, cx)
            .into_iter()
            .filter(|(name, _)| !StatusWidgets::is_hidden(name, cx))
            .map(|(name, view)| {
                div()
                    .id(name)
                    .flex()
                    .items_center()
                    .map(|widget| {
                        if giving_way.contains(&name) {
                            widget.min_w_0()
                        } else {
                            widget.flex_shrink_0()
                        }
                    })
                    .on_drag(DraggedWidget { name, is_right }, |dragged, _, _, cx| {
                        cx.new(|_| dragged.clone())
                    })
                    .drag_over::<DraggedWidget>(|style, _, _, cx| {
                        style.bg(cx.theme().colors().drop_target_background)
                    })
                    .on_drop(cx.listener(move |bar, dragged: &DraggedWidget, _, cx| {
                        bar.move_widget(dragged, name, is_right, cx)
                    }))
                    .child(view)
                    .into_any_element()
            })
            .collect()
    }

    /// Puts the dragged widget where the other one is.
    fn move_widget(
        &mut self,
        dragged: &DraggedWidget,
        target: &'static str,
        is_right: bool,
        cx: &mut Context<Self>,
    ) {
        if dragged.is_right != is_right || dragged.name == target {
            return;
        }
        let mut names: Vec<&str> = self
            .ordered_widgets(is_right, cx)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let (Some(from), Some(to)) = (
            names.iter().position(|name| *name == dragged.name),
            names.iter().position(|name| *name == target),
        ) else {
            return;
        };
        let moved = names.remove(from);
        names.insert(to.min(names.len()), moved);
        let order: Vec<String> = names.into_iter().map(String::from).collect();
        StatusWidgets::update(cx, |widgets| {
            if is_right {
                widgets.right_order = order;
            } else {
                widgets.left_order = order;
            }
        });
        cx.notify();
    }
}

struct WidgetsModal {
    menu: Entity<ContextMenu>,
    _subscription: Subscription,
}

impl WidgetsModal {
    fn new(names: Vec<&'static str>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let menu = widgets_menu(names, window, cx);
        let subscription = cx.subscribe(&menu, |_, _, _: &DismissEvent, cx| cx.emit(DismissEvent));
        Self {
            menu,
            _subscription: subscription,
        }
    }
}

impl EventEmitter<DismissEvent> for WidgetsModal {}

impl Focusable for WidgetsModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.menu.focus_handle(cx)
    }
}

impl ModalView for WidgetsModal {}

impl Render for WidgetsModal {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(self.menu.clone())
    }
}

#[cfg(test)]
mod tests;
