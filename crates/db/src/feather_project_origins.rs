//! Who opened a project. An agent session loads the folder that it works in as a project behind the
//! window, which gives that folder a row in `workspaces` like any other. The lists of recent
//! projects, in the IDE and in the tray program, leave out what the user never opened. The
//! `workspace` crate writes the table.

use std::path::Path;

use anyhow::Result;
use sqlez::connection::Connection;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectOrigin {
    User,
    /// Only agent sessions worked in it.
    AgentSession,
    /// The row is from a version that did not write down who opened a project, and nothing in it
    /// comes from a user.
    Unknown,
}

/// Only reads, so that the tray program can ask a database that an older version left behind.
pub fn project_origin(connection: &Connection, workspace_id: i64) -> Result<ProjectOrigin> {
    let opened_by_user = if has_table(connection, "feather_project_origins")? {
        connection.select_row_bound::<i64, bool>(
            "SELECT opened_by_user FROM feather_project_origins WHERE workspace_id = ?",
        )?(workspace_id)?
    } else {
        None
    };
    // A project behind the window belongs to no session of the app. One that has one was opened by
    // the user, also when Feather 1.0.1 opened it, which does not write to the table.
    let belongs_to_session = connection.select_row_bound::<i64, i64>(
        "SELECT 1 FROM workspaces WHERE workspace_id = ? AND session_id IS NOT NULL",
    )?(workspace_id)?
    .is_some();
    if opened_by_user == Some(true) || belongs_to_session {
        return Ok(ProjectOrigin::User);
    }
    if opened_by_user == Some(false) {
        return Ok(ProjectOrigin::AgentSession);
    }
    // It opens its files in the project on the screen.
    for (table, query) in [
        (
            "items",
            "SELECT 1 FROM items WHERE workspace_id = ? LIMIT 1",
        ),
        (
            "recent_navigation_history",
            "SELECT 1 FROM recent_navigation_history WHERE workspace_id = ? LIMIT 1",
        ),
    ] {
        if has_table(connection, table)?
            && connection.select_row_bound::<i64, i64>(query)?(workspace_id)?.is_some()
        {
            return Ok(ProjectOrigin::User);
        }
    }
    Ok(ProjectOrigin::Unknown)
}

fn has_table(connection: &Connection, name: &str) -> Result<bool> {
    let table = connection.select_row_bound::<&str, i64>(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
    )?(name)?;
    Ok(table.is_some())
}

/// Whether a folder is where agents get their worktrees: `..\worktrees\<project>\` for the sessions
/// of Feather, `.claude\worktrees\` for Claude Code. It decides about a project of unknown origin,
/// together with whether the folder is a worktree at all.
pub fn is_place_of_agent_worktrees(folder: &Path) -> bool {
    folder.ancestors().skip(1).any(|ancestor| {
        ancestor
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("worktrees"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_places_of_agent_worktrees() {
        for (folder, expected) in [
            ("/code/app/.claude/worktrees/fix", true),
            ("/code/worktrees/app/fix/app", true),
            ("/code/Worktrees/app", true),
            ("/code/gpui-mui-feather", false),
            ("/code/worktrees", false),
            ("/code/my-worktrees/app", false),
        ] {
            assert_eq!(
                is_place_of_agent_worktrees(Path::new(folder)),
                expected,
                "{folder}"
            );
        }
    }
}
