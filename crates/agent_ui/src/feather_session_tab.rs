//! Feather: an agent session as a tab of the editor area. The panel of the session's project owns
//! the session, and a tab only shows it. The project can be another one than that of the window.

#[path = "feather_session_tab/background_projects.rs"]
mod background_projects;

use super::*;
use crate::{
    ScheduledJob, ThreadWork,
    feather_outside_sessions::is_claude,
    feather_session_store::{CostSource, SESSION_TABS_TABLE, SessionStore, StoredCost},
    time_of_jobs,
};
use ::feather_schedules::pause_among;
use acp_thread::SessionCost;
use background_projects::window_of_project;
use feather_terminal_agents::TerminalAgent;
use futures::future::Shared;
use gpui::{AnyView, AnyWindowHandle, EntityId};
use project::trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent};
use remote::RemoteConnectionOptions;
use ui::Metrics;
use workspace::{
    ItemId, MultiWorkspaceEvent, Pane, SerializableItem, TabPlacement, ToggleWorktreeSecurity,
    delete_unloaded_items, feather_hidden_windows,
    item::{Item, TabIconState},
    session_tabs_enabled,
};

pub use background_projects::{load_project, unload_when_unused};

const REMOTE_PROJECT: &str = "This session is on another computer. Open its project first.";
const PANEL_TURNED_OFF: &str =
    "The agent panel is turned off. Turn on AI features in the settings first.";
const PROJECT_CLOSED: &str = "The project of this session was closed, and its agent ended with it.";
const SESSION_GONE: &str = "This session is no longer there.";
const RUNS_ELSEWHERE: &str =
    "Another program has this session open. Close it there first, or messages can get lost.";

/// The project that a session belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProject {
    pub folders: PathList,
    pub remote: Option<RemoteConnectionOptions>,
}

impl SessionProject {
    fn of(workspace: &Workspace, cx: &App) -> Self {
        Self {
            folders: PathList::new(&workspace.root_paths(cx)),
            remote: workspace
                .project()
                .read(cx)
                .remote_connection_options(cx)
                .cloned(),
        }
    }
}

/// Draws the line at the top of a session's tab. Set by the crate that knows how to review and
/// bring back the changes of a session. The view must hold the tab weakly: the tab holds the view.
pub struct SessionTabHeader(pub fn(Entity<AgentSessionTab>, &mut Window, &mut App) -> AnyView);

impl gpui::Global for SessionTabHeader {}

/// Says whether another program has a session of Claude Code open, so that opening it here as well
/// would make two writers. Set by the crate that reads the files of Claude Code.
pub struct RunsElsewhere(pub fn(SessionConversation, SharedString, &App) -> Task<bool>);

impl gpui::Global for RunsElsewhere {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opening {
    /// Nobody was asked whether to open a session that another program has open.
    Checked,
    /// The user wants it here, whatever other programs do.
    Wanted,
}

type Loading = Shared<Task<Result<(), SharedString>>>;

enum TabState {
    /// It was open when the window closed, and is loaded when the user sees it first.
    Saved,
    Loading,
    Open,
    /// The program of the agent ended. The conversation can go on.
    Ended,
    Failed(SharedString),
}

/// What the user sees of a session outside its content.
#[derive(Clone, Debug, PartialEq)]
struct SessionLook {
    title: SharedString,
    icon: IconName,
    icon_from_external_svg: Option<SharedString>,
    work: ThreadWork,
    /// What an idle agent waits for that its usage limit has stopped.
    pause: Option<ScheduledJob>,
    is_unread: bool,
}

pub struct AgentSessionTab {
    session: SessionConversation,
    project: SessionProject,
    /// The workspace and the panel of the session's project, while they are loaded.
    owner: WeakEntity<Workspace>,
    panel: WeakEntity<AgentPanel>,
    /// The workspace whose editor area holds the tab.
    shown_in: WeakEntity<Workspace>,
    state: TabState,
    loading: Option<Loading>,
    look: SessionLook,
    is_archived: bool,
    /// The project left the window while the tab was open, and its agents ended with it.
    is_project_closed: bool,
    is_closing: bool,
    /// The session was left alone, because another program has it open.
    runs_elsewhere: bool,
    was_shown: bool,
    has_asked_about_trust: bool,
    header: Option<AnyView>,
    menu_handle: PopoverMenuHandle<ContextMenu>,
    focus_handle: FocusHandle,
    window: AnyWindowHandle,
    _panel_subscriptions: Vec<Subscription>,
    _workspace_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl AgentSessionTab {
    fn new(
        session: SessionConversation,
        project: SessionProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let mut subscriptions = vec![
            cx.on_focus(&focus_handle, window, |this, window, cx| {
                this.focus_content(window, cx)
            }),
            cx.on_focus_in(&focus_handle, window, |this, window, cx| {
                this.make_current(window, cx);
                this.check_shown(window, cx);
                this.ask_about_trust(window, cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| this.check_shown(window, cx)),
        ];
        if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
            subscriptions.push(
                cx.observe_in(&multi_workspace, window, |this, _, window, cx| {
                    this.check_shown(window, cx)
                }),
            );
            subscriptions.push(cx.subscribe(
                &multi_workspace,
                |this, _, event: &MultiWorkspaceEvent, cx| {
                    if matches!(event, MultiWorkspaceEvent::WorkspaceRemoved(workspace)
                        if *workspace == this.owner.entity_id())
                    {
                        this.project_closed(cx);
                    }
                },
            ));
        }
        if let Some(store) = ThreadMetadataStore::try_global(cx) {
            subscriptions.push(cx.observe_in(&store, window, |this, _, window, cx| {
                this.refresh(window, cx)
            }));
        }
        if let Some(store) = TerminalThreadMetadataStore::try_global(cx) {
            subscriptions.push(cx.observe_in(&store, window, |this, _, window, cx| {
                this.refresh(window, cx)
            }));
        }
        if let Some(store) = SessionStore::try_global(cx) {
            subscriptions.push(cx.observe_in(&store, window, |this, _, window, cx| {
                this.refresh(window, cx)
            }));
        }
        // A tab also goes away with its whole workspace, and then no pane says so.
        cx.on_release(|this, cx| {
            let owner = this.owner.clone();
            let window = this.window;
            cx.defer(move |cx| {
                // A closed window has no projects to unload.
                window
                    .update(cx, |_, window, cx| unload_when_unused(&owner, window, cx))
                    .ok();
            });
        })
        .detach();

        Self {
            session,
            project,
            owner: WeakEntity::new_invalid(),
            panel: WeakEntity::new_invalid(),
            shown_in: WeakEntity::new_invalid(),
            state: TabState::Saved,
            loading: None,
            look: look_of_saved_session(session, cx),
            is_archived: is_archived(session, cx),
            is_project_closed: false,
            is_closing: false,
            runs_elsewhere: false,
            was_shown: false,
            has_asked_about_trust: false,
            header: None,
            menu_handle: PopoverMenuHandle::default(),
            focus_handle,
            window: window.window_handle(),
            _panel_subscriptions: Vec::new(),
            _workspace_subscription: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn session(&self) -> SessionConversation {
        self.session
    }

    pub fn project(&self) -> &SessionProject {
        &self.project
    }

    /// The workspace of the session's project, while it is loaded.
    pub fn owner(&self) -> Option<Entity<Workspace>> {
        self.owner.upgrade()
    }

    /// Takes the session from the panel of its project, which has it already.
    fn attach(
        &mut self,
        panel: &Entity<AgentPanel>,
        owner: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.owner = owner.downgrade();
        self.panel = panel.downgrade();
        self.is_project_closed = false;
        self.state = TabState::Open;
        let tab = cx.weak_entity();
        let session = self.session;
        panel.update(cx, |panel, _| panel.add_session_tab(session, tab));

        self._panel_subscriptions = vec![cx.observe_in(panel, window, |this, _, window, cx| {
            this.refresh(window, cx)
        })];
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            self._panel_subscriptions.push(cx.subscribe_in(
                &trusted_worktrees,
                window,
                |this, _, _: &TrustedWorktreesEvent, window, cx| {
                    this.ask_about_trust(window, cx);
                    cx.notify();
                },
            ));
        }
        self.refresh(window, cx);
        self.check_shown(window, cx);
        self.ask_about_trust(window, cx);
    }

    /// The project does not ask by itself while it is in the background.
    fn ask_about_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_asked_about_trust
            || !self.focus_handle.contains_focused(window, cx)
            || !self.is_restricted(cx)
        {
            return;
        }
        self.has_asked_about_trust = true;
        let owner = self.owner.clone();
        // The project can be in the middle of an update.
        window.defer(cx, move |window, cx| {
            owner
                .update(cx, |owner, cx| owner.ask_about_trust_in_tab(window, cx))
                .log_err();
        });
    }

    /// Loads the session, with its project when that is not open. Returns `None` when the session
    /// is there already.
    fn open(
        &mut self,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Loading> {
        if matches!(self.state, TabState::Open) {
            return None;
        }
        if let Some(loading) = &self.loading {
            return Some(loading.clone());
        }
        self.state = TabState::Loading;
        self.runs_elsewhere = false;
        cx.notify();

        let session = self.session;
        let project = self.project.clone();
        let is_checked = opening == Opening::Checked && !is_loaded(session, window, cx);
        let loading_project = (!is_checked).then(|| load_project(project.clone(), window, cx));
        let loading = cx
            .spawn_in(window, async move |this, cx| {
                let result = async {
                    let loading_project = match loading_project {
                        Some(loading_project) => loading_project,
                        None => {
                            wait_for_saved_sessions(cx).await?;
                            let check = cx.update(|_, cx| check_runs_elsewhere(session, cx))?;
                            if check.await {
                                return Ok(true);
                            }
                            cx.update(|window, cx| load_project(project, window, cx))?
                        }
                    };
                    Self::load(&this, loading_project, cx).await?;
                    anyhow::Ok(false)
                }
                .await
                .map_err(|error| SharedString::from(format!("{error:#}")));
                // Without the tab, nobody waits for the session.
                this.update(cx, |this, cx| {
                    this.loading = None;
                    this.state = match &result {
                        Ok(false) => return,
                        Ok(true) => TabState::Ended,
                        Err(message) => TabState::Failed(message.clone()),
                    };
                    this.runs_elsewhere = result.is_ok();
                    cx.emit(ItemEvent::UpdateTab);
                    cx.notify();
                })
                .ok();
                result.map(|_| ())
            })
            .shared();
        self.loading = Some(loading.clone());
        Some(loading)
    }

    async fn load(
        this: &WeakEntity<Self>,
        project: Task<Result<Entity<Workspace>>>,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let owner = project.await?;
        wait_for_saved_sessions(cx).await?;
        cx.update(|window, cx| -> Result<()> {
            present(&owner, window, cx);
            let panel = owner
                .read(cx)
                .panel::<AgentPanel>(cx)
                .context(PANEL_TURNED_OFF)?;
            let session = this.read_with(cx, |this, _| this.session)?;
            unarchive(session, cx);
            let is_there = panel.update(cx, |panel, cx| {
                panel.load_session(session, false, window, cx)
            });
            anyhow::ensure!(is_there, SESSION_GONE);
            this.update(cx, |this, cx| this.attach(&panel, &owner, window, cx))
        })?
    }

    fn content(&self, cx: &App) -> SessionContent {
        self.panel
            .read_with(cx, |panel, cx| panel.session_content(self.session, cx))
            .unwrap_or(SessionContent::None)
    }

    /// Follows the session. The panel, the lists of saved sessions and the store say when it
    /// changed.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let content = self.content(cx);
        let has_content = !matches!(content, SessionContent::None);

        let is_archived = is_archived(self.session, cx);
        let was_archived = std::mem::replace(&mut self.is_archived, is_archived);
        let is_deleted = !has_content && is_deleted(self.session, cx);
        if !matches!(self.state, TabState::Loading)
            && !self.is_project_closed
            && (is_deleted || (is_archived && !was_archived))
        {
            if !std::mem::replace(&mut self.is_closing, true) {
                cx.emit(ItemEvent::CloseItem);
            }
            return;
        }

        match (&self.state, has_content) {
            (TabState::Open, false) => self.state = TabState::Ended,
            (TabState::Ended | TabState::Failed(_), true) => self.state = TabState::Open,
            _ => {}
        }

        let look = self
            .panel
            .read_with(cx, |panel, cx| panel.session_look(self.session, cx))
            .ok()
            .flatten()
            .or_else(|| (!is_deleted).then(|| look_of_saved_session(self.session, cx)));
        if let Some(look) = look
            && self.look != look
        {
            self.look = look;
            cx.emit(ItemEvent::UpdateTab);
        }
        if self.focus_handle.is_focused(window) {
            self.focus_content(window, cx);
        }
        cx.notify();
    }

    /// The tab stays and says so, also when the session is archived or deleted right after this, as
    /// it is with a worktree that is removed.
    fn project_closed(&mut self, cx: &mut Context<Self>) {
        self.is_project_closed = true;
        self.state = TabState::Ended;
        self.panel = WeakEntity::new_invalid();
        self._panel_subscriptions.clear();
        self.look.work = ThreadWork::Idle;
        self.look.pause = None;
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    fn focus_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus_handle = match self.content(cx) {
            SessionContent::Thread(view) => view.read(cx).activation_focus_handle(cx),
            SessionContent::Terminal { view, .. } => view.focus_handle(cx),
            SessionContent::Starting | SessionContent::None => return,
        };
        focus_handle.focus(window, cx);
    }

    /// The commands of the panel act on the session that it shows, so this one becomes it.
    fn make_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, TabState::Open) {
            return;
        }
        if let Some(panel) = self.panel.upgrade() {
            panel.update(cx, |panel, cx| {
                panel.make_session_current(self.session, window, cx);
            });
        }
    }

    fn with_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut AgentPanel, &mut Window, &mut Context<AgentPanel>),
    ) {
        self.make_current(window, cx);
        match self.panel.upgrade() {
            Some(panel) => panel.update(cx, |panel, cx| run(panel, window, cx)),
            None => cx.propagate(),
        }
    }

    fn check_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_shown = window.is_window_active()
            && displayed_workspace(window, cx)
                .or_else(|| self.shown_in.upgrade())
                .is_some_and(|workspace| {
                    is_visible_item(workspace.read(cx).panes(), &[cx.entity_id()], cx)
                });
        let was_shown = std::mem::replace(&mut self.was_shown, is_shown);
        if !is_shown || (was_shown && !self.look.is_unread) {
            return;
        }
        if self.look.is_unread
            && let Some(store) = SessionStore::try_global(cx)
        {
            store.update(cx, |store, cx| {
                store.update_extras(self.session, |extras| extras.unread = false, cx);
            });
        }
        if let Some(panel) = self.panel.upgrade() {
            panel.update(cx, |panel, cx| {
                panel.session_was_shown(self.session, window, cx)
            });
        }
    }

    fn continue_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        let opening = if self.runs_elsewhere {
            Opening::Wanted
        } else {
            Opening::Checked
        };
        // What went wrong is in the tab.
        drop(self.open(opening, window, cx));
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match (self.session, self.content(cx)) {
            (SessionConversation::Terminal(terminal_id), _) => {
                self.with_panel(window, cx, |panel, window, cx| {
                    panel.edit_terminal_title(terminal_id, window, cx);
                });
            }
            (SessionConversation::Thread(_), SessionContent::Thread(view)) => {
                self.make_current(window, cx);
                if let Some(thread_view) = view.read(cx).root_thread_view() {
                    let title_editor = thread_view.read(cx).title_editor.clone();
                    title_editor.focus_handle(cx).focus(window, cx);
                }
            }
            _ => cx.propagate(),
        }
        cx.notify();
    }

    fn is_from_another_project(&self) -> bool {
        self.owner != self.shown_in
    }

    /// The question for this project, and not for the one that is on the screen.
    fn toggle_project_trust(
        &mut self,
        _: &ToggleWorktreeSecurity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.owner.upgrade() {
            Some(owner) if self.is_from_another_project() => owner.update(cx, |owner, cx| {
                owner.show_worktree_trust_security_modal(true, window, cx);
            }),
            _ => cx.propagate(),
        }
    }

    fn is_restricted(&self, cx: &App) -> bool {
        self.is_from_another_project()
            && self
                .panel
                .read_with(cx, |panel, cx| {
                    let worktree_store = panel.project.read(cx).worktree_store();
                    TrustedWorktrees::has_restricted_worktrees(&worktree_store, cx)
                })
                .unwrap_or(false)
    }

    fn render_header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session;
        let menu_handle = self.menu_handle.clone();
        let focus_handle = self.focus_handle.clone();
        let parts = self.panel.upgrade().map(|panel| {
            panel.update(cx, |panel, cx| {
                let title_editor = panel
                    .is_renaming_session(session, window, cx)
                    .then(|| panel.render_title_view(window, cx));
                let content = panel.session_content(session, cx);
                let view = match &content {
                    SessionContent::Thread(view) => Some(view.clone()),
                    _ => None,
                };
                let sandbox_status = view
                    .as_ref()
                    .and_then(|view| view.read(cx).root_thread_view())
                    .and_then(|thread_view| {
                        thread_view
                            .update(cx, |thread_view, cx| thread_view.render_sandbox_status(cx))
                    });
                let menu = panel
                    .render_options_menu(
                        Some(session),
                        view,
                        matches!(session, SessionConversation::Terminal(_)),
                        focus_handle,
                        menu_handle,
                        cx,
                    )
                    .into_any_element();
                (title_editor, sandbox_status, menu)
            })
        });
        let (title_editor, sandbox_status, menu) = match parts {
            Some((title_editor, sandbox_status, menu)) => {
                (title_editor, sandbox_status, Some(menu))
            }
            None => (None, None, None),
        };
        let metrics = Metrics::get(cx);

        h_flex()
            .id("agent-session-header")
            .h(ToolWindowHeader::height(cx))
            .flex_none()
            .w_full()
            .gap(metrics.action_gap.rems())
            .pl(metrics.header_inset.rems())
            .pr(metrics.header_inset_end.rems())
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(match (title_editor, &self.header) {
                        (Some(title_editor), _) => title_editor,
                        (None, Some(header)) => header.clone().into_any_element(),
                        (None, None) => Label::new(self.project_name())
                            .color(Color::Muted)
                            .truncate()
                            .into_any_element(),
                    }),
            )
            .children(sandbox_status)
            .children(menu)
    }

    fn project_name(&self) -> SharedString {
        self.project
            .folders
            .ordered_paths()
            .next()
            .and_then(|folder| folder.file_name())
            .map(|name| name.to_string_lossy().to_string().into())
            .unwrap_or_else(|| "No project".into())
    }

    fn render_restricted_mode(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("agent-session-restricted")
            .flex_none()
            .w_full()
            .px_2()
            .py_1()
            .gap_2()
            .bg(cx.theme().status().warning_background)
            .child(
                Icon::new(IconName::Warning)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .child(
                Label::new("Restricted Mode: you have not trusted this project yet.")
                    .size(LabelSize::Small),
            )
            .child(
                Button::new("trust-session-project", "Trust Project…")
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_project_trust(&ToggleWorktreeSecurity, window, cx);
                    })),
            )
    }

    fn render_message(
        &self,
        message: SharedString,
        action: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .size_full()
            .p_4()
            .gap_2()
            .items_center()
            .justify_center()
            .child(Label::new(message).color(Color::Muted))
            .children(action.map(|action| {
                Button::new("continue-session", action)
                    .style(ButtonStyle::Filled)
                    .tab_index(0isize)
                    .on_click(cx.listener(|this, _, window, cx| this.continue_session(window, cx)))
            }))
            .into_any_element()
    }

    fn render_content(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match &self.state {
            TabState::Saved | TabState::Loading => {
                return self.render_message("Loading the session…".into(), None, cx);
            }
            TabState::Ended => {
                let is_plain_terminal = matches!(self.session, SessionConversation::Terminal(_))
                    && self.look.icon == IconName::Terminal;
                let message = if self.is_project_closed {
                    PROJECT_CLOSED
                } else if self.runs_elsewhere {
                    RUNS_ELSEWHERE
                } else if is_plain_terminal {
                    "The terminal of this session has ended."
                } else {
                    "The agent of this session has ended."
                };
                let action = if self.runs_elsewhere {
                    "Continue Anyway"
                } else if is_plain_terminal {
                    "Open Again"
                } else {
                    "Continue"
                };
                let action = (!is_deleted(self.session, cx)).then_some(action);
                return self.render_message(message.into(), action, cx);
            }
            TabState::Failed(message) => {
                return self.render_message(message.clone(), Some("Try Again"), cx);
            }
            TabState::Open => {}
        }
        match self.content(cx) {
            SessionContent::Thread(view) => {
                let theme_settings = ThemeSettings::get_global(cx);
                WithRemSize::new(theme_settings.agent_ui_font_size(cx))
                    .size_full()
                    .font_family(theme_settings.agent_ui_font_family().clone())
                    .child(view)
                    .into_any_element()
            }
            SessionContent::Terminal { view, search_bar } => {
                AgentPanel::render_terminal(view, search_bar, cx).into_any_element()
            }
            SessionContent::Starting => {
                self.render_message("The agent is starting…".into(), None, cx)
            }
            SessionContent::None => {
                if self.panel.upgrade().is_none() {
                    self.state = TabState::Failed(PANEL_TURNED_OFF.into());
                    return self.render_content(cx);
                }
                div().into_any_element()
            }
        }
    }
}

impl EventEmitter<ItemEvent> for AgentSessionTab {}

impl Focusable for AgentSessionTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AgentSessionTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if matches!(self.state, TabState::Saved) {
            cx.defer_in(window, |this, window, cx| {
                // What goes wrong is in the tab.
                drop(this.open(Opening::Checked, window, cx));
            });
        }
        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add("AgentPanel");
        key_context.add("AgentSessionTab");
        let can_continue = matches!(self.state, TabState::Ended | TabState::Failed(_));

        v_flex()
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .on_action(cx.listener(|this, action: &NewThread, window, cx| {
                this.with_panel(window, cx, |panel, window, cx| {
                    panel.new_thread(action, window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &NewTerminalThread, window, cx| {
                cx.stop_propagation();
                this.with_panel(window, cx, |panel, window, cx| {
                    panel.new_terminal(None, AgentThreadSource::AgentPanel, window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &RenameSelectedThread, window, cx| {
                this.rename(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.with_panel(window, cx, |panel, window, cx| {
                    panel.open_configuration(window, cx);
                });
            }))
            .on_action(
                cx.listener(|this, action: &OpenActiveThreadAsMarkdown, window, cx| {
                    this.with_panel(window, cx, |panel, window, cx| {
                        panel.open_active_thread_as_markdown(action, window, cx);
                    });
                }),
            )
            .on_action(cx.listener(|this, action: &ManageSkills, window, cx| {
                this.with_panel(window, cx, |panel, window, cx| {
                    panel.manage_skills(action, window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleOptionsMenu, window, cx| {
                this.menu_handle.toggle(window, cx);
            }))
            .on_action(
                cx.listener(|this, action: &IncreaseBufferFontSize, window, cx| {
                    this.with_panel(window, cx, |panel, window, cx| {
                        panel.increase_font_size(action, window, cx);
                    });
                }),
            )
            .on_action(
                cx.listener(|this, action: &DecreaseBufferFontSize, window, cx| {
                    this.with_panel(window, cx, |panel, window, cx| {
                        panel.decrease_font_size(action, window, cx);
                    });
                }),
            )
            .on_action(
                cx.listener(|this, action: &ResetBufferFontSize, window, cx| {
                    this.with_panel(window, cx, |panel, window, cx| {
                        panel.reset_font_size(action, window, cx);
                    });
                }),
            )
            .on_action(
                cx.listener(|this, action: &crate::ToggleSearch, window, cx| {
                    this.with_panel(window, cx, |panel, window, cx| {
                        panel.toggle_terminal_thread_search(action, window, cx);
                    });
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|this, _: &OpenAgentDiff, window, cx| {
                this.with_panel(window, cx, |panel, window, cx| {
                    if let Some(thread) = panel.active_agent_thread(cx) {
                        AgentDiffPane::deploy(thread, panel.workspace.clone(), window, cx)
                            .log_err();
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &ReauthenticateAgent, window, cx| {
                if let SessionContent::Thread(view) = this.content(cx) {
                    view.update(cx, |view, cx| view.reauthenticate(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &LogoutAgent, window, cx| {
                if let SessionContent::Thread(view) = this.content(cx) {
                    view.update(cx, |view, cx| view.logout(window, cx));
                }
            }))
            .on_action(cx.listener(Self::toggle_project_trust))
            .when(can_continue, |this| {
                this.on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                    this.continue_session(window, cx);
                }))
            })
            .child(self.render_header(window, cx))
            .children(
                self.is_restricted(cx)
                    .then(|| self.render_restricted_mode(cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_content(cx)),
            )
    }
}

impl Item for AgentSessionTab {
    type Event = ItemEvent;

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.look.title.clone()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        let icon = match self.look.work {
            ThreadWork::Working => Icon::new(IconName::Ellipsis).color(Color::Accent),
            ThreadWork::WaitingForAnswer => Icon::new(IconName::Warning).color(Color::Warning),
            ThreadWork::Idle if self.look.pause.is_some() => {
                Icon::new(IconName::Clock).color(Color::Muted)
            }
            ThreadWork::Idle => {
                let icon = match &self.look.icon_from_external_svg {
                    Some(svg) => Icon::from_external_svg(svg.clone()),
                    None => Icon::new(self.look.icon),
                };
                icon.color(Color::Muted)
            }
        };
        Some(icon)
    }

    fn tab_icon_state(&self, _: &App) -> Option<TabIconState> {
        Some(
            if self.look.work == ThreadWork::Idle && self.look.is_unread {
                TabIconState::Unread
            } else {
                TabIconState::Colored
            },
        )
    }

    fn tab_tooltip_text(&self, _: &App) -> Option<SharedString> {
        let state = match (self.look.work, &self.look.pause) {
            (ThreadWork::Working, _) => " · Working".to_string(),
            (ThreadWork::WaitingForAnswer, _) => " · Waiting for your answer".to_string(),
            (ThreadWork::Idle, Some(pause)) => format!(" · {}", pause.label(time_of_jobs())),
            (ThreadWork::Idle, None) if self.look.is_unread => " · Finished".to_string(),
            (ThreadWork::Idle, None) => String::new(),
        };
        Some(format!("{} · {}{state}", self.look.title, self.project_name()).into())
    }

    fn to_item_events(event: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event);
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shown_in = workspace.weak_handle();
        self._workspace_subscription = self.shown_in.upgrade().map(|workspace| {
            cx.subscribe_in(
                &workspace,
                window,
                |this, _, event: &workspace::Event, window, cx| {
                    if matches!(event, workspace::Event::ActiveItemChanged) {
                        this.active_item_changed(window, cx);
                    }
                },
            )
        });
        // The workspace is being updated now, and says only later that the tab is its active one.
        cx.defer_in(window, |this, window, cx| {
            this.active_item_changed(window, cx)
        });
    }

    fn on_removed(&self, cx: &mut Context<Self>) {
        let tab = cx.entity();
        let window = self.window;
        cx.defer(move |cx| {
            // Nothing is left to do in a closed window.
            window
                .update(cx, |_, window, cx| tab_was_removed(&tab, window, cx))
                .ok();
        });
    }

    fn handle_drop(
        &self,
        _: &Pane,
        dropped: &dyn std::any::Any,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let paths = if let Some(paths) = dropped.downcast_ref::<ExternalPaths>() {
            paths.clone()
        } else if let Some(selection) = dropped.downcast_ref::<DraggedSelection>() {
            // The files are those of the project on the screen, which the session's one does not
            // know.
            let Some(shown_in) = self.shown_in.upgrade() else {
                return false;
            };
            let project = shown_in.read(cx).project().read(cx);
            ExternalPaths(
                selection
                    .items()
                    .filter_map(|item| {
                        let path = project.path_for_entry(item.entry_id, cx)?;
                        project.absolute_path(&path, cx)
                    })
                    .collect(),
            )
        } else {
            return false;
        };
        if paths.paths().is_empty() || !matches!(self.state, TabState::Open) {
            return false;
        }
        let Some(panel) = self.panel.upgrade() else {
            return false;
        };
        let session = self.session;
        window.defer(cx, move |window, cx| {
            panel.update(cx, |panel, cx| {
                panel.make_session_current(session, window, cx);
                panel.handle_external_paths_drop(&paths, window, cx);
            });
        });
        true
    }
}

impl AgentSessionTab {
    fn active_item_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_active = self.shown_in.upgrade().is_some_and(|workspace| {
            workspace
                .read(cx)
                .active_item(cx)
                .is_some_and(|item| item.item_id() == cx.entity_id())
        });
        if is_active {
            self.make_current(window, cx);
        }
        self.check_shown(window, cx);
    }
}

impl SerializableItem for AgentSessionTab {
    fn serialized_item_kind() -> &'static str {
        "AgentSessionTab"
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let Some(store) = SessionStore::try_global(cx) else {
            return Task::ready(Ok(()));
        };
        let db = store.read(cx).db().clone();
        delete_unloaded_items(alive_items, workspace_id, SESSION_TABS_TABLE, &db, cx)
    }

    fn deserialize(
        _: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        if !session_tabs_enabled(cx) {
            return Task::ready(Err(anyhow!("agent sessions have no tabs")));
        }
        let Some(store) = SessionStore::try_global(cx) else {
            return Task::ready(Err(anyhow!("the store of agent sessions is missing")));
        };
        let saved = store.read(cx).db().tab(workspace_id, item_id);
        window.spawn(cx, async move |cx| {
            let (session, folders) = saved?.context("the tab of an agent session was not saved")?;
            wait_for_saved_sessions(cx).await?;
            cx.update(|window, cx| {
                anyhow::ensure!(
                    !is_archived(session, cx) && !is_deleted(session, cx),
                    "the agent session of a saved tab is gone"
                );
                if let SessionConversation::Thread(thread_id) = session {
                    anyhow::ensure!(
                        !forget_empty_draft(thread_id, cx),
                        "the agent session of a saved tab was never used"
                    );
                }
                // Only the project of the window itself can be on another computer.
                let remote = workspace
                    .upgrade()
                    .map(|workspace| SessionProject::of(workspace.read(cx), cx))
                    .filter(|project| project.folders == folders)
                    .and_then(|project| project.remote);
                let project = SessionProject { folders, remote };
                Ok(new_tab(session, project, window, cx))
            })?
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        _closing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let db = SessionStore::try_global(cx)?.read(cx).db().clone();
        let session = self.session;
        let folders = self.project.folders.clone();
        Some(cx.background_spawn(async move {
            db.save_tab(workspace_id, item_id, session, folders).await
        }))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        matches!(event, ItemEvent::UpdateTab)
    }
}

// Opening a tab.

/// Shows a session in a tab of the window, whatever project it belongs to, and loads the project
/// when it is not open. A session whose project is open in another window is shown there. The task
/// ends when the session is loaded. An error is also in the tab, if there is one.
pub fn open_session(
    session: SessionConversation,
    project: SessionProject,
    focus: bool,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Entity<AgentSessionTab>>> {
    // The caller can be updating the window's view, a workspace or a panel.
    window.spawn(cx, async move |cx| {
        wait_for_saved_sessions(cx).await?;
        let other_window = cx.update(|window, cx| {
            let other_window = window_of_project(&project, window, cx)?;
            if focus {
                feather_hidden_windows::show(other_window, cx);
            }
            Some(AnyWindowHandle::from(other_window))
        })?;
        let opening = match other_window {
            Some(other_window) => other_window.update(cx, |_, window, cx| {
                if focus {
                    window.activate_window();
                }
                open_session_here(session, project, focus, window, cx)
            }),
            None => cx.update(|window, cx| open_session_here(session, project, focus, window, cx)),
        }?;
        opening.await
    })
}

fn open_session_here(
    session: SessionConversation,
    project: SessionProject,
    focus: bool,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Entity<AgentSessionTab>>> {
    let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() else {
        return Task::ready(Err(anyhow!("This window cannot show an agent session.")));
    };
    if project.remote.is_some() {
        let owner = multi_workspace.read(cx).workspace_for_paths(
            &project.folders,
            project.remote.as_ref(),
            cx,
        );
        let Some(owner) = owner else {
            return Task::ready(Err(anyhow!(REMOTE_PROJECT)));
        };
        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.activate(owner, None, window, cx);
        });
    }
    let displayed = multi_workspace.read(cx).workspace().clone();
    let existing_tab = tab_in(&displayed, session, cx);
    if existing_tab.is_none() && is_deleted(session, cx) && !is_loaded(session, window, cx) {
        return Task::ready(Err(anyhow!(SESSION_GONE)));
    }
    let tab = existing_tab.unwrap_or_else(|| new_tab(session, project, window, cx));
    let loading = tab.update(cx, |tab, cx| tab.open(Opening::Wanted, window, cx));
    displayed.update(cx, |displayed, cx| {
        displayed.show_session_tab(Box::new(tab.clone()), focus, window, cx);
    });
    window.spawn(cx, async move |_| {
        if let Some(loading) = loading {
            loading.await.map_err(|message| anyhow!(message))?;
        }
        Ok(tab)
    })
}

fn new_tab(
    session: SessionConversation,
    project: SessionProject,
    window: &mut Window,
    cx: &mut App,
) -> Entity<AgentSessionTab> {
    let tab = cx.new(|cx| AgentSessionTab::new(session, project, window, cx));
    let header = cx.try_global::<SessionTabHeader>().map(|header| header.0);
    if let Some(header) = header {
        let header = header(tab.clone(), window, cx);
        tab.update(cx, |tab, _| tab.header = Some(header));
    }
    tab
}

fn tab_in(
    workspace: &Entity<Workspace>,
    session: SessionConversation,
    cx: &App,
) -> Option<Entity<AgentSessionTab>> {
    workspace
        .read(cx)
        .items_of_type::<AgentSessionTab>(cx)
        .find(|tab| tab.read(cx).session == session)
}

fn displayed_workspace(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    let multi_workspace = window.root::<MultiWorkspace>().flatten()?;
    Some(multi_workspace.read(cx).workspace().clone())
}

fn is_visible_item(panes: &[Entity<Pane>], items: &[EntityId], cx: &App) -> bool {
    panes.iter().any(|pane| {
        pane.read(cx)
            .active_item()
            .is_some_and(|item| items.contains(&item.item_id()))
    })
}

/// What a workspace opens for its sessions is shown in the one on the screen, which has the tabs.
fn present(owner: &Entity<Workspace>, window: &Window, cx: &mut App) {
    let Some(displayed) = displayed_workspace(window, cx) else {
        return;
    };
    if displayed != *owner {
        owner.update(cx, |owner, _| {
            if owner.presenter().is_none() {
                owner.set_presenter(Some(displayed.downgrade()));
            }
        });
    }
}

/// Whether a click on a session of this workspace switches the window to it. A session on another
/// computer needs the window of its project, and without tabs every session does.
pub(crate) fn activate_for_session(
    multi_workspace: &mut MultiWorkspace,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut Context<MultiWorkspace>,
) {
    let is_remote = workspace
        .read(cx)
        .project()
        .read(cx)
        .remote_connection_options(cx)
        .is_some();
    if is_remote || !session_tabs_enabled(cx) {
        multi_workspace.activate(workspace.clone(), None, window, cx);
    }
}

/// Shows a session that its panel has loaded, or starts right now.
fn show_loaded_session(
    panel: &Entity<AgentPanel>,
    session: SessionConversation,
    placement: TabPlacement,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(owner) = panel.read(cx).workspace.upgrade() else {
        return;
    };
    // Something else can have taken its place since the panel asked.
    if matches!(
        panel.read(cx).session_content(session, cx),
        SessionContent::None
    ) {
        return;
    }
    let project = SessionProject::of(owner.read(cx), cx);
    let mut displayed = displayed_workspace(window, cx).unwrap_or_else(|| owner.clone());
    if displayed != owner && project.remote.is_some() {
        if placement != TabPlacement::Focused {
            return;
        }
        if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
            multi_workspace.update(cx, |multi_workspace, cx| {
                multi_workspace.activate(owner.clone(), None, window, cx);
            });
        }
        displayed = owner.clone();
    }
    present(&owner, window, cx);
    let tab =
        tab_in(&displayed, session, cx).unwrap_or_else(|| new_tab(session, project, window, cx));
    tab.update(cx, |tab, cx| tab.attach(panel, &owner, window, cx));
    displayed.update(cx, |displayed, cx| {
        displayed.show_session_tab(Box::new(tab), placement, window, cx);
    });
}

/// For a window that is shown again: what the user sees in it goes on as before.
fn continue_shown_sessions(window: &mut Window, cx: &mut App) {
    window.defer(cx, |window, cx| {
        let Some(displayed) = displayed_workspace(window, cx) else {
            return;
        };
        let tabs = displayed
            .read(cx)
            .panes()
            .iter()
            .filter_map(|pane| pane.read(cx).active_item()?.downcast::<AgentSessionTab>())
            .collect::<Vec<_>>();
        for tab in tabs {
            tab.update(cx, |tab, cx| {
                if matches!(tab.state, TabState::Ended) {
                    // What goes wrong is in the tab.
                    drop(tab.open(Opening::Checked, window, cx));
                }
            });
        }
    });
}

// Closing a tab.

/// A tab that is moved to another pane is removed too.
fn tab_was_removed(tab: &Entity<AgentSessionTab>, window: &mut Window, cx: &mut App) {
    let workspaces = match window.root::<MultiWorkspace>().flatten() {
        Some(multi_workspace) => multi_workspace
            .read(cx)
            .workspaces()
            .cloned()
            .collect::<Vec<_>>(),
        None => tab.read(cx).shown_in.upgrade().into_iter().collect(),
    };
    let is_open = workspaces.iter().any(|workspace| {
        workspace
            .read(cx)
            .panes()
            .iter()
            .any(|pane| pane.read(cx).index_for_item(tab).is_some())
    });
    if is_open {
        return;
    }
    let (session, panel, owner) = tab.update(cx, |tab, _| {
        tab.header = None;
        (tab.session, tab.panel.upgrade(), tab.owner.clone())
    });
    if let Some(panel) = panel {
        let tab_id = tab.entity_id();
        panel.update(cx, |panel, cx| {
            panel.session_tab_closed(session, tab_id, window, cx);
        });
    }
    unload_when_unused(&owner, window, cx);
}

// What is saved about a session.

/// Until then, a session that is not found can still be there.
async fn wait_for_saved_sessions(cx: &mut AsyncWindowContext) -> Result<()> {
    let (threads, terminals) = cx.update(|_, cx| {
        (
            ThreadMetadataStore::try_global(cx).map(|store| store.read(cx).reload_task()),
            TerminalThreadMetadataStore::try_global(cx).map(|store| store.read(cx).reload_task()),
        )
    })?;
    if let Some(threads) = threads {
        threads.await;
    }
    if let Some(terminals) = terminals {
        terminals.await;
    }
    Ok(())
}

/// Only Claude Code says which sessions it has open.
fn check_runs_elsewhere(session: SessionConversation, cx: &App) -> Task<bool> {
    let claude_session = || match session {
        SessionConversation::Thread(thread_id) => {
            let store = ThreadMetadataStore::try_global(cx)?.read(cx);
            let thread = store.entry(thread_id)?;
            let is_here = thread.remote_connection.is_none() && is_claude(thread.agent_id.as_ref());
            let session_id = thread.session_id.as_ref().filter(|_| is_here)?;
            Some(SharedString::from(session_id.0.to_string()))
        }
        SessionConversation::Terminal(terminal_id) => {
            let store = TerminalThreadMetadataStore::try_global(cx)?.read(cx);
            let terminal = store.entry(terminal_id)?;
            let agent = terminal.agent.as_ref()?;
            let is_here = terminal.remote_connection.is_none() && is_claude(&agent.id);
            agent.conversation.clone().filter(|_| is_here)
        }
    };
    match (cx.try_global::<RunsElsewhere>(), claude_session()) {
        (Some(check), Some(session_id)) => check.0(session, session_id, cx),
        _ => Task::ready(false),
    }
}

/// Only for a session that no panel holds: one that has just begun may not be saved yet.
fn is_deleted(session: SessionConversation, cx: &App) -> bool {
    match session {
        SessionConversation::Thread(thread_id) => {
            ThreadMetadataStore::try_global(cx).is_some_and(|store| {
                let store = store.read(cx);
                store.is_loaded() && store.entry(thread_id).is_none()
            })
        }
        SessionConversation::Terminal(terminal_id) => TerminalThreadMetadataStore::try_global(cx)
            .is_some_and(|store| {
                let store = store.read(cx);
                store.is_loaded() && store.entry(terminal_id).is_none()
            }),
    }
}

fn is_archived(session: SessionConversation, cx: &App) -> bool {
    match session {
        SessionConversation::Thread(thread_id) => ThreadMetadataStore::try_global(cx)
            .and_then(|store| Some(store.read(cx).entry(thread_id)?.archived))
            .unwrap_or(false),
        SessionConversation::Terminal(_) => SessionStore::try_global(cx)
            .is_some_and(|store| store.read(cx).extras(session).terminal_archived),
    }
}

fn unarchive(session: SessionConversation, cx: &mut App) {
    if !is_archived(session, cx) {
        return;
    }
    match session {
        SessionConversation::Thread(thread_id) => {
            ThreadMetadataStore::global(cx).update(cx, |store, cx| store.unarchive(thread_id, cx));
        }
        SessionConversation::Terminal(_) => {
            SessionStore::global(cx).update(cx, |store, cx| {
                store.update_extras(session, |extras| extras.terminal_archived = false, cx);
            });
        }
    }
}

/// A thread without a message and without a text that waits to be sent holds nothing, so the next
/// start does not bring it back. Returns whether it was one.
pub(super) fn forget_empty_draft(thread_id: ThreadId, cx: &mut App) -> bool {
    let Some(store) = ThreadMetadataStore::try_global(cx) else {
        return false;
    };
    let is_empty_draft = store
        .read(cx)
        .entry(thread_id)
        .is_some_and(|metadata| metadata.is_draft())
        && crate::draft_prompt_store::read(thread_id, cx).is_none_or(|prompt| prompt.is_empty());
    if is_empty_draft {
        store.update(cx, |store, cx| store.delete(thread_id, cx));
    }
    is_empty_draft
}

fn is_loaded(session: SessionConversation, window: &Window, cx: &App) -> bool {
    window
        .root::<MultiWorkspace>()
        .flatten()
        .is_some_and(|multi_workspace| {
            multi_workspace.read(cx).workspaces().any(|workspace| {
                workspace
                    .read(cx)
                    .panel::<AgentPanel>(cx)
                    .is_some_and(|panel| {
                        !matches!(
                            panel.read(cx).session_content(session, cx),
                            SessionContent::None
                        )
                    })
            })
        })
}

fn is_unread(session: SessionConversation, cx: &App) -> bool {
    SessionStore::try_global(cx).is_some_and(|store| store.read(cx).extras(session).unread)
}

fn look_of_saved_session(session: SessionConversation, cx: &App) -> SessionLook {
    let (title, icon) = match session {
        SessionConversation::Thread(thread_id) => {
            let store = ThreadMetadataStore::try_global(cx);
            match store
                .as_ref()
                .and_then(|store| store.read(cx).entry(thread_id))
            {
                Some(metadata) => (
                    metadata.display_title(),
                    thread_icon(&Agent::from(metadata.agent_id.clone())),
                ),
                None => (crate::DEFAULT_THREAD_TITLE.into(), IconName::ZedAgent),
            }
        }
        SessionConversation::Terminal(terminal_id) => {
            let store = TerminalThreadMetadataStore::try_global(cx);
            let metadata = store
                .as_ref()
                .and_then(|store| store.read(cx).entry(terminal_id));
            let agent = metadata
                .and_then(|metadata| metadata.agent.as_ref())
                .and_then(|agent| TerminalAgent::by_id(&agent.id));
            let title = metadata
                .map(|metadata| metadata.display_title())
                .unwrap_or_default();
            (
                title_of_terminal(title, agent),
                agent.map_or(IconName::Terminal, |agent| agent.icon),
            )
        }
    };
    SessionLook {
        title,
        icon,
        icon_from_external_svg: None,
        work: ThreadWork::Idle,
        pause: None,
        is_unread: is_unread(session, cx),
    }
}

/// As in the list of threads.
fn thread_icon(agent: &Agent) -> IconName {
    match agent {
        Agent::Custom { .. } => IconName::Terminal,
        _ => IconName::ZedAgent,
    }
}

fn title_of_terminal(title: SharedString, agent: Option<&TerminalAgent>) -> SharedString {
    if !title.trim().is_empty() {
        return title;
    }
    agent.map_or_else(|| "Terminal".into(), |agent| agent.name.into())
}

/// For a turn that ended while the user did not see its session.
pub(crate) fn mark_unread(session: SessionConversation, cx: &mut App) {
    set_unread(session, true, cx);
}

pub(crate) fn set_unread(session: SessionConversation, unread: bool, cx: &mut App) {
    if session_tabs_enabled(cx)
        && let Some(store) = SessionStore::try_global(cx)
    {
        store.update(cx, |store, cx| {
            store.update_extras(session, |extras| extras.unread = unread, cx);
        });
    }
}

/// Keeps what a thread cost beyond the time that it is loaded. The built-in agent passes on what
/// the provider of its model reports, and every other agent speaks for itself.
pub(crate) fn report_thread_cost(
    thread_id: ThreadId,
    cost: &SessionCost,
    is_native: bool,
    cx: &mut App,
) {
    let source = if is_native {
        CostSource::Provider
    } else {
        CostSource::Agent
    };
    if let Some(total) = StoredCost::from_amount(cost.amount, cost.currency.clone(), source)
        && let Some(store) = SessionStore::try_global(cx)
    {
        store.update(cx, |store, cx| {
            store.report_total_cost(SessionConversation::Thread(thread_id), total, cx);
        });
    }
}

// The part of the panel that the tabs use.

/// What the panel has of a session.
pub(super) enum SessionContent {
    Thread(Entity<ConversationView>),
    Terminal {
        view: Entity<TerminalView>,
        search_bar: Option<Entity<BufferSearchBar>>,
    },
    /// The terminal of the session opens as soon as its agent is ready to start.
    Starting,
    None,
}

impl AgentPanel {
    /// Whether the user can see the session right now, so that nothing has to tell them about it.
    pub fn is_session_shown(
        &self,
        session: SessionConversation,
        window: &Window,
        cx: &App,
    ) -> bool {
        if session_tabs_enabled(cx) {
            let tabs = self
                .session_tabs
                .iter()
                .filter(|(shown, tab)| *shown == session && tab.is_upgradable())
                .map(|(_, tab)| tab.entity_id())
                .collect::<Vec<_>>();
            return !tabs.is_empty()
                && window.is_window_active()
                && displayed_workspace(window, cx)
                    .or_else(|| self.workspace.upgrade())
                    .is_some_and(|workspace| {
                        is_visible_item(workspace.read(cx).panes(), &tabs, cx)
                    });
        }
        match session {
            SessionConversation::Terminal(terminal_id) => {
                self.active_terminal_visible(terminal_id, window, cx)
            }
            SessionConversation::Thread(thread_id) => {
                let is_in_panel = self
                    .visible_conversation_view()
                    .is_some_and(|view| view.read(cx).thread_id == thread_id);
                let is_displayed = displayed_workspace(window, cx)
                    .is_none_or(|displayed| self.workspace == displayed.downgrade());
                is_in_panel
                    && is_displayed
                    && window.is_window_active()
                    && self
                        .workspace
                        .upgrade()
                        .is_some_and(|workspace| AgentPanel::is_visible(&workspace, cx))
            }
        }
    }

    /// Whether the user works in the panel, or in a tab that shows one of its sessions.
    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self
                .session_tabs
                .iter()
                .filter_map(|(_, tab)| tab.upgrade())
                .any(|tab| tab.read(cx).focus_handle.contains_focused(window, cx))
    }

    pub(super) fn session_content(&self, session: SessionConversation, cx: &App) -> SessionContent {
        match session {
            SessionConversation::Thread(thread_id) => self
                .thread_in_memory(thread_id, cx)
                .map_or(SessionContent::None, SessionContent::Thread),
            SessionConversation::Terminal(terminal_id) => match self.terminals.get(&terminal_id) {
                Some(terminal) => SessionContent::Terminal {
                    view: terminal.view.clone(),
                    search_bar: terminal.search_bar.clone(),
                },
                None if self.pending_terminal_spawn == Some(terminal_id)
                    || self.starts_agent(terminal_id) =>
                {
                    SessionContent::Starting
                }
                None => SessionContent::None,
            },
        }
    }

    pub(super) fn thread_in_memory(
        &self,
        thread_id: ThreadId,
        cx: &App,
    ) -> Option<Entity<ConversationView>> {
        self.conversation_view_for_id(&thread_id, cx)
            .or_else(|| {
                self.draft_thread
                    .as_ref()
                    .filter(|draft| draft.read(cx).thread_id == thread_id)
            })
            .cloned()
    }

    fn session_look(&self, session: SessionConversation, cx: &App) -> Option<SessionLook> {
        let is_unread = is_unread(session, cx);
        match session {
            SessionConversation::Thread(thread_id) => {
                let view = self.thread_in_memory(thread_id, cx)?;
                let view = view.read(cx);
                let agent = view.agent_key();
                let icon_from_external_svg = match agent {
                    Agent::Custom { id } => {
                        let agents = self.project.read(cx).agent_server_store();
                        agents.read(cx).agent_icon(id)
                    }
                    _ => None,
                };
                Some(SessionLook {
                    title: view.session_title(cx),
                    icon: thread_icon(agent),
                    icon_from_external_svg,
                    work: view.work(cx),
                    pause: view
                        .root_thread(cx)
                        .and_then(|thread| pause_among(&thread.read(cx).scheduled_jobs()).cloned()),
                    is_unread,
                })
            }
            SessionConversation::Terminal(terminal_id) => {
                let terminal = self.terminals.get(&terminal_id)?;
                let agent = self
                    .agent_in_terminal(terminal_id)
                    .and_then(|agent| TerminalAgent::by_id(&agent.id));
                Some(SessionLook {
                    title: title_of_terminal(terminal.title(cx), agent),
                    icon: agent.map_or(IconName::Terminal, |agent| agent.icon),
                    icon_from_external_svg: None,
                    work: self
                        .agent_state(terminal_id)
                        .map(TerminalAgentState::work)
                        .or_else(|| self.work_of_joined_session(terminal_id))
                        .unwrap_or(ThreadWork::Idle),
                    pause: self.pause_of_agent(terminal_id),
                    is_unread,
                })
            }
        }
    }

    /// The session that the panel shows, or the terminal that it opens right now.
    fn current_session(&self, cx: &App) -> Option<SessionConversation> {
        self.pending_terminal_spawn
            .or_else(|| self.active_terminal_id())
            .map(SessionConversation::Terminal)
            .or_else(|| self.active_thread_id(cx).map(SessionConversation::Thread))
    }

    /// Asks for the tab of the session that the panel shows, and starts one when it shows none.
    pub(super) fn show_current_session(
        &mut self,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled(cx) {
            return;
        }
        self.look_for_terminal_agents(cx).detach();
        if self.current_session(cx).is_none() {
            self.start_first_session(window, cx);
        }
        if let Some(session) = self.current_session(cx) {
            self.request_tab(session, focus, window, cx);
        }
    }

    /// Without tabs, the panel does this as soon as it is visible. A caller that puts something
    /// into the open session right after it asked for the panel cannot wait for the tab.
    pub(super) fn start_first_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if session_tabs_enabled(cx) && self.has_open_project(cx) {
            self.ensure_thread_initialized(window, cx);
        }
    }

    /// Asks for the tab of a session. Returns false when sessions have no tabs. The tab comes after
    /// the running updates, because it touches the panel and the workspaces.
    pub(super) fn request_tab(
        &self,
        session: SessionConversation,
        placement: impl Into<TabPlacement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !session_tabs_enabled(cx) {
            return false;
        }
        let panel = cx.entity();
        let placement = placement.into();
        window.defer(cx, move |window, cx| {
            show_loaded_session(&panel, session, placement, window, cx);
        });
        true
    }

    pub(super) fn request_tab_of_shown_session(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let session = match &self.base_view {
            BaseView::Uninitialized => return false,
            BaseView::AgentThread { conversation_view } => {
                SessionConversation::Thread(conversation_view.read(cx).thread_id)
            }
            BaseView::Terminal { terminal_id } => SessionConversation::Terminal(*terminal_id),
        };
        self.request_tab(session, true, window, cx)
    }

    fn add_session_tab(&mut self, session: SessionConversation, tab: WeakEntity<AgentSessionTab>) {
        self.session_tabs
            .retain(|(_, other)| other.is_upgradable() && *other != tab);
        self.session_tabs.push((session, tab));
    }

    pub(super) fn has_session_tab(&self, session: SessionConversation) -> bool {
        self.session_tabs
            .iter()
            .any(|(shown, tab)| *shown == session && tab.is_upgradable())
    }

    /// Whether the user can reach a tab with a session of this panel. Nobody sees the tabs of a
    /// project that is in the background itself.
    fn has_reachable_tabs(&self, multi_workspace: &MultiWorkspace, cx: &App) -> bool {
        self.session_tabs
            .iter()
            .filter_map(|(_, tab)| tab.upgrade())
            .any(|tab| {
                tab.read(cx)
                    .shown_in
                    .upgrade()
                    .is_none_or(|shown_in| !multi_workspace.is_in_background(&shown_in))
            })
    }

    /// The agent goes on without its tab. Only a thread that was never used goes with it.
    fn session_tab_closed(
        &mut self,
        session: SessionConversation,
        tab: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_tabs
            .retain(|(_, other)| other.entity_id() != tab);
        if self.has_session_tab(session) {
            return;
        }
        if let SessionConversation::Thread(thread_id) = session
            && self.is_unused_draft(thread_id, cx)
        {
            self.remove_thread_without_activating_draft(thread_id, window, cx);
            return;
        }
        self.cleanup_retained_threads(cx);
    }

    fn is_unused_draft(&self, thread_id: ThreadId, cx: &App) -> bool {
        let Some(view) = self.thread_in_memory(thread_id, cx) else {
            return false;
        };
        let is_draft = ThreadMetadataStore::try_global(cx).is_some_and(|store| {
            store
                .read(cx)
                .entry(thread_id)
                .is_none_or(|metadata| metadata.is_draft())
        });
        is_draft && view.read(cx).work(cx) == ThreadWork::Idle && !self.draft_has_content(&view, cx)
    }

    /// Makes a session of the panel the one that its commands act on. The user is in its tab
    /// already, so nothing is asked for.
    fn make_session_current(
        &mut self,
        session: SessionConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match session {
            SessionConversation::Thread(thread_id) => {
                if self.active_thread_id(cx) == Some(thread_id) {
                    return;
                }
                if let Some(conversation_view) = self.thread_in_memory(thread_id, cx) {
                    self.remove_retained_thread(&thread_id);
                    self.set_base_view(
                        BaseView::AgentThread { conversation_view },
                        false,
                        window,
                        cx,
                    );
                }
            }
            SessionConversation::Terminal(terminal_id) => {
                if self.active_terminal_id() != Some(terminal_id) {
                    self.activate_terminal(terminal_id, false, window, cx);
                }
            }
        }
    }

    /// Takes back what told the user about the session.
    fn session_was_shown(
        &mut self,
        session: SessionConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let SessionConversation::Terminal(terminal_id) = session {
            self.dismiss_terminal_notification_if_visible(terminal_id, window, cx);
        }
        // The threads listen to this.
        cx.emit(AgentPanelEvent::ActiveViewFocused);
    }

    fn is_renaming_session(
        &self,
        session: SessionConversation,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        self.current_session(cx) == Some(session) && self.is_title_editor_focused(window, cx)
    }

    /// Opens the menu in the tab of the session that the panel shows.
    pub(super) fn toggle_menu_of_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.current_session(cx);
        window.defer(cx, move |window, cx| {
            let menu_handle = displayed_workspace(window, cx)
                .zip(session)
                .and_then(|(displayed, session)| tab_in(&displayed, session, cx))
                .map(|tab| tab.read(cx).menu_handle.clone());
            if let Some(menu_handle) = menu_handle {
                menu_handle.toggle(window, cx);
            }
        });
    }

    pub(super) fn continue_shown_sessions(&self, window: &mut Window, cx: &mut Context<Self>) {
        continue_shown_sessions(window, cx);
    }

    /// The shell of a terminal ended. Returns false when sessions have no tabs, and then the list of
    /// threads closes the terminal. With tabs, the conversation of an agent stays in the list of
    /// sessions, and any other terminal holds nothing that could go on.
    pub(super) fn shell_ended(
        &mut self,
        terminal_id: TerminalId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !session_tabs_enabled(cx) {
            return false;
        }
        let has_conversation = self
            .agent_in_terminal(terminal_id)
            .is_some_and(|agent| agent.conversation.is_some());
        if has_conversation {
            self.stop_session(SessionConversation::Terminal(terminal_id), window, cx);
        } else {
            self.close_terminal_without_activating_draft(terminal_id, window, cx);
        }
        true
    }
}

#[cfg(test)]
#[path = "feather_session_tab/tests.rs"]
mod tests;
