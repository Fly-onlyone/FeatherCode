use gpui::{App, Context, WeakEntity, Window};
use notifications::status_toast::StatusToast;
use std::sync::Arc;
use ui::{Color, Icon, IconName, IconSize, SharedString};
use util::ResultExt;
use workspace::{self, Workspace};

pub fn clone_and_open(
    repo_url: SharedString,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
    on_success: Arc<
        dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + Send + Sync + 'static,
    >,
) {
    let destination_prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Select as Repository Destination".into()),
    });

    window
        .spawn(cx, async move |cx| {
            let mut paths = destination_prompt.await.ok()?.ok()??;
            let mut destination_dir = paths.pop()?;

            let repo_name = repo_url
                .split('/')
                .next_back()
                .map(|name| name.trim_suffix(".git"))
                .unwrap_or("repository")
                .to_owned();

            let clone_task = workspace
                .update(cx, |workspace, cx| {
                    let fs = workspace.app_state().fs.clone();
                    let destination_dir = destination_dir.clone();
                    let repo_url = repo_url.clone();
                    cx.spawn(async move |_workspace, _cx| {
                        fs.git_clone(destination_dir.as_path(), &repo_url).await
                    })
                })
                .ok()?;

            if let Err(error) = clone_task.await {
                workspace
                    .update(cx, |workspace, cx| {
                        let toast = StatusToast::new(error.to_string(), cx, |this, _| {
                            this.icon(
                                Icon::new(IconName::XCircle)
                                    .size(IconSize::Small)
                                    .color(Color::Error),
                            )
                            .dismiss_button(true)
                        });
                        workspace.toggle_status_toast(toast, cx);
                    })
                    .log_err();
                return None;
            }

            destination_dir.push(&repo_name);

            // Feather: the clone opens as any other project does, with the question "This
            // Window" or "New Window" where the window has a project already.
            let multi_workspace = workspace
                .read_with(cx, |workspace, _| workspace.multi_workspace().cloned())
                .ok()
                .flatten()?;
            let open = multi_workspace
                .update_in(cx, |multi_workspace, window, cx| {
                    multi_workspace.open_project_from_ui(vec![destination_dir.clone()], window, cx)
                })
                .ok()?;
            open.await.log_err()?;

            multi_workspace
                .update_in(cx, |multi_workspace, window, cx| {
                    multi_workspace
                        .workspace()
                        .clone()
                        .update(cx, |workspace, cx| {
                            let shows_the_clone =
                                workspace.project().read(cx).visible_worktrees(cx).any(
                                    |worktree| {
                                        worktree.read(cx).abs_path().as_ref() == destination_dir
                                    },
                                );
                            // Not while the question is asked: the focus stays with it.
                            if shows_the_clone {
                                (on_success)(workspace, window, cx);
                            }
                        })
                })
                .log_err();

            Some(())
        })
        .detach();
}
