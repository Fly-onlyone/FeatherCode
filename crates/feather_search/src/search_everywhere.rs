//! One popup that searches classes, files, symbols, actions and text.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use editor::{Editor, SelectionEffects, scroll::Autoscroll};
use futures::StreamExt as _;
use fuzzy_nucleo::StringMatch;
use gpui::{
    App, Context, DismissEvent, Entity, EntityId, EventEmitter, FocusHandle, Focusable, Render,
    Task, WeakEntity, Window, rems,
};
use language::{Anchor, Bias, Buffer};
use picker::{Picker, PickerDelegate};
use project::{
    Project, ProjectPath, SearchResults, Symbol, WorktreeId,
    lsp_store::SymbolLocation,
    search::{SearchQuery, SearchResult},
};
use settings::Settings as _;
use ui::{HighlightedLabel, KeyBinding, ListItem, ListItemSpacing, Metrics, prelude::*};
use util::{ResultExt as _, paths::PathMatcher, rel_path::RelPath};
use workspace::{ModalView, Workspace, WorkspaceSettings, notifications::NotifyTaskExt as _};

use crate::{
    SelectNextTab, SelectPreviousTab, ToggleSearchEverywhere,
    sources::{
        Command, FileResult, SymbolMatch, TextMatch, available_commands, match_command_names,
        recent_files, search_files, search_symbols, text_matches,
    },
};

const WIDTH_REMS: f32 = 44.;
const MAX_SECTION_RESULTS_IN_ALL: usize = 8;
const MIN_TEXT_QUERY_CHARS: usize = 2;
const MAX_TEXT_MATCHES: usize = 200;
const TEXT_RESULTS_BATCH_SIZE: usize = 64;
const TEXT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    All,
    Classes,
    Files,
    Symbols,
    Actions,
    Text,
}

impl Tab {
    const ORDER: [Tab; 6] = [
        Tab::All,
        Tab::Classes,
        Tab::Files,
        Tab::Symbols,
        Tab::Actions,
        Tab::Text,
    ];

    fn label(self) -> &'static str {
        match self {
            Tab::All => "All",
            Tab::Classes => "Classes",
            Tab::Files => "Files",
            Tab::Symbols => "Symbols",
            Tab::Actions => "Actions",
            Tab::Text => "Text",
        }
    }

    fn sections(self) -> &'static [Section] {
        match self {
            Tab::All => &[
                Section::Classes,
                Section::Files,
                Section::Symbols,
                Section::Actions,
            ],
            Tab::Classes => &[Section::Classes],
            Tab::Files => &[Section::Files],
            Tab::Symbols => &[Section::Symbols],
            Tab::Actions => &[Section::Actions],
            Tab::Text => &[Section::Text],
        }
    }

    fn neighbor(self, forward: bool) -> Tab {
        let count = Self::ORDER.len();
        let position = Self::ORDER
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default();
        let step = if forward { 1 } else { count - 1 };
        Self::ORDER
            .get((position + step) % count)
            .copied()
            .unwrap_or(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Classes,
    Files,
    Symbols,
    Actions,
    Text,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Classes => "Classes",
            Section::Files => "Files",
            Section::Symbols => "Symbols",
            Section::Actions => "Actions",
            Section::Text => "Text",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    Header(Section),
    /// An index into the results of the section. Classes and symbols share their results.
    Result(Section, usize),
}

/// What identifies a row's result when the rows around it change.
#[derive(PartialEq)]
enum ResultKey {
    File(ProjectPath),
    Symbol {
        name: String,
        worktree_id: WorktreeId,
        path: Option<ProjectPath>,
        row: u32,
        column: u32,
    },
    Action(usize),
    Text(EntityId, Anchor),
}

/// The results of one source, tagged with the query they answer. Older results stay on screen
/// until the newer ones arrive.
pub(crate) struct Results<T> {
    pub items: Vec<T>,
    generation: usize,
}

impl<T> Results<T> {
    fn new(items: Vec<T>, generation: usize) -> Self {
        Self { items, generation }
    }
}

pub(crate) struct SearchEverywhere {
    pub picker: Entity<Picker<SearchEverywhereDelegate>>,
}

impl ModalView for SearchEverywhere {}

impl EventEmitter<DismissEvent> for SearchEverywhere {}

impl Focusable for SearchEverywhere {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleSearchEverywhere, window, cx| {
        SearchEverywhere::toggle(workspace, window, cx);
    });
}

impl SearchEverywhere {
    fn toggle(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        if workspace.active_modal::<Self>(cx).is_some() {
            workspace.hide_modal(window, cx);
            return;
        }
        if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
            return;
        }

        let previous_focus_handle = window
            .focused(cx)
            .unwrap_or_else(|| workspace.focus_handle(cx));
        let commands = available_commands(window, cx);
        let recent_files = recent_files(workspace, cx);
        let current_path = workspace
            .active_item(cx)
            .and_then(|item| item.project_path(cx))
            .map(|project_path| project_path.path);
        let project = workspace.project().clone();
        let weak_workspace = workspace.weak_handle();

        workspace.toggle_modal(window, cx, move |window, cx| {
            let delegate = SearchEverywhereDelegate {
                search_everywhere: cx.entity().downgrade(),
                workspace: weak_workspace,
                project,
                previous_focus_handle,
                recent_files,
                current_path,
                commands,
                tab: Tab::All,
                query: String::new(),
                generation: 0,
                symbols: Results::new(Vec::new(), 0),
                files: Results::new(Vec::new(), 0),
                actions: Results::new(Vec::new(), 0),
                text: Results::new(Vec::new(), 0),
                rows: Vec::new(),
                selected_index: 0,
                selection_chosen: false,
                pending_confirm: None,
                error: None,
                cancel_flag: Arc::new(AtomicBool::new(false)),
                search_tasks: Vec::new(),
            };
            let picker = cx.new(|cx| {
                Picker::uniform_list(delegate, window, cx)
                    .embedded()
                    .initial_width(rems(WIDTH_REMS))
                    .reopenable(false, cx)
                    .show_scrollbar(true)
            });
            SearchEverywhere { picker }
        });
    }

    pub(crate) fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.tab = tab;
            picker.refresh_placeholder(window, cx);
            picker.refresh(window, cx);
            picker.focus(window, cx);
        });
        cx.notify();
    }

    fn select_next_tab(&mut self, _: &SelectNextTab, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.picker.read(cx).delegate.tab.neighbor(true);
        self.set_tab(tab, window, cx);
    }

    fn select_previous_tab(
        &mut self,
        _: &SelectPreviousTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.picker.read(cx).delegate.tab.neighbor(false);
        self.set_tab(tab, window, cx);
    }
}

impl Render for SearchEverywhere {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected_tab = self.picker.read(cx).delegate.tab;
        let metrics = Metrics::get(cx);
        let tab_bar = h_flex()
            .h(metrics.search_tab_height.rems())
            .px(metrics.popup_inset.rems())
            .gap(metrics.action_gap.rems())
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .children(Tab::ORDER.into_iter().map(|tab| {
                Button::new(tab.label(), tab.label())
                    .toggle_state(tab == selected_tab)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_tab(tab, window, cx);
                    }))
            }));

        v_flex()
            .key_context("FeatherSearchEverywhere")
            .w(rems(WIDTH_REMS))
            .elevation_3(cx)
            .on_action(cx.listener(Self::select_next_tab))
            .on_action(cx.listener(Self::select_previous_tab))
            .child(tab_bar)
            .child(self.picker.clone())
    }
}

pub(crate) struct SearchEverywhereDelegate {
    search_everywhere: WeakEntity<SearchEverywhere>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    previous_focus_handle: FocusHandle,
    recent_files: Vec<FileResult>,
    current_path: Option<Arc<RelPath>>,
    pub commands: Vec<Command>,
    pub tab: Tab,
    query: String,
    generation: usize,
    symbols: Results<SymbolMatch>,
    pub files: Results<FileResult>,
    pub actions: Results<StringMatch>,
    pub text: Results<TextMatch>,
    pub rows: Vec<Row>,
    selected_index: usize,
    /// Whether the user moved the selection since the query changed.
    selection_chosen: bool,
    /// Enter was pressed before the selected result caught up with the query.
    pending_confirm: Option<bool>,
    error: Option<SharedString>,
    cancel_flag: Arc<AtomicBool>,
    search_tasks: Vec<Task<()>>,
}

impl SearchEverywhereDelegate {
    fn section_generation(&self, section: Section) -> usize {
        match section {
            Section::Classes | Section::Symbols => self.symbols.generation,
            Section::Files => self.files.generation,
            Section::Actions => self.actions.generation,
            Section::Text => self.text.generation,
        }
    }

    fn is_searching(&self) -> bool {
        self.tab
            .sections()
            .iter()
            .any(|section| self.section_generation(*section) != self.generation)
    }

    fn rebuild_rows(&mut self) {
        let show_headers = self.tab == Tab::All;
        let limit = if show_headers {
            MAX_SECTION_RESULTS_IN_ALL
        } else {
            usize::MAX
        };
        let mut rows = Vec::new();
        for &section in self.tab.sections() {
            let indices: Vec<usize> = match section {
                Section::Classes => self
                    .symbols
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, symbol_match)| symbol_match.is_class())
                    .map(|(index, _)| index)
                    .take(limit)
                    .collect(),
                // Next to the Classes section, the classes are not repeated.
                Section::Symbols => self
                    .symbols
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, symbol_match)| !(show_headers && symbol_match.is_class()))
                    .map(|(index, _)| index)
                    .take(limit)
                    .collect(),
                Section::Files => (0..self.files.items.len().min(limit)).collect(),
                Section::Actions => (0..self.actions.items.len().min(limit)).collect(),
                Section::Text => (0..self.text.items.len().min(limit)).collect(),
            };
            if indices.is_empty() {
                continue;
            }
            if show_headers {
                rows.push(Row::Header(section));
            }
            rows.extend(indices.into_iter().map(|index| Row::Result(section, index)));
        }
        self.rows = rows;
    }

    fn result_key(&self, row: Row) -> Option<(Section, ResultKey)> {
        let Row::Result(section, index) = row else {
            return None;
        };
        let key = match section {
            Section::Classes | Section::Symbols => {
                let symbol = &self.symbols.items.get(index)?.symbol;
                ResultKey::Symbol {
                    name: symbol.name.clone(),
                    worktree_id: symbol.source_worktree_id,
                    path: match &symbol.path {
                        SymbolLocation::InProject(project_path) => Some(project_path.clone()),
                        SymbolLocation::OutsideProject { .. } => None,
                    },
                    row: symbol.range.start.0.row,
                    column: symbol.range.start.0.column,
                }
            }
            Section::Files => ResultKey::File(self.files.items.get(index)?.project_path.clone()),
            Section::Actions => ResultKey::Action(self.actions.items.get(index)?.candidate_id),
            Section::Text => {
                let text_match = self.text.items.get(index)?;
                ResultKey::Text(text_match.buffer.entity_id(), text_match.range.start)
            }
        };
        Some((section, key))
    }

    fn selected_key(&self) -> Option<(Section, ResultKey)> {
        self.result_key(*self.rows.get(self.selected_index)?)
    }

    fn first_result_index(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row, Row::Result(..)))
    }

    fn open_symbol(
        &self,
        symbol: Symbol,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let buffer = self.project.update(cx, |project, cx| {
            project.open_buffer_for_symbol(&symbol, cx)
        });
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let buffer = buffer.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                let position = {
                    let buffer = buffer.read(cx);
                    buffer.anchor_before(buffer.clip_point_utf16(symbol.range.start, Bias::Left))
                };
                open_buffer_at(workspace, buffer, position, secondary, window, cx);
            })
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    fn open_file(
        &self,
        project_path: ProjectPath,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let weak_workspace = self.workspace.clone();
        self.workspace
            .update(cx, |workspace, cx| {
                let task = if secondary {
                    workspace.split_path_preview(project_path, false, None, window, cx)
                } else {
                    workspace.open_path(project_path, None, true, window, cx)
                };
                task.detach_and_notify_err(weak_workspace, window, cx);
            })
            .log_err();
    }

    fn dismiss(&self, cx: &mut Context<Picker<Self>>) {
        self.search_everywhere
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }
}

/// The commands that an abbreviation of the query names, the exact ones first. An abbreviation
/// is an entry of `command_aliases`, which the Keymap page adds.
fn abbreviated_commands(commands: &[Command], query: &str, cx: &App) -> Vec<StringMatch> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut matches: Vec<(bool, usize)> = WorkspaceSettings::get_global(cx)
        .command_aliases
        .iter()
        .filter(|(abbreviation, _)| abbreviation.to_lowercase().starts_with(&query))
        .filter_map(|(abbreviation, target)| {
            let target: &str = target.as_ref();
            let position = commands
                .iter()
                .position(|command| command.action.name() == target)?;
            Some((abbreviation.to_lowercase() != query, position))
        })
        .collect();
    matches.sort_unstable();
    matches
        .into_iter()
        .filter_map(|(_, candidate_id)| {
            Some(StringMatch {
                candidate_id,
                score: 1.,
                positions: Vec::new(),
                string: commands.get(candidate_id)?.name.clone(),
            })
        })
        .collect()
}

/// The abbreviated commands, then the others that the names matched.
fn with_abbreviated(
    mut abbreviated: Vec<StringMatch>,
    matches: Vec<StringMatch>,
) -> Vec<StringMatch> {
    abbreviated.dedup_by_key(|found| found.candidate_id);
    let others: Vec<StringMatch> = matches
        .into_iter()
        .filter(|found| {
            abbreviated
                .iter()
                .all(|first| first.candidate_id != found.candidate_id)
        })
        .collect();
    abbreviated.extend(others);
    abbreviated
}

fn open_buffer_at(
    workspace: &mut Workspace,
    buffer: Entity<Buffer>,
    position: Anchor,
    secondary: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let pane = secondary.then(|| workspace.adjacent_pane(window, cx));
    let editor =
        workspace.open_project_item::<Editor>(pane, buffer, true, true, true, true, window, cx);
    editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let Some(anchor) = snapshot.anchor_in_buffer(position) else {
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

/// Puts the results of one source on screen, keeping the selection where the user put it.
fn receive(
    picker: &mut Picker<SearchEverywhereDelegate>,
    generation: usize,
    window: &mut Window,
    cx: &mut Context<Picker<SearchEverywhereDelegate>>,
    apply: impl FnOnce(&mut SearchEverywhereDelegate),
) {
    let delegate = &mut picker.delegate;
    if delegate.generation != generation {
        return;
    }
    let chosen_key = delegate
        .selection_chosen
        .then(|| delegate.selected_key())
        .flatten();
    apply(delegate);
    delegate.rebuild_rows();
    let target = chosen_key
        .and_then(|key| {
            delegate
                .rows
                .iter()
                .position(|row| delegate.result_key(*row).as_ref() == Some(&key))
        })
        .or_else(|| delegate.first_result_index());

    match target {
        Some(index) => {
            let selection_chosen = delegate.selection_chosen;
            picker.set_selected_index(index, None, true, window, cx);
            picker.delegate.selection_chosen = selection_chosen;
        }
        None => picker.delegate.selected_index = 0,
    }
    if let Some(secondary) = picker.delegate.pending_confirm.take() {
        picker.delegate.confirm(secondary, window, cx);
    }
    cx.notify();
}

impl PickerDelegate for SearchEverywhereDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "feather search everywhere"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        match self.tab {
            Tab::All => "Search everywhere",
            Tab::Classes => "Search classes",
            Tab::Files => "Search files",
            Tab::Symbols => "Search symbols",
            Tab::Actions => "Search actions",
            Tab::Text => "Search in files",
        }
        .into()
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        let text = if self.is_searching() {
            "Searching…"
        } else if self.tab == Tab::Text && self.query.chars().count() < MIN_TEXT_QUERY_CHARS {
            "Type at least 2 characters"
        } else {
            "Nothing found"
        };
        Some(text.into())
    }

    fn match_count(&self) -> usize {
        self.rows.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
        self.selection_chosen = true;
    }

    fn can_select(
        &self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> bool {
        matches!(self.rows.get(index), Some(Row::Result(..)))
    }

    fn select_on_hover(&self) -> bool {
        false
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.cancel_flag.store(true, Ordering::Release);
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.search_tasks.clear();
        self.generation += 1;
        self.query = query.clone();
        self.selection_chosen = false;
        self.pending_confirm = None;
        self.error = None;

        let generation = self.generation;
        let sections = self.tab.sections();

        let wants_symbols =
            sections.contains(&Section::Classes) || sections.contains(&Section::Symbols);
        if wants_symbols && !query.is_empty() {
            let task = search_symbols(&self.project, query.clone(), self.cancel_flag.clone(), cx);
            self.search_tasks
                .push(cx.spawn_in(window, async move |picker, cx| {
                    let result = task.await;
                    picker
                        .update_in(cx, |picker, window, cx| {
                            receive(picker, generation, window, cx, |delegate| match result {
                                Ok(matches) => {
                                    delegate.symbols = Results::new(matches, generation);
                                }
                                Err(error) => {
                                    delegate.symbols = Results::new(Vec::new(), generation);
                                    delegate.error =
                                        Some(format!("Symbol search failed: {error:#}").into());
                                }
                            });
                        })
                        .log_err();
                }));
        } else {
            self.symbols = Results::new(Vec::new(), generation);
        }

        let wants_files = sections.contains(&Section::Files);
        if wants_files && !query.is_empty() {
            let task = search_files(
                &self.project,
                query.clone(),
                self.current_path.clone(),
                self.cancel_flag.clone(),
                cx,
            );
            self.search_tasks
                .push(cx.spawn_in(window, async move |picker, cx| {
                    let files = task.await;
                    picker
                        .update_in(cx, |picker, window, cx| {
                            receive(picker, generation, window, cx, |delegate| {
                                delegate.files = Results::new(files, generation);
                            });
                        })
                        .log_err();
                }));
        } else {
            let files = if wants_files {
                self.recent_files.clone()
            } else {
                Vec::new()
            };
            self.files = Results::new(files, generation);
        }

        let wants_actions =
            sections.contains(&Section::Actions) && (self.tab == Tab::Actions || !query.is_empty());
        if wants_actions {
            let names = self
                .commands
                .iter()
                .map(|command| command.name.clone())
                .collect();
            let task = match_command_names(names, &query, self.cancel_flag.clone(), cx);
            let abbreviated = abbreviated_commands(&self.commands, &query, cx);
            self.search_tasks
                .push(cx.spawn_in(window, async move |picker, cx| {
                    let matches = with_abbreviated(abbreviated, task.await);
                    picker
                        .update_in(cx, |picker, window, cx| {
                            receive(picker, generation, window, cx, |delegate| {
                                delegate.actions = Results::new(matches, generation);
                            });
                        })
                        .log_err();
                }));
        } else {
            self.actions = Results::new(Vec::new(), generation);
        }

        let wants_text =
            sections.contains(&Section::Text) && query.chars().count() >= MIN_TEXT_QUERY_CHARS;
        let search_query = wants_text.then(|| {
            SearchQuery::text(
                &query,
                false,
                false,
                false,
                PathMatcher::default(),
                PathMatcher::default(),
                false,
                None,
            )
        });
        match search_query {
            Some(Ok(search_query)) => {
                let project = self.project.clone();
                self.search_tasks
                    .push(cx.spawn_in(window, async move |picker, cx| {
                        cx.background_executor().timer(TEXT_SEARCH_DEBOUNCE).await;
                        let SearchResults {
                            task_handle: _search,
                            rx,
                        } = project.update(cx, |project, cx| project.search(search_query, cx));
                        let mut batches = std::pin::pin!(rx.ready_chunks(TEXT_RESULTS_BATCH_SIZE));
                        let mut total = 0;
                        while total < MAX_TEXT_MATCHES {
                            let Some(batch) = batches.next().await else {
                                break;
                            };
                            let mut found = Vec::new();
                            for result in batch {
                                if let SearchResult::Buffer { buffer, ranges } = result {
                                    let matches = text_matches(
                                        &buffer,
                                        &ranges,
                                        MAX_TEXT_MATCHES - total,
                                        cx,
                                    );
                                    total += matches.len();
                                    found.extend(matches);
                                }
                            }
                            if found.is_empty() {
                                continue;
                            }
                            let updated = picker.update_in(cx, |picker, window, cx| {
                                receive(picker, generation, window, cx, |delegate| {
                                    if delegate.text.generation != generation {
                                        delegate.text = Results::new(Vec::new(), generation);
                                    }
                                    delegate.text.items.extend(found);
                                });
                            });
                            if updated.log_err().is_none() {
                                return;
                            }
                        }
                        picker
                            .update_in(cx, |picker, window, cx| {
                                receive(picker, generation, window, cx, |delegate| {
                                    if delegate.text.generation != generation {
                                        delegate.text = Results::new(Vec::new(), generation);
                                    }
                                });
                            })
                            .log_err();
                    }));
            }
            Some(Err(error)) => {
                self.text = Results::new(Vec::new(), generation);
                self.error = Some(format!("Text search failed: {error:#}").into());
            }
            None => self.text = Results::new(Vec::new(), generation),
        }

        self.rebuild_rows();
        self.selected_index = self.first_result_index().unwrap_or(0);
        cx.notify();
        // The sources report on their own. Waiting for them here would hold back Enter until
        // the slowest one is done.
        Task::ready(())
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(Row::Result(section, index)) = self.rows.get(self.selected_index).copied() else {
            if self.is_searching() {
                self.pending_confirm = Some(secondary);
            }
            return;
        };
        if self.section_generation(section) != self.generation {
            self.pending_confirm = Some(secondary);
            return;
        }

        match section {
            Section::Classes | Section::Symbols => {
                let Some(symbol_match) = self.symbols.items.get(index) else {
                    return;
                };
                self.open_symbol(symbol_match.symbol.clone(), secondary, window, cx);
                self.dismiss(cx);
            }
            Section::Files => {
                let Some(file) = self.files.items.get(index) else {
                    return;
                };
                self.open_file(file.project_path.clone(), secondary, window, cx);
                self.dismiss(cx);
            }
            Section::Actions => {
                let Some(command) = self
                    .actions
                    .items
                    .get(index)
                    .and_then(|string_match| self.commands.get(string_match.candidate_id))
                else {
                    return;
                };
                let action = command.action.boxed_clone();
                window.focus(&self.previous_focus_handle, cx);
                self.dismiss(cx);
                window.dispatch_action(action, cx);
            }
            Section::Text => {
                let Some(text_match) = self.text.items.get(index) else {
                    return;
                };
                let buffer = text_match.buffer.clone();
                let position = text_match.range.start;
                self.workspace
                    .update(cx, |workspace, cx| {
                        open_buffer_at(workspace, buffer, position, secondary, window, cx);
                    })
                    .log_err();
                self.dismiss(cx);
            }
        }
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.cancel_flag.store(true, Ordering::Release);
        self.dismiss(cx);
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let row = *self.rows.get(index)?;
        let item = ListItem::new(index)
            .inset(true)
            .spacing(ListItemSpacing::Sparse);
        // The list measures one row for all of them, so headers and results share a height.
        let content = h_flex().w_full().gap_2().overflow_hidden();
        let detail = |text: SharedString| {
            Label::new(text)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate()
        };

        let item = match row {
            Row::Header(section) => {
                item.child(content.child(Label::new(section.title()).color(Color::Muted)))
            }
            Row::Result(Section::Classes | Section::Symbols, result) => {
                let symbol_match = self.symbols.items.get(result)?;
                let symbol = &symbol_match.symbol;
                let file_name = match &symbol.path {
                    SymbolLocation::InProject(project_path) => project_path
                        .path
                        .file_name()
                        .unwrap_or_default()
                        .to_string(),
                    SymbolLocation::OutsideProject { abs_path, .. } => abs_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                };
                let location = format!("{file_name}:{}", symbol.range.start.0.row + 1);
                let icon = if symbol_match.is_class() {
                    IconName::Box
                } else {
                    IconName::Code
                };
                item.toggle_state(selected)
                    .start_slot(Icon::new(icon).color(Color::Muted))
                    .child(
                        content
                            .child(HighlightedLabel::new(
                                symbol.label.filter_text().to_string(),
                                symbol_match.positions.clone(),
                            ))
                            .when_some(symbol.container_name.clone(), |this, container| {
                                this.child(detail(container.into()))
                            })
                            .child(detail(location.into())),
                    )
            }
            Row::Result(Section::Files, result) => {
                let file = self.files.items.get(result)?;
                item.toggle_state(selected)
                    .start_slot(file.icon(cx).color(Color::Muted))
                    .child(
                        content
                            .child(Label::new(file.name.clone()))
                            .child(detail(file.directory.clone())),
                    )
            }
            Row::Result(Section::Actions, result) => {
                let string_match = self.actions.items.get(result)?;
                let command = self.commands.get(string_match.candidate_id)?;
                item.toggle_state(selected)
                    .start_slot(Icon::new(IconName::ToolHammer).color(Color::Muted))
                    .child(content.justify_between().child(HighlightedLabel::new(
                        command.name.clone(),
                        string_match.positions.clone(),
                    )))
                    .end_slot(KeyBinding::for_action_in(
                        &*command.action,
                        &self.previous_focus_handle,
                        cx,
                    ))
            }
            Row::Result(Section::Text, result) => {
                let text_match = self.text.items.get(result)?;
                let location = format!("{}:{}", text_match.file_name, text_match.line_number);
                item.toggle_state(selected)
                    .start_slot(Icon::new(IconName::FileCode).color(Color::Muted))
                    .child(
                        content
                            .justify_between()
                            .child(
                                HighlightedLabel::from_ranges(
                                    text_match.line.clone(),
                                    vec![text_match.highlight.clone()],
                                )
                                .truncate(),
                            )
                            .child(detail(location.into())),
                    )
            }
        };
        Some(item)
    }

    fn render_footer(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        let error = self.error.clone()?;
        Some(
            h_flex()
                .px(Metrics::get(cx).popup_inset.doubled().rems())
                .py_1()
                .child(Label::new(error).size(LabelSize::Small).color(Color::Error))
                .into_any_element(),
        )
    }
}
