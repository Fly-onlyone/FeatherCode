//! The tools that Feather offers to a coding agent in one of its terminals, through MCP: the
//! problems of a file, formatting, renaming, symbols, run configurations, and keeping its session
//! when the window closes.
//!
//! The agent starts `feathercode --agent-tools`, a relay without logic, which passes everything on
//! to the running Feather through a socket. The token of a terminal says which session asks.

mod changes;
mod checks;
mod hosted_projects;
mod kept_files;
mod lookups;
mod open_files;
mod relay;
mod routing;
mod server;
#[cfg(test)]
mod test_support;
mod tools;

pub use relay::run_if_invoked;
pub use server::{Registration, register};

use anyhow::Result;
use chrono::{DateTime, Local};
use gpui::{App, Entity, Global, WeakEntity};
use project::Project;
use settings::{RegisterSetting, Settings};
use std::rc::Rc;

/// The name of the server, which is part of the name of each tool in Claude Code. It must not
/// change: the rules and permissions of users name it.
pub const SERVER_NAME: &str = "feather";

/// The tools that change no file, which an agent may call without asking its user.
pub const TOOLS_WITHOUT_QUESTION: [&str; 6] = [
    "get_file_problems",
    "search_symbol",
    "get_symbol_info",
    "get_run_configurations",
    "keep_session_running",
    "release_session",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub struct AgentToolsSettings {
    pub enabled: bool,
}

impl Settings for AgentToolsSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self {
            enabled: content
                .agent
                .as_ref()
                .and_then(|agent| agent.terminal_code_tools)
                .unwrap_or(true),
        }
    }
}

/// The session of one terminal, as its agent may use it.
#[derive(Clone)]
pub struct ToolSession {
    pub project: WeakEntity<Project>,
    pub keeper: Rc<dyn SessionKeeper>,
}

/// What the owner of a session does when its agent wants it to go on without the window.
pub trait SessionKeeper {
    /// Replaces what the agent asked for before. Fails when the session cannot go on.
    fn keep(&self, reason: String, until: DateTime<Local>, cx: &mut App) -> Result<()>;
    fn release(&self, cx: &mut App) -> Result<Released>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Released {
    pub was_kept: bool,
    /// The user keeps the session as well, which the agent cannot change.
    pub is_kept_by_user: bool,
}

/// Closing a window stops the language servers of its projects. Whoever closes them says here how
/// a tool gets them back.
#[derive(Clone, Copy)]
pub struct ClosedWindowServers {
    /// Starts the servers that ended with the window. `false` when they did not end with one, as
    /// when the user stopped them.
    pub wake: fn(&Entity<Project>, &mut App) -> bool,
    /// Stops them again, unless the window came back.
    pub sleep: fn(&Entity<Project>, &mut App),
}

impl Global for ClosedWindowServers {}

pub fn init(cx: &mut App) {
    server::init(cx);
}
