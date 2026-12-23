//! What agents that run in a terminal need from the terminals of a project.

use crate::Project;
use anyhow::Result;
use collections::HashMap;
use gpui::{AppContext as _, Context, Entity, Task};
use std::{path::PathBuf, sync::Arc};
use task::Shell;
use terminal::Terminal;
use util::get_system_shell;

impl Project {
    /// A terminal like that of `create_terminal_shell`, with more variables.
    pub fn create_terminal_shell_with_variables(
        &mut self,
        folder: Option<PathBuf>,
        variables: HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<Terminal>>> {
        self.create_terminal_shell_internal(folder, false, variables, None, cx)
    }

    /// A terminal with another shell than the one of the settings. Only for projects on this
    /// computer.
    pub fn create_terminal_with_shell(
        &mut self,
        folder: Option<PathBuf>,
        shell: Shell,
        variables: HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<Terminal>>> {
        self.create_terminal_shell_internal(folder, false, variables, Some(shell), cx)
    }

    /// The variables that a terminal in this folder gets on top of those of Feather. Only for
    /// projects on this computer.
    pub fn local_terminal_environment(
        &mut self,
        folder: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Task<HashMap<String, String>> {
        let settings = self.terminal_settings(&folder, cx).env.clone();
        let environment = folder.map(|folder| {
            self.environment.update(cx, |environment, cx| {
                environment.local_directory_environment(
                    &Shell::Program(get_system_shell()),
                    Arc::from(folder),
                    cx,
                )
            })
        });
        cx.background_spawn(async move {
            let mut variables = match environment {
                Some(environment) => environment.await.unwrap_or_default(),
                None => HashMap::default(),
            };
            variables.extend(settings);
            variables
        })
    }
}
