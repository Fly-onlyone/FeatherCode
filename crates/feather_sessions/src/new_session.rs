//! Starts a session at once, in the project folder, and draws the button for it.

use agent_ui::{Agent, AgentPanel, SessionConversation};
use anyhow::{Context as _, Result};
use db::kvp::KeyValueStore;
use gpui::{
    Anchor, AnyElement, App, Entity, Global, SharedString, Task, TaskExt as _, WeakEntity, Window,
};
use project::Project;
use settings::Settings as _;
use ui::{
    ButtonLike, ContextMenu, ContextMenuEntry, Metrics, PopoverMenu, SplitButton, SplitButtonStyle,
    Tooltip, prelude::*,
};
use util::ResultExt as _;
use workspace::Workspace;
use zed_actions::feather_sessions::{NewSession, NewSessionInWorktree};

use crate::{
    SessionSettings,
    new_session_modal::{agents_of, open_dialog},
    presets::{Start, StartChoice},
    session::{ConversationStart, SessionAgent, show_message, start_conversation},
    session_changes::remember_start,
};

const LAST_CHOICE_KEY: &str = "feather_last_session_start";
/// `OpenSettingsAt` path of the page with the agents.
const AGENTS_SETTINGS_PATH: &str = "agent_servers";

/// What was started last, in any window. `None` before the first session.
struct LastChoice(Option<StartChoice>);

impl Global for LastChoice {}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|_, _: &NewSession, window, cx| {
        let workspace = cx.entity();
        // The start updates the workspace.
        window.defer(cx, move |window, cx| start_last(workspace, window, cx));
    });
}

/// Starts a session with the preset of this name, or with what was started last. No workspace of
/// the window may be updating. The caller shows the error.
pub fn start_session_now(
    workspace: Entity<Workspace>,
    preset: Option<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<SessionConversation>> {
    let project = workspace.read(cx).project().clone();
    let choice = match preset {
        Some(preset) => StartChoice::Preset(preset.to_string()),
        None => choice_for_next_start(&workspace, cx).0,
    };
    let session = choice
        .resolve(&project, cx)
        .and_then(|start| start_session_with(&workspace, choice, start, window, cx));
    Task::ready(session)
}

fn start_session_with(
    workspace: &Entity<Workspace>,
    choice: StartChoice,
    start: Start,
    window: &mut Window,
    cx: &mut App,
) -> Result<SessionConversation> {
    let session = start_conversation(
        workspace,
        ConversationStart {
            agent: start.agent,
            options: start.options,
            title: None,
            text: start.text,
            sends_text: false,
            is_from_outside: false,
        },
        None,
        window,
        cx,
    )?;
    let project = workspace.read(cx).project().clone();
    remember_start(session, &project, cx);
    remember_choice(choice, cx);
    Ok(session)
}

fn start_last(workspace: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let session = start_session_now(workspace, None, window, cx);
    show_failure(session, window, cx);
}

fn start_choice(
    workspace: &WeakEntity<Workspace>,
    choice: StartChoice,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    let project = workspace.read(cx).project().clone();
    let session = choice
        .resolve(&project, cx)
        .and_then(|start| start_session_with(&workspace, choice, start, window, cx));
    show_failure(Task::ready(session), window, cx);
}

fn show_failure(session: Task<Result<SessionConversation>>, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let Err(error) = session.await else {
                return Ok(());
            };
            cx.update(|window, cx| {
                show_message(
                    format!("The session did not start. {error:#}"),
                    true,
                    window,
                    cx,
                );
            })
        })
        .detach_and_log_err(cx);
}

pub fn last_choice(cx: &mut App) -> Option<StartChoice> {
    if let Some(last) = cx.try_global::<LastChoice>() {
        return last.0.clone();
    }
    let saved = KeyValueStore::global(cx)
        .read_kvp(LAST_CHOICE_KEY)
        .log_err()
        .flatten()
        .and_then(|choice| serde_json::from_str(&choice).log_err());
    cx.set_global(LastChoice(saved.clone()));
    saved
}

/// The next session starts with the same.
pub fn remember_choice(choice: StartChoice, cx: &mut App) {
    if last_choice(cx).as_ref() == Some(&choice) {
        return;
    }
    let store = KeyValueStore::global(cx);
    let value = serde_json::to_string(&choice).context("saving what was started last");
    cx.background_spawn(async move { store.write_kvp(LAST_CHOICE_KEY.to_string(), value?).await })
        .detach_and_log_err(cx);
    cx.set_global(LastChoice(Some(choice)));
    // The buttons of all windows show the icon of the agent.
    cx.refresh_windows();
}

/// What was started last, when it can still start here. A preset can be gone and an agent can be
/// uninstalled, and then the agent of the panel takes its place.
fn choice_for_next_start(workspace: &Entity<Workspace>, cx: &mut App) -> (StartChoice, Start) {
    let project = workspace.read(cx).project().clone();
    let current = workspace
        .read(cx)
        .panel::<AgentPanel>(cx)
        .map(|panel| panel.read(cx).selected_agent(cx))
        .map(|agent| StartChoice::for_agent(&SessionAgent::Agent(agent)));
    [last_choice(cx), current]
        .into_iter()
        .flatten()
        .find_map(|choice| {
            let start = choice.resolve(&project, cx).ok()?;
            Some((choice, start))
        })
        .unwrap_or_else(|| {
            let agent = SessionAgent::Agent(Agent::NativeAgent);
            let start = Start {
                agent: agent.clone(),
                options: Default::default(),
                text: None,
                preset: None,
            };
            (StartChoice::for_agent(&agent), start)
        })
}

/// The picture of an agent, or an image file that the agent brings.
#[derive(Clone)]
enum AgentIcon {
    Named(IconName),
    Svg(SharedString),
}

impl AgentIcon {
    fn of(agent: &SessionAgent, project: &Entity<Project>, cx: &App) -> Self {
        match agent {
            SessionAgent::Terminal => Self::Named(IconName::Terminal),
            SessionAgent::AgentInTerminal(agent) => Self::Named(agent.icon),
            SessionAgent::Agent(agent) if agent.is_native() => Self::Named(IconName::ZedAgent),
            SessionAgent::Agent(agent) => project
                .read(cx)
                .agent_server_store()
                .read(cx)
                .agent_icon(&agent.id())
                .map_or(Self::Named(IconName::Sparkle), Self::Svg),
        }
    }

    fn icon(&self) -> Icon {
        match self {
            Self::Named(name) => Icon::new(*name),
            Self::Svg(path) => Icon::from_external_svg(path.clone()),
        }
    }

    fn entry(&self, label: impl Into<SharedString>) -> ContextMenuEntry {
        let entry = ContextMenuEntry::new(label).icon_color(Color::Muted);
        match self {
            Self::Named(name) => entry.icon(*name),
            Self::Svg(path) => entry.custom_icon_svg(path.clone()),
        }
    }
}

fn name_of(start: &Start, project: &Entity<Project>, cx: &App) -> SharedString {
    if let Some(preset) = &start.preset {
        return preset.clone();
    }
    match &start.agent {
        SessionAgent::Terminal => "Terminal".into(),
        SessionAgent::AgentInTerminal(agent) => agent.name_in_terminal().into(),
        SessionAgent::Agent(agent) => project
            .read(cx)
            .agent_server_store()
            .read(cx)
            .agent_display_name(&agent.id())
            .unwrap_or_else(|| agent.label()),
    }
}

/// The button that starts a session, with a menu of the agents and the presets. Empty while the
/// AI features are off.
pub fn new_session_button(
    workspace: WeakEntity<Workspace>,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(entity) = workspace
        .upgrade()
        .filter(|workspace| workspace.read(cx).panel::<AgentPanel>(cx).is_some())
    else {
        return gpui::Empty.into_any_element();
    };
    let project = entity.read(cx).project().clone();
    let (_, next) = choice_for_next_start(&entity, cx);
    let metrics = Metrics::get(cx);
    let tooltip = format!("New Session with {}", name_of(&next, &project, cx));
    let icon = AgentIcon::of(&next.agent, &project, cx)
        .icon()
        .size(IconSize::Medium);
    let button = ButtonLike::new("new-session")
        .height(metrics.toolbar_button.rems().into())
        .aria_label(tooltip.clone())
        .tab_index(0_isize)
        .child(
            h_flex()
                .gap_1p5()
                .child(icon)
                .child(Label::new("New Session").size(metrics.bar_label_size())),
        )
        .tooltip(move |_, cx| Tooltip::for_action(tooltip.clone(), &NewSession, cx))
        .on_click({
            let workspace = workspace.clone();
            move |_, window, cx| {
                if let Some(workspace) = workspace.upgrade() {
                    start_last(workspace, window, cx);
                }
            }
        });
    let menu = PopoverMenu::new("new-session-menu")
        .trigger_with_tooltip(
            IconButton::new("new-session-choices", IconName::ChevronDown)
                .icon_size(IconSize::XSmall)
                .icon_color(Color::Muted)
                .tab_index(0_isize)
                .aria_label("Agents and Presets"),
            Tooltip::text("Agents and Presets"),
        )
        .anchor(Anchor::TopRight)
        .menu(move |window, cx| build_menu(&workspace, window, cx));
    SplitButton::new(button, menu.into_any_element())
        .style(SplitButtonStyle::Transparent)
        .into_any_element()
}

fn build_menu(
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<ContextMenu>> {
    let entity = workspace.upgrade()?;
    let panel = entity.read(cx).panel::<AgentPanel>(cx)?;
    let menu = ContextMenu::build_persistent(window, cx, {
        let workspace = workspace.clone();
        move |menu, _, cx| fill_menu(menu.keep_open_on_confirm(false), &workspace, cx)
    });
    // An agent can have been installed since the last look.
    let known = panel.read(cx).terminal_agents().to_vec();
    let search = panel.update(cx, |panel, cx| panel.look_for_terminal_agents(cx));
    let open_menu = menu.downgrade();
    window
        .spawn(cx, async move |cx| {
            if search.await != known {
                // The user can have closed the menu.
                open_menu
                    .update_in(cx, |menu, window, cx| menu.rebuild(window, cx))
                    .ok();
            }
        })
        .detach();
    Some(menu)
}

fn fill_menu(mut menu: ContextMenu, workspace: &WeakEntity<Workspace>, cx: &App) -> ContextMenu {
    let Some(entity) = workspace.upgrade() else {
        return menu;
    };
    let project = entity.read(cx).project().clone();
    let start_entry = |entry: ContextMenuEntry, choice: StartChoice| {
        let workspace = workspace.clone();
        entry.handler(move |window, cx| {
            start_choice(&workspace, choice.clone(), window, cx);
        })
    };

    menu = menu.header("Agents");
    for (agent, name) in agents_of(entity.read(cx), cx) {
        let entry = AgentIcon::of(&agent, &project, cx).entry(name);
        menu = menu.item(start_entry(entry, StartChoice::for_agent(&agent)));
    }
    let presets = &SessionSettings::get_global(cx).presets;
    if !presets.is_empty() {
        menu = menu.separator().header("Presets");
    }
    for preset in presets {
        // A preset that does not work says why when it is chosen.
        let icon = Start::from_preset(preset, &project, cx)
            .map_or(AgentIcon::Named(IconName::Warning), |start| {
                AgentIcon::of(&start.agent, &project, cx)
            });
        menu = menu.item(start_entry(
            icon.entry(preset.name.clone()),
            StartChoice::Preset(preset.name.clone()),
        ));
    }

    let workspace = workspace.clone();
    menu.separator()
        .item(
            ContextMenuEntry::new("In a New Worktree…")
                .icon(IconName::GitBranch)
                .icon_color(Color::Muted)
                .action(Box::new(NewSessionInWorktree))
                .handler(move |window, cx| {
                    workspace
                        .update(cx, |workspace, cx| open_dialog(workspace, window, cx))
                        .log_err();
                }),
        )
        .item(
            ContextMenuEntry::new("Manage Agents…")
                .icon(IconName::Settings)
                .icon_color(Color::Muted)
                .handler(|window, cx| {
                    window.dispatch_action(
                        Box::new(zed_actions::OpenSettingsAt {
                            path: AGENTS_SETTINGS_PATH.to_string(),
                            target: None,
                        }),
                        cx,
                    );
                }),
        )
}
