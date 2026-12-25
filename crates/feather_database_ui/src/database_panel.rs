//! The Database window: the data sources of the project with their schemas, tables and columns.
//! Nothing connects before the user opens a data source or runs something.

use crate::{
    CopyDefinition, CopyName, CopyTable, Disconnect, DropObject, EditDataSource, Export,
    GenerateSql, GoToDdl, ImportCsv, ModifyTable, NewConsole, NewDataSource, NewObject,
    OpenConsole, OpenContextMenu, OpenTable, Refresh, RemoveDataSource, RenameObject, ShowDiagram,
    SpeedSearchDelete, ToggleFocus, TruncateTable,
    console::{open_console, open_console_file},
    copy_dialog::CopyDialog,
    count_of,
    data_editor::{self, TableRequest},
    data_source_dialog::DataSourceDialog,
    database_settings::{DatabaseSettings, content_position},
    describe_error, diagram_view, import_dialog,
    results_panel::ResultsPanel,
    schema_changes,
    schema_dialog::{Asked, SchemaDialog},
    session::{self, Session},
    store::{
        DatabaseStore, Level, NOT_TRUSTED, ShownSchemas, Source, SourceId, StoreEvent, TreeView,
    },
    update_in,
};
use anyhow::Result;
use collections::HashSet;
use feather_database::{
    DatabaseError, Engine, ExportFormat, SchemaChange, Support, browse_statement, change_statement,
    row_count,
    schema::{Routine, RoutineKind, Schema, SchemaObject, Table, TableKind},
};
use feather_shell::{empty_state, tree_row, tree_side_padding};
use gpui::{
    Action, Anchor, AnyElement, App, AsyncWindowContext, ClickEvent, ClipboardItem, Context,
    DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseDownEvent,
    Pixels, Point, PromptLevel, Render, ScrollStrategy, SharedString, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, anchored, deferred, point, px, uniform_list,
};
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use std::{ops::Range, sync::Arc};
use ui::{
    Banner, ContextMenu, HighlightedLabel, ListItem, ListItemSpacing, PopoverMenu, Severity,
    ToolWindowHeader, Tooltip, WithScrollbar as _, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    feather_side_windows::with_editors,
};

const PANEL_KEY: &str = "DatabasePanel";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Group {
    Tables,
    Views,
    Routines,
    Sequences,
    Types,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NodeKey {
    Source(SourceId),
    Schema(SourceId, String),
    Group(SourceId, String, Group),
    Table(SourceId, String, String),
    /// By schema, table and name. A column can have the same name as an index.
    Index(SourceId, String, String, String),
    /// With its arguments, because functions can share a name.
    Routine(SourceId, String, String, String),
    /// Something in a table or a group that cannot be opened.
    Leaf(Box<NodeKey>, String),
    /// "Loading…", or the error of the node above.
    Message(Box<NodeKey>),
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Self::Tables => "tables",
            Self::Views => "views",
            Self::Routines => "routines",
            Self::Sequences => "sequences",
            Self::Types => "types",
        }
    }
}

impl NodeKey {
    fn source(&self) -> &SourceId {
        match self {
            Self::Source(source)
            | Self::Schema(source, _)
            | Self::Group(source, ..)
            | Self::Table(source, ..)
            | Self::Index(source, ..)
            | Self::Routine(source, ..) => source,
            Self::Leaf(parent, _) | Self::Message(parent) => parent.source(),
        }
    }

    /// What has to be read before the children of this node are there.
    fn level(&self) -> Option<Level> {
        match self {
            Self::Source(_) => Some(Level::Schemas),
            Self::Schema(_, schema) => Some(Level::Objects(schema.clone())),
            Self::Table(_, schema, table) => Some(Level::Table(schema.clone(), table.clone())),
            Self::Group(..)
            | Self::Index(..)
            | Self::Routine(..)
            | Self::Leaf(..)
            | Self::Message(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
struct TreeRow {
    key: NodeKey,
    depth: usize,
    label: SharedString,
    detail: SharedString,
    icon: Option<IconName>,
    icon_color: Color,
    color: Color,
    /// `None` for a row without children.
    is_open: Option<bool>,
    /// How many of the schemas of a data source are shown.
    badge: Option<SharedString>,
}

/// The object that the selected row stands for.
enum Selected {
    Schema(String),
    Table(SourceId, String, String),
    Column(String, String, String),
    Index(String, String, String),
    Routine(SourceId, String, String, String),
}

struct OpenMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

pub struct DatabasePanel {
    focus_handle: FocusHandle,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    store: Entity<DatabaseStore>,
    open_nodes: HashSet<NodeKey>,
    /// Those that were open when their connection was closed by other properties.
    reopens: HashSet<SourceId>,
    rows: Vec<TreeRow>,
    selected: Option<NodeKey>,
    /// What went wrong with an action of this window.
    error: Option<SharedString>,
    menu: Option<OpenMenu>,
    scroll_handle: UniformListScrollHandle,
    /// What was typed to find a row.
    search: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl DatabasePanel {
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
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let store = DatabaseStore::of_project(&project, cx);
        let workspace = workspace.weak_handle();
        cx.new(|cx| {
            let focus_handle = cx.focus_handle();
            let subscriptions = vec![
                // What is typed later, somewhere else, is no part of the search.
                cx.on_focus_out(&focus_handle, window, |this: &mut Self, _, _, cx| {
                    if this.search.take().is_some() {
                        cx.notify();
                    }
                }),
                cx.observe(&store, |this: &mut Self, _, cx| this.rebuild(cx)),
                cx.subscribe(&store, |this, _, event, cx| {
                    if let StoreEvent::Opened(source) = event {
                        this.open_default_schema(source.clone(), cx);
                    }
                }),
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            ];
            let mut this = Self {
                focus_handle,
                project,
                workspace,
                store,
                open_nodes: HashSet::default(),
                reopens: HashSet::default(),
                rows: Vec::new(),
                selected: None,
                error: None,
                menu: None,
                scroll_handle: UniformListScrollHandle::new(),
                search: None,
                _subscriptions: subscriptions,
            };
            this.rebuild(cx);
            this
        })
    }

    fn open_default_schema(&mut self, source: SourceId, cx: &mut Context<Self>) {
        let default = self
            .store
            .read(cx)
            .source(&source)
            .and_then(|source| source.cache.snapshot().default_schema.clone());
        if self.reopens.remove(&source) {
            self.open_nodes.insert(NodeKey::Source(source.clone()));
        }
        if let Some(schema) = default {
            self.open_nodes.insert(NodeKey::Group(
                source.clone(),
                schema.clone(),
                Group::Tables,
            ));
            self.open_nodes.insert(NodeKey::Schema(source, schema));
        }
        self.rebuild(cx);
    }

    // The rows

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        let store = self.store.read(cx);
        // Other properties close the connection, and what was open would stand there empty.
        for source in store.sources().filter(|source| source.is_unread()) {
            if self.open_nodes.remove(&NodeKey::Source(source.id.clone())) {
                self.reopens.insert(source.id.clone());
            }
            self.open_nodes.retain(|node| *node.source() != source.id);
        }
        for source in store.sources() {
            let shown = store.options(&source.id).schemas;
            let view = store.tree_view(source.id.worktree_id);
            self.add_source(source, &shown, &view, &mut rows);
        }
        // The selection stays near when its row is gone.
        if let Some(selected) = &self.selected
            && !rows.iter().any(|row| row.key == *selected)
        {
            let index = self.selected_index().unwrap_or(0);
            self.selected = rows
                .get(index.min(rows.len().saturating_sub(1)))
                .map(|row| row.key.clone());
        }
        self.rows = rows;
        cx.notify();
    }

    /// The schemas of a data source that the user wants to see. All of them when the choice shows
    /// none.
    fn shown_schemas(source: &Source, shown: &ShownSchemas) -> Vec<Arc<Schema>> {
        let snapshot = source.cache.snapshot();
        let all: Vec<Arc<Schema>> = snapshot.schemas.iter().flatten().cloned().collect();
        let chosen: Vec<Arc<Schema>> = all
            .iter()
            .filter(|schema| match shown {
                ShownSchemas::All => true,
                ShownSchemas::Chosen(names) => names.contains(&schema.name),
                ShownSchemas::Default => snapshot.default_schema.as_ref() == Some(&schema.name),
            })
            .cloned()
            .collect();
        if chosen.is_empty() { all } else { chosen }
    }

    fn add_source(
        &self,
        source: &Source,
        shown: &ShownSchemas,
        view: &TreeView,
        rows: &mut Vec<TreeRow>,
    ) {
        let key = NodeKey::Source(source.id.clone());
        let (detail, is_open, color) = match &source.data.support {
            Support::Supported(settings) => {
                let detail = if settings.read_only {
                    format!("{}, read-only", settings.engine.name())
                } else {
                    settings.engine.name().to_string()
                };
                (detail, Some(self.open_nodes.contains(&key)), Color::Default)
            }
            Support::Unsupported(reason) => (reason.clone(), None, Color::Disabled),
        };
        let schemas = Self::shown_schemas(source, shown);
        let badge = source
            .cache
            .snapshot()
            .schemas
            .as_ref()
            .map(|all| SharedString::from(format!("{} of {}", schemas.len(), all.len())));
        rows.push(TreeRow {
            badge,
            key: key.clone(),
            depth: 0,
            label: source.name(),
            detail: detail.into(),
            icon: Some(IconName::Server),
            icon_color: if source.is_connected() {
                Color::Success
            } else {
                Color::Muted
            },
            color,
            is_open,
        });
        if is_open != Some(true) {
            return;
        }
        self.add_message(source, &key, 1, rows);
        for schema in &schemas {
            self.add_schema(source, schema, view, rows);
        }
    }

    /// The row that says that something is being read, or why it was not.
    fn add_message(&self, source: &Source, key: &NodeKey, depth: usize, rows: &mut Vec<TreeRow>) {
        let Some(level) = key.level() else {
            return;
        };
        let (label, color, icon) = if source.is_loading(&level) {
            ("Loading…".into(), Color::Muted, None)
        } else if let Some(error) = source.error(&level) {
            let text = error.message.replace('\n', " ");
            (text.into(), Color::Error, Some(IconName::Warning))
        } else {
            return;
        };
        rows.push(TreeRow {
            badge: None,
            key: NodeKey::Message(Box::new(key.clone())),
            depth,
            label,
            detail: SharedString::default(),
            icon,
            icon_color: Color::Error,
            color,
            is_open: None,
        });
    }

    fn add_schema(
        &self,
        source: &Source,
        schema: &Schema,
        view: &TreeView,
        rows: &mut Vec<TreeRow>,
    ) {
        let id = &source.id;
        let key = NodeKey::Schema(id.clone(), schema.name.clone());
        let is_open = self.open_nodes.contains(&key);
        rows.push(TreeRow {
            badge: None,
            key: key.clone(),
            depth: 1,
            label: schema.name.clone().into(),
            detail: SharedString::default(),
            icon: Some(IconName::Folder),
            icon_color: Color::Muted,
            color: if schema.is_system {
                Color::Muted
            } else {
                Color::Default
            },
            is_open: Some(is_open),
        });
        if !is_open {
            return;
        }
        self.add_message(source, &key, 2, rows);
        let Some(objects) = &schema.objects else {
            return;
        };
        let is_view =
            |table: &Table| matches!(table.kind, TableKind::View | TableKind::MaterializedView);
        for (group, count) in [
            (
                Group::Tables,
                objects
                    .tables
                    .iter()
                    .filter(|table| !is_view(table))
                    .count(),
            ),
            (
                Group::Views,
                objects.tables.iter().filter(|table| is_view(table)).count(),
            ),
            (Group::Routines, objects.routines.len()),
            (Group::Sequences, objects.sequences.len()),
            (Group::Types, objects.enums.len()),
        ] {
            let is_empty = count == 0;
            if view.hidden.contains(group.name())
                || is_empty && !(view.groups_by_kind && view.shows_empty_groups)
            {
                continue;
            }
            let key = NodeKey::Group(id.clone(), schema.name.clone(), group);
            let depth = if view.groups_by_kind {
                let is_open = self.open_nodes.contains(&key);
                rows.push(TreeRow {
                    badge: None,
                    key: key.clone(),
                    depth: 2,
                    label: group.name().into(),
                    detail: count.to_string().into(),
                    icon: None,
                    icon_color: Color::Muted,
                    color: if is_empty {
                        Color::Muted
                    } else {
                        Color::Default
                    },
                    is_open: (!is_empty).then_some(is_open),
                });
                if !is_open {
                    continue;
                }
                3
            } else {
                // Without the folders, the objects stand in the schema itself.
                2
            };
            match group {
                Group::Tables | Group::Views => {
                    for table in &objects.tables {
                        if is_view(table) == (group == Group::Views) {
                            self.add_table(source, &schema.name, table, depth, rows);
                        }
                    }
                }
                Group::Routines => {
                    for routine in &objects.routines {
                        let mut row = routine_row(id, &schema.name, routine);
                        row.depth = depth;
                        rows.push(row);
                    }
                }
                Group::Sequences => {
                    for name in &objects.sequences {
                        rows.push(leaf_row(&key, depth, name, String::new(), IconName::Hash));
                    }
                }
                Group::Types => {
                    for (name, values) in &objects.enums {
                        rows.push(leaf_row(
                            &key,
                            depth,
                            name,
                            values.join(", "),
                            IconName::ListTree,
                        ));
                    }
                }
            }
        }
        if objects.tables.is_empty()
            && objects.routines.is_empty()
            && objects.sequences.is_empty()
            && objects.enums.is_empty()
        {
            let mut row = leaf_row(&key, 2, "Nothing here", String::new(), IconName::Dash);
            row.icon = None;
            row.color = Color::Muted;
            rows.push(row);
        }
    }

    fn add_table(
        &self,
        source: &Source,
        schema: &str,
        table: &Table,
        depth: usize,
        rows: &mut Vec<TreeRow>,
    ) {
        let key = NodeKey::Table(source.id.clone(), schema.to_string(), table.name.clone());
        let is_open = self.open_nodes.contains(&key);
        let kind = match table.kind {
            TableKind::Table | TableKind::View => "",
            TableKind::MaterializedView => "materialized",
            TableKind::ForeignTable => "foreign",
            TableKind::VirtualTable => "virtual",
        };
        let detail = match &table.comment {
            Some(comment) if kind.is_empty() => one_comment(comment),
            Some(comment) => format!("{kind}, {}", one_comment(comment)),
            None => kind.to_string(),
        };
        rows.push(TreeRow {
            badge: None,
            key: key.clone(),
            depth,
            label: table.name.clone().into(),
            detail: detail.into(),
            icon: Some(
                if matches!(table.kind, TableKind::View | TableKind::MaterializedView) {
                    IconName::Eye
                } else {
                    IconName::Table
                },
            ),
            icon_color: Color::Muted,
            color: Color::Default,
            is_open: Some(is_open),
        });
        if !is_open {
            return;
        }
        let depth = depth + 1;
        self.add_message(source, &key, depth, rows);
        for column in table.columns.iter().flatten() {
            let mut detail = column.type_name.clone();
            if !column.is_nullable {
                detail.push_str(" not null");
            }
            if let Some(default) = &column.default {
                detail.push_str(if column.is_generated {
                    " generated as "
                } else {
                    " = "
                });
                detail.push_str(&one_comment(default));
            }
            let icon = if column.is_primary_key {
                IconName::Star
            } else {
                IconName::Dash
            };
            let mut row = leaf_row(&key, depth, &column.name, detail, icon);
            if column.is_primary_key {
                row.detail = format!("key, {}", row.detail).into();
                row.icon_color = Color::Accent;
            }
            rows.push(row);
        }
        for index in table.details.iter().flat_map(|details| &details.indexes) {
            let detail = if index.is_unique {
                format!("unique index, {}", one_comment(&index.definition))
            } else {
                format!("index, {}", one_comment(&index.definition))
            };
            let mut row = leaf_row(&key, depth, &index.name, detail, IconName::ListTree);
            row.key = NodeKey::Index(
                source.id.clone(),
                schema.to_string(),
                table.name.clone(),
                index.name.clone(),
            );
            rows.push(row);
        }
    }

    // The selection

    fn index_of(&self, key: &NodeKey) -> Option<usize> {
        self.rows.iter().position(|row| row.key == *key)
    }

    fn selected_index(&self) -> Option<usize> {
        self.index_of(self.selected.as_ref()?)
    }

    fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(index) {
            self.selected = Some(row.key.clone());
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn select(&mut self, key: NodeKey, cx: &mut Context<Self>) {
        if let Some(index) = self.index_of(&key) {
            self.select_index(index, cx);
        }
    }

    fn selected_source(&self) -> Option<SourceId> {
        if let Some(selected) = &self.selected {
            return Some(selected.source().clone());
        }
        // With one data source there is no doubt what is meant.
        let mut sources = self
            .rows
            .iter()
            .filter(|row| matches!(row.key, NodeKey::Source(_)));
        let first = sources.next()?;
        sources.next().is_none().then(|| first.key.source().clone())
    }

    /// The schema that the selected row is in.
    fn selected_schema(&self) -> Option<String> {
        fn schema_of(key: &NodeKey) -> Option<String> {
            match key {
                NodeKey::Source(_) => None,
                NodeKey::Schema(_, schema)
                | NodeKey::Group(_, schema, _)
                | NodeKey::Table(_, schema, _)
                | NodeKey::Index(_, schema, ..)
                | NodeKey::Routine(_, schema, ..) => Some(schema.clone()),
                NodeKey::Leaf(parent, _) | NodeKey::Message(parent) => schema_of(parent),
            }
        }
        schema_of(self.selected.as_ref()?)
    }

    /// The selected table, also when one of its columns is selected.
    fn selected_table(&self) -> Option<(SourceId, String, String)> {
        let key = match self.selected.as_ref()? {
            NodeKey::Leaf(parent, _) => parent.as_ref(),
            key => key,
        };
        match key {
            NodeKey::Table(source, schema, table) | NodeKey::Index(source, schema, table, _) => {
                Some((source.clone(), schema.clone(), table.clone()))
            }
            _ => None,
        }
    }

    fn selected_object(&self) -> Option<Selected> {
        match self.selected.as_ref()? {
            NodeKey::Schema(_, schema) => Some(Selected::Schema(schema.clone())),
            NodeKey::Table(source, schema, table) => Some(Selected::Table(
                source.clone(),
                schema.clone(),
                table.clone(),
            )),
            NodeKey::Index(_, schema, table, index) => Some(Selected::Index(
                schema.clone(),
                table.clone(),
                index.clone(),
            )),
            NodeKey::Routine(source, schema, name, arguments) => Some(Selected::Routine(
                source.clone(),
                schema.clone(),
                name.clone(),
                arguments.clone(),
            )),
            NodeKey::Leaf(parent, name) => match parent.as_ref() {
                NodeKey::Table(_, schema, table) => Some(Selected::Column(
                    schema.clone(),
                    table.clone(),
                    name.clone(),
                )),
                _ => None,
            },
            NodeKey::Source(_) | NodeKey::Group(..) | NodeKey::Message(_) => None,
        }
    }

    fn table_kind(&self, source: &SourceId, schema: &str, table: &str, cx: &App) -> TableKind {
        self.store
            .read(cx)
            .source(source)
            .and_then(|source| {
                let snapshot = source.cache.snapshot();
                snapshot
                    .table(Some(schema), table)
                    .map(|(_, table)| table.kind)
            })
            .unwrap_or(TableKind::Table)
    }

    // Speed search

    fn is_match(&self, row: &TreeRow) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| !matched_bytes(&row.label, search).is_empty())
    }

    /// Selects the next row that holds the typed text, from the selected one on.
    fn select_match(&mut self, forward: bool, includes_selected: bool, cx: &mut Context<Self>) {
        let count = self.rows.len();
        if count == 0 {
            return;
        }
        let start = self.selected_index().unwrap_or(0);
        let first = usize::from(!includes_selected);
        let found = (first..count)
            .map(|step| {
                if forward {
                    (start + step) % count
                } else {
                    (start + count - step % count) % count
                }
            })
            .find(|index| self.rows.get(*index).is_some_and(|row| self.is_match(row)));
        if let Some(found) = found {
            self.select_index(found, cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn speed_search(&self) -> Option<&str> {
        self.search.as_deref()
    }

    pub(crate) fn search_for(&mut self, text: &str, cx: &mut Context<Self>) {
        self.search.get_or_insert_default().push_str(text);
        self.select_match(true, true, cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if !self.focus_handle.is_focused(window)
            || modifiers.control
            || modifiers.alt
            || modifiers.platform
            || modifiers.function
        {
            return;
        }
        let Some(text) = event.keystroke.key_char.as_ref() else {
            return;
        };
        // A space alone is no start of a name.
        if text.chars().any(char::is_control) || self.search.is_none() && text.trim().is_empty() {
            return;
        }
        self.search_for(text, cx);
        cx.stop_propagation();
    }

    fn delete_from_search(
        &mut self,
        _: &SpeedSearchDelete,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(search) = &mut self.search {
            search.pop();
            if search.is_empty() {
                self.search = None;
            } else {
                self.select_match(true, true, cx);
            }
            cx.notify();
        }
    }

    fn cancel_search(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_some() {
            return self.select_match(true, false, cx);
        }
        let next = self.selected_index().map_or(0, |index| index + 1);
        self.select_index(next, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_some() {
            return self.select_match(false, false, cx);
        }
        let previous = self
            .selected_index()
            .map_or(0, |index| index.saturating_sub(1));
        self.select_index(previous, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select_index(0, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.select_index(self.rows.len().saturating_sub(1), cx);
    }

    fn select_child(&mut self, _: &SelectChild, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let Some(row) = self.rows.get(index) else {
            return;
        };
        match row.is_open {
            Some(false) => self.toggle(row.key.clone(), window, cx),
            Some(true) => self.select_index(index + 1, cx),
            None => {}
        }
    }

    fn select_parent(&mut self, _: &SelectParent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let Some(row) = self.rows.get(index) else {
            return;
        };
        if row.is_open == Some(true) {
            self.toggle(row.key.clone(), window, cx);
            return;
        }
        let depth = row.depth;
        let parent = self
            .rows
            .iter()
            .take(index)
            .rposition(|other| other.depth < depth);
        if let Some(parent) = parent {
            self.select_index(parent, cx);
        }
    }

    /// Opens or closes a node. Opening reads what is not known yet, and connects for it.
    pub(crate) fn toggle(&mut self, key: NodeKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_nodes.remove(&key) {
            self.rebuild(cx);
            return;
        }
        self.open_nodes.insert(key.clone());
        let is_known = {
            let store = self.store.read(cx);
            store.source(key.source()).is_some_and(|source| {
                let snapshot = source.cache.snapshot();
                match &key {
                    NodeKey::Source(_) => snapshot.schemas.is_some(),
                    NodeKey::Schema(_, schema) => snapshot
                        .schema(schema)
                        .is_some_and(|schema| schema.objects.is_some()),
                    NodeKey::Table(_, schema, table) => snapshot
                        .table(Some(schema), table)
                        .is_some_and(|(_, table)| table.details.is_some()),
                    _ => true,
                }
            })
        };
        if !is_known && let Some(level) = key.level() {
            self.store
                .update(cx, |store, cx| store.load(key.source(), level, window, cx));
        }
        self.rebuild(cx);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            cx.notify();
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        match &key {
            NodeKey::Table(..) | NodeKey::Leaf(..) | NodeKey::Index(..)
                if self.selected_table().is_some() =>
            {
                self.open_table(&OpenTable, window, cx)
            }
            // The message of an error: try again.
            NodeKey::Message(parent) => {
                if let Some(level) = parent.level() {
                    self.store.update(cx, |store, cx| {
                        store.load(parent.source(), level, window, cx)
                    });
                }
            }
            NodeKey::Source(source) => {
                let is_supported = self.store.read(cx).engine(source).is_some();
                if is_supported {
                    self.toggle(key, window, cx);
                }
            }
            NodeKey::Schema(..) | NodeKey::Group(..) => self.toggle(key, window, cx),
            NodeKey::Table(..) | NodeKey::Index(..) | NodeKey::Routine(..) | NodeKey::Leaf(..) => {}
        }
    }

    // The actions

    fn refresh(&mut self, _: &Refresh, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.store.update(cx, |store, cx| store.reload(cx));
        let Some(source) = self.selected_source() else {
            return;
        };
        self.open_nodes.insert(NodeKey::Source(source.clone()));
        self.store
            .update(cx, |store, cx| store.refresh(&source, window, cx));
    }

    pub(crate) fn open_table(
        &mut self,
        _: &OpenTable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, schema, table)) = self.selected_table() else {
            return;
        };
        let has_row_ids = self.store.read(cx).engine(&source) == Some(Engine::Sqlite)
            && self.table_kind(&source, &schema, &table, cx) == TableKind::Table;
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
                        data_editor::open_table(
                            workspace,
                            &store,
                            TableRequest {
                                source,
                                schema,
                                name: table,
                                has_row_ids,
                                filter: None,
                            },
                            window,
                            cx,
                        );
                    });
                })
                .log_err();
        });
    }

    /// Shows the results window and does something with it.
    fn with_results(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut ResultsPanel, &mut Window, &mut Context<ResultsPanel>) + 'static,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_in_main_window(window, cx, |workspace, window, cx| {
                        if let Some(panel) = workspace.focus_panel::<ResultsPanel>(window, cx) {
                            panel.update(cx, |panel, cx| action(panel, window, cx));
                        }
                    });
                })
                .log_err();
        });
    }

    fn open_console(&mut self, _: &OpenConsole, window: &mut Window, cx: &mut Context<Self>) {
        self.console(false, window, cx);
    }

    fn new_console(&mut self, _: &NewConsole, window: &mut Window, cx: &mut Context<Self>) {
        self.console(true, window, cx);
    }

    fn console(&mut self, is_new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.selected_source() else {
            self.fail("Select a data source first.", cx);
            return;
        };
        if self.store.read(cx).engine(&source).is_none() {
            self.fail("Feather cannot connect to this data source.", cx);
            return;
        }
        let schema = self.selected_schema();
        let store = self.store.clone();
        let open = with_editors(self.workspace.clone(), true, window, cx, |_, window, cx| {
            open_console(&store, source, schema, is_new, window, cx)
        })
        .unwrap_or_else(|error| Task::ready(Err(error)));
        cx.spawn(async move |this, cx| {
            if let Err(error) = open.await {
                // The window was closed when this fails.
                this.update(cx, |this, cx| {
                    this.fail(format!("The console did not open: {error:#}"), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn copy_name(&mut self, _: &CopyName, _: &mut Window, cx: &mut Context<Self>) {
        let name = match self.selected.as_ref() {
            Some(NodeKey::Source(source)) => self
                .store
                .read(cx)
                .source(source)
                .map(|source| source.name().to_string()),
            Some(NodeKey::Schema(_, name)) => Some(name.clone()),
            Some(NodeKey::Table(source, schema, name)) => {
                let engine = self.store.read(cx).engine(source);
                engine.map(|engine| {
                    format!("{}.{}", engine.identifier(schema), engine.identifier(name))
                })
            }
            Some(
                NodeKey::Routine(_, _, name, _)
                | NodeKey::Leaf(_, name)
                | NodeKey::Index(_, _, _, name),
            ) => Some(name.clone()),
            Some(NodeKey::Group(..) | NodeKey::Message(_)) | None => None,
        };
        if let Some(name) = name {
            cx.write_to_clipboard(ClipboardItem::new_string(name));
        }
    }

    fn copy_definition(&mut self, _: &CopyDefinition, window: &mut Window, cx: &mut Context<Self>) {
        let (source, schema, object) = match self.selected.as_ref() {
            Some(NodeKey::Routine(source, schema, name, arguments)) => {
                let kind = self
                    .store
                    .read(cx)
                    .source(source)
                    .and_then(|source| {
                        let snapshot = source.cache.snapshot();
                        let objects = snapshot.schema(schema)?.objects.clone()?;
                        objects
                            .routines
                            .iter()
                            .find(|routine| {
                                routine.name == *name && routine.arguments == *arguments
                            })
                            .map(|routine| routine.kind)
                    })
                    .unwrap_or(RoutineKind::Function);
                (
                    source.clone(),
                    schema.clone(),
                    SchemaObject::Routine {
                        name: name.clone(),
                        kind,
                        arguments: arguments.clone(),
                    },
                )
            }
            _ => match self.selected_table() {
                Some((source, schema, table)) => (source, schema, SchemaObject::Table(table)),
                None => return,
            },
        };
        let definition = self.store.update(cx, |store, cx| {
            store.definition(&source, schema, object, window, cx)
        });
        cx.spawn(async move |this, cx| {
            let result = definition.await;
            // The window was closed when this fails.
            this.update(cx, |this, cx| match result {
                Ok(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                Err(error) => this.fail(describe_error(&error), cx),
            })
            .ok();
        })
        .detach();
    }

    fn disconnect(&mut self, _: &Disconnect, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.selected_source() else {
            return;
        };
        self.after_transactions(source.clone(), window, cx, move |this, _, cx| {
            this.store
                .update(cx, |store, cx| store.disconnect(&source, cx));
            this.open_nodes.retain(|node| *node.source() != source);
            this.reopens.remove(&source);
            this.rebuild(cx);
        });
    }

    /// Does something that closes the connections of a data source.
    fn after_transactions(
        &mut self,
        source: SourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let sessions = self.store.read(cx).open_transactions(Some(&source), cx);
        cx.spawn_in(window, async move |this, cx| {
            if session::settle_transactions(sessions, cx).await {
                update_in(&this, cx, |this, window, cx| action(this, window, cx));
            }
        })
        .detach();
    }

    fn edit_data_source(
        &mut self,
        _: &EditDataSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.selected_source() else {
            return;
        };
        self.open_dialog(Some(source), window, cx);
    }

    fn open_dialog(&self, source: Option<SourceId>, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    DataSourceDialog::open(workspace, &store, source, None, window, cx)
                })
                .log_err();
        });
    }

    fn remove_data_source(
        &mut self,
        _: &RemoveDataSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only a data source goes away with this key, never a table.
        let Some(NodeKey::Source(id)) = self.selected.clone() else {
            return;
        };
        let Some(name) = self.store.read(cx).source(&id).map(Source::name) else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove the data source “{name}” from the project?"),
            Some("The database itself is not touched. The password that Feather stored for it is deleted."),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            update_in(&this, cx, |this, window, cx| {
                this.after_transactions(id.clone(), window, cx, move |this, _, cx| {
                    let removal = this.store.update(cx, |store, cx| store.remove(&id, cx));
                    cx.spawn(async move |this, cx| {
                        if let Err(error) = removal.await {
                            // The window was closed when this fails.
                            this.update(cx, |this, cx| {
                                this.fail(format!("The data source was not removed: {error:#}"), cx)
                            })
                            .ok();
                        }
                    })
                    .detach();
                });
            });
        })
        .detach();
    }

    fn export(&mut self, _: &Export, window: &mut Window, cx: &mut Context<Self>) {
        let Some((source, schema, table)) = self.selected_table() else {
            return;
        };
        let Some(engine) = self.store.read(cx).engine(&source) else {
            return;
        };
        let statement = browse_statement(engine, Some(&schema), &table, false);
        let label: SharedString = table.clone().into();
        let store = self.store.clone();
        self.with_results(window, cx, move |panel, window, cx| {
            let session = Session::new(&store, source, None, label.clone(), cx);
            panel.ask_for_export(
                label,
                statement,
                ExportFormat::Inserts {
                    engine,
                    schema: Some(schema),
                    table,
                },
                session,
                window,
                cx,
            );
        });
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }

    fn open_trust_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_worktree_trust_security_modal(true, window, cx)
                })
                .log_err();
        });
    }

    // Changes to the database

    /// The schema that a new object goes into: the selected one, else the default one.
    fn schema_for_new(&self, source: &SourceId, cx: &App) -> Option<String> {
        self.selected_schema().or_else(|| {
            self.store
                .read(cx)
                .source(source)?
                .cache
                .snapshot()
                .default_schema
                .clone()
        })
    }

    /// The source and its engine when it can be changed. Says why when not.
    fn writable_source(&mut self, cx: &mut Context<Self>) -> Option<(SourceId, Engine)> {
        let Some(source) = self.selected_source() else {
            self.fail("Select a data source first.", cx);
            return None;
        };
        match schema_changes::writable(&self.store, &source, cx) {
            Ok(engine) => Some((source, engine)),
            Err(reason) => {
                self.fail(reason, cx);
                None
            }
        }
    }

    fn ask(
        &self,
        source: SourceId,
        engine: Engine,
        asked: Asked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    SchemaDialog::open(workspace, store, source, engine, asked, window, cx)
                })
                .log_err();
        });
    }

    fn new_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((source, engine)) = self.writable_source(cx)
            && let Some(schema) = self.schema_for_new(&source, cx)
        {
            self.ask(source, engine, Asked::NewTable { schema }, window, cx);
        }
    }

    fn new_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((source, engine)) = self.writable_source(cx)
            && let Some(schema) = self.schema_for_new(&source, cx)
        {
            self.ask(source, engine, Asked::NewView { schema }, window, cx);
        }
    }

    fn new_schema(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((source, engine)) = self.writable_source(cx) {
            self.ask(source, engine, Asked::NewSchema, window, cx);
        }
    }

    fn new_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((source, schema, table)) = self.selected_table()
            && let Some((_, engine)) = self.writable_source(cx)
        {
            self.ask(
                source,
                engine,
                Asked::NewColumn { schema, table },
                window,
                cx,
            );
        }
    }

    fn new_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((source, schema, table)) = self.selected_table()
            && let Some((_, engine)) = self.writable_source(cx)
        {
            self.ask(
                source,
                engine,
                Asked::NewIndex { schema, table },
                window,
                cx,
            );
        }
    }

    fn rename(&mut self, _: &RenameObject, window: &mut Window, cx: &mut Context<Self>) {
        // The name of a data source is a field of its dialog.
        if let Some(NodeKey::Source(source)) = self.selected.clone() {
            self.open_dialog(Some(source), window, cx);
            return;
        }
        let Some(object) = self.selected_object() else {
            return;
        };
        let Some((source, engine)) = self.writable_source(cx) else {
            return;
        };
        let change = match object {
            Selected::Schema(schema) => SchemaChange::RenameSchema {
                new_name: schema.clone(),
                schema,
            },
            Selected::Table(source, schema, table) => SchemaChange::RenameTable {
                kind: self.table_kind(&source, &schema, &table, cx),
                new_name: table.clone(),
                schema,
                table,
            },
            Selected::Column(schema, table, column) => SchemaChange::RenameColumn {
                new_name: column.clone(),
                schema,
                table,
                column,
            },
            Selected::Index(schema, table, index) => SchemaChange::RenameIndex {
                new_name: index.clone(),
                schema,
                table,
                index,
            },
            Selected::Routine(..) => return,
        };
        // Asked before the dialog opens, so that no dialog is filled in for nothing.
        if let Err(reason) = change_statement(engine, &change) {
            self.fail(reason, cx);
            return;
        }
        self.ask(source, engine, Asked::Rename(change), window, cx);
    }

    fn modify_table(&mut self, _: &ModifyTable, window: &mut Window, cx: &mut Context<Self>) {
        let Some((source, schema, table)) = self.selected_table() else {
            return;
        };
        let Some((_, engine)) = self.writable_source(cx) else {
            return;
        };
        let details = self.store.update(cx, |store, cx| {
            store.table(&source, schema.clone(), table, window, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let details = details.await;
            update_in(&this, cx, |this, window, cx| match details {
                Ok(table) => this.ask(
                    source,
                    engine,
                    Asked::ModifyTable { schema, table },
                    window,
                    cx,
                ),
                Err(error) => this.fail(describe_error(&error), cx),
            });
        })
        .detach();
    }

    fn truncate(&mut self, _: &TruncateTable, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Selected::Table(source, schema, table)) = self.selected_object() else {
            return;
        };
        if matches!(
            self.table_kind(&source, &schema, &table, cx),
            TableKind::View | TableKind::MaterializedView
        ) {
            self.fail("A view holds no rows of its own.", cx);
            return;
        }
        let title = format!("Truncate the table “{table}”?");
        let counted = Some((schema.clone(), table.clone()));
        let change = SchemaChange::TruncateTable { schema, table };
        self.confirm_change(change, title, counted, "Truncate", window, cx);
    }

    fn drop_selected(&mut self, _: &DropObject, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.selected, Some(NodeKey::Source(_))) {
            self.remove_data_source(&RemoveDataSource, window, cx);
            return;
        }
        let Some(object) = self.selected_object() else {
            return;
        };
        let (change, title, counted) = match object {
            Selected::Schema(schema) => (
                SchemaChange::DropSchema {
                    schema: schema.clone(),
                },
                format!("Drop the schema “{schema}”?"),
                None,
            ),
            Selected::Table(source, schema, table) => {
                let kind = self.table_kind(&source, &schema, &table, cx);
                let is_view = matches!(kind, TableKind::View | TableKind::MaterializedView);
                let word = if is_view { "view" } else { "table" };
                (
                    SchemaChange::DropTable {
                        schema: schema.clone(),
                        table: table.clone(),
                        kind,
                    },
                    format!("Drop the {word} “{table}”?"),
                    (!is_view).then_some((schema, table)),
                )
            }
            Selected::Column(schema, table, column) => (
                SchemaChange::DropColumn {
                    schema: schema.clone(),
                    table: table.clone(),
                    column: column.clone(),
                },
                format!("Drop the column “{column}” of “{table}”?"),
                Some((schema, table)),
            ),
            Selected::Index(schema, table, index) => (
                SchemaChange::DropIndex {
                    schema,
                    table,
                    index: index.clone(),
                },
                format!("Drop the index “{index}”?"),
                None,
            ),
            Selected::Routine(..) => {
                self.fail("Feather does not drop routines. Use a console.", cx);
                return;
            }
        };
        self.confirm_change(change, title, counted, "Drop", window, cx);
    }

    /// Shows the statement and what it takes with it, and runs it after a yes.
    fn confirm_change(
        &mut self,
        change: SchemaChange,
        title: String,
        counted: Option<(String, String)>,
        verb: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, engine)) = self.writable_source(cx) else {
            return;
        };
        let statement = match change_statement(engine, &change) {
            Ok(statement) => statement,
            Err(reason) => return self.fail(reason, cx),
        };
        let rows = counted.map(|(schema, table)| {
            self.store.update(cx, |store, cx| {
                store.with_schema_connection(&source, window, cx, async move |connection, _| {
                    row_count(&connection, &schema, &table).await
                })
            })
        });
        let lost = match &change {
            SchemaChange::DropSchema { schema } => {
                let tables = self.store.read(cx).source(&source).and_then(|source| {
                    let snapshot = source.cache.snapshot();
                    Some(snapshot.schema(schema)?.objects.as_ref()?.tables.len())
                });
                match tables {
                    Some(1) => "It holds 1 table or view. ".to_string(),
                    Some(tables) => format!("It holds {tables} tables and views. "),
                    None => "Everything in it goes with it. ".to_string(),
                }
            }
            SchemaChange::DropIndex { .. } => "The rows stay. ".to_string(),
            _ => String::new(),
        };
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let rows = match rows {
                Some(rows) => match rows.await {
                    Ok(rows) => format!("The table holds {}. ", count_of("row", rows)),
                    Err(error) => format!("Feather could not count its rows: {}. ", error.message),
                },
                None => String::new(),
            };
            let detail = format!("{rows}{lost}This cannot be undone.\n\n{statement}");
            let answer = cx.prompt(
                PromptLevel::Warning,
                &title,
                Some(&detail),
                &[verb, "Cancel"],
            );
            if answer.await != Ok(0) {
                return;
            }
            let Ok(run) = cx.update(|window, cx| {
                schema_changes::run_change(&store, source, vec![statement], window, cx)
            }) else {
                return;
            };
            if let Err(error) = run.await {
                update_in(&this, cx, |this, _, cx| {
                    this.fail(describe_error(&error), cx)
                });
            }
        })
        .detach();
    }

    fn import_csv(&mut self, _: &ImportCsv, window: &mut Window, cx: &mut Context<Self>) {
        let Some((source, schema, table)) = self.selected_table() else {
            return;
        };
        if self.writable_source(cx).is_none() {
            return;
        }
        let import = import_dialog::open_import(
            self.workspace.clone(),
            self.store.clone(),
            source,
            schema,
            table,
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if let Err(message) = import.await {
                // The window was closed when this fails.
                this.update(cx, |this, cx| this.fail(message, cx)).ok();
            }
        })
        .detach();
    }

    fn copy_table(&mut self, _: &CopyTable, window: &mut Window, cx: &mut Context<Self>) {
        let Some((source, schema, table)) = self.selected_table() else {
            return;
        };
        if let Err(error) = self
            .store
            .update(cx, |store, cx| store.check_trust(source.worktree_id, cx))
        {
            return self.fail(error.message, cx);
        }
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    CopyDialog::open(workspace, store, source, schema, table, window, cx)
                })
                .log_err();
        });
    }

    /// The tables of the selected schema, or the selected table with those that its keys join.
    fn show_diagram(&mut self, _: &ShowDiagram, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.selected_source() else {
            return;
        };
        if self.store.read(cx).engine(&source).is_none() {
            return;
        }
        let table = self.selected_table().map(|(_, _, table)| table);
        // Without one, the diagram takes the default schema once it is connected.
        let schema = self.selected_schema();
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
                        diagram_view::open(workspace, &store, source, schema, table, window, cx)
                    });
                })
                .log_err();
        });
    }

    fn render_view_options(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = self
            .selected_source()
            .map(|source| source.worktree_id)
            .or_else(|| self.store.read(cx).first_folder())
            .map(|worktree_id| self.store.read(cx).tree_view(worktree_id))
            .unwrap_or_default();
        let store = self.store.clone();
        PopoverMenu::new("database-view-options")
            .trigger_with_tooltip(
                ToolWindowHeader::button("database-view-options-button", IconName::Eye)
                    .aria_label("View Options")
                    .tab_index(0isize),
                Tooltip::text("View Options"),
            )
            .anchor(Anchor::TopLeft)
            .menu(move |window, cx| {
                let view = view.clone();
                let store = store.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    let entry =
                        |menu: ContextMenu, label: &'static str, is_on: bool, changed: TreeView| {
                            let store = store.clone();
                            menu.toggleable_entry(
                                label,
                                is_on,
                                IconPosition::Start,
                                None,
                                move |_, cx| {
                                    store.update(cx, |store, cx| store.set_tree_view(&changed, cx));
                                },
                            )
                        };
                    let mut grouped = view.clone();
                    grouped.groups_by_kind = !view.groups_by_kind;
                    let mut menu = entry(
                        menu.header("View in Groups"),
                        "Schema Objects",
                        view.groups_by_kind,
                        grouped,
                    );
                    let mut empty = view.clone();
                    empty.shows_empty_groups = !view.shows_empty_groups;
                    menu = entry(
                        menu.header("Show Elements"),
                        "Empty Groups",
                        view.shows_empty_groups,
                        empty,
                    );
                    menu = menu.header("Filter");
                    for (label, group) in [
                        ("Tables", Group::Tables),
                        ("Views", Group::Views),
                        ("Routines", Group::Routines),
                        ("Sequences", Group::Sequences),
                        ("Types", Group::Types),
                    ] {
                        let is_shown = !view.hidden.contains(group.name());
                        let mut changed = view.clone();
                        if is_shown {
                            changed.hidden.insert(group.name().to_string());
                        } else {
                            changed.hidden.remove(group.name());
                        }
                        menu = entry(menu, label, is_shown, changed);
                    }
                    menu
                }))
            })
    }

    fn go_to_ddl(&mut self, _: &GoToDdl, window: &mut Window, cx: &mut Context<Self>) {
        let Some((source, schema, object, name)) = self.selected_definition(cx) else {
            return;
        };
        let definition = self.store.update(cx, |store, cx| {
            store.definition(&source, schema, object, window, cx)
        });
        self.open_statement(definition, format!("{name} (DDL)"), true, window, cx);
    }

    fn generate_sql(&mut self, _: &GenerateSql, window: &mut Window, cx: &mut Context<Self>) {
        let (source, schema, object, name) = match self.selected_definition(cx) {
            Some((source, schema, object, name)) => (source, schema, Some(object), name),
            None => match self.selected.clone() {
                Some(NodeKey::Schema(source, schema)) => (source, schema.clone(), None, schema),
                _ => return,
            },
        };
        let statements =
            schema_changes::generate_sql(&self.store, &source, schema, object, window, cx);
        self.open_statement(statements, format!("{name}.sql"), false, window, cx);
    }

    fn open_statement(
        &mut self,
        statement: Task<Result<String, DatabaseError>>,
        title: String,
        is_read_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| match statement.await {
            Ok(text) => {
                update_in(&workspace, cx, |workspace, window, cx| {
                    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
                        schema_changes::open_text(workspace, title, text, is_read_only, window, cx)
                    });
                });
            }
            Err(error) => {
                update_in(&this, cx, |this, _, cx| {
                    this.fail(describe_error(&error), cx)
                });
            }
        })
        .detach();
    }

    /// The object whose statement the selected row stands for, with its name.
    fn selected_definition(&self, cx: &App) -> Option<(SourceId, String, SchemaObject, String)> {
        if let Some(Selected::Routine(source, schema, name, arguments)) = self.selected_object() {
            let kind = self
                .store
                .read(cx)
                .source(&source)
                .and_then(|source| {
                    let snapshot = source.cache.snapshot();
                    let objects = snapshot.schema(&schema)?.objects.clone()?;
                    objects
                        .routines
                        .iter()
                        .find(|routine| routine.name == name && routine.arguments == arguments)
                        .map(|routine| routine.kind)
                })
                .unwrap_or(RoutineKind::Function);
            let object = SchemaObject::Routine {
                name: name.clone(),
                kind,
                arguments,
            };
            return Some((source, schema, object, name));
        }
        let (source, schema, table) = self.selected_table()?;
        Some((source, schema, SchemaObject::Table(table.clone()), table))
    }

    // The menus

    fn open_new_menu(&mut self, _: &NewObject, window: &mut Window, cx: &mut Context<Self>) {
        let has_table = self.selected_table().is_some();
        let engine = self
            .selected_source()
            .and_then(|source| self.store.read(cx).engine(&source));
        let focus_handle = self.focus_handle.clone();
        let view = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            add_new_entries(
                menu.context(focus_handle).header("New"),
                has_table,
                engine,
                view,
            )
        });
        let position = self.selection_position();
        self.show_menu(menu, position, window, cx);
    }

    /// Where the selected row is, for a menu that the keyboard opens.
    fn selection_position(&self) -> Point<Pixels> {
        let handle = self.scroll_handle.0.borrow().base_handle.clone();
        let bounds = handle.bounds();
        let row_height = self
            .scroll_handle
            .0
            .borrow()
            .last_item_size
            .map_or(px(24.), |size| {
                size.contents.height / self.rows.len().max(1) as f32
            });
        let row = self.selected_index().unwrap_or(0);
        let y = bounds.origin.y + handle.offset().y + row_height * (row + 1);
        point(
            bounds.origin.x + px(24.),
            y.max(bounds.origin.y).min(bounds.bottom()),
        )
    }

    fn open_context_menu(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self.selection_position();
        self.open_menu_at(position, window, cx);
    }

    fn open_menu_at(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_handle = self.focus_handle.clone();
        let selected = self.selected.clone();
        let has_table = self.selected_table().is_some();
        let source = self.selected_source();
        let engine = source
            .as_ref()
            .and_then(|source| self.store.read(cx).engine(source));
        let is_supported = engine.is_some();
        let consoles = match &source {
            Some(source) if is_supported => self.store.read(cx).console_files(source),
            _ => Vec::new(),
        };
        let store = self.store.clone();
        let view = cx.weak_entity();
        let is_table = matches!(selected, Some(NodeKey::Table(..)));
        let is_schema = matches!(selected, Some(NodeKey::Schema(..)));
        let is_routine = matches!(selected, Some(NodeKey::Routine(..)));
        let can_change = self.selected_object().is_some() && !is_routine;
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.context(focus_handle.clone());
            // The submenu below takes the handle with it.
            let diagram_focus = focus_handle.clone();
            menu = menu
                .submenu("New", move |menu, _, _| {
                    add_new_entries(
                        menu.context(focus_handle.clone()),
                        has_table,
                        engine,
                        view.clone(),
                    )
                })
                .separator();
            if has_table {
                menu = menu
                    .action("Open Table", OpenTable.boxed_clone())
                    .action("Modify Table…", ModifyTable.boxed_clone());
            }
            if has_table || is_routine {
                menu = menu.action("Go to DDL", GoToDdl.boxed_clone());
            }
            if has_table || is_routine || is_schema {
                menu = menu.action("SQL Generator…", GenerateSql.boxed_clone());
            }
            if can_change || matches!(selected, Some(NodeKey::Source(_))) {
                menu = menu.action("Rename…", RenameObject.boxed_clone());
            }
            if is_supported {
                menu = menu
                    .separator()
                    .action("Open Console", OpenConsole.boxed_clone())
                    .action("New Console", NewConsole.boxed_clone());
                for path in consoles {
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let store = store.clone();
                    menu = menu.entry(name, None, move |window, cx| {
                        open_console_file(&store, path.clone(), window, cx);
                    });
                }
            }
            if has_table {
                menu = menu
                    .separator()
                    .action("Copy Table to…", CopyTable.boxed_clone())
                    .action("Import Data from CSV…", ImportCsv.boxed_clone())
                    .action("Export…", Export.boxed_clone());
            }
            if is_supported && !is_routine {
                menu = menu.submenu("Diagrams", move |menu, _, _| {
                    menu.context(diagram_focus.clone())
                        .action("Show Diagram", ShowDiagram.boxed_clone())
                });
            }
            if is_table {
                menu = menu.action("Truncate…", TruncateTable.boxed_clone());
            }
            if can_change {
                menu = menu.action("Drop…", DropObject.boxed_clone());
            }
            menu = menu.separator();
            if is_supported {
                menu = menu.action("Refresh", Refresh.boxed_clone());
            }
            if matches!(selected, Some(ref key) if !matches!(key, NodeKey::Message(_) | NodeKey::Group(..)))
            {
                menu = menu.action("Copy Name", CopyName.boxed_clone());
            }
            if has_table || is_routine {
                menu = menu.action("Copy Definition", CopyDefinition.boxed_clone());
            }
            if source.is_some() {
                menu = menu.action("Properties…", EditDataSource.boxed_clone());
            }
            if is_supported {
                menu = menu.action("Disconnect", Disconnect.boxed_clone());
            }
            if matches!(selected, Some(NodeKey::Source(_))) {
                menu = menu.action("Remove…", RemoveDataSource.boxed_clone());
            }
            menu
        });
        self.show_menu(menu, position, window, cx);
    }

    /// Which schemas of a data source the tree shows.
    fn open_schema_menu(
        &mut self,
        source: SourceId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (options, all, shown) = {
            let store = self.store.read(cx);
            let options = store.options(&source);
            let Some(found) = store.source(&source) else {
                return;
            };
            let all: Vec<String> = found
                .cache
                .snapshot()
                .schemas
                .iter()
                .flatten()
                .map(|schema| schema.name.clone())
                .collect();
            let shown: Vec<String> = Self::shown_schemas(found, &options.schemas)
                .iter()
                .map(|schema| schema.name.clone())
                .collect();
            (options, all, shown)
        };
        let store = self.store.clone();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let choose = |schemas: ShownSchemas| {
                let store = store.clone();
                let source = source.clone();
                let mut options = options.clone();
                options.schemas = schemas;
                move |_: &mut Window, cx: &mut App| {
                    store.update(cx, |store, cx| {
                        store.set_options(&source, options.clone(), cx)
                    });
                }
            };
            let mut menu = menu
                .header("Schemas")
                .toggleable_entry(
                    "All Schemas",
                    options.schemas == ShownSchemas::All,
                    IconPosition::Start,
                    None,
                    choose(ShownSchemas::All),
                )
                .toggleable_entry(
                    "Default Schema",
                    options.schemas == ShownSchemas::Default,
                    IconPosition::Start,
                    None,
                    choose(ShownSchemas::Default),
                )
                .separator();
            for name in all {
                let is_shown = shown.contains(&name);
                let mut chosen = shown.clone();
                if is_shown {
                    chosen.retain(|other| *other != name);
                } else {
                    chosen.push(name.clone());
                }
                menu = menu.toggleable_entry(
                    name,
                    is_shown,
                    IconPosition::Start,
                    None,
                    choose(ShownSchemas::Chosen(chosen)),
                );
            }
            menu
        });
        self.show_menu(menu, position, window, cx);
    }

    fn show_menu(
        &mut self,
        menu: Entity<ContextMenu>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu_focus_handle = menu.focus_handle(cx);
        window.defer(cx, move |window, cx| window.focus(&menu_focus_handle, cx));
        let subscription =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    window.focus(&this.focus_handle, cx);
                }
                this.menu = None;
                cx.notify();
            });
        self.menu = Some(OpenMenu {
            menu,
            position,
            _subscription: subscription,
        });
        cx.notify();
    }

    // Drawing

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.rows.get(index)?;
        let is_selected = self.selected.as_ref() == Some(&row.key);
        let tooltip: SharedString = if row.detail.is_empty() {
            row.label.clone()
        } else {
            format!("{}\n{}", row.label, row.detail).into()
        };
        let toggled = row.key.clone();
        Some(
            tree_row(ListItem::new(("database-node", index)), row.depth, cx)
                .aria_label(row.label.clone())
                .spacing(ListItemSpacing::Dense)
                .toggle_state(is_selected)
                .toggle(row.is_open)
                .always_show_disclosure_icon(true)
                .on_toggle(
                    cx.listener(move |this, _, window, cx| {
                        this.toggle(toggled.clone(), window, cx)
                    }),
                )
                .start_slot::<Icon>(
                    row.icon
                        .map(|icon| Icon::new(icon).size(IconSize::Small).color(row.icon_color)),
                )
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .child(
                            HighlightedLabel::new(
                                row.label.clone(),
                                self.search.as_ref().map_or_else(Vec::new, |search| {
                                    matched_bytes(&row.label, search)
                                }),
                            )
                            .single_line()
                            .color(row.color)
                            // An error is longer than the panel is wide. The tooltip has all of it.
                            .when(matches!(row.key, NodeKey::Message(_)), |label| {
                                label.truncate()
                            }),
                        )
                        .child(
                            Label::new(row.detail.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .single_line()
                                .truncate(),
                        )
                        .children(row.badge.clone().map(|badge| {
                            let source = row.key.source().clone();
                            Button::new(("database-schemas", index), badge)
                                .label_size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .tooltip(Tooltip::text("Schemas that are shown"))
                                .on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        // The row behind the button would open or close.
                                        cx.stop_propagation();
                                        this.open_schema_menu(
                                            source.clone(),
                                            event.position(),
                                            window,
                                            cx,
                                        )
                                    },
                                ))
                        })),
                )
                .tooltip(Tooltip::text(tooltip))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.search = None;
                    this.select_index(index, cx);
                    window.focus(&this.focus_handle, cx);
                    if event.click_count() > 1 {
                        this.confirm(&Confirm, window, cx);
                    }
                }))
                .on_secondary_mouse_down(cx.listener(
                    move |this, event: &MouseDownEvent, window, cx| {
                        this.select_index(index, cx);
                        window.focus(&this.focus_handle, cx);
                        this.open_menu_at(event.position, window, cx);
                    },
                ))
                .into_any_element(),
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_source = self
            .selected_source()
            .is_some_and(|source| self.store.read(cx).engine(&source).is_some());
        let focus_handle = self.focus_handle.clone();
        let button = |id: &'static str,
                      icon: IconName,
                      label: &'static str,
                      action: Box<dyn Action>,
                      is_enabled: bool| {
            let tooltip_action = action.boxed_clone();
            let focus_handle = focus_handle.clone();
            ToolWindowHeader::button(id, icon)
                .aria_label(label)
                .tab_index(0isize)
                .disabled(!is_enabled)
                .tooltip(move |_, cx| Tooltip::for_action(label, &*tooltip_action, cx))
                .on_click(move |_, window, cx| focus_handle.dispatch_action(&*action, window, cx))
        };
        ToolWindowHeader::new("database-header")
            .title("Database")
            .action(button(
                "new-data-source",
                IconName::Plus,
                "New",
                Box::new(NewObject),
                true,
            ))
            .action(button(
                "refresh-database",
                IconName::RotateCw,
                "Refresh",
                Box::new(Refresh),
                has_source,
            ))
            // These four give way in a narrow tool window. The menu of the tree has them too.
            .minor_action(button(
                "open-database-console",
                IconName::Terminal,
                "Open Console",
                Box::new(OpenConsole),
                has_source,
            ))
            .minor_action(button(
                "open-database-table",
                IconName::Table,
                "Open Table",
                Box::new(OpenTable),
                self.selected_table().is_some(),
            ))
            .minor_action(button(
                "disconnect-database",
                IconName::Disconnected,
                "Disconnect",
                Box::new(Disconnect),
                has_source,
            ))
            .minor_action(button(
                "edit-data-source",
                IconName::Settings,
                "Properties…",
                Box::new(EditDataSource),
                self.selected_source().is_some(),
            ))
            .action(self.render_view_options(cx))
            // Feather: Options and Hide, as every tool window has them.
            .action(workspace::tool_window_actions(cx.entity_id(), cx))
    }

    fn render_messages(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let store = self.store.read(cx);
        let mut messages = Vec::new();
        if store.has_restricted_folders(cx) {
            messages.push(
                Banner::new()
                    .severity(Severity::Warning)
                    .wrap_content(true)
                    .child(Label::new(NOT_TRUSTED).size(LabelSize::Small))
                    .action_slot(
                        Button::new("trust-project", "Trust…")
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_trust_dialog(window, cx)
                            })),
                    )
                    .into_any_element(),
            );
        }
        for error in store.file_errors() {
            messages.push(
                Banner::new()
                    .severity(Severity::Error)
                    .child(
                        Label::new(format!("The data sources cannot be read. {error}"))
                            .size(LabelSize::Small),
                    )
                    .into_any_element(),
            );
        }
        if let Some(error) = &self.error {
            messages.push(
                Banner::new()
                    .severity(Severity::Error)
                    .child(Label::new(error.clone()).size(LabelSize::Small))
                    .action_slot(
                        IconButton::new("close-database-error", IconName::Close)
                            .icon_size(IconSize::Small)
                            .aria_label("Close")
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        messages
    }

    fn empty_sentence(&self, cx: &App) -> &'static str {
        let store = self.store.read(cx);
        if !store.is_supported(cx) {
            "Database tools only work for projects on this computer."
        } else if store.first_folder().is_none() {
            "Open a folder to see its data sources."
        } else if !store.is_loaded() {
            "Reading the data sources…"
        } else {
            "The project has no data source. Add one with the plus button."
        }
    }

    #[cfg(test)]
    pub(crate) fn labels(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| {
                let mut text = "  ".repeat(row.depth);
                text.push_str(&row.label);
                if !row.detail.is_empty() {
                    text.push_str(&format!(" ({})", row.detail));
                }
                text
            })
            .collect()
    }
}

/// The bytes of `label` that hold the searched text, without regard to case. Empty when it is not
/// in the label.
fn matched_bytes(label: &str, search: &str) -> Vec<usize> {
    let wanted: Vec<char> = search.chars().flat_map(char::to_lowercase).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    label
        .char_indices()
        .find_map(|(start, _)| {
            let mut matched = Vec::new();
            let mut left = wanted.iter();
            for (offset, character) in label.get(start..)?.char_indices() {
                for lower in character.to_lowercase() {
                    if left.next() != Some(&lower) {
                        return None;
                    }
                }
                matched.push(start + offset);
                if left.len() == 0 {
                    return Some(matched);
                }
            }
            None
        })
        .unwrap_or_default()
}

fn add_new_entries(
    menu: ContextMenu,
    has_table: bool,
    engine: Option<Engine>,
    view: WeakEntity<DatabasePanel>,
) -> ContextMenu {
    type Make = fn(&mut DatabasePanel, &mut Window, &mut Context<DatabasePanel>);
    let mut menu = menu.action("Data Source…", NewDataSource.boxed_clone());
    let Some(engine) = engine else {
        return menu;
    };
    menu = menu
        .action("Query Console", NewConsole.boxed_clone())
        .separator();
    let mut entries: Vec<(&'static str, Make)> = vec![("Table…", DatabasePanel::new_table)];
    if has_table {
        entries.push(("Column…", DatabasePanel::new_column));
        entries.push(("Index…", DatabasePanel::new_index));
    }
    entries.push(("View…", DatabasePanel::new_view));
    if engine != Engine::Sqlite {
        entries.push(("Schema…", DatabasePanel::new_schema));
    }
    for (label, make) in entries {
        let view = view.clone();
        menu = menu.entry(label, None, move |window, cx| {
            view.update(cx, |panel, cx| make(panel, window, cx))
                .log_err();
        });
    }
    menu
}

fn routine_row(source: &SourceId, schema: &str, routine: &Routine) -> TreeRow {
    let returns = match &routine.returns {
        Some(returns) => format!("({}) {returns}", routine.arguments),
        None => format!("({})", routine.arguments),
    };
    TreeRow {
        badge: None,
        key: NodeKey::Routine(
            source.clone(),
            schema.to_string(),
            routine.name.clone(),
            routine.arguments.clone(),
        ),
        depth: 3,
        label: routine.name.clone().into(),
        detail: returns.into(),
        icon: Some(IconName::Code),
        icon_color: Color::Muted,
        color: Color::Default,
        is_open: None,
    }
}

fn leaf_row(parent: &NodeKey, depth: usize, name: &str, detail: String, icon: IconName) -> TreeRow {
    TreeRow {
        badge: None,
        key: NodeKey::Leaf(Box::new(parent.clone()), name.to_string()),
        depth,
        label: name.to_string().into(),
        detail: detail.into(),
        icon: Some(icon),
        icon_color: Color::Muted,
        color: Color::Default,
        is_open: None,
    }
}

fn one_comment(text: &str) -> String {
    crate::one_line(text, 120)
}

impl EventEmitter<PanelEvent> for DatabasePanel {}

impl Focusable for DatabasePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DatabasePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.rows.is_empty() {
            empty_state(self.empty_sentence(cx)).into_any_element()
        } else {
            let list = uniform_list(
                "database-nodes",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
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
            .id("database-panel")
            .key_context(PANEL_KEY)
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::select_child))
            .on_action(cx.listener(Self::select_parent))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::open_table))
            .on_action(cx.listener(Self::open_console))
            .on_action(cx.listener(Self::new_console))
            .on_action(cx.listener(Self::copy_name))
            .on_action(cx.listener(Self::copy_definition))
            .on_action(cx.listener(Self::disconnect))
            .on_action(cx.listener(Self::edit_data_source))
            .on_action(cx.listener(Self::remove_data_source))
            .on_action(cx.listener(Self::export))
            .on_action(cx.listener(Self::open_context_menu))
            .on_action(cx.listener(Self::open_new_menu))
            .on_action(cx.listener(Self::rename))
            .on_action(cx.listener(Self::modify_table))
            .on_action(cx.listener(Self::truncate))
            .on_action(cx.listener(Self::drop_selected))
            .on_action(cx.listener(Self::import_csv))
            .on_action(cx.listener(Self::copy_table))
            .on_action(cx.listener(Self::show_diagram))
            .on_action(cx.listener(Self::go_to_ddl))
            .on_action(cx.listener(Self::generate_sql))
            .on_action(cx.listener(Self::delete_from_search))
            .on_action(cx.listener(Self::cancel_search))
            .on_key_down(cx.listener(Self::key_down))
            .child(self.render_header(cx))
            .children(self.render_messages(cx))
            .children(self.search.clone().map(|search| {
                h_flex()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .child(
                        Icon::new(IconName::MagnifyingGlass)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(Label::new(search).size(LabelSize::Small))
                    .when(!self.rows.iter().any(|row| self.is_match(row)), |this| {
                        this.child(
                            Label::new("Nothing matches")
                                .size(LabelSize::Small)
                                .color(Color::Error),
                        )
                    })
            }))
            .child(content)
            .children(self.menu.as_ref().map(|menu| {
                deferred(
                    anchored()
                        .position(menu.position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl Panel for DatabasePanel {
    fn persistent_name() -> &'static str {
        "Database Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        DatabaseSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            settings.database.get_or_insert_default().dock = Some(content_position(position));
        });
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        let settings = DatabaseSettings::get_global(cx);
        match self.position(window, cx) {
            DockPosition::Left | DockPosition::Right => settings.default_width,
            DockPosition::Bottom => settings.default_height,
        }
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        DatabaseSettings::get_global(cx)
            .button
            .then_some(IconName::Server)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Database")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        11
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.database.get_or_insert_default().button = Some(false);
        }))
    }
}
