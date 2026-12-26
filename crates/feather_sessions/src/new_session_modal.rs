//! The dialog that starts a session.

use agent_ui::{Agent, AgentPanel};
use editor::{Editor, EditorEvent};
use feather_terminal_agents::{TerminalAgent, TerminalAgentOptions};
use fs::Fs;
use git_ui::branch_picker;
use gpui::{
    Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle,
    Subscription, Task, TaskExt as _, WeakEntity, Window,
};
use settings::Settings as _;
use std::{path::Path, sync::Arc};
use ui::{
    ContextMenu, DropdownMenu, IconPosition, KeyBinding, Metrics, Modal, ModalFooter, ModalHeader,
    PopoverMenu, SwitchField, ToggleState, Tooltip, field_shape, prelude::*,
};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, Workspace};
use zed_actions::feather_sessions::NewSessionInWorktree;

use crate::{
    SessionSettings,
    names::{branch_for_task, branch_problem, folder_for_branch, title_for_task},
    new_session::{last_choice, remember_choice},
    presets::{Start, StartChoice, preset_for},
    session::{
        NewSession, ProjectInfo, SessionAgent, Source, folder_name, is_cancellation, load_project,
        show_message, start_session, worktree_paths,
    },
    worktree::{Cancellation, RepositoryInfo},
};

const WIDTH_REMS: f32 = 40.;
/// More names than this make a sentence unreadable.
const MAX_NAMES: usize = 6;

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &NewSessionInWorktree, window, cx| {
        open_dialog(workspace, window, cx);
    });
}

/// Asks here, whatever project the session is for. No workspace of the window may be updating.
pub fn open_worktree_dialog(owner: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    owner.update(cx, |owner, cx| open_dialog(owner, window, cx));
}

/// Asks for the task of a session that gets a worktree of its own.
pub fn open_dialog(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let project_info = load_project(workspace, cx);
    let agents = agents_of(workspace, cx);
    let project = workspace.project().clone();
    let last = last_choice(cx).and_then(|choice| choice.resolve(&project, cx).ok());
    let panel = workspace.panel::<AgentPanel>(cx);
    let selected_agent = panel
        .as_ref()
        .map(|panel| panel.read(cx).selected_agent(cx));
    let terminal_agents = match panel {
        Some(panel) => panel.update(cx, |panel, cx| panel.look_for_terminal_agents(cx)),
        None => Task::ready(Vec::new()),
    };
    let handle = cx.weak_entity();
    workspace.toggle_modal(window, cx, |window, cx| {
        NewSessionModal::new(
            handle,
            project_info,
            agents,
            terminal_agents,
            selected_agent,
            last,
            window,
            cx,
        )
    });
}

/// The agents that can start in a project, in the order of the menus: those of the chat, each with
/// its program for the terminal, and the plain terminal.
pub fn agents_of(workspace: &Workspace, cx: &App) -> Vec<(SessionAgent, SharedString)> {
    let mut agents = agents(workspace, cx);
    if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
        add_terminal_agents(&mut agents, panel.read(cx).terminal_agents());
    }
    agents
}

/// Puts each agent next to its entry for the chat view. The built-in agent stays the first one and
/// the plain terminal the last one.
fn add_terminal_agents(
    agents: &mut Vec<(SessionAgent, SharedString)>,
    terminal_agents: &[&'static TerminalAgent],
) {
    agents.retain(|(agent, _)| !matches!(agent, SessionAgent::AgentInTerminal(_)));
    let mut terminal_agents = terminal_agents.to_vec();
    terminal_agents.sort_by_key(|agent| agent.name.to_lowercase());
    for agent in terminal_agents {
        let name = agent.name_in_terminal();
        let position = agents
            .iter()
            .skip(1)
            .position(|(other, other_name)| {
                *other == SessionAgent::Terminal || other_name.to_lowercase() > name.to_lowercase()
            })
            .map_or(agents.len(), |position| position + 1);
        agents.insert(
            position,
            (SessionAgent::AgentInTerminal(agent), name.into()),
        );
    }
}

fn agents(workspace: &Workspace, cx: &App) -> Vec<(SessionAgent, SharedString)> {
    let project = workspace.project().read(cx);
    let store = project.agent_server_store().read(cx);
    let mut external_agents = store
        .external_agents()
        .map(|id| {
            let name = store.agent_display_name(id).unwrap_or_else(|| id.0.clone());
            (SessionAgent::Agent(Agent::from(id.clone())), name)
        })
        .collect::<Vec<_>>();
    external_agents.sort_by_key(|(_, name)| name.to_lowercase());

    let mut agents = vec![(
        SessionAgent::Agent(Agent::NativeAgent),
        Agent::NativeAgent.label(),
    )];
    agents.extend(external_agents);
    if project.supports_terminal(cx) {
        agents.push((SessionAgent::Terminal, "Terminal".into()));
    }
    agents
}

/// What the user has chosen, as far as the sentences in the dialog depend on it.
struct Choices<'a> {
    base: Option<&'a str>,
    take_changes: bool,
    copy_files: bool,
}

pub(crate) struct NewSessionModal {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    task_editor: Entity<Editor>,
    branch_editor: Entity<Editor>,
    /// The branch name that follows the task. The user's own name replaces it.
    suggested_branch: String,
    agents: Vec<(SessionAgent, SharedString)>,
    agent: SessionAgent,
    /// What the preset chooses for the agent.
    options: TerminalAgentOptions,
    preset: Option<SharedString>,
    /// The task that the preset brought. The user's own task stays when the preset changes.
    preset_text: String,
    /// The name of the preset that is about to be saved.
    preset_name_editor: Option<Entity<Editor>>,
    /// `None` stands for what is checked out.
    base: Option<SharedString>,
    take_changes: bool,
    copy_files: bool,
    /// `None` while the project is looked at.
    project: Option<ProjectInfo>,
    /// The folder of the worktree, when it is not named after the branch.
    other_folder: Option<String>,
    running: Option<Cancellation>,
    error: Option<SharedString>,
    scroll_handle: ScrollHandle,
    _loading: [Task<()>; 2],
    _subscriptions: Vec<Subscription>,
}

impl NewSessionModal {
    fn new(
        workspace: WeakEntity<Workspace>,
        project_info: Task<anyhow::Result<ProjectInfo>>,
        agents: Vec<(SessionAgent, SharedString)>,
        terminal_agents: Task<Vec<&'static TerminalAgent>>,
        selected_agent: Option<Agent>,
        last: Option<Start>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let task_editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(3, 10, window, cx);
            editor.set_placeholder_text("What should the agent do?", window, cx);
            editor
        });
        let branch_editor = cx.new(|cx| Editor::single_line(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(
                &task_editor,
                window,
                |this, _, event: &EditorEvent, window, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        this.error = None;
                        this.suggest_branch(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &branch_editor,
                window,
                |this, _, event: &EditorEvent, _, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        this.error = None;
                        this.find_folder(cx);
                    }
                },
            ),
        ];
        let loading_agents = cx.spawn(async move |this, cx| {
            let terminal_agents = terminal_agents.await;
            this.update(cx, |this, cx| {
                add_terminal_agents(&mut this.agents, &terminal_agents);
                cx.notify();
            })
            .log_err();
        });
        let loading = cx.spawn_in(window, async move |this, cx| {
            let project = project_info.await;
            this.update_in(cx, |this, window, cx| {
                match project {
                    Ok(project) => {
                        this.project = Some(project);
                        this.suggest_branch(window, cx);
                    }
                    Err(error) => {
                        this.error = Some(
                            format!("The repository of this project cannot be read. {error:#}")
                                .into(),
                        );
                    }
                }
                cx.notify();
            })
            .log_err();
        });

        let selected_agent = selected_agent.map(SessionAgent::Agent);
        let agent = agents
            .iter()
            .map(|(agent, _)| agent)
            .find(|agent| Some(*agent) == selected_agent.as_ref())
            .cloned()
            .unwrap_or(SessionAgent::Agent(Agent::NativeAgent));
        let mut this = Self {
            workspace,
            focus_handle: task_editor.focus_handle(cx),
            task_editor,
            branch_editor,
            suggested_branch: String::new(),
            agents,
            agent,
            options: TerminalAgentOptions::default(),
            preset: None,
            preset_text: String::new(),
            preset_name_editor: None,
            base: None,
            take_changes: false,
            copy_files: true,
            project: None,
            other_folder: None,
            running: None,
            error: None,
            scroll_handle: ScrollHandle::new(),
            _loading: [loading, loading_agents],
            _subscriptions: subscriptions,
        };
        if let Some(last) = last {
            this.choose(last, window, cx);
        }
        this
    }

    fn choose(&mut self, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        self.agent = start.agent;
        self.options = start.options;
        self.preset = start.preset;
        self.error = None;
        let text = start.text.unwrap_or_default();
        let task = self.task_editor.read(cx).text(cx);
        if task != text && (task.trim().is_empty() || task == self.preset_text) {
            self.task_editor
                .update(cx, |editor, cx| editor.set_text(text.clone(), window, cx));
        }
        self.preset_text = text;
        cx.notify();
    }

    /// Without a name, the agent stays and gets no choices.
    fn choose_preset(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = name else {
            let start = Start {
                agent: self.agent.clone(),
                options: TerminalAgentOptions::default(),
                text: None,
                preset: None,
            };
            return self.choose(start, window, cx);
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        match StartChoice::Preset(name).resolve(&project, cx) {
            Ok(start) => self.choose(start, window, cx),
            Err(error) => {
                self.error = Some(format!("{error:#}").into());
                cx.notify();
            }
        }
    }

    fn choose_agent(&mut self, agent: SessionAgent, cx: &mut Context<Self>) {
        if self.agent != agent {
            // The choices of a preset are in the words of its agent.
            self.agent = agent;
            self.options = TerminalAgentOptions::default();
            self.preset = None;
        }
        cx.notify();
    }

    fn name_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = match &self.preset {
            Some(preset) => preset.to_string(),
            None => {
                let task = self.task_editor.read(cx).text(cx);
                if task.trim().is_empty() {
                    String::new()
                } else {
                    title_for_task(&task)
                }
            }
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Name of the preset", window, cx);
            editor.set_text(name, window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor
        });
        window.focus(&editor.focus_handle(cx), cx);
        self.preset_name_editor = Some(editor);
        self.error = None;
        cx.notify();
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.preset_name_editor else {
            return;
        };
        let name = editor.read(cx).text(cx).trim().to_string();
        let is_taken = self.preset.as_ref().is_none_or(|preset| *preset != name)
            && SessionSettings::get_global(cx)
                .presets
                .iter()
                .any(|preset| preset.name == name);
        let task = self.task_editor.read(cx).text(cx);
        let preset = preset_for(name.clone(), &self.agent, &self.options, task);
        let problem = if name.is_empty() {
            Some("Give the preset a name.")
        } else if is_taken {
            Some("There is a preset with this name already.")
        } else if preset.is_none() {
            Some("A preset needs an agent, and the plain terminal has none.")
        } else {
            None
        };
        let (None, Some(preset)) = (problem, preset) else {
            self.error = problem.map(SharedString::from);
            cx.notify();
            return;
        };
        let saved = settings::update_settings_file_with_completion(
            <dyn Fs>::global(cx),
            cx,
            move |settings, _| {
                let presets = settings
                    .agent
                    .get_or_insert_default()
                    .session_presets
                    .get_or_insert_default();
                match presets.iter_mut().find(|known| known.name == preset.name) {
                    Some(known) => *known = preset,
                    None => presets.push(preset),
                }
            },
        );
        cx.spawn_in(window, async move |this, cx| {
            let result = match saved.await {
                Ok(result) => result,
                Err(_) => Err(anyhow::anyhow!("Feather stopped writing the settings.")),
            };
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        this.preset = Some(name.into());
                        this.preset_text = this.task_editor.read(cx).text(cx);
                        this.preset_name_editor = None;
                        window.focus(&this.focus_handle, cx);
                    }
                    Err(error) => {
                        this.error = Some(format!("The preset was not saved. {error:#}").into());
                    }
                }
                cx.notify();
            })
            // The dialog can be closed by now, and the preset is saved.
            .ok();
        })
        .detach();
    }

    fn sources(&self) -> &[Source] {
        match &self.project {
            Some(ProjectInfo::Repositories { sources, .. }) => sources,
            _ => &[],
        }
    }

    fn taken_branches(&self) -> Vec<String> {
        self.sources()
            .iter()
            .flat_map(|source| source.info.branches.iter().cloned())
            .collect()
    }

    fn suggest_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let branch = self.branch_editor.read(cx).text(cx);
        if branch != self.suggested_branch {
            cx.notify();
            return;
        }
        let task = self.task_editor.read(cx).text(cx);
        self.suggested_branch = branch_for_task(&task, &self.taken_branches());
        let suggestion = self.suggested_branch.clone();
        self.branch_editor
            .update(cx, |editor, cx| editor.set_text(suggestion, window, cx));
        self.find_folder(cx);
    }

    fn find_folder(&mut self, cx: &mut Context<Self>) {
        let branch = self.branch_editor.read(cx).text(cx);
        let wanted = folder_for_branch(&branch);
        self.other_folder = worktree_paths(self.sources(), &branch, cx)
            .ok()
            .and_then(|paths| {
                let folder = paths.first()?.parent()?.file_name()?;
                Some(folder.to_string_lossy().into_owned())
            })
            .filter(|folder| *folder != wanted);
        cx.notify();
    }

    fn branch_problem(&self, cx: &App) -> Option<String> {
        if self.sources().is_empty() {
            return None;
        }
        branch_problem(
            &self.branch_editor.read(cx).text(cx),
            &self.taken_branches(),
        )
    }

    fn can_take_changes(&self) -> bool {
        let sources = self.sources();
        sources
            .iter()
            .any(|source| !source.info.uncommitted.is_empty())
            && sources
                .iter()
                .all(|source| source.info.conflicted.is_empty())
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let names_preset = self
            .preset_name_editor
            .as_ref()
            .is_some_and(|editor| editor.focus_handle(cx).is_focused(window));
        if names_preset {
            return self.save_preset(window, cx);
        }
        if self.running.is_some() || self.project.is_none() {
            return;
        }
        let task = self.task_editor.read(cx).text(cx).trim().to_string();
        if task.is_empty() {
            self.error = Some("Describe the task first.".into());
            cx.notify();
            return;
        }
        if self.branch_problem(cx).is_some() {
            window.focus(&self.branch_editor.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        let Some(project) = self.project.clone() else {
            return;
        };
        let request = NewSession {
            task,
            title: None,
            agent: self.agent.clone(),
            options: self.options.clone(),
            branch: self.branch_editor.read(cx).text(cx),
            base: self.base.as_ref().map(ToString::to_string),
            take_changes: self.take_changes && self.can_take_changes(),
            copy_files: self.copy_files,
            is_from_outside: false,
        };
        let choice = match &self.preset {
            Some(preset) => StartChoice::Preset(preset.to_string()),
            None => StartChoice::for_agent(&self.agent),
        };
        let cancellation = Cancellation::default();
        self.running = Some(cancellation.clone());
        self.error = None;
        let session = start_session(
            self.workspace.clone(),
            project,
            request,
            cancellation,
            window,
            cx,
        );
        // Detached, so that what was created is deleted even when the window's dialog is gone.
        cx.spawn_in(window, async move |this, cx| {
            let result = session.await;
            if result.is_ok() {
                cx.update(|_, cx| remember_choice(choice, cx))?;
            }
            let is_dialog_open = this
                .update(cx, |this, cx| {
                    this.running = None;
                    match &result {
                        Ok(_) => cx.emit(DismissEvent),
                        Err(error) if is_cancellation(error) => cx.emit(DismissEvent),
                        Err(error) => this.error = Some(format!("{error:#}").into()),
                    }
                    cx.notify();
                })
                .is_ok();
            if let Err(error) = result
                && !is_dialog_open
                && !is_cancellation(&error)
            {
                cx.update(|window, cx| {
                    show_message(
                        format!("The session did not start. {error:#}"),
                        true,
                        window,
                        cx,
                    );
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.preset_name_editor.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        match &self.running {
            // The dialog closes when everything that was created is deleted.
            Some(cancellation) => cancellation.cancel(),
            None => cx.emit(DismissEvent),
        }
        cx.notify();
    }

    fn render_field(
        &self,
        label: &'static str,
        editor: &Entity<Editor>,
        problem: Option<String>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let is_focused = editor.focus_handle(cx).is_focused(window);
        let error_color = cx.theme().status().error;
        let metrics = Metrics::get(cx);
        v_flex()
            .w_full()
            .gap(metrics.dialog_label_gap.rems())
            .child(Label::new(label).size(LabelSize::Small))
            .child(
                field_shape(h_flex(), is_focused, cx)
                    .w_full()
                    .min_h(metrics.control_height.rems())
                    .px(metrics.control_inset.rems())
                    .when(problem.is_some(), |this| this.border_color(error_color))
                    .child(div().flex_1().min_w_0().child(editor.clone())),
            )
            .when_some(problem, |this, problem| {
                this.child(
                    Label::new(problem)
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
            })
    }

    fn render_agent(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected = self
            .agents
            .iter()
            .find(|(agent, _)| *agent == self.agent)
            .map(|(_, name)| name.clone())
            // Until the search is over, an agent in a terminal is not in the list.
            .unwrap_or_else(|| match &self.agent {
                SessionAgent::Agent(agent) => agent.label(),
                SessionAgent::Terminal => "Terminal".into(),
                SessionAgent::AgentInTerminal(agent) => agent.name_in_terminal().into(),
            });
        let agents = self.agents.clone();
        let current = self.agent.clone();
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (agent, name) in agents {
                let this = this.clone();
                menu = menu.toggleable_entry(
                    name,
                    agent == current,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        this.update(cx, |this, cx| this.choose_agent(agent.clone(), cx))
                            .log_err();
                    },
                );
            }
            menu
        });
        v_flex()
            .gap(Metrics::get(cx).dialog_label_gap.rems())
            .child(Label::new("Agent").size(LabelSize::Small))
            .child(DropdownMenu::new("session-agent", selected, menu).tab_index(0))
    }

    fn render_preset(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        const NO_PRESET: &str = "None";
        let presets = SessionSettings::get_global(cx)
            .presets
            .iter()
            .map(|preset| preset.name.clone())
            .collect::<Vec<_>>();
        if presets.is_empty() {
            return None;
        }
        let current = self.preset.clone();
        let selected = current.clone().unwrap_or_else(|| NO_PRESET.into());
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for name in std::iter::once(None).chain(presets.into_iter().map(Some)) {
                let this = this.clone();
                let is_current = name.as_deref() == current.as_deref();
                menu = menu.toggleable_entry(
                    name.clone().unwrap_or_else(|| NO_PRESET.to_string()),
                    is_current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        this.update(cx, |this, cx| {
                            this.choose_preset(name.clone(), window, cx);
                        })
                        .log_err();
                    },
                );
            }
            menu
        });
        Some(
            v_flex()
                .gap(Metrics::get(cx).dialog_label_gap.rems())
                .child(Label::new("Preset").size(LabelSize::Small))
                .child(DropdownMenu::new("session-preset", selected, menu).tab_index(0)),
        )
    }

    fn render_preset_name(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let editor = self.preset_name_editor.clone()?;
        Some(
            h_flex()
                .w_full()
                .items_end()
                .gap(Metrics::get(cx).dialog_button_gap.rems())
                .child(self.render_field("Preset Name", &editor, None, window, cx))
                .child(
                    Button::new("save-session-preset", "Save")
                        .for_dialog()
                        .style(ButtonStyle::Outlined)
                        .tab_index(0_isize)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save_preset(window, cx);
                        })),
                ),
        )
    }

    fn render_base(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let [source] = self.sources() else {
            return None;
        };
        let repository = source.repository.clone();
        let workspace = self.workspace.clone();
        let selected = self.base.clone();
        let label = selected.clone().unwrap_or_else(|| {
            source
                .info
                .branch
                .clone()
                .unwrap_or_else(|| "The checked out commit".to_string())
                .into()
        });
        let this = cx.weak_entity();
        Some(
            v_flex()
                .gap(Metrics::get(cx).dialog_label_gap.rems())
                .child(Label::new("Starts From").size(LabelSize::Small))
                .child(
                    PopoverMenu::new("session-base-picker")
                        .menu(move |window, cx| {
                            let this = this.clone();
                            let on_select = Arc::new(
                                move |branch: git::repository::Branch,
                                      _: &mut Window,
                                      cx: &mut App| {
                                    let name: SharedString = branch.name().to_owned().into();
                                    this.update(cx, |this, cx| this.set_base(name, cx))
                                        .log_err();
                                },
                            );
                            Some(branch_picker::select_popover(
                                workspace.clone(),
                                Some(repository.clone()),
                                selected.clone(),
                                on_select,
                                window,
                                cx,
                            ))
                        })
                        .trigger_with_tooltip(
                            Button::new("session-base", label)
                                .for_dialog()
                                .style(ButtonStyle::Outlined)
                                .tab_index(0_isize)
                                .end_icon(
                                    Icon::new(IconName::ChevronDown)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                ),
                            Tooltip::text("Choose the Branch the Session Starts From"),
                        ),
                ),
        )
    }

    fn set_base(&mut self, name: SharedString, cx: &mut Context<Self>) {
        let is_checked_out = self
            .sources()
            .first()
            .is_some_and(|source| source.info.branch.as_deref() == Some(name.as_ref()));
        self.base = (!is_checked_out).then_some(name);
        self.error = None;
        cx.notify();
    }

    fn notes(&self) -> Vec<String> {
        let choices = Choices {
            base: self.base.as_deref(),
            take_changes: self.take_changes,
            copy_files: self.copy_files,
        };
        let mut notes = match &self.project {
            None => vec!["Looking at the project…".to_string()],
            Some(project) => notes(project, &choices),
        };
        if let Some(folder) = &self.other_folder {
            notes.push(format!(
                "The folder with the name of the branch exists already, so the worktree goes into \
                 “{folder}”."
            ));
        }
        notes.extend(terminal_note(&self.agent));
        notes.extend(options_note(&self.options));
        notes
    }
}

/// What the preset chooses, which nothing else in the dialog shows.
fn options_note(options: &TerminalAgentOptions) -> Option<String> {
    let chosen = [
        ("model", &options.model),
        ("effort", &options.effort),
        ("mode", &options.mode),
    ]
    .into_iter()
    .filter_map(|(kind, value)| Some(format!("the {kind} “{}”", value.as_ref()?)))
    .collect::<Vec<_>>();
    (!chosen.is_empty()).then(|| format!("The preset chooses {}.", chosen.join(", ")))
}

fn terminal_note(agent: &SessionAgent) -> Option<String> {
    match agent {
        SessionAgent::Agent(_) => None,
        SessionAgent::Terminal => Some(
            "The terminal runs the command in agent.terminal_init_command. The task goes into the \
             input of the agent that starts there, and you press Enter."
                .to_string(),
        ),
        SessionAgent::AgentInTerminal(agent) => Some(format!(
            "{} starts in a terminal with the task in its input, and you press Enter.",
            agent.name
        )),
    }
}

/// What will happen, one plain sentence each.
fn notes(project: &ProjectInfo, choices: &Choices<'_>) -> Vec<String> {
    let (sources, other_folders) = match project {
        ProjectInfo::WithoutWorktree(reason) => return vec![reason.to_string()],
        ProjectInfo::Repositories {
            sources,
            other_folders,
        } => (sources, other_folders),
    };
    let mut notes = Vec::new();
    if sources.len() > 1 {
        notes.push(format!(
            "Each of the {} repositories gets a worktree that starts from what is checked out \
             there.",
            sources.len()
        ));
    }
    if !other_folders.is_empty() {
        notes.push(format!(
            "These folders are in no Git repository, so the session works on them directly: {}.",
            names(other_folders.iter().map(|folder| folder_name(folder)))
        ));
    }
    for source in sources {
        notes.extend(repository_notes(&source.folder, &source.info, choices));
    }
    notes
}

fn repository_notes(path: &Path, info: &RepositoryInfo, choices: &Choices<'_>) -> Vec<String> {
    let folder = folder_name(path);
    let mut notes = Vec::new();
    let base = choices.base.or(info.branch.as_deref());
    match (base, &info.head) {
        (None, Some(head)) => notes.push(format!(
            "{folder} is on no branch, so the session starts from the commit {}.",
            head.get(..8).unwrap_or(head)
        )),
        (Some(base), _) => {
            let elsewhere = info
                .checkouts
                .iter()
                .find(|(checkout, branch)| branch == base && checkout != path);
            if let Some((checkout, _)) = elsewhere {
                notes.push(format!(
                    "“{base}” is also checked out in {}. The session gets a branch of its own, \
                     so nothing changes there.",
                    checkout.display()
                ));
            }
        }
        (None, None) => {}
    }
    if !info.conflicted.is_empty() {
        notes.push(format!(
            "{folder} has unresolved conflicts, so its uncommitted changes cannot come along."
        ));
    } else if !info.uncommitted.is_empty() {
        let files = names(info.uncommitted.iter().cloned());
        notes.push(if choices.take_changes {
            format!(
                "These uncommitted changes of {folder} are copied into the session and stay \
                 where they are: {files}."
            )
        } else {
            format!(
                "These changes in {folder} are not committed, so the session starts without them: \
                 {files}."
            )
        });
    }
    if choices.copy_files && !info.files_to_copy.is_empty() {
        notes.push(format!(
            "These ignored files are copied into the session: {}.",
            info.files_to_copy.join(", ")
        ));
    }
    notes
}

fn names(names: impl Iterator<Item = String>) -> String {
    let names = names.collect::<Vec<_>>();
    match names.len().checked_sub(MAX_NAMES) {
        None | Some(0) => names.join(", "),
        Some(rest) => format!("{} and {rest} more", names[..MAX_NAMES].join(", ")),
    }
}

#[cfg(test)]
impl NewSessionModal {
    pub fn take_loading_task(&mut self) -> Task<()> {
        std::mem::replace(&mut self._loading[0], Task::ready(()))
    }

    pub fn branch(&self, cx: &App) -> String {
        self.branch_editor.read(cx).text(cx)
    }

    pub fn set_branch(&mut self, branch: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.branch_editor
            .update(cx, |editor, cx| editor.set_text(branch, window, cx));
    }
}

impl EventEmitter<DismissEvent> for NewSessionModal {}

impl Focusable for NewSessionModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for NewSessionModal {
    fn on_before_dismiss(&mut self, _: &mut Window, cx: &mut Context<Self>) -> DismissDecision {
        if let Some(cancellation) = &self.running {
            cancellation.cancel();
            cx.notify();
            return DismissDecision::Dismiss(false);
        }
        DismissDecision::Dismiss(true)
    }
}

impl Render for NewSessionModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_worktree = !self.sources().is_empty();
        let is_cancelling = self
            .running
            .as_ref()
            .is_some_and(Cancellation::is_cancelled);
        let has_files_to_copy = self
            .sources()
            .iter()
            .any(|source| !source.info.files_to_copy.is_empty());
        let can_take_changes = self.can_take_changes();

        let mut form = v_flex()
            .w_full()
            .flex_none()
            .px(Metrics::get(cx).dialog_inset_x.rems())
            .pb(Metrics::get(cx).dialog_inset_y.rems())
            .gap_3()
            .child(self.render_field("Task", &self.task_editor, None, window, cx))
            .child(
                h_flex()
                    .w_full()
                    .gap(Metrics::get(cx).dialog_column_gap.rems())
                    .children(self.render_preset(window, cx))
                    .child(self.render_agent(window, cx))
                    .children(self.render_base(cx)),
            );
        if has_worktree {
            form = form.child(self.render_field(
                "Branch",
                &self.branch_editor,
                self.branch_problem(cx),
                window,
                cx,
            ));
        }
        if can_take_changes {
            form = form.child(
                SwitchField::new(
                    "session-take-changes",
                    Some("Take uncommitted changes along"),
                    None,
                    ToggleState::from(self.take_changes),
                    cx.listener(|this, state: &ToggleState, _, cx| {
                        this.take_changes = *state == ToggleState::Selected;
                        cx.notify();
                    }),
                )
                .tab_index(0),
            );
        }
        if has_files_to_copy {
            form = form.child(
                SwitchField::new(
                    "session-copy-files",
                    Some("Copy ignored files"),
                    None,
                    ToggleState::from(self.copy_files),
                    cx.listener(|this, state: &ToggleState, _, cx| {
                        this.copy_files = *state == ToggleState::Selected;
                        cx.notify();
                    }),
                )
                .tab_index(0),
            );
        }
        form = form.children(self.render_preset_name(window, cx)).child(
            v_flex()
                .w_full()
                .gap(Metrics::get(cx).dialog_row_gap.rems())
                .children(
                    self.notes()
                        .into_iter()
                        .map(|note| Label::new(note).size(LabelSize::Small).color(Color::Muted)),
                )
                .children(
                    self.error
                        .clone()
                        .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
                ),
        );

        v_flex()
            .id("new-session")
            .key_context("FeatherSession")
            .w(rems(WIDTH_REMS))
            .max_w(modal_max_width(window))
            .max_h(modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                Modal::new("new-session-modal", Some(self.scroll_handle.clone()))
                    .header(
                        ModalHeader::new()
                            .headline("New Session")
                            .description(
                                "An agent works on the task on a branch and in a worktree of its \
                                 own. You review the changes and bring them back.",
                            )
                            .show_dismiss_button(true),
                    )
                    .child(form)
                    .footer(
                        ModalFooter::new()
                            .start_slot(
                                Button::new("name-session-preset", "Save as Preset…")
                                    .for_dialog()
                                    .tab_index(0_isize)
                                    .disabled(self.agent == SessionAgent::Terminal)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.name_preset(window, cx);
                                    })),
                            )
                            .end_slot(
                                h_flex()
                                    .gap(Metrics::get(cx).dialog_button_gap.rems())
                                    .child(
                                        Button::new(
                                            "cancel-session",
                                            if is_cancelling {
                                                "Canceling…"
                                            } else {
                                                "Cancel"
                                            },
                                        )
                                        .for_dialog()
                                        .tab_index(0_isize)
                                        .disabled(is_cancelling)
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.preset_name_editor = None;
                                                this.cancel(&menu::Cancel, window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new("start-session", "Start Session")
                                            .for_dialog()
                                            .style(ButtonStyle::Filled)
                                            .tab_index(0_isize)
                                            .loading(self.running.is_some())
                                            .disabled(
                                                self.running.is_some() || self.project.is_none(),
                                            )
                                            .key_binding(KeyBinding::for_action(&menu::Confirm, cx))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.confirm(&menu::Confirm, window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const NOTHING_CHOSEN: Choices<'static> = Choices {
        base: None,
        take_changes: false,
        copy_files: false,
    };

    fn info() -> RepositoryInfo {
        RepositoryInfo {
            head: Some("0123456789abcdef".into()),
            branch: Some("main".into()),
            branches: vec!["main".into()],
            checkouts: vec![(PathBuf::from("/code/app"), "main".into())],
            ..RepositoryInfo::default()
        }
    }

    fn notes_for(info: &RepositoryInfo, choices: &Choices<'_>) -> String {
        repository_notes(Path::new("/code/app"), info, choices).join("\n")
    }

    #[test]
    fn test_each_special_case_has_a_sentence() {
        assert_eq!(notes_for(&info(), &NOTHING_CHOSEN), "");

        let detached = RepositoryInfo {
            branch: None,
            ..info()
        };
        assert_eq!(
            notes_for(&detached, &NOTHING_CHOSEN),
            "app is on no branch, so the session starts from the commit 01234567."
        );

        let elsewhere = RepositoryInfo {
            checkouts: vec![(PathBuf::from("/code/other"), "topic".into())],
            ..info()
        };
        let choices = Choices {
            base: Some("topic"),
            ..NOTHING_CHOSEN
        };
        assert!(notes_for(&elsewhere, &choices).starts_with("“topic” is also checked out in"));
        assert_eq!(notes_for(&elsewhere, &NOTHING_CHOSEN), "");

        let dirty = RepositoryInfo {
            uncommitted: vec!["a.txt".into(), "b.txt".into()],
            files_to_copy: vec![".env".into(), "web/.env.local".into()],
            ..info()
        };
        assert_eq!(
            notes_for(&dirty, &NOTHING_CHOSEN),
            "These changes in app are not committed, so the session starts without them: a.txt, \
             b.txt."
        );
        let choices = Choices {
            base: None,
            take_changes: true,
            copy_files: true,
        };
        assert_eq!(
            notes_for(&dirty, &choices),
            "These uncommitted changes of app are copied into the session and stay where they \
             are: a.txt, b.txt.\n\
             These ignored files are copied into the session: .env, web/.env.local."
        );

        let conflicted = RepositoryInfo {
            uncommitted: vec!["a.txt".into()],
            conflicted: vec!["a.txt".into()],
            ..info()
        };
        assert!(notes_for(&conflicted, &choices).contains("has unresolved conflicts"));
    }

    #[test]
    fn test_an_agent_in_a_terminal_stands_next_to_its_chat() {
        let external = |name: &'static str| {
            let id = project::AgentId(name.into());
            (
                SessionAgent::Agent(Agent::from(id)),
                SharedString::from(name),
            )
        };
        let mut agents = vec![
            (
                SessionAgent::Agent(Agent::NativeAgent),
                "Feather Agent".into(),
            ),
            external("Claude Code"),
            external("Codex"),
            (SessionAgent::Terminal, "Terminal".into()),
        ];
        let found = ["gemini", "codex", "claude"].map(|id| TerminalAgent::by_id(id).unwrap());
        // The second search replaces the result of the first one.
        for _ in 0..2 {
            add_terminal_agents(&mut agents, &found);
            let names = agents.iter().map(|(_, name)| name.as_ref());
            assert_eq!(
                names.collect::<Vec<_>>(),
                [
                    "Feather Agent",
                    "Claude Code",
                    "Claude Code in Terminal",
                    "Codex",
                    "Codex in Terminal",
                    "Gemini CLI in Terminal",
                    "Terminal",
                ]
            );
        }
        add_terminal_agents(&mut agents, &[]);
        assert_eq!(agents.len(), 4);

        let note = terminal_note(&SessionAgent::AgentInTerminal(found[2]));
        assert!(note.is_some_and(|note| note.starts_with("Claude Code starts in a terminal")));
        assert_eq!(
            terminal_note(&SessionAgent::Agent(Agent::NativeAgent)),
            None
        );
    }

    #[test]
    fn test_the_dialog_says_what_a_preset_chooses() {
        assert_eq!(options_note(&TerminalAgentOptions::default()), None);
        let options = TerminalAgentOptions {
            model: Some("opus".into()),
            effort: None,
            mode: Some("plan".into()),
            ..TerminalAgentOptions::default()
        };
        assert_eq!(
            options_note(&options).as_deref(),
            Some("The preset chooses the model “opus”, the mode “plan”.")
        );
    }

    #[test]
    fn test_names_are_cut_off() {
        let name = |number: usize| format!("{number}");
        assert_eq!(names((1..=2).map(name)), "1, 2");
        assert_eq!(names((1..=6).map(name)), "1, 2, 3, 4, 5, 6");
        assert_eq!(names((1..=8).map(name)), "1, 2, 3, 4, 5, 6 and 2 more");
    }
}
