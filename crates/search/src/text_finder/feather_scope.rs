//! Feather: where Find in Files looks, which of its matches it keeps, its earlier searches, and
//! the request that shows the same search in the Find tool window.

use std::{ops::Range, sync::Arc};

use anyhow::Result;
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use editor::Editor;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Window};
use language::{Buffer, BufferSnapshot, LanguageRegistry};
use project::{
    Project, ProjectPath, WorktreeId,
    idea::{FolderKind, IdeaModels},
    search::SearchQuery,
};
use text::Anchor;
use util::{ResultExt as _, paths::PathMatcher, rel_path::RelPath};
use workspace::{Workspace, WorkspaceId};

use crate::{SearchOptions, project_search::split_glob_patterns};

const HISTORY_NAMESPACE: &str = "text_finder_history";
const HISTORY_LIMIT: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextContext {
    #[default]
    Anywhere,
    InComments,
    InStringLiterals,
    ExceptComments,
    ExceptStringLiterals,
    ExceptCommentsAndStringLiterals,
}

impl TextContext {
    pub const ALL: [Self; 6] = [
        Self::Anywhere,
        Self::InComments,
        Self::InStringLiterals,
        Self::ExceptComments,
        Self::ExceptStringLiterals,
        Self::ExceptCommentsAndStringLiterals,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Anywhere => "Anywhere",
            Self::InComments => "In Comments",
            Self::InStringLiterals => "In String Literals",
            Self::ExceptComments => "Except Comments",
            Self::ExceptStringLiterals => "Except String Literals",
            Self::ExceptCommentsAndStringLiterals => "Except Comments and String Literals",
        }
    }

    fn keeps(self, kind: TextKind) -> bool {
        let comment = kind == TextKind::Comment;
        let string = kind == TextKind::StringLiteral;
        match self {
            Self::Anywhere => true,
            Self::InComments => comment,
            Self::InStringLiterals => string,
            Self::ExceptComments => !comment,
            Self::ExceptStringLiterals => !string,
            Self::ExceptCommentsAndStringLiterals => !comment && !string,
        }
    }
}

/// What the text at one place is, as far as the syntax tree tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    Code,
    Comment,
    StringLiteral,
    Import,
}

const IMPORT_NODES: [&str; 11] = [
    "use_declaration",
    "import_statement",
    "import_from_statement",
    "import_declaration",
    "import_spec",
    "import_header",
    "import_clause",
    "import_specifier",
    "using_directive",
    "preproc_include",
    "namespace_use_declaration",
];

pub fn text_kind(snapshot: &BufferSnapshot, offset: usize) -> TextKind {
    let end = (offset + 1).min(snapshot.len());
    let mut string = false;
    let mut import = false;
    // Every layer is asked: a documentation comment can hold a second language, whose own tree
    // knows nothing of the comment around it.
    for layer in snapshot.syntax_layers_for_range(offset..end, true) {
        let mut interpolated = false;
        let mut node = layer.node().descendant_for_byte_range(offset, end);
        while let Some(current) = node {
            // An anonymous node can be a keyword such as `string` in a type.
            if current.is_named() {
                let kind = current.kind();
                if kind.contains("comment") {
                    return TextKind::Comment;
                }
                if kind.contains("interpolation") || kind.contains("substitution") {
                    interpolated = true;
                } else if !interpolated && (kind.contains("string") || kind == "char_literal") {
                    string = true;
                }
                import |= IMPORT_NODES.contains(&kind);
            }
            node = current.parent();
        }
    }
    if string {
        TextKind::StringLiteral
    } else if import {
        TextKind::Import
    } else {
        TextKind::Code
    }
}

/// Whether the name at `offset` is called there, as `name` in `name()` and in `value.name()`. A
/// language server does not tell a call from another read.
pub fn is_call(snapshot: &BufferSnapshot, offset: usize) -> bool {
    let end = (offset + 1).min(snapshot.len());
    snapshot
        .syntax_layers_for_range(offset..end, true)
        .any(|layer| {
            let Some(mut node) = layer.node().descendant_for_byte_range(offset, end) else {
                return false;
            };
            while let Some(parent) = node.parent() {
                let is_field = |field: &str| parent.child_by_field_name(field) == Some(node);
                match parent.kind() {
                    "call_expression" | "invocation_expression" => return is_field("function"),
                    "call" => return is_field("function") || is_field("method"),
                    "method_invocation" => return is_field("name"),
                    "new_expression" => return is_field("constructor"),
                    // The last part of a path or of a member, and a name with type arguments,
                    // stand for the whole of it.
                    "member_expression" if is_field("property") => {}
                    "field_expression" | "selector_expression" if is_field("field") => {}
                    "scoped_identifier" | "qualified_identifier" | "member_access_expression"
                        if is_field("name") => {}
                    "attribute" if is_field("attribute") => {}
                    "generic_function" if is_field("function") => {}
                    _ => return false,
                }
                node = parent;
            }
            false
        })
}

/// The syntax of a buffer, with the text at the same moment, whose offsets it shares. A buffer
/// that was just opened gets its language only once that is loaded, so the text of such a buffer
/// is parsed in a copy, and the project's buffer is left to whoever sets its language.
pub async fn parsed_snapshot(
    buffer: &Entity<Buffer>,
    languages: Arc<LanguageRegistry>,
    cx: &mut AsyncApp,
) -> (BufferSnapshot, text::BufferSnapshot) {
    let path_without_language = buffer.read_with(cx, |buffer, cx| {
        if buffer.language().is_some() {
            return None;
        }
        buffer.file().map(|file| file.full_path(cx))
    });
    let language = match path_without_language {
        Some(path) => languages
            .load_language_for_file_path(&path)
            .await
            .ok()
            .filter(|language| language.grammar().is_some()),
        None => None,
    };
    match language {
        Some(language) => {
            let original = buffer.read_with(cx, |buffer, _| buffer.text_snapshot());
            let text = original.text();
            let copy = cx.new(|cx| {
                let mut copy = Buffer::local(text, cx);
                copy.set_language_registry(languages.clone());
                copy.set_language(Some(language), cx);
                copy
            });
            copy.read_with(cx, |copy, _| copy.parsing_idle()).await;
            (copy.read_with(cx, |copy, _| copy.snapshot()), original)
        }
        None => {
            buffer
                .read_with(cx, |buffer, _| buffer.parsing_idle())
                .await;
            buffer.read_with(cx, |buffer, _| (buffer.snapshot(), buffer.text_snapshot()))
        }
    }
}

/// The scope as the popup's buttons name it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScopeKind {
    #[default]
    Project,
    Module,
    Directory,
    OpenFiles,
    ChangedFiles,
}

impl ScopeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Project => "In Project",
            Self::Module => "Module",
            Self::Directory => "Directory",
            Self::OpenFiles => "Open Files",
            Self::ChangedFiles => "Changed Files",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    Project,
    Module(ProjectPath),
    /// As the project view names it: from the root of the project, with the name of the root in
    /// front when there is more than one.
    Directory(String),
    OpenFiles,
    ChangedFiles,
}

/// What the scopes are made of, read when the popup opens.
#[derive(Clone, Default)]
pub struct ScopeContext {
    /// The directory of the file in the editor.
    pub directory: String,
    pub module: Option<(ProjectPath, SharedString)>,
    pub open_buffers: Vec<Entity<Buffer>>,
}

/// The files in editor tabs.
pub fn open_buffers(workspace: &Workspace, cx: &App) -> Vec<Entity<Buffer>> {
    let mut seen = HashSet::default();
    workspace
        .items_of_type::<Editor>(cx)
        .filter_map(|editor| editor.read(cx).buffer().read(cx).as_singleton())
        .filter(|buffer| buffer.read(cx).file().is_some() && seen.insert(buffer.entity_id()))
        .collect()
}

impl ScopeContext {
    pub fn capture(workspace: &Workspace, cx: &App) -> Self {
        let project = workspace.project().read(cx);
        let active = workspace
            .active_item(cx)
            .and_then(|item| item.project_path(cx));
        let mut context = Self {
            open_buffers: open_buffers(workspace, cx),
            ..Self::default()
        };
        let Some(active) = active else {
            return context;
        };
        let full_paths = project.visible_worktrees(cx).count() > 1;
        if let Some(parent) = active.path.parent() {
            context.directory = shown_path(project, active.worktree_id, parent, full_paths, cx);
        }
        let Some(model) = IdeaModels::model(active.worktree_id, cx) else {
            return context;
        };
        let module = model
            .folders
            .of_kind(FolderKind::ContentRoot)
            .filter(|folder| active.path.starts_with(folder))
            .max_by_key(|folder| folder.as_unix_str().len());
        if let Some(folder) = module {
            let name = match folder.file_name() {
                Some(name) => Some(name.to_string()),
                None => project
                    .worktree_for_id(active.worktree_id, cx)
                    .map(|worktree| worktree.read(cx).root_name_str().to_string()),
            };
            context.module = name.map(|name| {
                (
                    ProjectPath {
                        worktree_id: active.worktree_id,
                        path: folder.clone(),
                    },
                    name.into(),
                )
            });
        }
        context
    }
}

/// A path as the searches and their filters see it, with `/` between its parts.
fn shown_path(
    project: &Project,
    worktree_id: WorktreeId,
    path: &RelPath,
    full_paths: bool,
    cx: &App,
) -> String {
    let relative = path.as_unix_str();
    if !full_paths {
        return relative.to_string();
    }
    let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
        return relative.to_string();
    };
    let root = worktree.read(cx).root_name_str().to_string();
    if relative.is_empty() {
        root
    } else {
        format!("{root}/{relative}")
    }
}

/// A path that a glob takes literally.
fn literal_glob(path: &str) -> String {
    let mut glob = String::with_capacity(path.len());
    for character in path.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '{' | '}') {
            glob.push('[');
            glob.push(character);
            glob.push(']');
        } else {
            glob.push(character);
        }
    }
    glob
}

fn normalized_directory(directory: &str) -> String {
    let directory = directory.trim().replace('\\', "/");
    let directory = directory.trim_matches('/');
    let directory = directory.strip_prefix("./").unwrap_or(directory);
    if directory == "." {
        String::new()
    } else {
        directory.to_string()
    }
}

#[derive(Clone, Default)]
enum Allowed {
    #[default]
    Any,
    Under(String),
    Files(Arc<HashSet<String>>),
}

/// What the query itself cannot express, applied to the matches of each file.
#[derive(Clone, Default)]
pub struct ResultFilter {
    allowed: Allowed,
    mask: Option<PathMatcher>,
    context: TextContext,
    roots: Arc<HashMap<WorktreeId, String>>,
    languages: Option<Arc<LanguageRegistry>>,
}

impl ResultFilter {
    fn allows_path(&self, path: &str) -> bool {
        let in_scope = match &self.allowed {
            Allowed::Any => true,
            Allowed::Under(directory) => path
                .strip_prefix(directory.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/')),
            Allowed::Files(files) => files.contains(path),
        };
        let Some(mask) = &self.mask else {
            return in_scope;
        };
        let Some(mut path) = RelPath::from_unix_str(path).log_err() else {
            return false;
        };
        // A mask that names a folder takes what is in it, as the include filter of a query does.
        in_scope
            && loop {
                if mask.is_match(path) {
                    break true;
                }
                match path.parent() {
                    Some(parent) if !parent.is_empty() => path = parent,
                    _ => break false,
                }
            }
    }

    pub async fn apply(
        &self,
        buffer: &Entity<Buffer>,
        ranges: Vec<Range<Anchor>>,
        cx: &mut AsyncApp,
    ) -> Vec<Range<Anchor>> {
        if !matches!(self.allowed, Allowed::Any) || self.mask.is_some() {
            let path = buffer.read_with(cx, |buffer, cx| {
                let file = buffer.file()?;
                let relative = file.path().as_unix_str();
                Some(match self.roots.get(&file.worktree_id(cx)) {
                    Some(root) => format!("{root}/{relative}"),
                    None => relative.to_string(),
                })
            });
            if !path.is_some_and(|path| self.allows_path(&path)) {
                return Vec::new();
            }
        }
        let context = self.context;
        if context == TextContext::Anywhere {
            return ranges;
        }
        let Some(languages) = self.languages.clone() else {
            return ranges;
        };
        let (parsed, original) = parsed_snapshot(buffer, languages, cx).await;
        cx.background_spawn(async move {
            ranges
                .into_iter()
                .filter(|range| {
                    let offset: usize = original.summary_for_anchor(&range.start);
                    context.keeps(text_kind(&parsed, offset))
                })
                .collect()
        })
        .await
    }
}

/// A search of Find in Files, which can be run again.
#[derive(Clone)]
pub struct FindRequest {
    pub text: String,
    pub options: SearchOptions,
    pub file_mask: String,
    pub exclude: PathMatcher,
    pub scope: Scope,
    pub context: TextContext,
    /// `Some` for Replace in Files.
    pub replacement: Option<String>,
    /// Whether every occurrence is to be replaced as soon as they are all found.
    pub replace_all: bool,
}

pub struct PreparedSearch {
    pub query: SearchQuery,
    pub filter: ResultFilter,
}

impl FindRequest {
    /// The query and its filter, or `None` when the scope holds no file.
    pub fn prepare(
        &self,
        project: &Entity<Project>,
        open_buffers: &[Entity<Buffer>],
        cx: &App,
    ) -> Result<Option<PreparedSearch>> {
        let project = project.read(cx);
        let path_style = project.path_style(cx);
        let full_paths = project.visible_worktrees(cx).count() > 1;
        let globs = split_glob_patterns(&self.file_mask)
            .into_iter()
            .map(str::trim)
            .filter(|glob| !glob.is_empty())
            .collect::<Vec<_>>();
        let mask = PathMatcher::new(&globs, path_style)?;

        let allowed = match &self.scope {
            Scope::Project | Scope::OpenFiles => Allowed::Any,
            Scope::Module(module) => {
                let folder = shown_path(project, module.worktree_id, &module.path, full_paths, cx);
                if folder.is_empty() {
                    Allowed::Any
                } else {
                    Allowed::Under(folder)
                }
            }
            Scope::Directory(directory) => {
                let directory = normalized_directory(directory);
                if directory.is_empty() {
                    Allowed::Any
                } else {
                    Allowed::Under(directory)
                }
            }
            Scope::ChangedFiles => {
                let mut files = HashSet::default();
                for repository in project.git_store().read(cx).repositories().values() {
                    let repository = repository.read(cx);
                    for entry in repository.cached_status() {
                        if let Some(path) =
                            repository.repo_path_to_project_path(&entry.repo_path, cx)
                        {
                            files.insert(shown_path(
                                project,
                                path.worktree_id,
                                &path.path,
                                full_paths,
                                cx,
                            ));
                        }
                    }
                }
                if files.is_empty() {
                    return Ok(None);
                }
                Allowed::Files(Arc::new(files))
            }
        };

        // The query is narrowed to the scope so that the limit of the search is not used up
        // elsewhere. Its include filter is a list of alternatives, so the mask then has to be
        // applied to the results.
        let (include, filter_mask) = match &allowed {
            Allowed::Any => (mask, None),
            Allowed::Under(directory) => (
                PathMatcher::new([literal_glob(directory)], path_style)?,
                (!globs.is_empty()).then_some(mask),
            ),
            Allowed::Files(files) => (
                PathMatcher::new(files.iter().map(|file| literal_glob(file)), path_style)?,
                (!globs.is_empty()).then_some(mask),
            ),
        };
        let buffers = matches!(self.scope, Scope::OpenFiles).then(|| open_buffers.to_vec());
        let mut query = self.options.build_query(
            &self.text,
            include,
            self.exclude.clone(),
            full_paths,
            buffers,
        )?;
        if let Some(replacement) = &self.replacement {
            query = query.with_replacement(replacement.clone());
        }
        let roots = if full_paths {
            project
                .visible_worktrees(cx)
                .map(|worktree| {
                    let worktree = worktree.read(cx);
                    (worktree.id(), worktree.root_name_str().to_string())
                })
                .collect()
        } else {
            HashMap::default()
        };
        Ok(Some(PreparedSearch {
            query,
            filter: ResultFilter {
                allowed,
                mask: filter_mask,
                context: self.context,
                roots: Arc::new(roots),
                languages: Some(project.languages().clone()),
            },
        }))
    }
}

/// Shows a search in the Find tool window. The crate of that window sets it.
#[derive(Clone, Copy)]
pub struct FindWindow(pub fn(FindRequest, &mut Workspace, &mut Window, &mut Context<Workspace>));

impl Global for FindWindow {}

/// The earlier searches of a project, the newest first.
pub(crate) fn load_history(workspace_id: Option<WorkspaceId>, cx: &App) -> Vec<String> {
    let Some(workspace_id) = workspace_id else {
        return Vec::new();
    };
    KeyValueStore::global(cx)
        .scoped(HISTORY_NAMESPACE)
        .read(&i64::from(workspace_id).to_string())
        .log_err()
        .flatten()
        .and_then(|history| serde_json::from_str(&history).log_err())
        .unwrap_or_default()
}

fn add_to_history(history: &mut Vec<String>, query: String) {
    if query.is_empty() {
        return;
    }
    history.retain(|earlier| *earlier != query);
    history.insert(0, query);
    history.truncate(HISTORY_LIMIT);
}

pub(crate) fn remember(workspace_id: Option<WorkspaceId>, query: String, cx: &App) {
    let Some(workspace_id) = workspace_id else {
        return;
    };
    let mut history = load_history(Some(workspace_id), cx);
    add_to_history(&mut history, query);
    let Some(history) = serde_json::to_string(&history).log_err() else {
        return;
    };
    let store = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        store
            .scoped(HISTORY_NAMESPACE)
            .write(i64::from(workspace_id).to_string(), history)
            .await
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_holds_only_what_is_in_it() {
        let filter = ResultFilter {
            allowed: Allowed::Under("src/net".to_string()),
            ..ResultFilter::default()
        };
        assert!(filter.allows_path("src/net/socket.rs"));
        assert!(filter.allows_path("src/net"));
        assert!(!filter.allows_path("src/network.rs"));
        assert!(!filter.allows_path("tests/src/net/socket.rs"));
    }

    #[test]
    fn a_path_with_glob_characters_is_taken_literally() {
        let matcher = PathMatcher::new(
            [literal_glob("app/[id]/{a}.tsx")],
            util::paths::PathStyle::Unix,
        )
        .unwrap();
        assert!(matcher.is_match(RelPath::from_unix_str("app/[id]/{a}.tsx").unwrap()));
        assert!(!matcher.is_match(RelPath::from_unix_str("app/i/a.tsx").unwrap()));
    }

    #[test]
    fn the_history_keeps_each_search_once_and_the_newest_first() {
        let mut history = Vec::new();
        for query in ["a", "b", "a", ""] {
            add_to_history(&mut history, query.to_string());
        }
        assert_eq!(history, ["a", "b"]);
        for number in 0..HISTORY_LIMIT + 5 {
            add_to_history(&mut history, number.to_string());
        }
        assert_eq!(history.len(), HISTORY_LIMIT);
    }

    #[test]
    fn typed_directories_are_read_the_same_way() {
        for typed in ["src/net", "src\\net\\", "./src/net/", "  src/net "] {
            assert_eq!(normalized_directory(typed), "src/net", "{typed:?}");
        }
        assert_eq!(normalized_directory("."), "");
    }
}
