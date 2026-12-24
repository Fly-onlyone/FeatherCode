//! Backup and Sync: keeps the settings of several computers the same through one zip archive,
//! which usually lies in a folder that a cloud service keeps on all of them.

mod archive;
mod local_files;
mod setting_categories;
mod sync_engine;
#[cfg(test)]
mod sync_tests;

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context as _;
use fs::{Fs, PathEventKind};
use futures::{
    FutureExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{
    App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Task, actions,
};
use settings::{RegisterSetting, Settings, SettingsStore};
use util::ResultExt as _;
use workspace::{
    Workspace,
    notifications::{
        NotificationId, dismiss_app_notification, show_app_notification,
        simple_message_notification::MessageNotification,
    },
};
use zed_actions::OpenSettingsPage;

pub use local_files::KeptBackReason;
pub use setting_categories::{Category, STAYING_SETTINGS};
pub use sync_engine::{KeptBackItem, Winner};

use local_files::{LocalPaths, SettingsWrite, WriteOutcome, write_settings};
use sync_engine::{SettingsWriter, SyncEngine, SyncProblem, SyncReport, SyncRequest};

/// The title of the page in the settings dialog.
pub const SETTINGS_PAGE: &str = "Backup and Sync";
/// The name of the archive in a folder that the user chooses.
pub const ARCHIVE_FILE_NAME: &str = "feather-settings.zip";

const CHANGE_DELAY: Duration = Duration::from_secs(5);
const SYNC_INTERVAL: Duration = Duration::from_secs(30 * 60);
const FIRST_RETRY_DELAY: Duration = Duration::from_secs(60);

actions!(
    backup_and_sync,
    [
        /// Syncs the settings with the archive of Backup and Sync now.
        SyncNow,
        /// Opens the settings page of Backup and Sync.
        OpenSettings,
    ]
);

#[derive(Clone, Debug, Default, PartialEq, Eq, RegisterSetting)]
pub struct BackupAndSyncSettings {
    pub enabled: bool,
    pub path: Option<PathBuf>,
    pub categories: BTreeSet<Category>,
}

impl Settings for BackupAndSyncSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let content = content.backup_and_sync.clone().unwrap_or_default();
        let switches = content.categories.unwrap_or_default();
        Self {
            enabled: content.enabled.unwrap_or(false),
            path: content
                .path
                .map(|path| path.0.trim().to_string())
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            categories: Category::ALL
                .into_iter()
                .filter(|category| {
                    match category {
                        Category::Ui => switches.ui,
                        Category::Keymap => switches.keymap,
                        Category::CodeEditing => switches.code_editing,
                        Category::Tools => switches.tools,
                        Category::Extensions => switches.extensions,
                        Category::System => switches.system,
                    }
                    .unwrap_or(true)
                })
                .collect(),
        }
    }
}

/// An archive that was found at a newly chosen path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExistingArchive {
    pub devices: Vec<String>,
    pub changed_at: SystemTime,
}

/// What the settings page shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncStatus {
    pub is_syncing: bool,
    pub last_synced_at: Option<SystemTime>,
    pub problem: Option<SharedString>,
    /// The user has to choose a `Winner` before anything is synced.
    pub question: Option<ExistingArchive>,
    pub kept_back: Vec<KeptBackItem>,
}

struct GlobalBackupAndSync(Entity<BackupAndSync>);

impl Global for GlobalBackupAndSync {}

pub struct BackupAndSync {
    settings: BackupAndSyncSettings,
    engine: Arc<SyncEngine>,
    status: SyncStatus,
    /// One pass runs at a time. It is never cancelled, so that no write stops halfway.
    is_busy: bool,
    waiting: Option<WaitingPass>,
    /// Backup and Sync was switched off, and the archive is to be forgotten.
    must_leave: bool,
    failures: u32,
    change_timer: Option<Task<()>>,
    next_pass: Option<Task<()>>,
    _settings_writer: Task<()>,
    _file_watcher: Task<()>,
    _settings_subscription: Option<Subscription>,
}

#[derive(Clone, Copy, Debug, Default)]
struct WaitingPass {
    winner: Option<Winner>,
    is_manual: bool,
}

pub fn init(fs: Arc<dyn Fs>, cx: &mut App) {
    let settings = BackupAndSyncSettings::get_global(cx).clone();
    let device_name = sysinfo::System::host_name().unwrap_or_else(|| "Unknown computer".into());
    let sync = cx.new(|cx| {
        let mut sync = BackupAndSync::new(
            fs.clone(),
            LocalPaths::of_this_computer(),
            Arc::new(archive::FileArchiveStorage(fs)),
            device_name,
            Arc::new(milliseconds_since_1970),
            cx,
        );
        sync._settings_subscription = Some(cx.observe_global::<SettingsStore>(
            |sync: &mut BackupAndSync, cx: &mut Context<BackupAndSync>| {
                let settings = BackupAndSyncSettings::get_global(cx).clone();
                sync.apply_settings(settings, cx);
            },
        ));
        sync.start(settings, cx);
        sync
    });

    let mut shown = None;
    cx.observe(&sync, move |sync, cx| {
        let attention = sync.read(cx).needs_attention();
        if attention != shown {
            shown = attention.clone();
            update_notification(attention, cx);
        }
    })
    .detach();
    cx.set_global(GlobalBackupAndSync(sync));

    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|_, _: &OpenSettings, window, cx| {
            window.dispatch_action(settings_page_action(), cx);
        });
        workspace.register_action(|_, _: &SyncNow, window, cx| {
            let is_started = BackupAndSync::global(cx)
                .is_some_and(|sync| sync.update(cx, |sync, cx| sync.sync_now(cx)));
            if !is_started {
                window.dispatch_action(settings_page_action(), cx);
            }
        });
    })
    .detach();
}

fn settings_page_action() -> Box<dyn gpui::Action> {
    Box::new(OpenSettingsPage {
        page: SETTINGS_PAGE.to_string(),
        target: None,
    })
}

fn update_notification(message: Option<SharedString>, cx: &mut App) {
    struct BackupAndSyncNotification;
    let id = NotificationId::unique::<BackupAndSyncNotification>();
    let Some(message) = message else {
        dismiss_app_notification(&id, cx);
        return;
    };
    show_app_notification(id, cx, move |cx| {
        let message = message.clone();
        cx.new(|cx| {
            MessageNotification::new(message, cx)
                .with_title(SETTINGS_PAGE)
                .primary_message("Open Settings")
                .primary_on_click(|window, cx| {
                    window.dispatch_action(settings_page_action(), cx);
                })
        })
    });
}

fn milliseconds_since_1970() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

fn time_from_milliseconds(milliseconds: u64) -> SystemTime {
    // Calendars end with the year 9999. A later time can only come from a broken archive.
    const YEAR_9999: u64 = 253_370_764_800_000;
    UNIX_EPOCH + Duration::from_millis(milliseconds.min(YEAR_9999))
}

impl BackupAndSync {
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalBackupAndSync>()
            .map(|global| global.0.clone())
    }

    fn new(
        fs: Arc<dyn Fs>,
        paths: LocalPaths,
        storage: Arc<dyn archive::ArchiveStorage>,
        device_name: String,
        now: sync_engine::Clock,
        cx: &mut Context<Self>,
    ) -> Self {
        let (write_settings, settings_writer) = settings_writer(fs.clone(), paths.clone(), cx);
        let file_watcher = watch_files(fs.clone(), paths.clone(), cx);
        Self {
            settings: BackupAndSyncSettings::default(),
            engine: Arc::new(SyncEngine {
                fs,
                storage,
                paths,
                executor: cx.background_executor().clone(),
                device_name,
                now,
                write_settings,
            }),
            status: SyncStatus::default(),
            is_busy: false,
            waiting: None,
            must_leave: false,
            failures: 0,
            change_timer: None,
            next_pass: None,
            _settings_writer: settings_writer,
            _file_watcher: file_watcher,
            _settings_subscription: None,
        }
    }

    pub fn status(&self) -> &SyncStatus {
        &self.status
    }

    pub fn can_sync(&self) -> bool {
        self.settings.enabled && self.settings.path.is_some()
    }

    /// Returns `false` when Backup and Sync is off or has no path.
    pub fn sync_now(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.can_sync() {
            return false;
        }
        self.request_pass(
            WaitingPass {
                winner: None,
                is_manual: true,
            },
            cx,
        );
        true
    }

    /// Answers `SyncStatus::question`.
    pub fn choose(&mut self, winner: Winner, cx: &mut Context<Self>) {
        self.request_pass(
            WaitingPass {
                winner: Some(winner),
                is_manual: true,
            },
            cx,
        );
    }

    fn start(&mut self, settings: BackupAndSyncSettings, cx: &mut Context<Self>) {
        // It can have been switched off in the settings file while Feather was not running.
        self.must_leave = !settings.enabled;
        self.settings = settings;
        self.settings_changed(cx);
    }

    fn apply_settings(&mut self, settings: BackupAndSyncSettings, cx: &mut Context<Self>) {
        if settings == self.settings {
            return;
        }
        self.must_leave = self.settings.enabled && !settings.enabled;
        if settings.path != self.settings.path {
            self.status = SyncStatus {
                is_syncing: self.status.is_syncing,
                ..Default::default()
            };
        }
        self.settings = settings;
        self.settings_changed(cx);
    }

    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        self.failures = 0;
        self.waiting = None;
        self.next_pass = None;
        self.change_timer = None;
        self.status.question = None;
        self.status.problem = None;
        if self.can_sync() {
            self.request_pass(WaitingPass::default(), cx);
        } else {
            self.status.kept_back.clear();
            if self.settings.enabled {
                self.status.problem = Some("Choose where the archive is stored.".into());
            }
            self.run_next(cx);
        }
        cx.notify();
    }

    fn files_changed(&mut self, cx: &mut Context<Self>) {
        if !self.can_sync() {
            return;
        }
        self.change_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHANGE_DELAY).await;
            this.update(cx, |this, cx| this.request_pass(WaitingPass::default(), cx))
                .log_err();
        }));
    }

    fn request_pass(&mut self, pass: WaitingPass, cx: &mut Context<Self>) {
        let waiting = self.waiting.get_or_insert_default();
        waiting.winner = pass.winner.or(waiting.winner);
        waiting.is_manual |= pass.is_manual;
        self.run_next(cx);
    }

    fn run_next(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        if self.must_leave {
            self.must_leave = false;
            self.is_busy = true;
            let engine = self.engine.clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move { engine.leave().await })
                    .await;
                if let Err(problem) = result {
                    log::error!("Backup and Sync: {}", problem.message());
                }
                this.update(cx, |this, cx| {
                    this.is_busy = false;
                    this.run_next(cx);
                })
                .log_err();
            })
            .detach();
            return;
        }
        if !self.can_sync() {
            return;
        }
        let (Some(pass), Some(archive_path)) = (self.waiting.take(), self.settings.path.clone())
        else {
            return;
        };

        self.is_busy = true;
        self.status.is_syncing = true;
        self.change_timer = None;
        self.next_pass = None;
        cx.notify();
        let engine = self.engine.clone();
        let request = SyncRequest {
            archive_path,
            categories: self.settings.categories.clone(),
            winner: pass.winner,
            is_manual: pass.is_manual,
        };
        cx.spawn(async move |this, cx| {
            let (request, result, last_synced_at) = cx
                .background_spawn(async move {
                    let result = engine.sync(&request).await;
                    let last_synced_at = match &result {
                        Ok(report) => Some(report.synced_at),
                        Err(_) => engine.last_synced_at(&request.archive_path).await,
                    };
                    (request, result, last_synced_at)
                })
                .await;
            this.update(cx, |this, cx| {
                this.pass_finished(&request, result, last_synced_at, cx)
            })
            .log_err();
        })
        .detach();
    }

    fn pass_finished(
        &mut self,
        request: &SyncRequest,
        result: Result<SyncReport, SyncProblem>,
        last_synced_at: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        self.is_busy = false;
        self.status.is_syncing = false;
        // The settings can have changed while the pass ran.
        if self.can_sync() && self.settings.path.as_ref() == Some(&request.archive_path) {
            self.status.last_synced_at = last_synced_at.map(time_from_milliseconds);
            self.status.problem = None;
            self.status.question = None;
            let delay = match result {
                Ok(report) => {
                    if !report.applied.is_empty() || !report.uploaded.is_empty() {
                        log::info!(
                            "Backup and Sync took over {:?} and wrote {:?}",
                            report.applied,
                            report.uploaded
                        );
                    }
                    self.failures = 0;
                    self.status.kept_back = report.kept_back;
                    SYNC_INTERVAL
                }
                Err(problem) => {
                    log::warn!("Backup and Sync: {}", problem.message());
                    self.status.problem = Some(problem.message().into());
                    if let SyncProblem::NeedsChoice {
                        devices,
                        changed_at,
                    } = problem
                    {
                        self.status.question = Some(ExistingArchive {
                            devices: devices.into_iter().collect(),
                            changed_at: time_from_milliseconds(changed_at),
                        });
                    }
                    let delay = FIRST_RETRY_DELAY * 2u32.saturating_pow(self.failures.min(10));
                    self.failures += 1;
                    delay.min(SYNC_INTERVAL)
                }
            };
            self.next_pass = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                this.update(cx, |this, cx| this.request_pass(WaitingPass::default(), cx))
                    .log_err();
            }));
        }
        self.run_next(cx);
        cx.notify();
    }

    /// The problems that do not go away by themselves.
    fn needs_attention(&self) -> Option<SharedString> {
        let is_lasting = self.status.question.is_some() || self.failures >= 3;
        self.status.problem.clone().filter(|_| is_lasting)
    }
}

/// Writes the settings file in the queue of the settings store, so that a write of the
/// settings dialog and one of the sync cannot overwrite each other.
fn settings_writer(
    fs: Arc<dyn Fs>,
    paths: LocalPaths,
    cx: &mut Context<BackupAndSync>,
) -> (SettingsWriter, Task<()>) {
    type Reply = oneshot::Sender<anyhow::Result<WriteOutcome>>;
    let (sender, mut receiver) = mpsc::unbounded::<(SettingsWrite, Reply)>();
    let task = cx.spawn(async move |_, cx| {
        while let Some((write, reply)) = receiver.next().await {
            let fs = fs.clone();
            let path = paths.settings.clone();
            cx.update(|cx| {
                cx.global::<SettingsStore>()
                    .run_in_settings_file_queue(move |cx| {
                        async move {
                            let result = cx
                                .background_spawn(async move {
                                    write_settings(fs.as_ref(), &path, &write).await
                                })
                                .await;
                            // Fails only when the pass that waits for it is gone.
                            reply.send(result).ok();
                            Ok(())
                        }
                        .boxed_local()
                    });
            });
        }
    });
    let writer: SettingsWriter = Arc::new(move |write| {
        let (reply, result) = oneshot::channel();
        let is_sent = sender.unbounded_send((write, reply));
        async move {
            is_sent
                .ok()
                .context("the settings can no longer be written")?;
            result
                .await
                .context("the settings can no longer be written")?
        }
        .boxed()
    });
    (writer, task)
}

fn watch_files(fs: Arc<dyn Fs>, paths: LocalPaths, cx: &mut Context<BackupAndSync>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let Some(folder) = paths.settings.parent().map(PathBuf::from) else {
            return;
        };
        let (mut events, watcher) = fs.watch(&folder, Duration::from_millis(500)).await;
        // These are watched with their parent on Windows and macOS only.
        for folder in [&paths.snippets, &paths.themes, &paths.keymaps] {
            if fs.is_dir(folder).await {
                watcher.add(folder).log_err();
            }
        }
        while let Some(events) = events.next().await {
            let is_synced = events.iter().any(|event| {
                event.kind == Some(PathEventKind::Rescan) || paths.is_synced_path(&event.path)
            });
            if is_synced && this.update(cx, |this, cx| this.files_changed(cx)).is_err() {
                break;
            }
        }
    })
}
