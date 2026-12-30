//! Finds the project that answers for a file. The file decides, not the window in front.

use crate::ToolSession;
use anyhow::{Result, bail};
use gpui::{AsyncApp, Entity};
use project::{Project, ProjectPath};
use std::path::PathBuf;

/// A path in a project that is open or loaded for the tools.
#[derive(Clone)]
pub(crate) struct Place {
    pub project: Entity<Project>,
    pub path: ProjectPath,
    /// As it is on the disk, without links.
    pub abs_path: PathBuf,
}

/// Fails with a sentence for the agent: the path is relative, lies outside the session's project,
/// or the user has not trusted the project.
pub(crate) async fn place_of(
    _session: &ToolSession,
    _path: &str,
    _cx: &mut AsyncApp,
) -> Result<Place> {
    bail!("not there yet")
}
