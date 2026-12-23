//! Feather: an agent session as a tab of the editor area. The panel of the session's project owns
//! the session, and a tab only shows it. The project can be another one than that of the window.

use super::*;
use gpui::AnyView;
use remote::RemoteConnectionOptions;
use workspace::{OpenMode, item::Item};

/// The project that a session belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProject {
    pub folders: PathList,
    pub remote: Option<RemoteConnectionOptions>,
}

/// Draws the line at the top of a session's tab. Set by the crate that knows how to review and
/// bring back the changes of a session.
pub struct SessionTabHeader(pub fn(Entity<AgentSessionTab>, &mut Window, &mut App) -> AnyView);

impl gpui::Global for SessionTabHeader {}

pub struct AgentSessionTab {
    session: SessionConversation,
    owner: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
}

impl AgentSessionTab {
    pub fn session(&self) -> SessionConversation {
        self.session
    }

    /// The workspace of the session's project, while it is loaded.
    pub fn owner(&self) -> Option<Entity<Workspace>> {
        self.owner.upgrade()
    }
}

impl EventEmitter<ItemEvent> for AgentSessionTab {}

impl Focusable for AgentSessionTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AgentSessionTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().track_focus(&self.focus_handle)
    }
}

impl Item for AgentSessionTab {
    type Event = ItemEvent;

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "Agent Session".into()
    }

    fn to_item_events(event: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event);
    }
}

/// Shows a session, whatever project it belongs to, and loads the project when it is not open.
/// Until sessions have tabs, the window shows the project with its panel, and the tab that comes
/// back is in no pane.
pub fn open_session(
    session: SessionConversation,
    project: SessionProject,
    focus: bool,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Entity<AgentSessionTab>>> {
    let loading = load_project(project, window, cx);
    window.spawn(cx, async move |cx| {
        let workspace = loading.await?;
        cx.update(|window, cx| -> Result<Entity<AgentSessionTab>> {
            if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
                multi_workspace.update(cx, |multi_workspace, cx| {
                    multi_workspace.activate(workspace.clone(), None, window, cx);
                });
            }
            let panel = workspace.update(cx, |workspace, cx| {
                if focus {
                    return workspace.focus_panel::<AgentPanel>(window, cx);
                }
                workspace.open_panel::<AgentPanel>(window, cx);
                workspace.panel::<AgentPanel>(cx)
            });
            let panel = panel.context(
                "The agent panel is turned off. Turn on AI features in the settings first.",
            )?;
            let is_shown = panel.update(cx, |panel, cx| panel.show_session(session, window, cx));
            anyhow::ensure!(is_shown, "This session is no longer there.");
            Ok(cx.new(|cx| AgentSessionTab {
                session,
                owner: workspace.downgrade(),
                focus_handle: cx.focus_handle(),
            }))
        })?
    })
}

/// The workspace of a project in this window, with its panels. Until projects load in the
/// background, a project that is not open yet opens as if the user had chosen it.
pub fn load_project(
    project: SessionProject,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Entity<Workspace>>> {
    let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() else {
        return Task::ready(Err(anyhow!("This window cannot open a project.")));
    };
    let SessionProject { folders, remote } = project;
    let opening = multi_workspace.update(cx, |multi_workspace, cx| {
        if let Some(workspace) = multi_workspace.workspace_for_paths(&folders, remote.as_ref(), cx)
        {
            return Task::ready(Ok(workspace));
        }
        if remote.is_some() {
            return Task::ready(Err(anyhow!(
                "This session is on another computer. Open its project first."
            )));
        }
        multi_workspace.find_or_create_local_workspace(
            folders,
            None,
            None,
            OpenMode::Activate,
            None,
            window,
            cx,
        )
    });
    window.spawn(cx, async move |cx| {
        let workspace = opening.await?;
        let panels = workspace.update(cx, |workspace, _| workspace.take_panels_task());
        if let Some(panels) = panels {
            panels.await.log_err();
        }
        Ok(workspace)
    })
}

impl AgentPanel {
    /// Whether the user can see the session right now, so that nothing has to tell them about it.
    pub fn is_session_shown(
        &self,
        session: SessionConversation,
        window: &Window,
        cx: &App,
    ) -> bool {
        match session {
            SessionConversation::Terminal(terminal_id) => {
                self.active_terminal_visible(terminal_id, window, cx)
            }
            SessionConversation::Thread(thread_id) => {
                let is_in_panel = self
                    .visible_conversation_view()
                    .is_some_and(|view| view.read(cx).thread_id == thread_id);
                let is_displayed =
                    window
                        .root::<MultiWorkspace>()
                        .flatten()
                        .is_none_or(|multi_workspace| {
                            self.workspace == multi_workspace.read(cx).workspace().downgrade()
                        });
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
}
