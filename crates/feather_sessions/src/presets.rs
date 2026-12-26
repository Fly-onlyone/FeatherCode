//! What a new session starts with: an agent, or a preset of `agent.session_presets`. An agent in the
//! chat gets the choices of a preset once it is connected, one in a terminal gets them as arguments.

use std::rc::Rc;

use acp_thread::{
    AcpThread, AgentModelList, AgentModelSelector, AgentSessionConfigOptions, AgentSessionModes,
};
use agent_client_protocol::v2::schema as acp;
use agent_settings::{AgentProfileId, AgentSettings};
use agent_ui::{Agent, AgentPanel, ConversationView, SessionConversation};
use anyhow::{Context as _, Result, anyhow, ensure};
use feather_terminal_agents::{TerminalAgent, TerminalAgentOptions};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, AsyncWindowContext, ClipboardItem, Entity, SharedString, WeakEntity, Window};
use notifications::status_toast::StatusToast;
use project::{AgentId, Project};
use serde::{Deserialize, Serialize};
use settings::{AgentSessionPresetContent, Settings as _};
use ui::prelude::*;
use util::ResultExt as _;

use crate::{
    SessionSettings,
    session::{SessionAgent, show_message},
    session_changes::shown_workspace,
};

/// The name of the built-in agent in presets. Its id has another name for reasons of history.
const BUILT_IN_AGENT: &str = "Feather Agent";

/// What the user can start from a menu. Saved as what was started last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartChoice {
    /// An agent in the chat, by the name that presets use.
    Agent(String),
    Terminal,
    AgentInTerminal(String),
    Preset(String),
}

impl StartChoice {
    pub fn for_agent(agent: &SessionAgent) -> Self {
        match agent {
            SessionAgent::Terminal => Self::Terminal,
            SessionAgent::Agent(agent) => Self::Agent(agent_key(agent)),
            SessionAgent::AgentInTerminal(agent) => Self::AgentInTerminal(agent.id.to_string()),
        }
    }

    /// Finds the agent. The error is a sentence for the user.
    pub fn resolve(&self, project: &Entity<Project>, cx: &App) -> Result<Start> {
        let plain = |agent| Start {
            agent,
            options: TerminalAgentOptions::default(),
            text: None,
            preset: None,
        };
        match self {
            Self::Agent(name) => Ok(plain(chat_agent(name, project, cx)?)),
            Self::Terminal => Ok(plain(SessionAgent::Terminal)),
            Self::AgentInTerminal(id) => Ok(plain(terminal_agent(id)?)),
            Self::Preset(name) => {
                let presets = &SessionSettings::get_global(cx).presets;
                let preset = presets
                    .iter()
                    .find(|preset| preset.name == *name)
                    .with_context(|| format!("There is no preset with the name “{name}”."))?;
                Start::from_preset(preset, project, cx)
            }
        }
    }
}

/// What starts, and how.
#[derive(Clone, Debug, PartialEq)]
pub struct Start {
    pub agent: SessionAgent,
    pub options: TerminalAgentOptions,
    /// Goes into the input and is not sent.
    pub text: Option<String>,
    /// The preset that this comes from.
    pub preset: Option<SharedString>,
}

impl Start {
    pub fn from_preset(
        preset: &AgentSessionPresetContent,
        project: &Entity<Project>,
        cx: &App,
    ) -> Result<Self> {
        let agent = if preset.in_terminal.unwrap_or_default() {
            terminal_agent(&preset.agent)
        } else {
            chat_agent(&preset.agent, project, cx)
        }
        .with_context(|| format!("The preset “{}” does not work", preset.name))?;
        let chosen = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        Ok(Self {
            agent,
            options: TerminalAgentOptions {
                model: chosen(&preset.model),
                effort: chosen(&preset.effort),
                mode: chosen(&preset.mode),
                ..TerminalAgentOptions::default()
            },
            text: preset.text.clone().filter(|text| !text.trim().is_empty()),
            preset: Some(preset.name.clone().into()),
        })
    }
}

/// The preset that starts what a dialog shows. `None` for the plain terminal, which has no agent.
pub fn preset_for(
    name: String,
    agent: &SessionAgent,
    options: &TerminalAgentOptions,
    text: String,
) -> Option<AgentSessionPresetContent> {
    let (agent, in_terminal) = match agent {
        SessionAgent::Terminal => return None,
        SessionAgent::Agent(agent) => (agent_key(agent), None),
        SessionAgent::AgentInTerminal(agent) => (agent.id.to_string(), Some(true)),
    };
    Some(AgentSessionPresetContent {
        name,
        agent,
        in_terminal,
        model: options.model.clone(),
        effort: options.effort.clone(),
        mode: options.mode.clone(),
        text: (!text.trim().is_empty()).then_some(text),
    })
}

fn agent_key(agent: &Agent) -> String {
    if agent.is_native() {
        BUILT_IN_AGENT.to_string()
    } else {
        agent.id().0.to_string()
    }
}

fn terminal_agent(id: &str) -> Result<SessionAgent> {
    TerminalAgent::by_id(id)
        .map(SessionAgent::AgentInTerminal)
        .with_context(|| {
            let known = TerminalAgent::all()
                .iter()
                .map(|agent| agent.id)
                .collect::<Vec<_>>();
            format!(
                "Feather does not know the agent “{id}” in a terminal. It knows {}.",
                known.join(", ")
            )
        })
}

fn chat_agent(name: &str, project: &Entity<Project>, cx: &App) -> Result<SessionAgent> {
    let agent = Agent::from(AgentId(name.to_string().into()));
    if name.eq_ignore_ascii_case(BUILT_IN_AGENT) || agent.is_native() {
        return Ok(SessionAgent::Agent(Agent::NativeAgent));
    }
    #[cfg(test)]
    if agent == Agent::Stub {
        return Ok(SessionAgent::Agent(agent));
    }
    let store = project.read(cx).agent_server_store().read(cx);
    ensure!(
        store.external_agents().any(|id| id.0.as_ref() == name),
        "The agent “{name}” is not installed. Add it under Manage Agents."
    );
    Ok(SessionAgent::Agent(agent))
}

/// What happens to a chat as soon as its agent is connected.
pub struct Preparation {
    pub options: TerminalAgentOptions,
    pub text: Option<String>,
    /// Whether the text is the task, which the agent begins with, or waits in the input.
    pub sends_text: bool,
}

/// Applies the choices of a preset to a chat, and then hands the text over. Works on while the user
/// signs in to the agent.
pub fn prepare_chat(
    panel: WeakEntity<AgentPanel>,
    conversation: SessionConversation,
    view: WeakEntity<ConversationView>,
    preparation: Preparation,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            let Preparation {
                options,
                text,
                sends_text,
            } = preparation;
            let thread = match wait_for_thread(&view, cx).await {
                Ok(Some(thread)) => thread,
                // The user closed the session.
                Ok(None) => return,
                Err(error) => {
                    // The chat shows why the agent did not start. The task would be gone.
                    if let Some(text) = text {
                        cx.update(|window, cx| give_text_back(&error, text, window, cx))
                            .log_err();
                    }
                    return;
                }
            };
            let refused = apply_options(&view, &thread, &options, cx).await;
            if !refused.is_empty() {
                let message = refused_message(&refused);
                cx.update(|window, cx| show_message(message, true, window, cx))
                    .log_err();
            }
            let Some(text) = text else {
                return;
            };
            let delivered = if sends_text {
                send(&panel, conversation, text.clone(), cx).await
            } else {
                insert(&view, &text, cx)
            };
            if let Err(error) = delivered {
                cx.update(|window, cx| give_text_back(&error, text, window, cx))
                    .log_err();
            }
        })
        .detach();
}

async fn send(
    panel: &WeakEntity<AgentPanel>,
    conversation: SessionConversation,
    text: String,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    panel
        .update_in(cx, |panel, window, cx| {
            panel.send_to_conversation(Some(conversation), text, window, cx)
        })?
        .await?;
    Ok(())
}

fn insert(
    view: &WeakEntity<ConversationView>,
    text: &str,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    view.update_in(cx, |view, window, cx| {
        let thread_view = view.root_thread_view().context("The chat was closed.")?;
        let editor = thread_view.read(cx).message_editor.clone();
        editor.update(cx, |editor, cx| editor.insert_text(text, window, cx));
        Ok(())
    })?
}

fn give_text_back(error: &anyhow::Error, text: String, window: &mut Window, cx: &mut App) {
    let Some(workspace) = shown_workspace(window, cx) else {
        return;
    };
    let message = format!("The text did not reach the agent. {error:#}");
    let toast = StatusToast::new(message, cx, |toast, _| {
        toast
            .icon(
                Icon::new(IconName::Close)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .auto_dismiss(false)
            .dismiss_button(true)
            .action("Copy Text", move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            })
    });
    workspace.update(cx, |workspace, cx| workspace.toggle_status_toast(toast, cx));
}

/// `None` when the chat was closed before its agent was there.
async fn wait_for_thread(
    view: &WeakEntity<ConversationView>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Entity<AcpThread>>> {
    let (changed, mut changes) = mpsc::unbounded();
    let _subscription = {
        let Some(view) = view.upgrade() else {
            return Ok(None);
        };
        cx.update(|_, cx| {
            cx.observe(&view, move |_, _| {
                // The receiver is gone once the thread is there.
                changed.unbounded_send(()).ok();
            })
        })?
    };
    loop {
        let state = view.read_with(cx, |view, cx| {
            let thread = view
                .root_thread_view()
                .map(|thread_view| thread_view.read(cx).thread.clone());
            let has_failed = !view.is_loading() && view.as_connected().is_none();
            (thread, has_failed)
        });
        match state {
            Err(_) => return Ok(None),
            Ok((Some(thread), _)) => return Ok(Some(thread)),
            Ok((None, true)) => return Err(anyhow!("The agent did not start.")),
            Ok((None, false)) => {}
        }
        if changes.next().await.is_none() {
            return Ok(None);
        }
    }
}

/// A choice that the agent did not take.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused {
    kind: &'static str,
    value: String,
    /// `None` when the agent does not offer the value.
    reason: Option<String>,
}

pub fn refused_message(refused: &[Refused]) -> String {
    let mut sentences = refused
        .iter()
        .map(|refused| match &refused.reason {
            None => format!(
                "The agent does not offer the {} “{}”.",
                refused.kind, refused.value
            ),
            Some(reason) => format!(
                "The agent did not take the {} “{}”: {}.",
                refused.kind,
                refused.value,
                reason.trim_end_matches('.')
            ),
        })
        .collect::<Vec<_>>();
    sentences.push("The session started without it.".to_string());
    sentences.join(" ")
}

/// How a chat takes the choices. Agents offer them in different ways.
struct Controls {
    config: Option<Rc<dyn AgentSessionConfigOptions>>,
    modes: Option<Rc<dyn AgentSessionModes>>,
    models: Option<Rc<dyn AgentModelSelector>>,
}

/// The mode of the built-in agent brings a model of its own, and the efforts depend on the model,
/// so the order counts.
pub async fn apply_options(
    view: &WeakEntity<ConversationView>,
    thread: &Entity<AcpThread>,
    options: &TerminalAgentOptions,
    cx: &mut AsyncWindowContext,
) -> Vec<Refused> {
    let mut refused = Vec::new();
    if *options == TerminalAgentOptions::default() {
        return refused;
    }
    let controls = thread.read_with(cx, |thread, cx| {
        let connection = thread.connection();
        let session_id = thread.session_id();
        Controls {
            config: connection.session_config_options(session_id, cx),
            modes: connection.session_modes(session_id, cx),
            models: connection.model_selector(session_id),
        }
    });
    for (kind, wanted) in [
        ("mode", &options.mode),
        ("model", &options.model),
        ("effort", &options.effort),
    ] {
        let Some(wanted) = wanted else {
            continue;
        };
        let result = match (&controls.config, kind) {
            (Some(config), _) => set_config_option(config, kind, wanted, cx).await,
            (None, "mode") => set_mode(view, controls.modes.as_ref(), wanted, cx).await,
            (None, "model") => set_model(controls.models.as_ref(), wanted, cx).await,
            (None, _) => set_effort(view, wanted, cx),
        };
        let reason = match result {
            Ok(true) => continue,
            Ok(false) => None,
            Err(error) => Some(format!("{error:#}")),
        };
        refused.push(Refused {
            kind,
            value: wanted.clone(),
            reason,
        });
    }
    refused
}

/// The id that a value names. People also write the name they see in the menu.
fn find_value<Id: Clone>(offered: &[(Id, String, String)], wanted: &str) -> Option<Id> {
    let position = |matches: &dyn Fn(&str, &str) -> bool| {
        offered.iter().position(|(_, id, name)| matches(id, name))
    };
    position(&|id, _| id == wanted)
        .or_else(|| position(&|id, _| id.eq_ignore_ascii_case(wanted)))
        .or_else(|| position(&|_, name| name.eq_ignore_ascii_case(wanted)))
        .and_then(|position| offered.get(position))
        .map(|(id, ..)| id.clone())
}

fn select_values(
    options: &acp::SessionConfigSelectOptions,
) -> Vec<(acp::SessionConfigValueId, String, String)> {
    let values = match options {
        acp::SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect::<Vec<_>>(),
        acp::SessionConfigSelectOptions::Grouped(groups) => {
            groups.iter().flat_map(|group| &group.options).collect()
        }
        _ => Vec::new(),
    };
    values
        .into_iter()
        .map(|option| {
            (
                option.value.clone(),
                option.value.0.to_string(),
                option.name.clone(),
            )
        })
        .collect()
}

/// Returns false when the agent does not offer the value.
async fn set_config_option(
    config: &Rc<dyn AgentSessionConfigOptions>,
    kind: &str,
    wanted: &str,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let category = match kind {
        "mode" => acp::SessionConfigOptionCategory::Mode,
        "model" => acp::SessionConfigOptionCategory::Model,
        _ => acp::SessionConfigOptionCategory::ThoughtLevel,
    };
    let options = config.config_options();
    // An agent may leave out the category, which is only a hint.
    let option = options
        .iter()
        .find(|option| option.category.as_ref() == Some(&category))
        .or_else(|| {
            options
                .iter()
                .find(|option| option.config_id.0.eq_ignore_ascii_case(kind))
        });
    let Some(option) = option else {
        return Ok(false);
    };
    let acp::SessionConfigKind::Select(select) = &option.kind else {
        return Ok(false);
    };
    let Some(value) = find_value(&select_values(&select.options), wanted) else {
        return Ok(false);
    };
    if value == select.current_value {
        return Ok(true);
    }
    if config.is_read_only() {
        return Ok(false);
    }
    let config_id = option.config_id.clone();
    let changing = cx.update(|_, cx| {
        config.set_config_option(config_id, acp::SessionConfigOptionValue::id(value), cx)
    })?;
    changing.await?;
    Ok(true)
}

async fn set_mode(
    view: &WeakEntity<ConversationView>,
    modes: Option<&Rc<dyn AgentSessionModes>>,
    wanted: &str,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let Some(modes) = modes else {
        return set_profile(view, wanted, cx);
    };
    let offered = modes
        .all_modes()
        .into_iter()
        .map(|mode| {
            let id = mode.value.0.to_string();
            (mode.value, id, mode.name)
        })
        .collect::<Vec<_>>();
    let Some(mode) = find_value(&offered, wanted) else {
        return Ok(false);
    };
    if modes.current_mode() != mode {
        cx.update(|_, cx| modes.set_mode(mode, cx))?.await?;
    }
    Ok(true)
}

/// The modes of the built-in agent are its profiles.
fn set_profile(
    view: &WeakEntity<ConversationView>,
    wanted: &str,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    view.update(cx, |view, cx| {
        let Some(thread) = view.as_native_thread(cx) else {
            return false;
        };
        let offered = AgentSettings::get_global(cx)
            .profiles
            .iter()
            .map(|(id, profile)| {
                (
                    id.clone(),
                    id.as_str().to_string(),
                    profile.name.to_string(),
                )
            })
            .collect::<Vec<(AgentProfileId, _, _)>>();
        let Some(profile) = find_value(&offered, wanted) else {
            return false;
        };
        thread.update(cx, |thread, cx| {
            // Otherwise the choice becomes the default of all new threads.
            thread.mark_thread_only(cx);
            thread.set_profile(profile, cx);
        });
        true
    })
}

async fn set_model(
    models: Option<&Rc<dyn AgentModelSelector>>,
    wanted: &str,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let Some(models) = models else {
        return Ok(false);
    };
    let list = match cx.update(|_, cx| models.list_models(cx))?.await? {
        AgentModelList::Flat(models) => models,
        AgentModelList::Grouped(groups) => groups.into_values().flatten().collect(),
    };
    let offered = list
        .into_iter()
        .map(|model| {
            let id = model.id.as_str().to_string();
            (model.id, id, model.name.to_string())
        })
        .collect::<Vec<_>>();
    let Some(model) = find_value(&offered, wanted) else {
        return Ok(false);
    };
    cx.update(|_, cx| {
        models.mark_thread_only(cx);
        models.select_model(model, cx)
    })?
    .await?;
    Ok(true)
}

/// Only the built-in agent has an effort outside of its options.
fn set_effort(
    view: &WeakEntity<ConversationView>,
    wanted: &str,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    view.update(cx, |view, cx| {
        let Some(thread) = view.as_native_thread(cx) else {
            return false;
        };
        let offered = thread
            .read(cx)
            .model()
            .map(|model| model.supported_effort_levels())
            .unwrap_or_default()
            .into_iter()
            .map(|level| {
                let value = level.value.to_string();
                (level.value, value, level.name.to_string())
            })
            .collect::<Vec<_>>();
        let Some(effort) = find_value(&offered, wanted) else {
            return false;
        };
        thread.update(cx, |thread, cx| {
            thread.mark_thread_only(cx);
            thread.set_thinking_enabled(true, cx);
            thread.set_thinking_effort(Some(effort.to_string()), cx);
        });
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_value_is_found_by_its_id_and_by_its_name() {
        let offered = [
            ("opus-4", "Opus"),
            ("opus", "Opus (latest)"),
            ("plan", "Plan Mode"),
        ]
        .map(|(id, name)| (id, id.to_string(), name.to_string()));
        assert_eq!(find_value(&offered, "opus"), Some("opus"));
        assert_eq!(find_value(&offered, "OPUS-4"), Some("opus-4"));
        assert_eq!(find_value(&offered, "plan mode"), Some("plan"));
        assert_eq!(find_value(&offered, "sonnet"), None);
    }

    #[test]
    fn test_each_refused_choice_has_a_sentence() {
        let refused = [
            Refused {
                kind: "model",
                value: "sonnet".into(),
                reason: None,
            },
            Refused {
                kind: "mode",
                value: "plan".into(),
                reason: Some("Not signed in.".into()),
            },
        ];
        assert_eq!(
            refused_message(&refused),
            "The agent does not offer the model “sonnet”. The agent did not take the mode \
             “plan”: Not signed in. The session started without it."
        );
    }

    #[test]
    fn test_a_preset_keeps_what_the_dialog_shows() {
        let options = TerminalAgentOptions {
            mode: Some("plan".into()),
            ..TerminalAgentOptions::default()
        };
        let claude = TerminalAgent::by_id("claude").unwrap();
        let preset = preset_for(
            "Plan".into(),
            &SessionAgent::AgentInTerminal(claude),
            &options,
            " ".into(),
        );
        assert_eq!(
            preset,
            Some(AgentSessionPresetContent {
                name: "Plan".into(),
                agent: "claude".into(),
                in_terminal: Some(true),
                mode: Some("plan".into()),
                ..AgentSessionPresetContent::default()
            })
        );
        let native = SessionAgent::Agent(Agent::NativeAgent);
        assert_eq!(
            preset_for("A".into(), &native, &options, "Go".into()).map(|preset| (
                preset.agent,
                preset.in_terminal,
                preset.text
            )),
            Some(("Feather Agent".into(), None, Some("Go".into())))
        );
        assert_eq!(
            preset_for("A".into(), &SessionAgent::Terminal, &options, "Go".into()),
            None
        );
    }
}
