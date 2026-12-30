//! Feather: writes down whether the user opened a project or only an agent session did, and leaves
//! the latter out of the recent projects.

use anyhow::Result;
use db::{
    feather_project_origins::{ProjectOrigin, is_place_of_agent_worktrees, project_origin},
    query,
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use fs::Fs;

use crate::{RecentWorkspace, SerializedWorkspaceLocation, WorkspaceDb, WorkspaceId};

pub(crate) struct ProjectOriginsDb(ThreadSafeConnection);

impl Domain for ProjectOriginsDb {
    const NAME: &str = stringify!(ProjectOriginsDb);

    // The id of a deleted row is given out again, so its origin has to go with it.
    const MIGRATIONS: &[&str] = &[sql!(
        CREATE TABLE feather_project_origins(
            workspace_id INTEGER PRIMARY KEY,
            opened_by_user INTEGER NOT NULL,
            FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
            ON DELETE CASCADE
            ON UPDATE CASCADE
        ) STRICT;
    )];
}

db::static_connection!(ProjectOriginsDb, [WorkspaceDb]);

impl ProjectOriginsDb {
    /// Before the project is saved for the first time. That save takes the signs of the user out of
    /// a row from before the table, so they are written down here.
    pub(crate) async fn opened_in_background(
        &self,
        workspace_id: WorkspaceId,
        is_new: bool,
    ) -> Result<()> {
        if is_new {
            self.opened_for_session(workspace_id).await
        } else if project_origin(self, workspace_id.into())? == ProjectOrigin::User {
            self.opened_by_user(workspace_id).await
        } else {
            Ok(())
        }
    }

    query! {
        async fn opened_for_session(workspace_id: WorkspaceId) -> Result<()> {
            INSERT OR IGNORE INTO feather_project_origins(workspace_id, opened_by_user)
            VALUES (?, 0)
        }
    }

    query! {
        pub(crate) async fn opened_by_user(workspace_id: WorkspaceId) -> Result<()> {
            INSERT OR REPLACE INTO feather_project_origins(workspace_id, opened_by_user)
            VALUES (?, 1)
        }
    }
}

impl WorkspaceDb {
    /// The raw history without the projects that only agent sessions opened.
    pub async fn projects_of_user_ungrouped(&self, fs: &dyn Fs) -> Result<Vec<RecentWorkspace>> {
        let mut projects = Vec::new();
        for workspace in self.recent_project_workspaces_ungrouped(fs).await? {
            if !self.is_only_for_sessions(&workspace, fs).await? {
                projects.push(workspace);
            }
        }
        Ok(projects)
    }

    async fn is_only_for_sessions(&self, workspace: &RecentWorkspace, fs: &dyn Fs) -> Result<bool> {
        if workspace.location != SerializedWorkspaceLocation::Local {
            return Ok(false);
        }
        match project_origin(self, workspace.workspace_id.into())? {
            ProjectOrigin::User => Ok(false),
            ProjectOrigin::AgentSession => Ok(true),
            ProjectOrigin::Unknown => {
                for folder in workspace.paths.paths() {
                    // The `.git` of a worktree is a file.
                    if is_place_of_agent_worktrees(folder) && fs.is_file(&folder.join(".git")).await
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use db::AppDatabase;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use util::path;

    use super::*;
    use crate::PathList;

    #[gpui::test]
    async fn test_worktrees_of_sessions_do_not_stand_for_their_repository(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/code"),
            json!({
                "app": {
                    ".git": {
                        "HEAD": "ref: refs/heads/main",
                        "worktrees": {
                            "fix": { "commondir": "../..", "HEAD": "ref: refs/heads/fix" }
                        }
                    },
                    ".claude": { "worktrees": { "fix": {
                        ".git": concat!("gitdir: ", path!("/code/app/.git/worktrees/fix"))
                    } } }
                },
                "elsewhere": {}
            }),
        )
        .await;
        let (workspaces, origins) = cx.update(|cx| {
            cx.set_global(AppDatabase::test_new());
            (WorkspaceDb::global(cx), ProjectOriginsDb::global(cx))
        });
        let repository = path!("/code/app");
        let worktree = path!("/code/app/.claude/worktrees/fix");
        let elsewhere = path!("/code/elsewhere");
        let mut ids = Vec::new();
        for (index, folder) in [repository, elsewhere, worktree].into_iter().enumerate() {
            let id = workspaces.next_id().await.unwrap();
            let paths = PathList::new(&[Path::new(folder)]).serialize();
            workspaces
                .write(move |connection| {
                    connection.exec_bound::<(String, String, String, WorkspaceId)>(
                        "UPDATE workspaces SET paths = ?, paths_order = ?, timestamp = ?
                         WHERE workspace_id = ?",
                    )?((
                        paths.paths,
                        paths.order,
                        format!("2026-12-26 10:0{index}:00"),
                        id,
                    ))
                })
                .await
                .unwrap();
            ids.push(id);
        }
        let recent = async || {
            workspaces
                .recent_project_workspaces(fs.as_ref())
                .await
                .unwrap()
                .into_iter()
                .map(|workspace| workspace.paths.paths()[0].to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };

        // Rows from before the table was there.
        assert_eq!(recent().await, [elsewhere, repository]);

        origins.opened_for_session(ids[1]).await.unwrap();
        assert_eq!(recent().await, [repository]);

        // What the user opened stays so when a session works in it later.
        origins.opened_by_user(ids[1]).await.unwrap();
        origins.opened_for_session(ids[1]).await.unwrap();
        assert_eq!(recent().await, [elsewhere, repository]);

        origins.opened_by_user(ids[2]).await.unwrap();
        assert_eq!(recent().await, [worktree, elsewhere]);

        // The next project can get the id of a deleted one.
        workspaces.delete_workspace_by_id(ids[2]).await.unwrap();
        let origin = project_origin(&workspaces, ids[2].into()).unwrap();
        assert_eq!(origin, ProjectOrigin::Unknown);
    }
}
