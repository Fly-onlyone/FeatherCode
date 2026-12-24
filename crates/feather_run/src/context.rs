//! Running what the user looks at: the code at the caret, the open file, or a file of the project
//! tree.

use anyhow::Context as _;
use editor::{Editor, RunnableAction, RunnableFiles};
use feather_idea::run_configuration::{RunConfiguration, RunConfigurationKind};
use gpui::{App, Context, Entity, Focusable as _, TaskExt as _, WeakEntity, Window};
use project::ProjectPath;
use ui::ContextMenu;
use util::ResultExt as _;
use workspace::Workspace;

use crate::{
    Mode, RunStore,
    dialog::RunConfigurationsDialog,
    launch::debug_adapter,
    runner::{configuration_of_runnable, run, show_notice},
    store::ConfigurationId,
};

const PROJECT_DIRECTORY: &str = "$PROJECT_DIR$";

pub(crate) fn init(cx: &mut App) {
    cx.set_global(RunnableFiles(|path| configuration_of_file(path).is_some()));
}

/// The configuration that runs a file, by its path below the project with `/`.
pub(crate) fn configuration_of_file(path: &str) -> Option<RunConfiguration> {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    let absolute = |path: &str| {
        if path.is_empty() {
            PROJECT_DIRECTORY.to_string()
        } else {
            format!("{PROJECT_DIRECTORY}/{path}")
        }
    };
    let new = |kind| RunConfiguration::new(kind, name);
    let mut configuration = match extension.to_ascii_lowercase().as_str() {
        "py" => {
            let mut configuration = new(RunConfigurationKind::Python);
            configuration.set_value("SCRIPT_NAME", absolute(path));
            configuration.set_value("WORKING_DIRECTORY", absolute(folder));
            configuration
        }
        "js" | "cjs" | "mjs" | "ts" | "cts" | "mts" => {
            // A file of tests needs its framework, which the run icons in it know.
            if stem.ends_with(".test") || stem.ends_with(".spec") || stem.ends_with(".d") {
                return None;
            }
            let mut configuration = new(RunConfigurationKind::Node);
            configuration.set_value("path-to-js-file", absolute(path));
            configuration.set_value("working-dir", absolute(folder));
            configuration
        }
        "sh" | "bash" | "bat" | "cmd" => {
            let mut configuration = new(RunConfigurationKind::Shell);
            configuration.set_value("SCRIPT_PATH", absolute(path));
            configuration.set_value("SCRIPT_WORKING_DIRECTORY", absolute(folder));
            configuration
        }
        "go" => {
            let is_test = stem.ends_with("_test");
            let mut configuration = new(if is_test {
                RunConfigurationKind::GoTest
            } else {
                RunConfigurationKind::GoBuild
            });
            configuration.set_value("kind", "FILE");
            configuration.set_value("filePath", absolute(path));
            configuration.set_value("working_directory", absolute(folder));
            configuration
        }
        "rs" => {
            let (package, command) = cargo_target(folder, stem)?;
            let mut configuration = new(RunConfigurationKind::Cargo);
            configuration.set_value("command", command);
            configuration.set_value("workingDirectory", absolute(&package));
            configuration
        }
        _ => return None,
    };
    configuration.is_temporary = true;
    Some(configuration)
}

/// The folder of the package and the command, for a file that Cargo makes a program of.
fn cargo_target(folder: &str, stem: &str) -> Option<(String, String)> {
    let below = |folder: &str, name: &str| {
        folder
            .strip_suffix(name)
            .filter(|rest| rest.is_empty() || rest.ends_with('/'))
            .map(|rest| rest.trim_end_matches('/').to_string())
    };
    if let Some(package) = below(folder, "src/bin") {
        return Some((package, format!("run --bin {stem}")));
    }
    if let Some(package) = below(folder, "examples") {
        return Some((package, format!("run --example {stem}")));
    }
    if let Some(package) = below(folder, "tests") {
        return Some((package, format!("test --test {stem}")));
    }
    if stem != "main" {
        return None;
    }
    if let Some(package) = below(folder, "src") {
        return Some((package, "run".to_string()));
    }
    // `src/bin/tool/main.rs`
    let (parent, name) = folder.rsplit_once('/')?;
    Some((below(parent, "src/bin")?, format!("run --bin {name}")))
}

/// Whether `file_entries` has something to offer for this file.
pub fn can_run_file(path: &ProjectPath) -> bool {
    configuration_of_file(path.path.as_unix_str()).is_some()
}

/// The entries of the project tree's menu for a file: Run, Debug and Modify Run Configuration. The
/// menu stays as it is for a file that cannot run.
pub fn file_entries(
    menu: ContextMenu,
    workspace: &WeakEntity<Workspace>,
    path: &ProjectPath,
) -> ContextMenu {
    let Some(configuration) = configuration_of_file(path.path.as_unix_str()) else {
        return menu;
    };
    let name = configuration.name;
    let can_debug = configuration
        .kind
        .is_some_and(|kind| debug_adapter(kind).is_some());
    let handler = |action: RunnableAction| {
        let workspace = workspace.clone();
        let path = path.clone();
        move |window: &mut Window, cx: &mut App| {
            workspace
                .update(cx, |workspace, cx| {
                    use_file(workspace, &path, action, true, window, cx)
                })
                .log_err();
        }
    };
    let mut menu = menu.entry(format!("Run '{name}'"), None, handler(RunnableAction::Run));
    if can_debug {
        menu = menu.entry(
            format!("Debug '{name}'"),
            None,
            handler(RunnableAction::Debug),
        );
    }
    menu.entry(
        "Modify Run Configuration…",
        None,
        handler(RunnableAction::Modify),
    )
    .separator()
}

/// Ctrl+Shift+F10: the code at the caret, or else the file.
pub(crate) fn use_context(
    workspace: &mut Workspace,
    action: RunnableAction,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let editor = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx));
    // The chord also works in a list. Only in the editor it means the caret.
    if let Some(editor) = editor.filter(|editor| {
        editor.focus_handle(cx).contains_focused(window, cx)
            || !has_panel_focus(workspace, window, cx)
    }) {
        let workspace_handle = cx.weak_entity();
        // The editor reads the workspace, which is being updated right now.
        window.defer(cx, move |window, cx| {
            let has_runnable = editor.update(cx, |editor, cx| {
                editor.use_runnable_at_caret(action, window, cx)
            });
            if !has_runnable {
                workspace_handle
                    .update(cx, |workspace, cx| {
                        use_current_file(workspace, action, true, window, cx)
                    })
                    .log_err();
            }
        });
        return;
    }
    use_current_file(workspace, action, true, window, cx);
}

fn has_panel_focus(workspace: &Workspace, window: &Window, cx: &App) -> bool {
    workspace.all_docks().into_iter().any(|dock| {
        dock.read(cx)
            .active_panel()
            .is_some_and(|panel| panel.panel_focus_handle(cx).contains_focused(window, cx))
    })
}

/// The path of the file in the active editor tab.
pub fn current_file(workspace: &Workspace, cx: &App) -> Option<ProjectPath> {
    workspace.active_item(cx)?.project_path(cx)
}

/// With `selects`, the file becomes the chosen run configuration.
pub(crate) fn use_current_file(
    workspace: &mut Workspace,
    action: RunnableAction,
    selects: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // The files are in the main window when this one has only a tool window.
    if workspace.own_tool_window().is_some() {
        workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
            use_current_file(workspace, action, selects, window, cx);
        });
        return;
    }
    match current_file(workspace, cx) {
        Some(path) => use_file(workspace, &path, action, selects, window, cx),
        None => show_notice(workspace, "Open a file to run it.", cx),
    }
}

fn use_file(
    workspace: &mut Workspace,
    path: &ProjectPath,
    action: RunnableAction,
    selects: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let store = RunStore::of_project(workspace.project(), cx);
    if !store.read(cx).is_supported(cx) {
        show_notice(
            workspace,
            "A file can only be run by itself in a project on this computer.",
            cx,
        );
        return;
    }
    let Some(configuration) = configuration_of_file(path.path.as_unix_str()) else {
        let name = path.path.file_name().unwrap_or_default().to_string();
        show_notice(
            workspace,
            format!("Feather does not know how to run “{name}”. A run configuration can."),
            cx,
        );
        return;
    };
    let mode = match action {
        RunnableAction::Run => Mode::Run,
        RunnableAction::Debug => Mode::Debug,
        RunnableAction::Modify => {
            RunConfigurationsDialog::open_with(
                workspace,
                &store,
                path.worktree_id,
                configuration,
                window,
                cx,
            );
            return;
        }
    };
    let added = store.update(cx, |store, cx| {
        let id = store.keep_temporary(path.worktree_id, configuration, cx)?;
        if selects {
            store.select(&id, cx);
        }
        anyhow::Ok(id)
    });
    match added {
        Ok(id) => run(workspace, &store, &id, mode, window, cx),
        Err(error) => show_notice(workspace, format!("{error:#}"), cx),
    }
}

/// Opens the dialog for a task of the gutter, with the configuration that it would become.
pub(crate) fn modify_task(
    workspace: &mut Workspace,
    task: &task::ResolvedTask,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let store = RunStore::of_project(workspace.project(), cx);
    let found = configuration_of_runnable(store.read(cx), task);
    match found {
        Some((worktree_id, configuration)) => RunConfigurationsDialog::open_with(
            workspace,
            &store,
            worktree_id,
            configuration,
            window,
            cx,
        ),
        None => show_notice(
            workspace,
            "This task has no command that a run configuration can hold.",
            cx,
        ),
    }
}

/// Makes a temporary configuration a stored one. It keeps its name.
pub fn save_temporary(
    store: &Entity<RunStore>,
    id: &ConfigurationId,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(configuration) = store
        .read(cx)
        .entry(id)
        .map(|entry| entry.configuration.clone())
    else {
        return;
    };
    let name = configuration.name.clone();
    let mut edited = configuration.clone();
    edited.is_temporary = false;
    let change = crate::Change::Update {
        id: id.clone(),
        base: configuration,
        edited,
        storage: crate::Storage::Workspace,
    };
    let saving = store.update(cx, |store, cx| store.apply(change, cx));
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = saving
                .await
                .with_context(|| format!("“{name}” was not saved"))
            {
                workspace.update(cx, |workspace, cx| {
                    show_notice(workspace, format!("{error:#}"), cx)
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configuration(path: &str) -> Option<RunConfiguration> {
        configuration_of_file(path)
    }

    #[test]
    fn a_script_runs_in_its_folder() {
        let python = configuration("tools/build.py").expect("it runs");
        assert_eq!(python.name, "build.py");
        assert_eq!(python.value("SCRIPT_NAME"), "$PROJECT_DIR$/tools/build.py");
        assert_eq!(python.value("WORKING_DIRECTORY"), "$PROJECT_DIR$/tools");
        assert!(python.is_temporary);

        let node = configuration("server.mjs").expect("it runs");
        assert_eq!(node.value("working-dir"), "$PROJECT_DIR$");
        let go = configuration("api/api_test.go").expect("it runs");
        assert_eq!(go.kind, Some(RunConfigurationKind::GoTest));
    }

    #[test]
    fn a_rust_file_runs_through_its_package() {
        let command = |path: &str| {
            configuration(path).map(|configuration| {
                format!(
                    "{} in {}",
                    configuration.value("command"),
                    configuration.value("workingDirectory")
                )
            })
        };
        assert_eq!(
            command("src/main.rs"),
            Some("run in $PROJECT_DIR$".to_string())
        );
        assert_eq!(
            command("crates/demo/src/bin/tool.rs"),
            Some("run --bin tool in $PROJECT_DIR$/crates/demo".to_string())
        );
        assert_eq!(
            command("src/bin/tool/main.rs"),
            Some("run --bin tool in $PROJECT_DIR$".to_string())
        );
        assert_eq!(
            command("demo/tests/it.rs"),
            Some("test --test it in $PROJECT_DIR$/demo".to_string())
        );
        assert_eq!(command("src/lib.rs"), None);
    }

    #[test]
    fn other_files_do_not_run() {
        for path in [
            "README.md",
            "Makefile",
            ".env",
            "a.test.ts",
            "types.d.ts",
            ".py",
        ] {
            assert_eq!(configuration(path), None, "{path}");
        }
    }
}
