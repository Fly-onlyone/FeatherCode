//! The background tasks as JetBrains IDEs show them: a bar beside the message in the status bar,
//! and a popup that lists every task, with Cancel for those that can be cancelled.

use gpui::{Entity, WeakEntity};
use language::LanguageServerId;
use project::ProgressToken;
use ui::{ContextMenu, ProgressBar, prelude::*};
use util::ResultExt as _;

use super::*;

struct BackgroundTask {
    title: String,
    percentage: Option<usize>,
    cancel: Option<(LanguageServerId, ProgressToken)>,
}

impl ActivityIndicator {
    fn background_tasks(&self, cx: &App) -> Vec<BackgroundTask> {
        let mut tasks: Vec<BackgroundTask> = self
            .pending_language_server_work(cx)
            .map(|work| {
                let mut title = work
                    .progress
                    .title
                    .clone()
                    .unwrap_or_else(|| work.progress_token.to_string());
                if let Some(message) = &work.progress.message {
                    title.push_str(": ");
                    title.push_str(message);
                }
                BackgroundTask {
                    title,
                    percentage: work.progress.percentage,
                    cancel: work
                        .progress
                        .is_cancellable
                        .then(|| (work.language_server_id, work.progress_token.clone())),
                }
            })
            .collect();
        let without_progress = |title: String| BackgroundTask {
            title,
            percentage: None,
            cancel: None,
        };
        let project = self.project.read(cx);
        tasks.extend(
            project
                .dap_store()
                .read(cx)
                .sessions()
                .filter(|session| !session.read(cx).is_started())
                .map(|session| without_progress(format!("Debug: {}", session.read(cx).adapter()))),
        );
        if let Some(job) = project
            .active_repository(cx)
            .and_then(|repository| repository.read(cx).current_job())
        {
            tasks.push(without_progress(job.message.to_string()));
        }
        tasks.extend(
            self.fs_jobs
                .iter()
                .map(|job| without_progress(job.message.to_string())),
        );
        tasks
    }

    /// The bar beside the message, when a task says how far it is.
    pub(super) fn render_progress_bar(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let percentage = self
            .pending_language_server_work(cx)
            .find_map(|work| work.progress.percentage)?;
        Some(div().w_24().child(ProgressBar::new(
            "activity-progress",
            percentage as f32,
            100.,
            cx,
        )))
    }

    pub(super) fn processes_menu(
        indicator: &WeakEntity<ActivityIndicator>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let tasks = indicator.upgrade()?.read(cx).background_tasks(cx);
        if tasks.is_empty() {
            return None;
        }
        let indicator = indicator.clone();
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            menu = menu.header("Background Tasks");
            for (index, task) in tasks.into_iter().enumerate() {
                let title = SharedString::from(task.title);
                let percentage = task.percentage;
                let can_cancel = task.cancel.is_some();
                let row = move |_: &mut Window, cx: &mut App| {
                    v_flex()
                        .w_full()
                        .min_w_64()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .gap_4()
                                .child(Label::new(title.clone()))
                                .when(can_cancel, |this| {
                                    this.child(Label::new("Cancel").color(Color::Accent))
                                }),
                        )
                        .when_some(percentage, |this, percentage| {
                            this.child(ProgressBar::new(
                                ("background-task", index),
                                percentage as f32,
                                100.,
                                cx,
                            ))
                        })
                        .into_any_element()
                };
                menu = match task.cancel {
                    Some((server, token)) => {
                        let indicator = indicator.clone();
                        menu.custom_entry(row, move |_, cx| {
                            let token = token.clone();
                            indicator
                                .update(cx, |indicator, cx| {
                                    indicator.project.update(cx, |project, cx| {
                                        project.cancel_language_server_work(
                                            server,
                                            Some(token),
                                            cx,
                                        );
                                    });
                                    indicator.context_menu_handle.hide(cx);
                                    cx.notify();
                                })
                                .log_err();
                        })
                    }
                    None => menu.custom_row(row),
                };
            }
            menu
        }))
    }
}
