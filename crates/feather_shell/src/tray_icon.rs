//! Starts the tray program, which is a process of its own: with Feather, and when the user wants
//! its icon back.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use feather_background::{TRAY_PROGRAM, TRAY_SHOW_ICON, TRAY_WITH_IDE};
use gpui::{App, BackgroundExecutor, Context, Entity, FutureExt as _, Task, TaskExt as _, actions};
use notifications::status_toast::StatusToast;
use ui::prelude::*;
use util::{
    ResultExt as _,
    command::{Child, Stdio, new_command},
};
use workspace::{MultiWorkspace, Workspace};

actions!(
    feather_shell,
    [
        /// Shows the Feather icon beside the clock again.
        ShowTrayIcon,
    ]
);

/// The tray program ends within this time when it does not show the icon.
const REFUSAL_LIMIT: Duration = Duration::from_secs(1);

pub(crate) fn init(cx: &mut App) {
    after_first_window(cx, |cx| start_with_ide(cx).detach_and_log_err(cx));
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|_, _: &ShowTrayIcon, _, cx| show_tray_icon(cx));
}

/// Calls `action` once, when the first window has drawn its first frame.
fn after_first_window(cx: &mut App, action: impl FnOnce(&mut App) + 'static) {
    let action = Cell::new(Some(action));
    cx.observe_new(move |_: &mut MultiWorkspace, window, _| {
        if let Some(window) = window
            && let Some(action) = action.take()
        {
            window.on_next_frame(move |_, cx| action(cx));
        }
    })
    .detach();
}

fn start_with_ide(cx: &App) -> Task<Result<()>> {
    cx.background_spawn(async {
        let program = tray_program()?;
        // A build that was not installed has none.
        if !program.try_exists()? {
            return Ok(());
        }
        start(&program, TRAY_WITH_IDE)?;
        Ok(())
    })
}

fn show_tray_icon(cx: &mut Context<Workspace>) {
    let executor = cx.background_executor().clone();
    let started = cx.background_spawn(async move {
        let program = start(&tray_program()?, TRAY_SHOW_ICON)?;
        wait_for_refusal(program, &executor).await
    });
    cx.spawn(async move |workspace, cx| {
        let started = started.await;
        workspace.update(cx, |workspace, cx| {
            let toast = toast(&started, cx);
            workspace.toggle_status_toast(toast, cx);
        })
    })
    .detach_and_log_err(cx);
}

/// Returns when the tray program goes on running, or ends because the icon is there already.
async fn wait_for_refusal(mut program: Child, executor: &BackgroundExecutor) -> Result<()> {
    if let Ok(status) = program.status().with_timeout(REFUSAL_LIMIT, executor).await {
        ensure!(
            status?.success(),
            "This happens while Feather is being installed or runs as administrator. The reason is in \
             tray.log."
        );
    }
    Ok(())
}

fn message(started: &Result<()>) -> String {
    match started {
        // Windows puts a new icon behind the arrow, where the user does not see it come.
        Ok(()) => "The tray icon is there. If you do not see it, click the arrow beside the clock."
            .to_string(),
        Err(error) => format!("The tray icon could not be shown. {error:#}"),
    }
}

fn toast(started: &Result<()>, cx: &mut App) -> Entity<StatusToast> {
    let (icon, color) = match started {
        Ok(()) => (IconName::Check, Color::Success),
        Err(_) => (IconName::Close, Color::Error),
    };
    let has_started = started.is_ok();
    StatusToast::new(message(started), cx, |toast, _| {
        toast
            .icon(Icon::new(icon).size(IconSize::Small).color(color))
            .auto_dismiss(has_started)
            .dismiss_button(true)
    })
}

fn tray_program() -> Result<PathBuf> {
    let program = std::env::current_exe()?;
    let folder = program
        .parent()
        .with_context(|| format!("{} is in no folder", program.display()))?;
    Ok(folder.join("tools").join(TRAY_PROGRAM))
}

fn start(program: &Path, argument: &str) -> Result<Child> {
    let mut command = new_command(program);
    // It stays until the user signs out, and hands its variables on to each Feather that it starts.
    // Those of a terminal or of an agent in which Feather was started do not belong there.
    #[cfg(target_os = "windows")]
    command.use_environment_of_user().log_err();
    command
        .arg(argument)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // It stays when Feather ends, and Windows does not delete the folder that a program runs in.
    if let Some(folder) = program.parent() {
        command.current_dir(folder);
    }
    command
        .spawn_independent()
        .with_context(|| format!("failed to start {}", program.display()))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::Project;

    use super::*;

    #[gpui::test]
    async fn the_tray_program_starts_once_after_the_first_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let starts = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let starts = starts.clone();
            after_first_window(cx, move |_| starts.set(starts.get() + 1));
        });
        cx.run_until_parked();
        assert_eq!(starts.get(), 0, "no window is open");

        let fs = FakeFs::new(cx.executor());
        for window_number in 1..=2 {
            let project = Project::test(fs.clone(), [], cx).await;
            let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
            if window_number == 1 {
                assert_eq!(starts.get(), 0, "the window has not drawn a frame yet");
            }
            cx.update_window(window.into(), |_, window, cx| {
                window.simulate_next_frame(cx);
            })
            .unwrap();
            assert_eq!(starts.get(), 1, "after window {window_number}");
        }
    }

    #[test]
    fn a_program_that_is_missing_is_named() {
        let folder = std::env::temp_dir().join("no such installation of Feather");
        let started = start(&folder.join(TRAY_PROGRAM), TRAY_SHOW_ICON).map(|_| ());
        let message = message(&started);
        assert!(message.contains("could not be shown"), "{message}");
        assert!(message.contains(TRAY_PROGRAM), "{message}");
    }
}
