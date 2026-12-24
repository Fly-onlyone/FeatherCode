//! The Problems tool window: what the language servers report, for the current file or for the
//! project.

#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use editor::{Editor, actions::ToggleCodeActions};
use feather_shell::{FileTree, empty_state, file_label, file_row, tree_row, tree_side_padding};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClickEvent, ClipboardItem, Context, Entity,
    EntityId, EventEmitter, FocusHandle, Focusable, KeyContext, Pixels, SharedString, Subscription,
    Task, WeakEntity, Window, actions, uniform_list,
};
use language::{Anchor, Buffer, BufferEvent, Point, ToOffset as _, ToPoint as _};
use lsp::DiagnosticSeverity;
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use picker::{MatchLocation, PreviewBackend, PreviewLayout, PreviewUpdate};
use project::{Project, ProjectPath};
use ui::{
    ContextMenu, ListItem, ListItemSpacing, PopoverMenu, PopoverMenuHandle, ToolWindowHeader,
    ToolWindowTab, Tooltip, WithScrollbar, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

actions!(
    feather_problems,
    [
        /// Focuses the Problems tool window, or hides it when it has the focus.
        ToggleFocus,
        /// Shows the problems of the current file in the Problems tool window.
        ShowCurrentFile,
        /// Goes to the selected problem in the editor.
        JumpToSource,
        /// Goes to the selected problem and offers its fixes.
        ShowQuickFixes,
        /// Copies the message of the selected problem.
        CopyDescription,
        /// Switches between the problems of the file and of the project.
        SwitchTab,
        /// Opens every file of the list.
        ExpandAll,
        /// Closes every file of the list.
        CollapseAll,
        /// Shows or hides the preview beside the list.
        TogglePreview,
        /// Shows or hides the errors.
        ToggleErrors,
        /// Shows or hides the warnings.
        ToggleWarnings,
        /// Shows or hides the information and the hints.
        ToggleInformation,
    ]
);

const PANEL_KEY: &str = "ProblemsPanel";
const DEBOUNCE: Duration = Duration::from_millis(200);
/// Each of these is opened, so that its problems can be listed.
const FILE_LIMIT: usize = 200;

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            if !workspace.toggle_panel_focus::<ProblemsPanel>(window, cx) {
                workspace.close_panel::<ProblemsPanel>(window, cx);
            }
        });
        workspace.register_action(|workspace, _: &ShowCurrentFile, window, cx| {
            if let Some(panel) = workspace.focus_panel::<ProblemsPanel>(window, cx) {
                panel.update(cx, |panel, cx| panel.set_tab(Tab::File, window, cx));
            }
        });
    })
    .detach();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    File,
    Project,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Severities {
    errors: bool,
    warnings: bool,
    information: bool,
}

impl Default for Severities {
    fn default() -> Self {
        Self {
            errors: true,
            warnings: true,
            information: true,
        }
    }
}

impl Severities {
    fn allows(&self, severity: DiagnosticSeverity) -> bool {
        match severity {
            DiagnosticSeverity::ERROR => self.errors,
            DiagnosticSeverity::WARNING => self.warnings,
            _ => self.information,
        }
    }
}

/// The more severe, the lower.
fn rank(severity: DiagnosticSeverity) -> u8 {
    match severity {
        DiagnosticSeverity::ERROR => 0,
        DiagnosticSeverity::WARNING => 1,
        DiagnosticSeverity::INFORMATION => 2,
        _ => 3,
    }
}

struct Problem {
    severity: DiagnosticSeverity,
    message: SharedString,
    /// The first line of the message.
    summary: SharedString,
    source: Option<SharedString>,
    range: Range<Anchor>,
    /// Zero-based.
    row: u32,
    column: u32,
}

/// A problem with several places is one problem at its primary place.
fn problems_of(buffer: &Buffer) -> Vec<Problem> {
    let snapshot = buffer.snapshot();
    let mut problems = snapshot
        .diagnostics_in_range::<_, Anchor>(Point::zero()..snapshot.max_point(), false)
        .filter(|entry| entry.diagnostic.is_primary)
        .map(|entry| {
            let start: Point = entry.range.start.to_point(&snapshot);
            let message = entry.diagnostic.message.as_str();
            Problem {
                severity: entry.diagnostic.severity,
                message: message.to_string().into(),
                summary: message
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string()
                    .into(),
                source: entry.diagnostic.source.clone().map(SharedString::from),
                range: entry.range.clone(),
                row: start.row,
                column: start.column,
            }
        })
        .collect::<Vec<_>>();
    problems.sort_by_key(|problem| (rank(problem.severity), problem.row, problem.column));
    problems
}

struct FileProblems {
    buffer: Entity<Buffer>,
    problems: Vec<Problem>,
    _subscription: Subscription,
}

pub struct ProblemsPanel {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    tab: Tab,
    active: bool,
    severities: Severities,
    files: BTreeMap<ProjectPath, FileProblems>,
    current_path: Option<ProjectPath>,
    current: Option<FileProblems>,
    tree: FileTree<Option<ProjectPath>>,
    limit_reached: bool,
    error: Option<SharedString>,
    load_task: Task<()>,
    refresh_task: Task<()>,
    preview: Arc<dyn PreviewBackend>,
    preview_shown: bool,
    previewed: Option<(EntityId, Anchor)>,
    view_menu: PopoverMenuHandle<ContextMenu>,
    _subscriptions: [Subscription; 2],
}

fn active_buffer(workspace: &Workspace, cx: &App) -> Option<Entity<Buffer>> {
    let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
    let editor = editor.read(cx);
    if !editor.mode().is_full() {
        return None;
    }
    editor.buffer().read(cx).as_singleton()
}

fn buffer_path(buffer: &Buffer, cx: &App) -> Option<ProjectPath> {
    buffer.file().map(|file| ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    })
}

impl ProblemsPanel {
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
        let workspace_entity = cx.entity();
        // In a window of its own this follows the tabs of the main window.
        let editors = workspace.editor_workspace(cx);
        let initial_buffer = if workspace.own_tool_window().is_some() {
            active_buffer(editors.read(cx), cx)
        } else {
            active_buffer(workspace, cx)
        };

        cx.new(|cx| {
            let subscriptions = [
                cx.subscribe_in(
                    &editors,
                    window,
                    |this: &mut Self, workspace, event, window, cx| {
                        if let workspace::Event::ActiveItemChanged = event {
                            let buffer = active_buffer(workspace.read(cx), cx);
                            this.set_current_buffer(buffer, cx);
                            this.sync_preview(window, cx);
                        }
                    },
                ),
                cx.subscribe_in(&project, window, Self::on_project_event),
            ];
            let mut this = Self {
                preview: picker_preview::editor_preview(project.clone(), window, cx),
                project: project.clone(),
                workspace: workspace_entity.downgrade(),
                focus_handle: cx.focus_handle(),
                tab: Tab::File,
                active: false,
                severities: Severities::default(),
                files: BTreeMap::new(),
                current_path: None,
                current: None,
                tree: FileTree::default(),
                limit_reached: false,
                error: None,
                load_task: Task::ready(()),
                refresh_task: Task::ready(()),
                preview_shown: true,
                previewed: None,
                view_menu: PopoverMenuHandle::default(),
                _subscriptions: subscriptions,
            };
            this.set_current_buffer(initial_buffer, cx);
            this
        })
    }

    fn on_project_event(
        &mut self,
        _: &Entity<Project>,
        event: &project::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            event,
            project::Event::DiagnosticsUpdated { .. }
                | project::Event::LanguageServerRemoved(_)
                | project::Event::WorktreeRemoved(_)
                | project::Event::WorktreeUpdatedEntries(..)
        ) {
            return;
        }
        // The count on the button of the stripe follows even while the list is hidden.
        cx.notify();
        if !self.active {
            return;
        }
        self.refresh_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            this.update_in(cx, |this, window, cx| {
                this.refresh_files(window, cx);
            })
            .log_err();
        });
    }

    fn set_current_buffer(&mut self, buffer: Option<Entity<Buffer>>, cx: &mut Context<Self>) {
        let previous = self.current.as_ref().map(|current| &current.buffer);
        if previous == buffer.as_ref() {
            return;
        }
        self.current_path = buffer
            .as_ref()
            .and_then(|buffer| buffer_path(buffer.read(cx), cx));
        self.current = buffer.map(|buffer| {
            let subscription = cx.subscribe(&buffer, |this, buffer, event, cx| {
                if !changes_problems(event) {
                    return;
                }
                let path = buffer_path(buffer.read(cx), cx);
                let problems = problems_of(buffer.read(cx));
                if let Some(current) = &mut this.current
                    && current.buffer == buffer
                {
                    current.problems = problems;
                    this.current_path = path;
                    this.show(cx);
                }
            });
            FileProblems {
                problems: problems_of(buffer.read(cx)),
                buffer,
                _subscription: subscription,
            }
        });
        if self.tab == Tab::File {
            self.show(cx);
        }
    }

    /// Brings the files of the project up to what the servers report. Nothing is opened while
    /// the window is hidden.
    fn refresh_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self
            .project
            .read(cx)
            .diagnostic_summaries(false, cx)
            .filter(|(_, _, summary)| summary.error_count + summary.warning_count > 0)
            .map(|(path, _, _)| path)
            .collect::<BTreeSet<_>>();
        self.files.retain(|path, _| paths.contains(path));
        self.limit_reached = paths.len() > FILE_LIMIT;
        let room = FILE_LIMIT.saturating_sub(self.files.len());
        let missing = paths
            .into_iter()
            .filter(|path| !self.files.contains_key(path))
            .take(room)
            .collect::<Vec<_>>();
        self.error = None;
        self.show(cx);
        self.sync_preview(window, cx);
        if missing.is_empty() {
            self.load_task = Task::ready(());
            return;
        }
        let project = self.project.clone();
        self.load_task = cx.spawn_in(window, async move |this, cx| {
            for path in missing {
                let buffer = project
                    .update(cx, |project, cx| project.open_buffer(path.clone(), cx))
                    .await;
                let added = this.update_in(cx, |this, window, cx| {
                    match buffer {
                        Ok(buffer) => this.add_file(path, buffer, cx),
                        Err(error) => {
                            log::error!("cannot list the problems of {path:?}: {error:#}");
                            this.error = Some(
                                format!("Some files with problems could not be opened: {error}")
                                    .into(),
                            );
                            cx.notify();
                        }
                    }
                    this.sync_preview(window, cx);
                });
                if added.is_err() {
                    return;
                }
            }
        });
    }

    fn add_file(&mut self, path: ProjectPath, buffer: Entity<Buffer>, cx: &mut Context<Self>) {
        let subscription = cx.subscribe(&buffer, {
            let path = path.clone();
            move |this, buffer, event, cx| {
                if !changes_problems(event) {
                    return;
                }
                let problems = problems_of(buffer.read(cx));
                if let Some(file) = this.files.get_mut(&path) {
                    file.problems = problems;
                    this.show(cx);
                }
            }
        });
        let problems = problems_of(buffer.read(cx));
        self.files.insert(
            path,
            FileProblems {
                buffer,
                problems,
                _subscription: subscription,
            },
        );
        self.show(cx);
    }

    fn file(&self, path: Option<&ProjectPath>) -> Option<&FileProblems> {
        match self.tab {
            Tab::File => self.current.as_ref(),
            Tab::Project => self.files.get(path?),
        }
    }

    fn listed(&self, file: &FileProblems) -> Vec<usize> {
        file.problems
            .iter()
            .enumerate()
            .filter(|(_, problem)| self.severities.allows(problem.severity))
            .map(|(index, _)| index)
            .collect()
    }

    fn show(&mut self, cx: &mut Context<Self>) {
        let files = match self.tab {
            Tab::File => self
                .current
                .iter()
                .map(|current| (self.current_path.clone(), self.listed(current)))
                .filter(|(_, items)| !items.is_empty())
                .collect::<Vec<_>>(),
            Tab::Project => self
                .files
                .iter()
                .map(|(path, file)| (Some(path.clone()), self.listed(file)))
                .filter(|(_, items)| !items.is_empty())
                .collect::<Vec<_>>(),
        };
        self.tree.set_files(files);
        cx.notify();
    }

    fn selected_problem(&self) -> Option<(&Entity<Buffer>, &Problem)> {
        let (path, item) = self.tree.selected_row()?;
        let file = self.file(path.as_ref())?;
        Some((&file.buffer, file.problems.get(item?)?))
    }

    fn sync_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .selected_problem()
            .filter(|_| self.preview_shown)
            .map(|(buffer, problem)| (buffer.clone(), problem.range.clone()));
        let key = target
            .as_ref()
            .map(|(buffer, range)| (buffer.entity_id(), range.start));
        if key == self.previewed {
            return;
        }
        self.previewed = key;
        match target {
            Some((buffer, anchor_range)) => {
                let snapshot = buffer.read(cx).snapshot();
                let range =
                    anchor_range.start.to_offset(&snapshot)..anchor_range.end.to_offset(&snapshot);
                self.preview.update(
                    PreviewUpdate::from_buffer(
                        buffer,
                        MatchLocation {
                            anchor_range,
                            range,
                        },
                    ),
                    window,
                    cx,
                );
            }
            None => self.preview.clear(cx),
        }
    }

    /// Goes to the selected problem, and offers its fixes there when they are asked for.
    fn open_selected(&mut self, fixes: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((buffer, start)) = self
            .selected_problem()
            .map(|(buffer, problem)| (buffer.clone(), problem.range.start))
        else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
                        let point: Point = start.to_point(&buffer.read(cx).snapshot());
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
                            editor.go_to_singleton_buffer_point(point, window, cx);
                            if fixes {
                                editor.toggle_code_actions(
                                    &ToggleCodeActions::default(),
                                    window,
                                    cx,
                                );
                            }
                        });
                    });
                })
                .log_err();
        });
    }

    fn update_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut FileTree<Option<ProjectPath>>),
    ) {
        change(&mut self.tree);
        self.sync_preview(window, cx);
        cx.notify();
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.show(cx);
        self.sync_preview(window, cx);
    }

    fn switch_tab(&mut self, _: &SwitchTab, window: &mut Window, cx: &mut Context<Self>) {
        let tab = match self.tab {
            Tab::File => Tab::Project,
            Tab::Project => Tab::File,
        };
        self.set_tab(tab, window, cx);
    }

    fn change_severities(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Severities),
    ) {
        change(&mut self.severities);
        self.show(cx);
        self.sync_preview(window, cx);
    }

    /// The paths of the list, each once.
    fn listed_files(&self) -> Vec<Option<ProjectPath>> {
        (0..self.tree.len())
            .filter_map(|index| self.tree.row(index))
            .filter(|(_, item)| item.is_none())
            .map(|(path, _)| path.clone())
            .collect()
    }

    fn set_all_expanded(&mut self, expanded: bool, window: &mut Window, cx: &mut Context<Self>) {
        for path in self.listed_files() {
            if self.tree.is_expanded(&path) != expanded {
                self.tree.toggle(&path);
            }
        }
        self.sync_preview(window, cx);
        cx.notify();
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.tree.selected_row() {
            Some((path, None)) => {
                let path = path.clone();
                self.update_list(window, cx, |tree| tree.toggle(&path));
            }
            Some(_) => self.open_selected(false, window, cx),
            None => {}
        }
    }

    fn jump_to_source(&mut self, _: &JumpToSource, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected(false, window, cx);
    }

    fn show_quick_fixes(
        &mut self,
        _: &ShowQuickFixes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_selected(true, window, cx);
    }

    fn copy_description(&mut self, _: &CopyDescription, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, problem)) = self.selected_problem() {
            cx.write_to_clipboard(ClipboardItem::new_string(problem.message.to_string()));
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        // Escape then goes back to the editor.
        cx.propagate();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (path, item) = self.tree.row(index)?;
        let selected = self.tree.selected() == Some(index);
        let row = match item {
            None => {
                let (name, directory) = match path {
                    Some(path) => file_label(self.project.read(cx), path, cx),
                    None => ("untitled".into(), SharedString::default()),
                };
                let toggled = path.clone();
                file_row(
                    index,
                    name,
                    directory,
                    self.file(path.as_ref())
                        .map_or(0, |file| self.listed(file).len()),
                    self.tree.is_expanded(path),
                    selected,
                    cx,
                )
                .on_toggle(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.update_list(window, cx, |tree| tree.toggle(&toggled));
                }))
            }
            Some(item) => {
                let problem = self.file(path.as_ref())?.problems.get(item)?;
                let (icon, color) = match problem.severity {
                    DiagnosticSeverity::ERROR => (IconName::XCircle, Color::Error),
                    DiagnosticSeverity::WARNING => (IconName::Warning, Color::Warning),
                    _ => (IconName::Info, Color::Info),
                };
                let message = problem.message.clone();
                tree_row(ListItem::new(("tool-window-row", index)), 1, cx)
                    .aria_label(problem.summary.clone())
                    .spacing(ListItemSpacing::Dense)
                    .toggle_state(selected)
                    .start_slot(Icon::new(icon).size(IconSize::Small).color(color))
                    .tooltip(Tooltip::text(message))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(Label::new(problem.summary.clone()).single_line().truncate())
                            .children(problem.source.clone().map(|source| {
                                Label::new(source)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .single_line()
                            }))
                            .child(
                                Label::new(format!(":{}", problem.row + 1))
                                    .size(LabelSize::Small)
                                    .color(Color::Placeholder),
                            ),
                    )
            }
        };
        Some(
            row.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.update_list(window, cx, |tree| tree.select(index));
                if event.click_count() > 1 {
                    this.confirm(&Confirm, window, cx);
                }
            }))
            .into_any_element(),
        )
    }

    fn button(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        action: impl Action + Clone,
    ) -> IconButton {
        let focus_handle = self.focus_handle.clone();
        let tooltip_action = action.clone();
        let tooltip_focus_handle = focus_handle.clone();
        ToolWindowHeader::button(id, icon)
            .aria_label(label)
            .tooltip(move |_window, cx| {
                Tooltip::for_action_in(label, &tooltip_action, &tooltip_focus_handle, cx)
            })
            .on_click(move |_, window, cx| {
                window.focus(&focus_handle, cx);
                focus_handle.dispatch_action(&action, window, cx);
            })
    }

    fn render_view_menu(&self) -> impl IntoElement + use<> {
        let severities = self.severities;
        let focus_handle = self.focus_handle.clone();
        PopoverMenu::new("problems-view-menu")
            .with_handle(self.view_menu.clone())
            .trigger(ToolWindowHeader::button("problems-view", IconName::Eye))
            .menu(move |window, cx| {
                let focus_handle = focus_handle.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    let entries: [(&str, bool, Box<dyn Action>); 3] = [
                        ("Show Errors", severities.errors, Box::new(ToggleErrors)),
                        (
                            "Show Warnings",
                            severities.warnings,
                            Box::new(ToggleWarnings),
                        ),
                        (
                            "Show Information and Hints",
                            severities.information,
                            Box::new(ToggleInformation),
                        ),
                    ];
                    for (label, checked, action) in entries {
                        let focus_handle = focus_handle.clone();
                        menu = menu.toggleable_entry(
                            label,
                            checked,
                            IconPosition::End,
                            Some(action.boxed_clone()),
                            move |window, cx| {
                                focus_handle.dispatch_action(&*action, window, cx);
                            },
                        );
                    }
                    menu
                }))
            })
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let file_count = self
            .current
            .as_ref()
            .map_or(0, |current| self.listed(current).len());
        let summary = self.project.read(cx).diagnostic_summary(false, cx);
        let project_count = if self.severities.errors {
            summary.error_count
        } else {
            0
        } + if self.severities.warnings {
            summary.warning_count
        } else {
            0
        };
        let tab = |id: &'static str, label: &'static str, tab: Tab, count: usize| {
            ToolWindowTab::new(id, label)
                .toggle_state(self.tab == tab)
                .end_slot(
                    Label::new(count.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_tab(tab, window, cx);
                }))
        };
        let file_tab = tab("problems-file-tab", "File", Tab::File, file_count);
        let project_tab = tab(
            "problems-project-tab",
            "Project Errors",
            Tab::Project,
            project_count,
        );
        ToolWindowHeader::new("problems-header")
            .title("Problems")
            .tab(file_tab)
            .tab(project_tab)
            .action(self.render_view_menu())
            .action(self.button(
                "problems-quick-fixes",
                IconName::ToolHammer,
                "Show Quick-Fixes",
                ShowQuickFixes,
            ))
            .action(
                self.button(
                    "problems-preview",
                    IconName::FileTextOutlined,
                    "Open Editor Preview",
                    TogglePreview,
                )
                .toggle_state(self.preview_shown),
            )
            .action(self.button(
                "problems-expand",
                IconName::ExpandVertical,
                "Expand All",
                ExpandAll,
            ))
            .action(self.button(
                "problems-collapse",
                IconName::ListCollapse,
                "Collapse All",
                CollapseAll,
            ))
            .action(workspace::tool_window_actions(cx.entity_id(), cx))
    }

    fn empty_sentence(&self) -> &'static str {
        let (has_problems, what) = match self.tab {
            Tab::File if self.current.is_none() => return "Open a file to see its problems.",
            Tab::File => (
                self.current
                    .as_ref()
                    .is_some_and(|current| !current.problems.is_empty()),
                "No problems in this file.",
            ),
            Tab::Project => (
                self.files.values().any(|file| !file.problems.is_empty()),
                "The language servers report no errors or warnings in this project.",
            ),
        };
        if has_problems {
            "Every problem is hidden by the view options."
        } else {
            what
        }
    }
}

fn changes_problems(event: &BufferEvent) -> bool {
    matches!(
        event,
        BufferEvent::DiagnosticsUpdated | BufferEvent::Edited { .. } | BufferEvent::Reloaded
    )
}

impl Render for ProblemsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = if self.tree.is_empty() {
            empty_state(self.empty_sentence()).into_any_element()
        } else {
            let list = uniform_list(
                "problems-rows",
                self.tree.len(),
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|index| this.render_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .size_full()
            .px(tree_side_padding(cx))
            .py_1()
            .track_scroll(&self.tree.scroll_handle);
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(list)
                .vertical_scrollbar_for(&self.tree.scroll_handle, window, cx)
                .into_any_element()
        };
        let preview = self.preview_shown.then(|| {
            div()
                .w(relative(0.4))
                .flex_none()
                .h_full()
                .border_l_1()
                .border_color(cx.theme().colors().border_variant)
                .child(self.preview.render(PreviewLayout::Right, cx))
        });
        let limit = self.limit_reached.then(|| {
            SharedString::from(format!(
                "The list stops at {FILE_LIMIT} files, so some are not shown."
            ))
        });
        let notices = limit
            .filter(|_| self.tab == Tab::Project)
            .into_iter()
            .chain(self.error.clone())
            .collect::<Vec<_>>();

        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add(PANEL_KEY);
        key_context.add("menu");

        v_flex()
            .id("problems-panel")
            .size_full()
            .overflow_hidden()
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::jump_to_source))
            .on_action(cx.listener(Self::show_quick_fixes))
            .on_action(cx.listener(Self::copy_description))
            .on_action(cx.listener(Self::switch_tab))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                this.update_list(window, cx, |tree| tree.select_next());
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                this.update_list(window, cx, |tree| tree.select_previous());
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| {
                this.update_list(window, cx, |tree| tree.select_first());
            }))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| {
                this.update_list(window, cx, |tree| tree.select_last());
            }))
            .on_action(cx.listener(|this, _: &SelectChild, window, cx| {
                this.update_list(window, cx, |tree| tree.expand_selected());
            }))
            .on_action(cx.listener(|this, _: &SelectParent, window, cx| {
                this.update_list(window, cx, |tree| tree.collapse_selected());
            }))
            .on_action(cx.listener(|this, _: &ExpandAll, window, cx| {
                this.set_all_expanded(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CollapseAll, window, cx| {
                this.set_all_expanded(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &TogglePreview, window, cx| {
                this.preview_shown = !this.preview_shown;
                this.previewed = None;
                this.sync_preview(window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleErrors, window, cx| {
                this.change_severities(window, cx, |severities| {
                    severities.errors = !severities.errors;
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleWarnings, window, cx| {
                this.change_severities(window, cx, |severities| {
                    severities.warnings = !severities.warnings;
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleInformation, window, cx| {
                this.change_severities(window, cx, |severities| {
                    severities.information = !severities.information;
                });
            }))
            .child(self.render_header(cx))
            .children(notices.into_iter().map(|notice| {
                div().px_2().py_1().child(
                    Label::new(notice)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(list)
                    .children(preview),
            )
    }
}

impl Focusable for ProblemsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for ProblemsPanel {}

impl Panel for ProblemsPanel {
    fn persistent_name() -> &'static str {
        "Problems Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(300.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Warning)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Problems")
    }

    // The errors of the project, on the button.
    fn icon_label(&self, _: &Window, cx: &App) -> Option<String> {
        let errors = self
            .project
            .read(cx)
            .diagnostic_summary(false, cx)
            .error_count;
        (errors > 0).then(|| errors.to_string())
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            self.refresh_files(window, cx);
        } else {
            self.refresh_task = Task::ready(());
            self.load_task = Task::ready(());
        }
    }

    fn activation_priority(&self) -> u32 {
        22
    }
}
