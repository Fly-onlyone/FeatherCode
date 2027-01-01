//! The nodes after the files of the Project view: "External Libraries", with the packages of
//! Cargo, of `node_modules` and of Python environments, and "Scratches and Consoles". Their
//! content is read only when they are opened.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use editor::Editor;
use file_icons::FileIcons;
use fs::Fs;
use futures::StreamExt as _;
use gpui::{
    App, ClickEvent, ClipboardItem, Context, DismissEvent, Entity, Focusable as _, Global,
    MouseButton, MouseDownEvent, Pixels, Point, ScrollStrategy, SharedString, Stateful, Task,
    Window,
};
use language::Capability;
use project::{Project, WorktreeId};
use settings::{ProjectPanelEntrySpacing, Settings as _};
use ui::{ContextMenu, HighlightedLabel, ListItem, Metrics, Tooltip, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{OpenOptions, OpenVisible, PreviewTabsSettings};

use crate::{
    DeployedContextMenu, ProjectPanel, SelectedEntry, feather_views::ProjectView, get_item_color,
    project_panel_settings::ProjectPanelSettings,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NodeId {
    Libraries,
    Scratches,
    Consoles,
    Package(String),
    Path(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NodeKind {
    Libraries,
    Scratches,
    /// The consoles of the databases, in these folders.
    Consoles(Vec<ConsoleFolder>),
    /// The consoles of one data source.
    ConsoleFolder(PathBuf),
    /// The folders that hold the package. There is none where Feather does not know them.
    Package(Vec<PathBuf>),
    Directory(PathBuf),
    LibraryFile(PathBuf),
    ScratchFile(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    pub id: NodeId,
    pub label: SharedString,
    /// Shown after the label, such as the version of a package.
    pub detail: Option<SharedString>,
    pub kind: NodeKind,
}

/// A folder that holds consoles of a database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleFolder {
    /// The data source whose consoles these are. `None` for a folder that several share.
    pub data_source: Option<SharedString>,
    pub path: PathBuf,
}

/// Says where the consoles of the databases of a project lie. Set by the crate of the databases,
/// of which this one knows nothing.
pub struct ConsoleFolderProvider(pub fn(&Entity<Project>, &mut App) -> Vec<ConsoleFolder>);

impl Global for ConsoleFolderProvider {}

impl Node {
    fn is_expandable(&self) -> bool {
        match &self.kind {
            NodeKind::Libraries
            | NodeKind::Scratches
            | NodeKind::Consoles(_)
            | NodeKind::ConsoleFolder(_)
            | NodeKind::Directory(_) => true,
            NodeKind::Package(paths) => !paths.is_empty(),
            NodeKind::LibraryFile(_) | NodeKind::ScratchFile(_) => false,
        }
    }

    fn path(&self) -> Option<&Path> {
        match &self.kind {
            NodeKind::Libraries | NodeKind::Scratches | NodeKind::Consoles(_) => None,
            NodeKind::Package(paths) => paths.first().map(PathBuf::as_path),
            NodeKind::ConsoleFolder(path)
            | NodeKind::Directory(path)
            | NodeKind::LibraryFile(path)
            | NodeKind::ScratchFile(path) => Some(path),
        }
    }

    fn file(path: PathBuf, kind: fn(PathBuf) -> NodeKind) -> Self {
        Self {
            id: NodeId::Path(path.clone()),
            label: file_name_of(&path).into(),
            detail: None,
            kind: kind(path),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NodeRow {
    pub depth: usize,
    pub node: Node,
    is_expanded: bool,
}

#[derive(Default)]
pub(crate) struct ExtraNodes {
    pub rows: Vec<NodeRow>,
    /// The selected node, which counts only while no entry of the tree is selected.
    pub selected: Option<NodeId>,
    expanded: HashSet<NodeId>,
    children: HashMap<NodeId, Vec<Node>>,
    loading: HashMap<NodeId, Task<()>>,
    /// Where Cargo keeps the packages, when it is not the usual place.
    pub cargo_home: Option<PathBuf>,
}

impl ExtraNodes {
    fn add_rows(&self, node: Node, depth: usize, rows: &mut Vec<NodeRow>) {
        let is_expanded = self.expanded.contains(&node.id);
        let id = node.id.clone();
        rows.push(NodeRow {
            depth,
            node,
            is_expanded,
        });
        if !is_expanded {
            return;
        }
        for child in self.children.get(&id).into_iter().flatten() {
            self.add_rows(child.clone(), depth + 1, rows);
        }
    }
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// The packages of a `Cargo.lock` that come from somewhere else, with where they come from.
pub(crate) fn cargo_packages(lock: &str) -> Vec<(String, String, String)> {
    let value = |line: &str, key: &str| {
        line.strip_prefix(key)?
            .trim_start()
            .strip_prefix('=')?
            .trim()
            .strip_prefix('"')?
            .strip_suffix('"')
            .map(str::to_string)
    };
    lock.split("[[package]]")
        .skip(1)
        .filter_map(|block| {
            let field = |key: &str| block.lines().find_map(|line| value(line, key));
            Some((field("name")?, field("version")?, field("source")?))
        })
        .collect()
}

async fn read_directory(fs: &Arc<dyn Fs>, directory: &Path) -> Result<Vec<PathBuf>> {
    let mut entries = fs
        .read_dir(directory)
        .await
        .with_context(|| format!("Cannot read {}", directory.display()))?;
    let mut paths = Vec::new();
    while let Some(entry) = entries.next().await {
        paths.push(entry?);
    }
    paths.sort_by_key(|path| file_name_of(path).to_lowercase());
    Ok(paths)
}

/// The content of a folder of a library: folders first, then files.
async fn directory_nodes(fs: &Arc<dyn Fs>, directory: &Path) -> Result<Vec<Node>> {
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for path in read_directory(fs, directory).await? {
        if fs.is_dir(&path).await {
            folders.push(Node::file(path, NodeKind::Directory));
        } else {
            files.push(Node::file(path, NodeKind::LibraryFile));
        }
    }
    folders.extend(files);
    Ok(folders)
}

fn package_node(ecosystem: &str, name: String, version: String, paths: Vec<PathBuf>) -> Node {
    Node {
        id: NodeId::Package(format!("{ecosystem}:{name}:{version}")),
        label: name.into(),
        detail: Some(version.into()),
        kind: NodeKind::Package(paths),
    }
}

pub(crate) async fn cargo_libraries(
    fs: &Arc<dyn Fs>,
    root: &Path,
    cargo_home: &Path,
) -> Result<Vec<Node>> {
    let lock = root.join("Cargo.lock");
    if !fs.is_file(&lock).await {
        return Ok(Vec::new());
    }
    let packages = cargo_packages(&fs.load(&lock).await?);
    let registry = cargo_home.join("registry").join("src");
    let indexes = if fs.is_dir(&registry).await {
        read_directory(fs, &registry).await?
    } else {
        Vec::new()
    };
    let checkouts_folder = cargo_home.join("git").join("checkouts");
    let checkouts = if fs.is_dir(&checkouts_folder).await {
        read_directory(fs, &checkouts_folder).await?
    } else {
        Vec::new()
    };
    // A repository often holds many packages, so each checkout is walked once.
    let mut packages_of_checkouts = HashMap::new();
    let mut nodes = Vec::new();
    for (name, version, source) in packages {
        let mut paths = Vec::new();
        if let Some((repository, commit)) = git_source(&source) {
            let checkout = git_checkout(fs, &checkouts, &repository, commit).await?;
            if let Some(checkout) = checkout {
                if !packages_of_checkouts.contains_key(&checkout) {
                    let found = packages_in(fs, &checkout).await?;
                    packages_of_checkouts.insert(checkout.clone(), found);
                }
                let directory = packages_of_checkouts
                    .get(&checkout)
                    .and_then(|packages| packages.get(&name));
                paths.extend(directory.cloned());
            }
        } else {
            for index in &indexes {
                let directory = index.join(format!("{name}-{version}"));
                if fs.is_dir(&directory).await {
                    paths.push(directory);
                    break;
                }
            }
        }
        nodes.push(package_node("cargo", name, version, paths));
    }
    Ok(nodes)
}

/// The name of the repository and the commit of a source such as
/// `git+https://host/owner/name.git?branch=main#0123abc`.
pub(crate) fn git_source(source: &str) -> Option<(String, &str)> {
    let (address, commit) = source.strip_prefix("git+")?.split_once('#')?;
    let address = address.split('?').next().unwrap_or(address);
    let name = address.trim_end_matches('/').rsplit('/').next()?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    Some((name.to_lowercase(), commit))
}

/// Cargo keeps a commit of a repository in `checkouts/<name>-<hash of the address>/<start of
/// the commit>`.
async fn git_checkout(
    fs: &Arc<dyn Fs>,
    checkouts: &[PathBuf],
    repository: &str,
    commit: &str,
) -> Result<Option<PathBuf>> {
    for checkout in checkouts {
        let folder = file_name_of(checkout).to_lowercase();
        let is_of_repository = folder
            .rsplit_once('-')
            .is_some_and(|(name, _)| name == repository);
        if !is_of_repository {
            continue;
        }
        for revision in read_directory(fs, checkout).await? {
            if commit.starts_with(&file_name_of(&revision)) {
                return Ok(Some(revision));
            }
        }
    }
    Ok(None)
}

/// The name of the package of a `Cargo.toml`.
fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "name"
        {
            return value.split('"').nth(1).map(str::to_string);
        }
    }
    None
}

/// The folders of the packages of a checkout, by their names.
async fn packages_in(fs: &Arc<dyn Fs>, checkout: &Path) -> Result<HashMap<String, PathBuf>> {
    /// How far below the root of a repository packages are looked for.
    const DEPTH: usize = 4;
    let mut packages = HashMap::new();
    let mut folders = vec![(checkout.to_path_buf(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        let manifest = folder.join("Cargo.toml");
        if fs.is_file(&manifest).await
            && let Some(name) = fs
                .load(&manifest)
                .await
                .log_err()
                .and_then(|text| package_name(&text))
        {
            packages.entry(name).or_insert_with(|| folder.clone());
        }
        if depth == DEPTH {
            continue;
        }
        for path in read_directory(fs, &folder).await? {
            let name = file_name_of(&path);
            if !name.starts_with('.') && name != "target" && fs.is_dir(&path).await {
                folders.push((path, depth + 1));
            }
        }
    }
    Ok(packages)
}

fn is_console(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("sql"))
}

/// The console files of a folder, none for a folder that does not exist.
async fn console_nodes(fs: &Arc<dyn Fs>, directory: &Path) -> Result<Vec<Node>> {
    if !fs.is_dir(directory).await {
        return Ok(Vec::new());
    }
    Ok(read_directory(fs, directory)
        .await?
        .into_iter()
        .filter(|path| is_console(path))
        .map(|path| Node::file(path, NodeKind::ScratchFile))
        .collect())
}

/// What "Database Consoles" lists: a folder for each data source that has consoles of its own,
/// and the consoles of the folders that data sources share.
async fn database_console_nodes(fs: Arc<dyn Fs>, folders: Vec<ConsoleFolder>) -> Result<Vec<Node>> {
    let mut nodes = Vec::new();
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for folder in folders {
        if !seen.insert(folder.path.clone()) {
            continue;
        }
        let consoles = console_nodes(&fs, &folder.path).await?;
        match folder.data_source {
            Some(data_source) if !consoles.is_empty() => nodes.push(Node {
                id: NodeId::Path(folder.path.clone()),
                label: data_source,
                detail: None,
                kind: NodeKind::ConsoleFolder(folder.path),
            }),
            Some(_) => {}
            None => files.extend(consoles),
        }
    }
    nodes.extend(files);
    Ok(nodes)
}

async fn node_libraries(fs: &Arc<dyn Fs>, root: &Path) -> Result<Vec<Node>> {
    let modules = root.join("node_modules");
    if !fs.is_dir(&modules).await {
        return Ok(Vec::new());
    }
    let mut directories = Vec::new();
    for path in read_directory(fs, &modules).await? {
        let name = file_name_of(&path);
        if name.starts_with('.') {
            continue;
        }
        if name.starts_with('@') {
            for scoped in read_directory(fs, &path).await? {
                directories.push((format!("{name}/{}", file_name_of(&scoped)), scoped));
            }
        } else {
            directories.push((name, path));
        }
    }
    let mut nodes = Vec::new();
    for (name, directory) in directories {
        let manifest = directory.join("package.json");
        if !fs.is_file(&manifest).await {
            continue;
        }
        let version = fs
            .load(&manifest)
            .await
            .log_err()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).log_err())
            .and_then(|manifest| Some(manifest.get("version")?.as_str()?.to_string()))
            .unwrap_or_default();
        nodes.push(package_node("node", name, version, vec![directory]));
    }
    Ok(nodes)
}

async fn python_libraries(fs: &Arc<dyn Fs>, root: &Path) -> Result<Vec<Node>> {
    let mut nodes = Vec::new();
    for environment in [".venv", "venv"] {
        let environment = root.join(environment);
        if !fs.is_file(&environment.join("pyvenv.cfg")).await {
            continue;
        }
        let mut site_packages = vec![environment.join("Lib").join("site-packages")];
        let library = environment.join("lib");
        if fs.is_dir(&library).await {
            for version in read_directory(fs, &library).await? {
                site_packages.push(version.join("site-packages"));
            }
        }
        for directory in site_packages {
            if !fs.is_dir(&directory).await {
                continue;
            }
            for path in read_directory(fs, &directory).await? {
                let folder = file_name_of(&path);
                let Some((name, version)) = folder
                    .strip_suffix(".dist-info")
                    .and_then(|stem| stem.rsplit_once('-'))
                else {
                    continue;
                };
                // The folders that the package installed, which can have other names than it.
                let top_level_list = path.join("top_level.txt");
                let top_level = if fs.is_file(&top_level_list).await {
                    fs.load(&top_level_list).await.log_err().unwrap_or_default()
                } else {
                    name.replace('-', "_")
                };
                let mut paths = Vec::new();
                for module in top_level
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                {
                    let package = directory.join(module);
                    let single_file = directory.join(format!("{module}.py"));
                    if fs.is_dir(&package).await {
                        paths.push(package);
                    } else if fs.is_file(&single_file).await {
                        paths.push(single_file);
                    }
                }
                if paths.is_empty() {
                    paths.push(path.clone());
                }
                nodes.push(package_node(
                    "python",
                    name.to_string(),
                    version.to_string(),
                    paths,
                ));
            }
        }
    }
    Ok(nodes)
}

async fn library_nodes(
    fs: Arc<dyn Fs>,
    roots: Vec<PathBuf>,
    cargo_home: PathBuf,
) -> Result<Vec<Node>> {
    let mut nodes = Vec::new();
    for root in roots {
        nodes.extend(cargo_libraries(&fs, &root, &cargo_home).await?);
        nodes.extend(node_libraries(&fs, &root).await?);
        nodes.extend(python_libraries(&fs, &root).await?);
    }
    nodes.sort_by_key(|node| node.label.to_lowercase());
    let mut seen = HashSet::new();
    nodes.retain(|node| seen.insert(node.id.clone()));
    Ok(nodes)
}

async fn package_nodes(fs: Arc<dyn Fs>, paths: Vec<PathBuf>) -> Result<Vec<Node>> {
    if let [only] = paths.as_slice()
        && fs.is_dir(only).await
    {
        return directory_nodes(&fs, only).await;
    }
    let mut nodes = Vec::new();
    for path in paths {
        let kind = if fs.is_dir(&path).await {
            NodeKind::Directory
        } else {
            NodeKind::LibraryFile
        };
        nodes.push(Node::file(path, kind));
    }
    Ok(nodes)
}

async fn scratch_nodes(fs: Arc<dyn Fs>, consoles: Vec<ConsoleFolder>) -> Result<Vec<Node>> {
    let mut nodes: Vec<Node> =
        feather_templates::scratch::list_scratches(&fs, paths::scratches_dir())
            .await?
            .into_iter()
            .map(|scratch| Node::file(scratch.path, NodeKind::ScratchFile))
            .collect();
    if !database_console_nodes(fs, consoles.clone())
        .await?
        .is_empty()
    {
        nodes.push(Node {
            id: NodeId::Consoles,
            label: "Database Consoles".into(),
            detail: None,
            kind: NodeKind::Consoles(consoles),
        });
    }
    Ok(nodes)
}

impl ProjectPanel {
    fn shows_libraries(&self, cx: &App) -> bool {
        ProjectPanelSettings::get_global(cx).external_libraries
            && self.project.read(cx).is_local()
            && self.project.read(cx).visible_worktrees(cx).any(|worktree| {
                let worktree = worktree.read(cx);
                ["Cargo.lock", "node_modules", ".venv", "venv"]
                    .into_iter()
                    .filter_map(|name| RelPath::from_unix_str(name).log_err())
                    .any(|path| worktree.entry_for_path(path).is_some())
            })
    }

    fn shows_scratches(&self, cx: &App) -> bool {
        ProjectPanelSettings::get_global(cx).scratches_and_consoles
            && self.project.read(cx).is_local()
    }

    /// Lists the rows of the nodes again, after their content or what they depend on changed.
    pub(crate) fn rebuild_extra_rows(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        if self.feather.view == ProjectView::Project && !self.state.visible_entries.is_empty() {
            if self.shows_libraries(cx) {
                self.feather.extra.add_rows(
                    Node {
                        id: NodeId::Libraries,
                        label: "External Libraries".into(),
                        detail: None,
                        kind: NodeKind::Libraries,
                    },
                    0,
                    &mut rows,
                );
            }
            if self.shows_scratches(cx) {
                self.feather.extra.add_rows(
                    Node {
                        id: NodeId::Scratches,
                        label: "Scratches and Consoles".into(),
                        detail: None,
                        kind: NodeKind::Scratches,
                    },
                    0,
                    &mut rows,
                );
            }
        }
        self.feather.extra.rows = rows;
        cx.notify();
    }

    /// The number of rows of the list: the entries, then the nodes.
    pub(crate) fn entry_row_count(&self) -> usize {
        self.state
            .visible_entries
            .iter()
            .map(|worktree| worktree.entries.len())
            .sum()
    }

    pub(crate) fn selected_node(&self) -> Option<&NodeId> {
        if self.selection.is_some() {
            return None;
        }
        self.feather.extra.selected.as_ref()
    }

    fn selected_node_index(&self) -> Option<usize> {
        let selected = self.selected_node()?;
        self.feather
            .extra
            .rows
            .iter()
            .position(|row| row.node.id == *selected)
    }

    fn node_row(&self, id: &NodeId) -> Option<&NodeRow> {
        self.feather
            .extra
            .rows
            .iter()
            .find(|row| row.node.id == *id)
    }

    pub(crate) fn select_node(&mut self, id: NodeId, cx: &mut Context<Self>) {
        self.selection = None;
        self.marked_entries.clear();
        if let Some(index) = self
            .feather
            .extra
            .rows
            .iter()
            .position(|row| row.node.id == id)
        {
            self.scroll_handle
                .scroll_to_item(self.entry_row_count() + index, ScrollStrategy::Nearest);
        }
        self.feather.extra.selected = Some(id);
        cx.notify();
    }

    fn entry_row_at(&self, index: usize) -> Option<SelectedEntry> {
        self.entry_at_index(index)
            .map(|(worktree_id, entry): (WorktreeId, _)| SelectedEntry {
                worktree_id,
                entry_id: entry.id,
            })
    }

    /// Moves between the nodes, and from the last entry to the first node and back. Returns
    /// `false` where the tree moves by itself.
    pub(crate) fn step_through_nodes(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let count = self.feather.extra.rows.len();
        if let Some(index) = self.selected_node_index() {
            let next = if forward {
                index + 1
            } else if index == 0 {
                if let Some(entry) = self
                    .entry_row_count()
                    .checked_sub(1)
                    .and_then(|last| self.entry_row_at(last))
                {
                    self.selection = Some(entry);
                    self.autoscroll(cx);
                    cx.notify();
                }
                return true;
            } else {
                index - 1
            };
            let next = self
                .feather
                .extra
                .rows
                .get(next)
                .map(|row| row.node.id.clone());
            if let Some(next) = next {
                self.select_node(next, cx);
            }
            return true;
        }
        if !forward || count == 0 {
            return false;
        }
        let is_last_entry = self
            .selection
            .and_then(|selection| self.index_for_selection(selection))
            .is_some_and(|(_, _, index)| index + 1 == self.entry_row_count());
        let first = self
            .feather
            .extra
            .rows
            .first()
            .map(|row| row.node.id.clone());
        if is_last_entry && let Some(first) = first {
            self.select_node(first, cx);
            return true;
        }
        false
    }

    pub(crate) fn select_last_node(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(last) = self
            .feather
            .extra
            .rows
            .last()
            .map(|row| row.node.id.clone())
        else {
            return false;
        };
        self.select_node(last, cx);
        true
    }

    /// Right arrow on a node.
    pub(crate) fn expand_selected_node(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(row) = self.selected_node().and_then(|id| self.node_row(id)) else {
            return self.selected_node().is_some();
        };
        if !row.node.is_expandable() {
            return true;
        }
        if row.is_expanded {
            self.step_through_nodes(true, cx);
        } else {
            let id = row.node.id.clone();
            self.toggle_node(id, cx);
        }
        true
    }

    /// Left arrow on a node: closes it, or goes to the node that it is in.
    pub(crate) fn collapse_selected_node(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.selected_node_index() else {
            return false;
        };
        let Some(row) = self.feather.extra.rows.get(index) else {
            return false;
        };
        if row.is_expanded {
            let id = row.node.id.clone();
            self.toggle_node(id, cx);
            return true;
        }
        let depth = row.depth;
        let parent = self
            .feather
            .extra
            .rows
            .iter()
            .take(index)
            .rev()
            .find(|parent| parent.depth < depth)
            .map(|parent| parent.node.id.clone());
        if let Some(parent) = parent {
            self.select_node(parent, cx);
        }
        true
    }

    /// Enter on a node.
    pub(crate) fn open_selected_node(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.selected_node().cloned() else {
            return false;
        };
        self.open_node(&id, true, window, cx);
        true
    }

    fn open_node(
        &mut self,
        id: &NodeId,
        focus_opened_item: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.node_row(id) else {
            return;
        };
        match row.node.kind.clone() {
            NodeKind::LibraryFile(path) => {
                self.open_file_of_node(path, true, focus_opened_item, window, cx)
            }
            NodeKind::ScratchFile(path) => {
                self.open_file_of_node(path, false, focus_opened_item, window, cx)
            }
            _ => {
                if row.node.is_expandable() {
                    self.toggle_node(id.clone(), cx);
                }
            }
        }
    }

    fn open_file_of_node(
        &mut self,
        path: PathBuf,
        is_read_only: bool,
        focus_opened_item: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let open = workspace.update(cx, |workspace, cx| {
            workspace.open_abs_path(
                path,
                OpenOptions {
                    visible: Some(OpenVisible::None),
                    focus: Some(focus_opened_item),
                    ..OpenOptions::default()
                },
                window,
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let item = open.await;
            this.update(cx, |this, cx| {
                let Some(item) = this.feather_report(item, cx) else {
                    return;
                };
                if !is_read_only {
                    return;
                }
                if let Some(editor) = item.act_as::<Editor>(cx) {
                    editor.update(cx, |editor, cx| {
                        if let Some(buffer) = editor.buffer().read(cx).as_singleton() {
                            buffer.update(cx, |buffer, cx| {
                                buffer.set_capability(Capability::ReadOnly, cx)
                            });
                        }
                        editor.set_read_only(true);
                        cx.notify();
                    });
                }
            })
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn toggle_node(&mut self, id: NodeId, cx: &mut Context<Self>) {
        if self.feather.extra.expanded.remove(&id) {
            self.rebuild_extra_rows(cx);
            return;
        }
        self.feather.extra.expanded.insert(id.clone());
        self.load_node(id, cx);
        self.rebuild_extra_rows(cx);
    }

    /// Reads the content of a node. It is read again each time the node is opened.
    fn load_node(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let Some(node) = self.node_row(&id).map(|row| row.node.clone()) else {
            return;
        };
        let fs = self.fs.clone();
        let load: Task<Result<Vec<Node>>> = match node.kind {
            NodeKind::Libraries => {
                let roots = self
                    .project
                    .read(cx)
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                    .collect();
                let cargo_home = self.feather.extra.cargo_home.clone().unwrap_or_else(|| {
                    std::env::var_os("CARGO_HOME")
                        .map_or_else(|| util::paths::home_dir().join(".cargo"), PathBuf::from)
                });
                cx.background_spawn(library_nodes(fs, roots, cargo_home))
            }
            NodeKind::Scratches => {
                let consoles = cx
                    .try_global::<ConsoleFolderProvider>()
                    .map(|provider| provider.0)
                    .map_or_else(Vec::new, |folders| folders(&self.project, cx));
                cx.background_spawn(scratch_nodes(fs, consoles))
            }
            NodeKind::Consoles(folders) => cx.background_spawn(database_console_nodes(fs, folders)),
            NodeKind::ConsoleFolder(path) => {
                cx.background_spawn(async move { console_nodes(&fs, &path).await })
            }
            NodeKind::Package(paths) => cx.background_spawn(package_nodes(fs, paths)),
            NodeKind::Directory(path) => {
                cx.background_spawn(async move { directory_nodes(&fs, &path).await })
            }
            NodeKind::LibraryFile(_) | NodeKind::ScratchFile(_) => return,
        };
        let task = cx.spawn({
            let id = id.clone();
            async move |this, cx| {
                let nodes = load.await;
                this.update(cx, |this, cx| {
                    this.feather.extra.loading.remove(&id);
                    let nodes = this.feather_report(nodes, cx).unwrap_or_default();
                    this.feather.extra.children.insert(id, nodes);
                    this.rebuild_extra_rows(cx);
                })
                .log_err();
            }
        });
        self.feather.extra.loading.insert(id, task);
    }

    /// Reads the content of the open nodes again.
    pub(crate) fn reload_nodes(&mut self, cx: &mut Context<Self>) {
        let expanded: Vec<NodeId> = self.feather.extra.expanded.iter().cloned().collect();
        for id in expanded {
            self.load_node(id, cx);
        }
    }

    fn deploy_node_menu(
        &mut self,
        id: NodeId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_node(id.clone(), cx);
        let Some(node) = self.node_row(&id).map(|row| row.node.clone()) else {
            return;
        };
        let focus_handle = self.focus_handle.clone();
        let panel = cx.weak_entity();
        let path = node.path().map(Path::to_path_buf);
        let project = self.project.clone();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let menu = menu.context(focus_handle);
            let menu = match &node.kind {
                NodeKind::LibraryFile(_) | NodeKind::ScratchFile(_) => {
                    let id = node.id.clone();
                    let panel = panel.clone();
                    menu.entry("Open", None, move |window, cx| {
                        panel
                            .update(cx, |panel, cx| panel.open_node(&id, true, window, cx))
                            .log_err();
                    })
                }
                NodeKind::Scratches => menu.entry("New Scratch File", None, |window, cx| {
                    window.dispatch_action(Box::new(feather_templates::NewScratchFile), cx);
                }),
                _ => menu,
            };
            match path {
                Some(path) => {
                    let shown = path.clone();
                    menu.entry("Copy Path", None, move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            shown.to_string_lossy().into_owned(),
                        ));
                    })
                    .entry("Explorer", None, move |_, cx| {
                        project.update(cx, |project, cx| project.reveal_path(&path, cx));
                    })
                }
                None => {
                    let panel = panel.clone();
                    menu.entry("Reload from Disk", None, move |_, cx| {
                        panel
                            .update(cx, |panel, cx| panel.reload_nodes(cx))
                            .log_err();
                    })
                }
            }
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu.take();
            cx.notify();
        });
        self.context_menu = Some(DeployedContextMenu {
            menu,
            position,
            anchor: None,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// A row of a node, as high and framed as the row of an entry.
    pub(crate) fn render_node_row(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let row = self.feather.extra.rows.get(index)?.clone();
        let settings = ProjectPanelSettings::get_global(cx);
        let indent_size = settings.indent_size;
        let entry_spacing = settings.entry_spacing;
        let folder_indicator = settings.folder_indicator;
        let file_icons = settings.file_icons;
        let id = row.node.id.clone();
        let is_selected = self.selected_node() == Some(&id);
        let colors = get_item_color(false, cx);
        let selected_color = colors.selected(self.has_keyboard(window, cx));
        let background = if is_selected {
            selected_color
        } else {
            colors.default
        };
        let hover = if is_selected {
            selected_color
        } else {
            colors.hover
        };
        let shows_focus = is_selected && self.contains_focus(window, cx);
        let border = if shows_focus {
            colors.focused
        } else {
            background
        };
        let row_height = Metrics::get(cx).framed_row_height(cx);

        let folder = |path: &Path, cx: &App| {
            let indicators =
                FileIcons::get_folder_indicators(folder_indicator, row.is_expanded, path, cx);
            (indicators.chevron, indicators.icon)
        };
        let (chevron, icon_path) = match &row.node.kind {
            NodeKind::Libraries
            | NodeKind::Scratches
            | NodeKind::Consoles(_)
            | NodeKind::ConsoleFolder(_) => folder(Path::new(""), cx),
            NodeKind::Package(paths) if paths.is_empty() => (None, None),
            NodeKind::Package(_) => folder(Path::new(row.node.label.as_ref()), cx),
            NodeKind::Directory(path) => folder(path, cx),
            NodeKind::LibraryFile(path) | NodeKind::ScratchFile(path) => (
                None,
                file_icons.then(|| FileIcons::get_icon(path, cx)).flatten(),
            ),
        };
        let icon = match &row.node.kind {
            NodeKind::Libraries => Some(Icon::new(IconName::Book)),
            NodeKind::Scratches => Some(Icon::new(IconName::Notepad)),
            _ => icon_path.map(|path| Icon::from_path(path.to_string())),
        };
        let element_id = ("project-node", index);
        let tooltip_path = row
            .node
            .path()
            .map(|path| SharedString::from(path.to_string_lossy().into_owned()));
        let selector = row.node.label.clone();

        Some(
            div()
                .id(element_id)
                .debug_selector(move || format!("project_panel_node_{selector}"))
                .cursor_pointer()
                .bg(background)
                .border_1()
                .border_r_2()
                .border_color(border)
                .hover(move |style| style.bg(hover))
                .when_some(tooltip_path, |this, path| this.tooltip(Tooltip::text(path)))
                .on_click(cx.listener({
                    let id = id.clone();
                    move |this, event: &ClickEvent, window, cx| {
                        if event.is_right_click() {
                            return;
                        }
                        cx.stop_propagation();
                        this.end_speed_search(cx);
                        window.focus(&this.focus_handle, cx);
                        this.select_node(id.clone(), cx);
                        let is_expandable = this
                            .node_row(&id)
                            .is_some_and(|row| row.node.is_expandable());
                        let double_click = event.click_count() > 1;
                        let preview_tabs = PreviewTabsSettings::get_global(cx);
                        let single_click = ProjectPanelSettings::get_global(cx)
                            .open_files_with_single_click
                            || preview_tabs.enabled
                                && preview_tabs.enable_preview_from_project_panel;
                        if is_expandable {
                            this.toggle_node(id.clone(), cx);
                        } else if double_click || single_click {
                            this.open_node(&id, double_click, window, cx);
                        }
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.deploy_node_menu(id.clone(), event.position, window, cx);
                    }),
                )
                .child(
                    ListItem::new(element_id)
                        .aria_label(row.node.label.clone())
                        .indent_level(row.depth)
                        .indent_step_size(px(indent_size))
                        .height(match entry_spacing {
                            ProjectPanelEntrySpacing::Comfortable => row_height,
                            ProjectPanelEntrySpacing::Standard => row_height - px(2.),
                        })
                        .selectable(false)
                        .child(
                            h_flex()
                                .gap_0p5()
                                .children(chevron.map(|chevron| {
                                    Icon::from_path(chevron.to_string()).color(Color::Muted)
                                }))
                                .children(icon.map(|icon| icon.color(Color::Muted))),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    HighlightedLabel::new(
                                        row.node.label.clone(),
                                        self.speed_search_positions(&row.node.label),
                                    )
                                    .single_line(),
                                )
                                .children(row.node.detail.clone().map(|detail| {
                                    Label::new(detail).color(Color::Muted).single_line()
                                })),
                        ),
                ),
        )
    }
}

/// The rows of the nodes as text.
#[cfg(test)]
pub(crate) fn node_labels(panel: &ProjectPanel) -> Vec<String> {
    panel
        .feather
        .extra
        .rows
        .iter()
        .map(|row| {
            let detail = row
                .node
                .detail
                .as_ref()
                .map_or(String::new(), |detail| format!(" {detail}"));
            format!("{}{}{detail}", "  ".repeat(row.depth), row.node.label)
        })
        .collect()
}
