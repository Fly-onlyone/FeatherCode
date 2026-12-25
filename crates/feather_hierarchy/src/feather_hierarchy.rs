//! The Hierarchy tool window: type, call and method hierarchies, as far as the language server of
//! the file can answer.

mod hierarchy_settings;
mod inherited_members;
mod queries;
#[cfg(test)]
mod tests;

use std::ops::Range;

use anyhow::Result;
use editor::{Editor, SelectionEffects, scroll::Autoscroll};
use feather_shell::{empty_state, tree_row, tree_side_padding};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Focusable, Pixels, Render, SharedString, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, actions, uniform_list,
};
use language::{Anchor, Buffer, Location, ToOffset as _};
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use outline::feather_arrange::InheritedMembersView;
use project::Project;
use settings::{Settings as _, SettingsStore};
use ui::{
    IconButtonShape, ListItem, ListItemSpacing, ToolWindowHeader, ToolWindowTab, Tooltip,
    WithScrollbar, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotifyTaskExt as _,
};

use crate::{
    hierarchy_settings::HierarchyPanelSettings,
    queries::{Query, Roots, Seed},
};

actions!(
    feather_hierarchy,
    [
        /// Focuses the Hierarchy tool window, or hides it when it has the focus.
        ToggleFocus,
        /// Shows the supertypes and subtypes of the class at the cursor.
        TypeHierarchy,
        /// Shows the callers of the method at the cursor.
        CallHierarchy,
        /// Shows where the method at the cursor is overridden or implemented.
        MethodHierarchy,
        /// Loads the shown hierarchy again.
        Refresh,
        /// Keeps the tab, so that the next hierarchy opens in another one.
        TogglePin,
        /// Closes the shown hierarchy.
        CloseTab,
    ]
);

const PANEL_KEY: &str = "HierarchyPanel";
const FROM_IMPLEMENTATIONS: &str = "Implementations (the server has no type hierarchy)";

pub fn init(cx: &mut App) {
    cx.set_global(InheritedMembersView(inherited_members::build));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            if !workspace.toggle_panel_focus::<HierarchyPanel>(window, cx) {
                workspace.close_panel::<HierarchyPanel>(window, cx);
            }
        });
        workspace.register_action(|workspace, _: &TypeHierarchy, window, cx| {
            show(workspace, Kind::Type, window, cx);
        });
        workspace.register_action(|workspace, _: &CallHierarchy, window, cx| {
            show(workspace, Kind::Call, window, cx);
        });
        workspace.register_action(|workspace, _: &MethodHierarchy, window, cx| {
            show(workspace, Kind::Method, window, cx);
        });
    })
    .detach();
}

/// Builds the hierarchy of what is at the cursor of the active editor.
fn show(workspace: &mut Workspace, kind: Kind, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(panel) = workspace.panel_of_project::<HierarchyPanel>(cx) else {
        return;
    };
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else {
        return;
    };
    let cursor = editor.read(cx).selections.newest_anchor().head();
    let Some((buffer, position)) = editor
        .read(cx)
        .buffer()
        .read(cx)
        .text_anchor_for_position(cursor, cx)
    else {
        return;
    };
    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
        workspace.focus_panel::<HierarchyPanel>(window, cx);
        panel.update(cx, |panel, cx| panel.open(kind, buffer, position, cx));
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Type,
    Call,
    Method,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    /// The supertypes above the class and its subtypes below.
    Class,
    Supertypes,
    Subtypes,
    Callers,
    Callees,
    Implementations,
}

impl View {
    fn of(kind: Kind) -> &'static [View] {
        match kind {
            Kind::Type => &[View::Class, View::Supertypes, View::Subtypes],
            Kind::Call => &[View::Callers, View::Callees],
            Kind::Method => &[View::Implementations],
        }
    }

    fn label(self) -> &'static str {
        match self {
            View::Class => "Class",
            View::Supertypes => "Supertypes",
            View::Subtypes => "Subtypes",
            View::Callers => "Callers",
            View::Callees => "Callees",
            View::Implementations => "Implementations",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    Project,
    ThisFile,
}

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Scope::All => "All",
            Scope::Project => "Project",
            Scope::ThisFile => "This File",
        }
    }

    fn next(self) -> Self {
        match self {
            Scope::All => Scope::Project,
            Scope::Project => Scope::ThisFile,
            Scope::ThisFile => Scope::All,
        }
    }
}

pub(crate) struct Node {
    pub name: SharedString,
    pub detail: SharedString,
    pub icon: IconName,
    /// What the children are asked for with. `None` for a node that can have none.
    query: Option<Query>,
    /// Where a double click goes.
    target: Location,
    /// The symbol of the node, by which recursion is seen.
    symbol: Location,
    parent: Option<usize>,
    depth: usize,
    /// `None` while they are not loaded.
    pub children: Option<Vec<usize>>,
    pub expanded: bool,
    loading: bool,
}

struct HierarchyTab {
    id: usize,
    kind: Kind,
    view: View,
    origin: Entity<Buffer>,
    position: Anchor,
    title: SharedString,
    pinned: bool,
    nodes: Vec<Node>,
    roots: Vec<usize>,
    selected: Option<usize>,
    loading: bool,
    /// Why there is nothing, or why a node could not be loaded.
    notice: Option<SharedString>,
    /// The server has no type hierarchy, and the implementations are shown in its place.
    from_implementations: bool,
    tasks: Vec<Task<()>>,
}

impl HierarchyTab {
    /// The nodes whose parents are all open, in the order shown.
    fn visible(&self) -> Vec<usize> {
        let mut visible = Vec::new();
        let mut stack = self.roots.iter().rev().copied().collect::<Vec<_>>();
        while let Some(index) = stack.pop() {
            let Some(node) = self.nodes.get(index) else {
                continue;
            };
            visible.push(index);
            if node.expanded
                && let Some(children) = &node.children
            {
                stack.extend(children.iter().rev().copied());
            }
        }
        visible
    }

    fn add(&mut self, seed: Seed, parent: Option<usize>, cx: &App) -> usize {
        let depth = parent
            .and_then(|parent| self.nodes.get(parent))
            .map_or(0, |parent| parent.depth + 1);
        let recursive = self.has_ancestor(parent, &seed.symbol, cx);
        let index = self.nodes.len();
        self.nodes.push(Node {
            name: seed.name,
            detail: if recursive {
                "recursive".into()
            } else {
                seed.detail
            },
            icon: seed.icon,
            children: (recursive || seed.query.is_none()).then(Vec::new),
            query: seed.query,
            target: seed.target,
            symbol: seed.symbol,
            parent,
            depth,
            expanded: false,
            loading: false,
        });
        index
    }

    fn has_ancestor(&self, mut parent: Option<usize>, symbol: &Location, cx: &App) -> bool {
        let start = |location: &Location| {
            (
                location.buffer.entity_id(),
                location.range.start.to_offset(location.buffer.read(cx)),
            )
        };
        let sought = start(symbol);
        while let Some(node) = parent.and_then(|index| self.nodes.get(index)) {
            if start(&node.symbol) == sought {
                return true;
            }
            parent = node.parent;
        }
        false
    }
}

pub struct HierarchyPanel {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    tabs: Vec<HierarchyTab>,
    active: usize,
    next_id: usize,
    scope: Scope,
    sort_by_name: bool,
    scroll_handle: UniformListScrollHandle,
    _subscription: Subscription,
}

impl HierarchyPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            Self::new(workspace, window, cx)
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        _window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let workspace_handle = cx.entity().downgrade();
        cx.new(|cx| Self {
            project,
            workspace: workspace_handle,
            focus_handle: cx.focus_handle(),
            tabs: Vec::new(),
            active: 0,
            next_id: 0,
            scope: Scope::All,
            sort_by_name: false,
            scroll_handle: UniformListScrollHandle::new(),
            _subscription: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        })
    }

    fn tab(&self) -> Option<&HierarchyTab> {
        self.tabs.get(self.active)
    }

    fn tab_mut(&mut self, id: usize) -> Option<&mut HierarchyTab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    /// A new hierarchy takes the place of the shown one, unless that one is pinned.
    fn open(
        &mut self,
        kind: Kind,
        origin: Entity<Buffer>,
        position: Anchor,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = View::of(kind).first().copied() else {
            return;
        };
        self.next_id += 1;
        let tab = HierarchyTab {
            id: self.next_id,
            kind,
            view,
            origin,
            position,
            title: match kind {
                Kind::Type => "Type Hierarchy",
                Kind::Call => "Call Hierarchy",
                Kind::Method => "Method Hierarchy",
            }
            .into(),
            pinned: false,
            nodes: Vec::new(),
            roots: Vec::new(),
            selected: None,
            loading: false,
            notice: None,
            from_implementations: false,
            tasks: Vec::new(),
        };
        let id = tab.id;
        match self.tabs.get_mut(self.active) {
            Some(shown) if !shown.pinned => *shown = tab,
            _ => {
                self.tabs.push(tab);
                self.active = self.tabs.len() - 1;
            }
        }
        self.load_tab(id, cx);
    }

    /// Asks the language server for the root of a tab, and opens it.
    fn load_tab(&mut self, id: usize, cx: &mut Context<Self>) {
        let project = self.project.clone();
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        tab.nodes.clear();
        tab.roots.clear();
        tab.selected = None;
        tab.notice = None;
        tab.from_implementations = false;
        tab.tasks.clear();
        tab.loading = true;
        let (kind, view, origin, position) = (tab.kind, tab.view, tab.origin.clone(), tab.position);
        let task = cx.spawn(async move |this, cx| {
            let found = queries::roots(&project, kind, view, origin, position, cx).await;
            this.update(cx, |this, cx| this.set_roots(id, found, cx))
                .log_err();
        });
        tab.tasks.push(task);
        cx.notify();
    }

    /// The chain of `roots` is the path from the top to the node the hierarchy was asked for.
    fn set_roots(&mut self, id: usize, roots: Result<Roots>, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        tab.loading = false;
        match roots {
            Ok(Roots {
                chain,
                from_implementations,
            }) => {
                tab.from_implementations = from_implementations;
                let mut parent = None;
                for seed in chain {
                    let index = tab.add(seed, parent, cx);
                    match parent.and_then(|parent| tab.nodes.get_mut(parent)) {
                        Some(node) => {
                            node.children = Some(vec![index]);
                            node.expanded = true;
                        }
                        None => tab.roots.push(index),
                    }
                    parent = Some(index);
                }
                if let Some(last) = parent {
                    if let Some(node) = tab.nodes.get(last) {
                        tab.title = node.name.clone();
                    }
                    tab.selected = Some(last);
                    self.expand(id, last, cx);
                }
            }
            Err(error) => tab.notice = Some(notice_of(&error)),
        }
        cx.notify();
    }

    /// Opens a node, and loads its children the first time.
    fn expand(&mut self, id: usize, index: usize, cx: &mut Context<Self>) {
        let project = self.project.clone();
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        let (view, origin) = (tab.view, tab.origin.clone());
        let Some(node) = tab.nodes.get_mut(index) else {
            return;
        };
        node.expanded = true;
        if node.children.is_none() && !node.loading {
            if let Some(query) = node.query.clone() {
                node.loading = true;
                let symbol = node.symbol.clone();
                let task = cx.spawn(async move |this, cx| {
                    let found = queries::children(&project, view, query, symbol, cx).await;
                    this.update(cx, |this, cx| {
                        this.set_children(id, index, origin, found, cx)
                    })
                    .log_err();
                });
                tab.tasks.push(task);
            }
        }
        cx.notify();
    }

    fn set_children(
        &mut self,
        id: usize,
        parent: usize,
        origin: Entity<Buffer>,
        found: Result<Vec<Seed>>,
        cx: &mut Context<Self>,
    ) {
        let scope = self.scope;
        let sort_by_name = self.sort_by_name;
        let project = self.project.clone();
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        if let Some(node) = tab.nodes.get_mut(parent) {
            node.loading = false;
        }
        match found {
            Ok(mut seeds) => {
                seeds.retain(|seed| in_scope(scope, &seed.symbol, &origin, &project, cx));
                if sort_by_name {
                    seeds.sort_by_key(|seed| seed.name.to_lowercase());
                }
                let children = seeds
                    .into_iter()
                    .map(|seed| tab.add(seed, Some(parent), cx))
                    .collect();
                if let Some(node) = tab.nodes.get_mut(parent) {
                    node.children = Some(children);
                }
            }
            Err(error) => {
                if let Some(node) = tab.nodes.get_mut(parent) {
                    node.expanded = false;
                }
                tab.notice = Some(notice_of(&error));
            }
        }
        cx.notify();
    }

    fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.view = view;
        let id = tab.id;
        self.load_tab(id, cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.tab().map(|tab| tab.id) {
            self.load_tab(id, cx);
        }
    }

    fn toggle_node(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let id = tab.id;
        let Some(node) = tab.nodes.get_mut(index) else {
            return;
        };
        if node.expanded {
            node.expanded = false;
            cx.notify();
        } else {
            self.expand(id, index, cx);
        }
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.selected = Some(index);
        if let Some(position) = tab.visible().iter().position(|visible| *visible == index) {
            self.scroll_handle
                .scroll_to_item(position, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Selects the row that `step` points at, counted in the rows shown.
    fn move_selection(
        &mut self,
        step: impl FnOnce(Option<usize>, usize) -> usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tab() else {
            return;
        };
        let visible = tab.visible();
        if visible.is_empty() {
            return;
        }
        let current = visible
            .iter()
            .position(|index| Some(*index) == tab.selected);
        let position = step(current, visible.len());
        if let Some(index) = visible.get(position).copied() {
            self.select(index, cx);
        }
    }

    fn jump(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self
            .tab()
            .and_then(|tab| tab.nodes.get(index))
            .map(|node| node.target.clone())
        else {
            return;
        };
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            workspace.update_in(cx, |workspace, window, cx| {
                open_location(workspace, target, window, cx);
            })
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    fn close_tab(&mut self, position: usize, cx: &mut Context<Self>) {
        if position >= self.tabs.len() {
            return;
        }
        self.tabs.remove(position);
        if position < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        cx.notify();
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tab().and_then(|tab| tab.selected) {
            self.jump(index, window, cx);
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        // Escape then goes back to the editor.
        cx.propagate();
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(
            |current, count| current.map_or(0, |row| (row + 1) % count),
            cx,
        );
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(
            |current, count| current.map_or(0, |row| (row + count - 1) % count),
            cx,
        );
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(|_, _| 0, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(|_, count| count.saturating_sub(1), cx);
    }

    fn expand_selected(&mut self, _: &SelectChild, _: &mut Window, cx: &mut Context<Self>) {
        let Some((id, index)) = self.tab().and_then(|tab| Some((tab.id, tab.selected?))) else {
            return;
        };
        self.expand(id, index, cx);
    }

    fn collapse_selected(&mut self, _: &SelectParent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(node) = tab.selected.and_then(|index| tab.nodes.get_mut(index)) else {
            return;
        };
        if node.expanded
            && node
                .children
                .as_ref()
                .is_some_and(|children| !children.is_empty())
        {
            node.expanded = false;
            cx.notify();
        } else if let Some(parent) = node.parent {
            self.select(parent, cx);
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> ToolWindowHeader {
        let mut header = ToolWindowHeader::new("hierarchy-header").title("Hierarchy");
        let tabs = self
            .tabs
            .iter()
            .enumerate()
            .map(|(position, tab)| {
                ToolWindowTab::new(("hierarchy-tab", tab.id), tab.title.clone())
                    .toggle_state(position == self.active)
                    .end_slot(
                        IconButton::new(("close-hierarchy", tab.id), IconName::Close)
                            .shape(IconButtonShape::Square)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Close Tab"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_tab(position, cx);
                            })),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active = position;
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        header = header.tabs(tabs);
        let window_actions = workspace::tool_window_actions(cx.entity_id(), cx);
        let Some(tab) = self.tab() else {
            return header.action(window_actions);
        };
        let pinned = tab.pinned;
        header
            .action(
                ToolWindowHeader::button("hierarchy-refresh", IconName::RotateCw)
                    .tooltip(Tooltip::text("Refresh"))
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .action(
                ToolWindowHeader::button("hierarchy-pin", IconName::Pin)
                    .toggle_state(pinned)
                    .tooltip(Tooltip::text("Pin Tab"))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pin(cx))),
            )
            .action(window_actions)
    }

    fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.pinned = !tab.pinned;
            cx.notify();
        }
    }

    fn render_options(
        &self,
        view: View,
        kind: Kind,
        from_implementations: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        // Implementations have no supertypes to switch to.
        let views: &[View] = if from_implementations {
            &[]
        } else {
            View::of(kind)
        };
        h_flex()
            .flex_wrap()
            .gap_1()
            .px_2()
            .py_1()
            .children(views.iter().copied().map(|choice| {
                Button::new(("hierarchy-view", choice as usize), choice.label())
                    .label_size(LabelSize::Small)
                    .toggle_state(choice == view)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_view(choice, cx)))
            }))
            .when(from_implementations, |this| {
                this.child(Label::new(FROM_IMPLEMENTATIONS).size(LabelSize::Small))
            })
            .child(div().flex_1())
            .child(
                Button::new("hierarchy-scope", format!("Scope: {}", self.scope.label()))
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.scope = this.scope.next();
                        this.reload(cx);
                    })),
            )
            .child(
                Button::new("hierarchy-sort", "Sort by Name")
                    .label_size(LabelSize::Small)
                    .toggle_state(self.sort_by_name)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sort_by_name = !this.sort_by_name;
                        this.reload(cx);
                    })),
            )
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tab = self.tab()?;
        let node = tab.nodes.get(index)?;
        let has_toggle = node
            .children
            .as_ref()
            .is_none_or(|children| !children.is_empty());
        let row = tree_row(ListItem::new(("hierarchy-row", index)), node.depth, cx)
            .aria_label(node.name.clone())
            .spacing(ListItemSpacing::Dense)
            .toggle_state(tab.selected == Some(index))
            .toggle(has_toggle.then_some(node.expanded))
            .on_toggle(cx.listener(move |this, _, _, cx| this.toggle_node(index, cx)))
            .start_slot::<Icon>(Icon::new(node.icon).color(Color::Muted))
            .child(
                h_flex()
                    .min_w_0()
                    .gap_2()
                    .child(Label::new(node.name.clone()).single_line())
                    .child(
                        Label::new(if node.loading {
                            "Loading…".into()
                        } else {
                            node.detail.clone()
                        })
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .single_line()
                        .truncate(),
                    ),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.select(index, cx);
                if event.click_count() > 1 {
                    this.jump(index, window, cx);
                }
            }));
        Some(row.into_any_element())
    }

    fn sentence(&self) -> SharedString {
        match self.tab() {
            None => "Ctrl+H shows the type hierarchy, Ctrl+Alt+H the call hierarchy.".into(),
            Some(tab) if tab.loading => "Loading the hierarchy…".into(),
            Some(tab) => tab
                .notice
                .clone()
                .unwrap_or_else(|| "Nothing found.".into()),
        }
    }

    #[cfg(test)]
    fn shown(&self) -> Vec<(String, usize)> {
        self.tab()
            .map(|tab| {
                tab.visible()
                    .into_iter()
                    .filter_map(|index| tab.nodes.get(index))
                    .map(|node| (node.name.to_string(), node.depth))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// What the tool window says about an error. Its causes, among them the text of a server, are for
/// the log.
fn notice_of(error: &anyhow::Error) -> SharedString {
    log::warn!("the hierarchy could not be loaded: {error:#}");
    error.to_string().into()
}

fn in_scope(
    scope: Scope,
    symbol: &Location,
    origin: &Entity<Buffer>,
    project: &Entity<Project>,
    cx: &App,
) -> bool {
    match scope {
        Scope::All => true,
        Scope::ThisFile => &symbol.buffer == origin,
        Scope::Project => symbol.buffer.read(cx).file().is_some_and(|file| {
            project
                .read(cx)
                .worktree_for_id(file.worktree_id(cx), cx)
                .is_some_and(|worktree| worktree.read(cx).is_visible())
        }),
    }
}

fn open_location(
    workspace: &mut Workspace,
    location: Location,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Location { buffer, range } = location;
    let pane = workspace.active_pane().clone();
    let editor = workspace.open_project_item::<Editor>(
        Some(pane),
        buffer,
        true,
        true,
        true,
        false,
        window,
        cx,
    );
    editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let Some(anchor) = snapshot.anchor_in_buffer(range.start) else {
            return;
        };
        editor.change_selections(
            SelectionEffects::scroll(Autoscroll::center()).unfold(),
            window,
            cx,
            |selections| selections.select_ranges([anchor..anchor]),
        );
    });
}

impl Render for HierarchyPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.tab().map(HierarchyTab::visible).unwrap_or_default();
        let options = self
            .tab()
            .map(|tab| (tab.view, tab.kind, tab.from_implementations))
            .map(|(view, kind, from_implementations)| {
                self.render_options(view, kind, from_implementations, cx)
            });
        // With rows shown, a node that could not be loaded is still explained.
        let notice = self
            .tab()
            .filter(|_| !visible.is_empty())
            .and_then(|tab| tab.notice.clone());
        let content = if visible.is_empty() {
            empty_state(self.sentence()).into_any_element()
        } else {
            let count = visible.len();
            let list = uniform_list(
                "hierarchy-rows",
                count,
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|position| visible.get(position).copied())
                        .filter_map(|index| this.render_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .size_full()
            .px(tree_side_padding(cx))
            .py_1()
            .track_scroll(&self.scroll_handle);
            div()
                .flex_1()
                .min_h_0()
                .size_full()
                .child(list)
                .vertical_scrollbar_for(&self.scroll_handle, window, cx)
                .into_any_element()
        };

        v_flex()
            .id("hierarchy-panel")
            .size_full()
            .overflow_hidden()
            .key_context("HierarchyPanel menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::expand_selected))
            .on_action(cx.listener(Self::collapse_selected))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &TogglePin, _, cx| this.toggle_pin(cx)))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| this.close_tab(this.active, cx)))
            .child(self.render_header(cx))
            .children(options)
            .children(notice.map(|notice| {
                div().px_2().py_1().child(
                    Label::new(notice)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            }))
            .child(content)
    }
}

impl Focusable for HierarchyPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for HierarchyPanel {}

impl Panel for HierarchyPanel {
    fn persistent_name() -> &'static str {
        "Hierarchy Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        HierarchyPanelSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Right | DockPosition::Bottom)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            let dock = match position {
                DockPosition::Left => settings::DockPosition::Left,
                DockPosition::Bottom => settings::DockPosition::Bottom,
                DockPosition::Right => settings::DockPosition::Right,
            };
            settings.hierarchy_panel.get_or_insert_default().dock = Some(dock);
        });
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        let settings = HierarchyPanelSettings::get_global(cx);
        match self.position(window, cx) {
            DockPosition::Left | DockPosition::Right => settings.default_width,
            DockPosition::Bottom => settings.default_height,
        }
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        // As in IntelliJ, the window has a button once a hierarchy was built.
        (HierarchyPanelSettings::get_global(cx).button && !self.tabs.is_empty())
            .then_some(IconName::ListTree)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Hierarchy")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        24
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.hierarchy_panel.get_or_insert_default().button = Some(false);
        }))
    }
}
