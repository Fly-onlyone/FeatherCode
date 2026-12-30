//! The socket that the relays connect to, and the tokens that open it.

use crate::ToolSession;
use anyhow::{Result, bail};
use gpui::{App, Task};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) fn init(_cx: &mut App) {}

/// The access of one terminal. Dropping it ends the access and deletes the file.
pub struct Registration {
    config_path: PathBuf,
}

impl Registration {
    /// The file for `claude --mcp-config`.
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }
}

/// Lets the agent of a terminal use the tools. `file_id` names the files of this start.
pub fn register(_session: ToolSession, _file_id: Uuid, _cx: &mut App) -> Task<Result<Registration>> {
    Task::ready((|| bail!("not there yet"))())
}
