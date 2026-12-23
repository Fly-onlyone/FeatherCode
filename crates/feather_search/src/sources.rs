//! The data the popups search: files, actions, symbols and text.

use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::Result;
use command_palette_hooks::CommandPaletteFilter;
use file_icons::FileIcons;
use futures::StreamExt as _;
use fuzzy_nucleo::{MaxResults, StringMatch, StringMatchCandidate, StringMatchOptions};
use git::repository::{LogSource, SearchCommitArgs};
use gpui::{Action, App, AppContext as _, AsyncApp, Entity, Task, Window};
use language::{
    Anchor, Bias, Buffer, Point, SymbolKind, ToOffset as _, ToPoint as _,
    language_settings::AllLanguageSettings,
};
use project::{Project, ProjectPath, Symbol, WorktreeId, lsp_store::SymbolLocation};
use settings::{Settings as _, SettingsContent};
use ui::{Icon, IconName, SharedString};
use util::{paths::PathStyle, rel_path::RelPath};
use workspace::{StatusBarSettings, TabBarSettings, Workspace};
use zed_actions::OpenSettingsPage;

const MAX_RECENT_FILES: usize = 50;
const MAX_RANKED_RESULTS: usize = 200;
/// How much of a matched line is shown around the match, so that a minified file does not put
/// a whole megabyte line into a row.
const TEXT_BYTES_BEFORE_MATCH: usize = 40;
const TEXT_BYTES_AFTER_MATCH: usize = 160;
const MAX_FILE_TYPES: usize = 40;
const MAX_GIT_BRANCHES: usize = 50;
const MAX_GIT_COMMITS: usize = 30;
/// A shorter query would match nearly every commit.
const MIN_COMMIT_QUERY_CHARS: usize = 3;

/// The titles of the pages of the settings editor. A test compares them with the pages.
pub(crate) const SETTINGS_PAGES: &[&str] = &[
    "Appearance",
    "Tool Windows",
    "System Settings",
    "Keymap",
    "General",
    "Editor Appearance",
    "Editor Tabs",
    "Font",
    "Color Scheme",
    "Code Style",
    "Inspections",
    "File and Code Templates",
    "Live Templates",
    "File Types",
    "Inlay Hints",
    "Version Control",
    "Debugger",
    "Languages & Tools",
    "Terminal",
    "AI",
    "Developer",
    "Backup and Sync",
];

#[derive(Clone, Debug)]
pub(crate) struct FileResult {
    pub project_path: ProjectPath,
    pub name: SharedString,
    pub directory: SharedString,
}

impl FileResult {
    fn new(project_path: ProjectPath, shown_path: &RelPath, path_style: PathStyle) -> Self {
        Self {
            project_path,
            name: shown_path
                .file_name()
                .unwrap_or_default()
                .to_string()
                .into(),
            directory: shown_path
                .parent()
                .map(|parent| parent.display(path_style).into_owned())
                .unwrap_or_default()
                .into(),
        }
    }

    pub fn icon(&self, cx: &App) -> Icon {
        FileIcons::get_icon(Path::new(self.name.as_ref()), cx)
            .map(Icon::from_path)
            .unwrap_or_else(|| Icon::new(IconName::File))
    }
}

fn shows_worktree_root_names(project: &Project, cx: &App) -> bool {
    project
        .visible_worktrees(cx)
        .filter(|worktree| !worktree.read(cx).is_single_file())
        .nth(1)
        .is_some()
}

/// The files the workspace visited, most recent first. The file that is on screen comes last,
/// so that the first entry is the one to go back to.
pub(crate) fn recent_files(workspace: &Workspace, cx: &App) -> Vec<FileResult> {
    let project = workspace.project().read(cx);
    let path_style = project.path_style(cx);
    let show_root_names = shows_worktree_root_names(project, cx);
    let mut files = workspace
        .recent_navigation_history(Some(MAX_RECENT_FILES), cx)
        .into_iter()
        .filter_map(|(project_path, _)| {
            let worktree = project.worktree_for_id(project_path.worktree_id, cx)?;
            let worktree = worktree.read(cx);
            if !worktree.entry_for_path(&project_path.path)?.is_file() {
                return None;
            }
            let shown_path = if show_root_names || worktree.is_single_file() {
                worktree.root_name().join(&project_path.path)
            } else {
                project_path.path.to_rel_path_buf()
            };
            Some(FileResult::new(project_path, &shown_path, path_style))
        })
        .collect::<Vec<_>>();

    let current_path = workspace
        .active_item(cx)
        .and_then(|item| item.project_path(cx));
    if let Some(current_path) = current_path
        && let Some(position) = files
            .iter()
            .position(|file| file.project_path == current_path)
    {
        let current_file = files.remove(position);
        files.push(current_file);
    }
    files
}

/// The extension by which the file type filter tells files apart, empty for a file without one.
pub(crate) fn file_type(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => extension.to_lowercase(),
        _ => String::new(),
    }
}

/// The types of the files in the project, the most frequent ones, sorted by name.
pub(crate) fn project_file_types(project: &Entity<Project>, cx: &App) -> Task<Vec<String>> {
    let snapshots = project
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).snapshot())
        .collect::<Vec<_>>();
    cx.background_spawn(async move {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for snapshot in &snapshots {
            for entry in snapshot.files(false, 0) {
                if let Some(name) = entry.path.file_name() {
                    *counts.entry(file_type(name)).or_default() += 1;
                }
            }
        }
        let mut counts = counts.into_iter().collect::<Vec<_>>();
        counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let mut types = counts
            .into_iter()
            .take(MAX_FILE_TYPES)
            .map(|(file_type, _)| file_type)
            .collect::<Vec<_>>();
        types.sort();
        types
    })
}

/// With `include_non_project` the ignored and excluded files are searched too.
pub(crate) fn search_files(
    project: &Entity<Project>,
    query: String,
    relative_to: Option<Arc<RelPath>>,
    include_non_project: bool,
    cancel_flag: Arc<AtomicBool>,
    cx: &App,
) -> Task<Vec<FileResult>> {
    let project = project.read(cx);
    let path_style = project.path_style(cx);
    let include_root_name = shows_worktree_root_names(project, cx);
    let worktree_store = project.worktree_store();
    let mut single_file_worktrees = HashSet::new();
    let candidate_sets = worktree_store
        .read(cx)
        .visible_worktrees_and_single_files(cx)
        .map(|worktree| {
            let worktree = worktree.read(cx);
            if worktree.is_single_file() {
                single_file_worktrees.insert(worktree.id());
            }
            project::PathMatchCandidateSet {
                snapshot: worktree.snapshot(),
                include_ignored: include_non_project
                    || worktree.root_entry().is_some_and(|entry| entry.is_ignored),
                include_root_name,
                candidates: project::Candidates::Files,
                idea_model: (!include_non_project)
                    .then(|| project::idea::IdeaModels::model(worktree.id(), cx))
                    .flatten(),
            }
        })
        .collect::<Vec<_>>();
    let executor = cx.background_executor().clone();

    cx.spawn(async move |_| {
        let matches = fuzzy_nucleo::match_path_sets(
            candidate_sets.as_slice(),
            &query,
            &relative_to,
            fuzzy_nucleo::PathMatchOptions {
                max_results: MaxResults::limit::<MAX_RANKED_RESULTS>(),
                cancel_flag: Some(&cancel_flag),
                ..Default::default()
            },
            executor,
        )
        .await;
        matches
            .into_iter()
            .map(|path_match| {
                let worktree_id = WorktreeId::from_usize(path_match.worktree_id);
                let shown_path = path_match.path_prefix.join(&path_match.path);
                // A single-file worktree addresses its file by the empty path.
                let path = if single_file_worktrees.contains(&worktree_id) {
                    RelPath::empty_arc()
                } else {
                    path_match.path
                };
                FileResult::new(ProjectPath { worktree_id, path }, &shown_path, path_style)
            })
            .collect()
    })
}

/// A boolean setting that Search Everywhere lists with its switch.
pub(crate) struct SettingSwitch {
    pub name: &'static str,
    pub read: fn(&App) -> bool,
    pub write: fn(&mut SettingsContent, bool),
}

const SWITCHES: &[SettingSwitch] = &[
    SettingSwitch {
        name: "Show Line Numbers",
        read: |cx| editor::EditorSettings::get_global(cx).gutter.line_numbers,
        write: |content, value| {
            content.editor.gutter.get_or_insert_default().line_numbers = Some(value);
        },
    },
    SettingSwitch {
        name: "Show Sticky Lines",
        read: |cx| editor::EditorSettings::get_global(cx).sticky_scroll.enabled,
        write: |content, value| {
            content.editor.sticky_scroll.get_or_insert_default().enabled = Some(value);
        },
    },
    SettingSwitch {
        name: "Show Inlay Hints",
        read: |cx| {
            AllLanguageSettings::get_global(cx)
                .defaults
                .inlay_hints
                .enabled
        },
        write: |content, value| {
            content
                .project
                .all_languages
                .defaults
                .inlay_hints
                .get_or_insert_default()
                .enabled = Some(value);
        },
    },
    SettingSwitch {
        name: "Show Editor Tabs",
        read: |cx| TabBarSettings::get_global(cx).show,
        write: |content, value| {
            content.tab_bar.get_or_insert_default().show = Some(value);
        },
    },
    SettingSwitch {
        name: "Show Status Bar",
        read: |cx| StatusBarSettings::get_global(cx).show,
        write: |content, value| {
            content.status_bar.get_or_insert_default().show = Some(value);
        },
    },
];

pub(crate) enum CommandKind {
    Action(Box<dyn Action>),
    Switch(&'static SettingSwitch),
}

pub(crate) struct Command {
    pub name: SharedString,
    pub kind: CommandKind,
}

/// The actions that apply to what is focused, the settings pages and the switches. Call this
/// before a popup takes the focus.
pub(crate) fn available_commands(window: &mut Window, cx: &mut App) -> Vec<Command> {
    let filter = CommandPaletteFilter::try_global(cx);
    let mut commands = window
        .available_actions(cx)
        .into_iter()
        .filter(|action| !filter.is_some_and(|filter| filter.is_hidden(&**action)))
        .map(|action| Command {
            name: command_palette::humanize_action_name(action.name()).into(),
            kind: CommandKind::Action(action),
        })
        .collect::<Vec<_>>();
    commands.extend(SETTINGS_PAGES.iter().map(|page| Command {
        name: format!("Settings: {page}").into(),
        kind: CommandKind::Action(Box::new(OpenSettingsPage {
            page: (*page).to_string(),
            target: None,
        })),
    }));
    commands.extend(SWITCHES.iter().map(|switch| Command {
        name: switch.name.into(),
        kind: CommandKind::Switch(switch),
    }));
    commands.sort_by(|left, right| left.name.cmp(&right.name));
    commands
}

/// Ranks action names against the query. An empty query keeps every name in its given order.
pub(crate) fn match_command_names(
    names: Vec<SharedString>,
    query: &str,
    cancel_flag: Arc<AtomicBool>,
    cx: &App,
) -> Task<Vec<StringMatch>> {
    let query = command_palette::normalize_action_query(query);
    cx.background_spawn(async move {
        let candidates = names
            .into_iter()
            .enumerate()
            .map(|(id, name)| StringMatchCandidate::new(id, name))
            .collect::<Vec<_>>();
        fuzzy_nucleo::match_strings(
            &candidates,
            &query,
            StringMatchOptions {
                cancel_flag: Some(&cancel_flag),
                ..Default::default()
            },
        )
    })
}

pub(crate) struct SymbolMatch {
    pub symbol: Symbol,
    pub positions: Vec<usize>,
}

impl SymbolMatch {
    pub fn is_class(&self) -> bool {
        matches!(
            self.symbol.kind,
            SymbolKind::Class | SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Interface
        )
    }
}

pub(crate) fn search_symbols(
    project: &Entity<Project>,
    query: String,
    cancel_flag: Arc<AtomicBool>,
    cx: &mut App,
) -> Task<Result<Vec<SymbolMatch>>> {
    let symbols = project.update(cx, |project, cx| project.symbols(&query, cx));
    // Language servers such as rust-analyzer accept a path as the query; only its last segment
    // is part of a symbol's name.
    let name_query = query
        .rsplit_once("::")
        .map_or(query.as_str(), |(_, name)| name)
        .to_owned();
    cx.spawn(async move |cx| {
        let symbols = symbols.await?;
        let matches = cx
            .background_spawn(async move {
                let candidates = symbols
                    .iter()
                    .enumerate()
                    .map(|(id, symbol)| {
                        StringMatchCandidate::new(id, symbol.label.filter_text().to_string())
                    })
                    .collect::<Vec<_>>();
                let string_matches = fuzzy_nucleo::match_strings(
                    &candidates,
                    &name_query,
                    StringMatchOptions {
                        max_results: MaxResults::limit::<MAX_RANKED_RESULTS>(),
                        cancel_flag: Some(&cancel_flag),
                        ..Default::default()
                    },
                );
                let mut symbols = symbols.into_iter().map(Some).collect::<Vec<_>>();
                let mut matches = string_matches
                    .into_iter()
                    .filter_map(|string_match| {
                        let symbol = symbols.get_mut(string_match.candidate_id)?.take()?;
                        Some(SymbolMatch {
                            symbol,
                            positions: string_match.positions,
                        })
                    })
                    .collect::<Vec<_>>();
                // Stable, so the ranking holds within the project's symbols and within the rest.
                matches.sort_by_key(|symbol_match| {
                    !matches!(symbol_match.symbol.path, SymbolLocation::InProject(_))
                });
                matches
            })
            .await;
        Ok(matches)
    })
}

pub(crate) struct TextMatch {
    pub buffer: Entity<Buffer>,
    pub range: Range<Anchor>,
    pub line: SharedString,
    pub highlight: Range<usize>,
    pub file_name: SharedString,
    pub line_number: u32,
}

pub(crate) fn text_matches(
    buffer: &Entity<Buffer>,
    ranges: &[Range<Anchor>],
    limit: usize,
    cx: &AsyncApp,
) -> Vec<TextMatch> {
    let (snapshot, file_name) = buffer.read_with(cx, |buffer, cx| {
        let file_name = buffer
            .file()
            .map(|file| SharedString::from(file.file_name(cx).to_string()))
            .unwrap_or_default();
        (buffer.snapshot(), file_name)
    });
    ranges
        .iter()
        .take(limit)
        .map(|range| {
            let start = range.start.to_offset(&snapshot);
            let end = range.end.to_offset(&snapshot);
            let row = range.start.to_point(&snapshot).row;
            let line_start = snapshot.point_to_offset(Point::new(row, 0));
            let line_end = snapshot.point_to_offset(Point::new(row, snapshot.line_len(row)));
            let shown_start = snapshot.clip_offset(
                start
                    .saturating_sub(TEXT_BYTES_BEFORE_MATCH)
                    .max(line_start),
                Bias::Left,
            );
            let shown_end = snapshot.clip_offset(
                start.saturating_add(TEXT_BYTES_AFTER_MATCH).min(line_end),
                Bias::Right,
            );
            let shown = snapshot
                .text_for_range(shown_start..shown_end)
                .collect::<String>();
            let line = shown.trim_start();
            let trimmed_bytes = shown.len() - line.len();
            let in_line = |offset: usize| {
                offset
                    .min(shown_end)
                    .saturating_sub(shown_start)
                    .saturating_sub(trimmed_bytes)
            };
            TextMatch {
                buffer: buffer.clone(),
                range: range.clone(),
                highlight: in_line(start)..in_line(end),
                line: line.to_string().into(),
                file_name: file_name.clone(),
                line_number: row + 1,
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GitHit {
    Branch {
        name: SharedString,
        is_head: bool,
    },
    Commit {
        sha: SharedString,
        subject: SharedString,
    },
}

/// The branches whose names match, then the commits whose message or hash does.
pub(crate) fn search_git(
    project: &Entity<Project>,
    query: String,
    cancel_flag: Arc<AtomicBool>,
    cx: &mut App,
) -> Task<Vec<GitHit>> {
    let Some(repository) = project.read(cx).active_repository(cx) else {
        return Task::ready(Vec::new());
    };
    let branches = repository
        .read(cx)
        .branch_list
        .iter()
        .map(|branch| {
            (
                SharedString::from(branch.name().to_string()),
                branch.is_head,
            )
        })
        .collect::<Vec<_>>();
    cx.spawn(async move |cx| {
        let branch_query = query.clone();
        let mut hits = cx
            .background_spawn(async move {
                let candidates = branches
                    .iter()
                    .enumerate()
                    .map(|(id, (name, _))| StringMatchCandidate::new(id, name.clone()))
                    .collect::<Vec<_>>();
                let ids = if branch_query.is_empty() {
                    (0..branches.len()).collect::<Vec<_>>()
                } else {
                    fuzzy_nucleo::match_strings(
                        &candidates,
                        &branch_query,
                        StringMatchOptions {
                            cancel_flag: Some(&cancel_flag),
                            ..Default::default()
                        },
                    )
                    .into_iter()
                    .map(|string_match| string_match.candidate_id)
                    .collect()
                };
                ids.into_iter()
                    .take(MAX_GIT_BRANCHES)
                    .filter_map(|id| branches.get(id))
                    .map(|(name, is_head)| GitHit::Branch {
                        name: name.clone(),
                        is_head: *is_head,
                    })
                    .collect::<Vec<_>>()
            })
            .await;
        if query.chars().count() < MIN_COMMIT_QUERY_CHARS {
            return hits;
        }

        let (sender, receiver) = async_channel::unbounded();
        repository.update(cx, |repository, cx| {
            repository.search_commits(
                LogSource::All,
                SearchCommitArgs {
                    query: query.into(),
                    case_sensitive: false,
                },
                sender,
                cx,
            );
        });
        let mut commits = std::pin::pin!(receiver.take(MAX_GIT_COMMITS));
        while let Some(oid) = commits.next().await {
            let details = repository.update(cx, |repository, _| repository.show(oid.to_string()));
            if let Ok(Ok(details)) = details.await {
                let subject = details.message.lines().next().unwrap_or_default();
                hits.push(GitHit::Commit {
                    sha: details.sha.clone(),
                    subject: subject.to_string().into(),
                });
            }
        }
        hits
    })
}
