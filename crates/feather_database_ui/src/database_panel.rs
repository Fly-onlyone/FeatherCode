//! The Database window: the data sources of the project with their schemas, tables and columns.
//! Nothing connects before the user opens a data source or runs something.

use crate::{
    CopyDefinition, CopyName, Disconnect, EditDataSource, Export, NewConsole, NewDataSource,
    OpenConsole, OpenContextMenu, OpenTable, Refresh, RemoveDataSource, ToggleFocus,
    console::{open_console, open_console_file},
    data_source_dialog::DataSourceDialog,
    database_settings::{DatabaseSettings, content_position},
    describe_error,
    results_panel::ResultsPanel,
    session::{self, Session},
    store::{DatabaseStore, Level, NOT_TRUSTED, Source, SourceId, StoreEvent},
    update_in,
};
use anyhow::Result;
use collections::HashSet;
use feather_database::{
    Engine, ExportFormat, Support, browse_statement,
    schema::{Routine, RoutineKind, Schema, SchemaObject, Table, TableKind},
};
use feather_shell::{empty_state, tree_row, tree_side_padding};
use gpui::{
    Action, Anchor, AnyElement, App, AsyncWindowContext, ClickEvent, ClipboardItem, Context,
    DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, MouseDownEvent, Pixels, Point,
    PromptLevel, Render, ScrollStrategy, SharedString, Subscription, UniformListScrollHandle,
    WeakEntity, Window, anchored, deferred, point, px, uniform_list,
};
use menu::{
    Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use std::ops::Range;
use ui::{
    Banner, ContextMenu, ListItem, ListItemSpacing, Severity, ToolWindowHeader, Tooltip,
    WithScrollbar as _, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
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
            Self::Group(..) | Self::Routine(..) | Self::Leaf(..) | Self::Message(_) => None,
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
    rows: Vec<TreeRow>,
    selected: Option<NodeKey>,
    /// What went wrong with an action of this window.
    error: Option<SharedString>,
    menu: Option<OpenMenu>,
    scroll_handle: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl DatabasePanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, _, cx| Self::new(workspace, cx))
    }

    pub fn new(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> Entity<Self> {
        let project = workspace.project().clone();
        let store = DatabaseStore::of_project(&project, cx);
        let workspace = workspace.weak_handle();
        cx.new(|cx| {
            let subscriptions = vec![
                cx.observe(&store, |this: &mut Self, _, cx| this.rebuild(cx)),
                cx.subscribe(&store, |this, _, event, cx| {
                    if let StoreEvent::Opened(source) = event {
                        this.open_default_schema(source.clone(), cx);
                    }
                }),
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            ];
            let mut this = Self {
                focus_handle: cx.focus_handle(),
                project,
                workspace,
                store,
                open_nodes: HashSet::default(),
                rows: Vec::new(),
                selected: None,
                error: None,
                menu: None,
                scroll_handle: UniformListScrollHandle::new(),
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
        for source in self.store.read(cx).sources() {
            self.add_source(source, &mut rows);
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

    fn add_source(&self, source: &Source, rows: &mut Vec<TreeRow>) {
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
        rows.push(TreeRow {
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
        let snapshot = source.cache.snapshot();
        for schema in snapshot.schemas.iter().flatten() {
            self.add_schema(source, schema, rows);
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

    fn add_schema(&self, source: &Source, schema: &Schema, rows: &mut Vec<TreeRow>) {
        let id = &source.id;
        let key = NodeKey::Schema(id.clone(), schema.name.clone());
        let is_open = self.open_nodes.contains(&key);
        rows.push(TreeRow {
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
            if count == 0 {
                continue;
            }
            let key = NodeKey::Group(id.clone(), schema.name.clone(), group);
            let is_open = self.open_nodes.contains(&key);
            rows.push(TreeRow {
                key: key.clone(),
                depth: 2,
                label: group.name().into(),
                detail: count.to_string().into(),
                icon: None,
                icon_color: Color::Muted,
                color: Color::Default,
                is_open: Some(is_open),
            });
            if !is_open {
                continue;
            }
            match group {
                Group::Tables | Group::Views => {
                    for table in &objects.tables {
                        if is_view(table) == (group == Group::Views) {
                            self.add_table(source, &schema.name, table, rows);
                        }
                    }
                }
                Group::Routines => {
                    for routine in &objects.routines {
                        rows.push(routine_row(id, &schema.name, routine));
                    }
                }
                Group::Sequences => {
                    for name in &objects.sequences {
                        rows.push(leaf_row(&key, 3, name, String::new(), IconName::Hash));
                    }
                }
                Group::Types => {
                    for (name, values) in &objects.enums {
                        rows.push(leaf_row(
                            &key,
                            3,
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

    fn add_table(&self, source: &Source, schema: &str, table: &Table, rows: &mut Vec<TreeRow>) {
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
            key: key.clone(),
            depth: 3,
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
        self.add_message(source, &key, 4, rows);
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
            let mut row = leaf_row(&key, 4, &column.name, detail, icon);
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
            rows.push(leaf_row(&key, 4, &index.name, detail, IconName::ListTree));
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
            NodeKey::Table(source, schema, table) => {
                Some((source.clone(), schema.clone(), table.clone()))
            }
            _ => None,
        }
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let next = self.selected_index().map_or(0, |index| index + 1);
        self.select_index(next, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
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
        let Some(key) = self.selected.clone() else {
            return;
        };
        match &key {
            NodeKey::Table(..) | NodeKey::Leaf(..) if self.selected_table().is_some() => {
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
            NodeKey::Table(..) | NodeKey::Routine(..) | NodeKey::Leaf(..) => {}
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
        let has_row_ids = {
            let store = self.store.read(cx);
            store.engine(&source) == Some(Engine::Sqlite)
                && store.source(&source).is_some_and(|source| {
                    source
                        .cache
                        .snapshot()
                        .table(Some(&schema), &table)
                        .is_some_and(|(_, table)| table.kind == TableKind::Table)
                })
        };
        self.with_results(window, cx, move |panel, window, cx| {
            panel.open_table(source, schema, table, has_row_ids, window, cx)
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
                    if let Some(panel) = workspace.focus_panel::<ResultsPanel>(window, cx) {
                        panel.update(cx, |panel, cx| action(panel, window, cx));
                    }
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
        let open = open_console(&store, source, schema, is_new, window, cx);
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
            Some(NodeKey::Routine(_, _, name, _) | NodeKey::Leaf(_, name)) => Some(name.clone()),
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

    // The menu

    fn open_context_menu(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let position = point(
            bounds.origin.x + px(24.),
            y.max(bounds.origin.y).min(bounds.bottom()),
        );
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
        let is_supported = source
            .as_ref()
            .is_some_and(|source| self.store.read(cx).engine(source).is_some());
        let consoles = match &source {
            Some(source) if is_supported => self.store.read(cx).console_files(source),
            _ => Vec::new(),
        };
        let store = self.store.clone();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.context(focus_handle);
            if has_table {
                menu = menu
                    .action("Open Table", OpenTable.boxed_clone())
                    .action("Export…", Export.boxed_clone())
                    .separator();
            }
            if is_supported {
                menu = menu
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
                menu = menu.separator().action("Refresh", Refresh.boxed_clone());
            }
            if matches!(selected, Some(ref key) if !matches!(key, NodeKey::Message(_) | NodeKey::Group(..)))
            {
                menu = menu.action("Copy Name", CopyName.boxed_clone());
            }
            if has_table || matches!(selected, Some(NodeKey::Routine(..))) {
                menu = menu.action("Copy Definition", CopyDefinition.boxed_clone());
            }
            menu = menu
                .separator()
                .action("New Data Source…", NewDataSource.boxed_clone());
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
                        .child(Label::new(row.label.clone()).single_line().color(row.color))
                        .child(
                            Label::new(row.detail.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .single_line()
                                .truncate(),
                        ),
                )
                .tooltip(Tooltip::text(tooltip))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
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
                "New Data Source…",
                Box::new(NewDataSource),
                true,
            ))
            .action(button(
                "refresh-database",
                IconName::RotateCw,
                "Refresh",
                Box::new(Refresh),
                has_source,
            ))
            .action(button(
                "open-database-console",
                IconName::Terminal,
                "Open Console",
                Box::new(OpenConsole),
                has_source,
            ))
            .action(button(
                "open-database-table",
                IconName::Table,
                "Open Table",
                Box::new(OpenTable),
                self.selected_table().is_some(),
            ))
            .action(button(
                "disconnect-database",
                IconName::Disconnected,
                "Disconnect",
                Box::new(Disconnect),
                has_source,
            ))
            .action(button(
                "edit-data-source",
                IconName::Settings,
                "Properties…",
                Box::new(EditDataSource),
                self.selected_source().is_some(),
            ))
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

fn routine_row(source: &SourceId, schema: &str, routine: &Routine) -> TreeRow {
    let returns = match &routine.returns {
        Some(returns) => format!("({}) {returns}", routine.arguments),
        None => format!("({})", routine.arguments),
    };
    TreeRow {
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
            .child(self.render_header(cx))
            .children(self.render_messages(cx))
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
