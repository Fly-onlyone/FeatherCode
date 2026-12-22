//! Local History: older versions of the files of the open projects, on this computer, also without
//! Git. `recorder` decides what is kept, `store` keeps it, and `history_view` shows it.

mod dialogs;
mod history_view;
mod recorder;
mod revert;
mod store;
#[cfg(test)]
mod tests;

use std::{path::PathBuf, rc::Rc, sync::Arc};

use acp_thread::{AcpThread, AcpThreadEvent, ThreadStatus};
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use fs::Fs;
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, SharedString,
    Subscription, Task,
};
use language::Buffer;
use parking_lot::Mutex;
use project::{
    Project,
    feather_local_history::{LocalHistoryHook, RiskyAction, set_hook},
    worktree_store::WorktreeStore,
};
use settings::{RegisterSetting, Settings, SettingsStore};
use util::ResultExt as _;
use workspace::{
    Workspace,
    notifications::{
        NotificationId, show_app_notification, simple_message_notification::MessageNotification,
    },
};

use recorder::{Job, ProjectRecorder, Worker, WorkerEvent, WorktreeScope, now};
use store::{Cause, HistoryStore, NewLabel};

const FOLDER_NAME: &str = "local_history";

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub struct LocalHistorySettings {
    pub enabled: bool,
    pub days: u64,
    /// In bytes, as the next one.
    pub maximum_size: u64,
    pub maximum_file_size: u64,
}

impl Settings for LocalHistorySettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let content = content.local_history.clone().unwrap_or_default();
        Self {
            enabled: content.enabled.unwrap_or(true),
            days: content.days.unwrap_or(5).max(1),
            maximum_size: content
                .maximum_size_mb
                .unwrap_or(500)
                .max(1)
                .saturating_mul(1024 * 1024),
            maximum_file_size: content
                .maximum_file_size_kb
                .unwrap_or(1024)
                .saturating_mul(1024),
        }
    }
}

struct GlobalLocalHistory(Entity<LocalHistory>);

impl Global for GlobalLocalHistory {}

pub(crate) enum LocalHistoryEvent {
    /// There is something new to show.
    Changed,
}

impl EventEmitter<LocalHistoryEvent> for LocalHistory {}

pub(crate) struct LocalHistory {
    store: Arc<HistoryStore>,
    jobs: mpsc::UnboundedSender<Job>,
    settings: Arc<Mutex<LocalHistorySettings>>,
    /// By the worktree store of the project.
    recorders: HashMap<EntityId, Entity<ProjectRecorder>>,
    threads_at_work: HashSet<EntityId>,
    _worker: Task<()>,
    _events: Task<()>,
    _subscriptions: Vec<Subscription>,
}

pub fn init(fs: Arc<dyn Fs>, cx: &mut App) {
    let path = (!*zed_env_vars::ZED_STATELESS)
        .then(|| paths::data_dir().join(FOLDER_NAME).join(store::FILE_NAME));
    init_with_file(fs, path, cx);
}

/// Without a path the history is only in memory.
fn init_with_file(fs: Arc<dyn Fs>, path: Option<PathBuf>, cx: &mut App) {
    let history = cx.new(|cx| LocalHistory::new(fs, path, cx));
    cx.set_global(GlobalLocalHistory(history));
    set_hook(Rc::new(Hook), cx);

    cx.observe_new(|project: &mut Project, _, cx: &mut Context<Project>| {
        if project.is_local()
            && let Some(history) = LocalHistory::global(cx)
        {
            let entity = cx.entity();
            history.update(cx, |history, cx| history.add_project(project, &entity, cx));
        }
    })
    .detach();
    cx.observe_new(|_: &mut AcpThread, _, cx: &mut Context<AcpThread>| {
        if let Some(history) = LocalHistory::global(cx) {
            let thread = cx.entity();
            history.update(cx, |_, cx| {
                cx.subscribe(&thread, LocalHistory::on_thread_event)
                    .detach();
                let id = thread.entity_id();
                cx.observe_release(&thread, move |this, _, _| this.end_turn(id))
                    .detach();
            });
        }
    })
    .detach();
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        history_view::register(workspace);
        dialogs::register(workspace);
    })
    .detach();
}

struct Hook;

impl LocalHistoryHook for Hook {
    fn before(
        &self,
        action: RiskyAction,
        worktree_store: &Entity<WorktreeStore>,
        cx: &mut App,
    ) -> Task<()> {
        let recorder = LocalHistory::global(cx).and_then(|history| {
            history
                .read(cx)
                .recorders
                .get(&worktree_store.entity_id())
                .cloned()
        });
        match recorder {
            Some(recorder) => recorder.update(cx, |recorder, cx| recorder.before(action, cx)),
            None => Task::ready(()),
        }
    }
}

impl LocalHistory {
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalLocalHistory>()
            .map(|history| history.0.clone())
    }

    fn new(fs: Arc<dyn Fs>, path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let settings = Arc::new(Mutex::new(*LocalHistorySettings::get_global(cx)));
        let (jobs, new_jobs) = mpsc::unbounded();
        let (events, mut new_events) = mpsc::unbounded();
        let (notices, mut new_notices) = mpsc::unbounded::<String>();
        let store = Arc::new(HistoryStore::new(path, notices));

        let worker = Worker::new(store.clone(), fs, settings.clone(), events);
        let worker = cx.background_spawn(worker.run(new_jobs));
        let show_events = cx.spawn(async move |this, cx| {
            loop {
                let event = futures::select_biased! {
                    notice = new_notices.next() => notice.map(WorkerEvent::Notice),
                    event = new_events.next() => event,
                };
                let Some(event) = event else {
                    return;
                };
                let is_alive = this.update(cx, |_, cx| match event {
                    WorkerEvent::Notice(message) => show_notice(message, cx),
                    WorkerEvent::Changed => cx.emit(LocalHistoryEvent::Changed),
                });
                if is_alive.is_err() {
                    return;
                }
            }
        });

        let subscriptions = vec![
            cx.observe_global::<SettingsStore>(Self::settings_changed),
            cx.on_app_quit(|this, cx| {
                let is_written = this.flush(cx);
                async move {
                    is_written.await.ok();
                }
            }),
        ];
        Self {
            store,
            jobs,
            settings,
            recorders: HashMap::default(),
            threads_at_work: HashSet::default(),
            _worker: worker,
            _events: show_events,
            _subscriptions: subscriptions,
        }
    }

    fn send(&self, job: Job) {
        self.jobs.unbounded_send(job).log_err();
    }

    /// Ends when everything that is known by now is written.
    fn flush(&self, cx: &mut App) -> oneshot::Receiver<()> {
        for recorder in self.recorders.values() {
            recorder.update(cx, |recorder, cx| recorder.send_changes(cx));
        }
        let (done, is_done) = oneshot::channel();
        self.send(Job::Barrier(done));
        is_done
    }

    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let new_settings = *LocalHistorySettings::get_global(cx);
        let old_settings = std::mem::replace(&mut *self.settings.lock(), new_settings);
        if old_settings == new_settings {
            return;
        }
        if new_settings.enabled && !old_settings.enabled {
            for recorder in self.recorders.values() {
                recorder.update(cx, |recorder, cx| {
                    recorder.keep_files_different_from_git(cx);
                });
            }
        }
        self.send(Job::CleanUp);
    }

    fn add_project(&mut self, project: &Project, entity: &Entity<Project>, cx: &mut Context<Self>) {
        let worktree_store = project.worktree_store();
        let id = worktree_store.entity_id();
        let buffer_store = project.buffer_store().clone();
        let git_store = project.git_store().clone();
        let jobs = self.jobs.clone();
        let settings = self.settings.clone();
        let recorder = cx.new(|cx| {
            ProjectRecorder::new(
                entity,
                worktree_store,
                buffer_store,
                git_store,
                jobs,
                settings,
                cx,
            )
        });
        self.recorders.insert(id, recorder);
        cx.observe_release(entity, move |this, _, cx| {
            if let Some(recorder) = this.recorders.remove(&id) {
                recorder.update(cx, |recorder, cx| recorder.send_changes(cx));
            }
        })
        .detach();
    }

    /// One label for a turn of an agent, however many files it changes. A turn that changes
    /// nothing has none.
    fn on_thread_event(
        &mut self,
        thread: Entity<AcpThread>,
        event: &AcpThreadEvent,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            event,
            AcpThreadEvent::StatusChanged | AcpThreadEvent::Stopped { .. }
        ) {
            return;
        }
        let id = thread.entity_id();
        // What a subagent does belongs to the turn that started it.
        let is_at_work = {
            let thread = thread.read(cx);
            thread.status() == ThreadStatus::Generating && thread.parent_session_id().is_none()
        };
        if !is_at_work {
            self.end_turn(id);
        } else if self.threads_at_work.insert(id) {
            let project = thread.read(cx).project().clone();
            let scopes = self.scope_keys(&project, cx);
            if !scopes.is_empty() {
                self.send(Job::WaitingLabel {
                    owner: id,
                    label: NewLabel {
                        time: now(),
                        cause: Cause::Action,
                        text: "Before the Agent's Changes".to_string(),
                        scopes,
                    },
                });
            }
        }
    }

    fn end_turn(&mut self, thread: EntityId) {
        if self.threads_at_work.remove(&thread) {
            self.send(Job::DropWaitingLabel { owner: thread });
        }
    }

    fn recorder(&self, project: &Entity<Project>, cx: &App) -> Option<Entity<ProjectRecorder>> {
        let worktree_store = project.read(cx).worktree_store();
        self.recorders.get(&worktree_store.entity_id()).cloned()
    }

    fn scope_keys(&self, project: &Entity<Project>, cx: &mut App) -> Vec<String> {
        let Some(recorder) = self.recorder(project, cx) else {
            return Vec::new();
        };
        let scopes = recorder.update(cx, |recorder, cx| recorder.scopes(cx));
        scopes.values().filter_map(WorktreeScope::key).collect()
    }

    fn is_enabled(&self) -> bool {
        self.settings.lock().enabled
    }

    fn put_label(&self, project: &Entity<Project>, text: String, cx: &mut App) -> Result<()> {
        anyhow::ensure!(
            self.is_enabled(),
            "Local History is switched off in the settings."
        );
        let scopes = self.scope_keys(project, cx);
        anyhow::ensure!(
            !scopes.is_empty(),
            "Local History keeps nothing of this project. It has to be on this computer, and you \
            have to trust it."
        );
        if let Some(recorder) = self.recorder(project, cx) {
            recorder.update(cx, |recorder, cx| recorder.send_changes(cx));
        }
        self.send(Job::Label(NewLabel {
            time: now(),
            cause: Cause::Label,
            text,
            scopes,
        }));
        Ok(())
    }

    fn keep_before(
        &self,
        project: &Entity<Project>,
        label: SharedString,
        files: Vec<PathBuf>,
        cx: &mut App,
    ) -> Task<()> {
        match self.recorder(project, cx) {
            Some(recorder) => recorder.update(cx, |recorder, cx| {
                let action = RiskyAction {
                    label: Some(label),
                    files,
                };
                recorder.before(action, cx)
            }),
            None => Task::ready(()),
        }
    }

    fn keep_unsaved(&self, project: &Entity<Project>, buffer: &Entity<Buffer>, cx: &mut App) {
        if let Some(recorder) = self.recorder(project, cx) {
            recorder.update(cx, |recorder, cx| recorder.send_unsaved(buffer, cx));
        }
    }

    fn keep_reverted(
        &self,
        project: &Entity<Project>,
        files: Vec<PathBuf>,
        label: String,
        cx: &mut App,
    ) {
        if let Some(recorder) = self.recorder(project, cx) {
            recorder.update(cx, |recorder, cx| {
                recorder.send_reverted(files, label, cx);
            });
        }
    }

    /// Deletes the history of a project, or without one the history of everything.
    fn delete(&self, project: Option<&Entity<Project>>, cx: &mut App) -> Task<Result<()>> {
        let folders = project.map(|project| project_keys(project, cx));
        let (done, is_done) = oneshot::channel();
        self.send(Job::Delete { folders, done });
        cx.background_spawn(async move {
            is_done
                .await
                .context("Local History has stopped. Start Feather again.")?
        })
    }
}

/// The folders of the project, also those of which nothing is kept at the moment.
fn project_folders(project: &Entity<Project>, cx: &App) -> Vec<PathBuf> {
    project
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .collect()
}

fn project_keys(project: &Entity<Project>, cx: &App) -> Vec<String> {
    project_folders(project, cx)
        .iter()
        .filter_map(|folder| store::path_key(folder))
        .collect()
}

pub(crate) fn show_notice(message: impl Into<SharedString>, cx: &mut App) {
    struct LocalHistoryNotice;

    let message = message.into();
    show_app_notification(
        NotificationId::unique::<LocalHistoryNotice>(),
        cx,
        move |cx| {
            let message = message.clone();
            cx.new(|cx| MessageNotification::new(message, cx).with_title("Local History"))
        },
    );
}

pub(crate) fn format_time(milliseconds: i64) -> String {
    let time = time::OffsetDateTime::from_unix_timestamp_nanos(
        i128::from(milliseconds).saturating_mul(1_000_000),
    );
    let Ok(time) = time else {
        return "Unknown time".to_string();
    };
    time_format::format_localized_timestamp(
        time,
        time::OffsetDateTime::now_utc(),
        time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC),
        time_format::TimestampFormat::EnhancedAbsolute,
    )
}
