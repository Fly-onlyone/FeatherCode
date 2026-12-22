//! The window that opens from the icon.

mod page;
#[cfg(test)]
mod tests;

use std::{fs, path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result};
use assets::Assets;
use feather_material::AssetsWithFallback;
use feather_update::AvailableRelease;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, Application, AsyncApp, Bounds, Context, FocusHandle, Focusable,
    KeyBinding, Pixels, Size, Subscription, Task, WeakEntity, Window, WindowBounds, WindowKind,
    WindowOptions, actions, point, px, size,
};
use semver::Version;
use settings::{Settings as _, SettingsStore};
use theme::{SystemAppearance, ThemeRegistry};
use theme_settings::ThemeSettings;
use ui::SharedString;
use util::ResultExt as _;

use crate::{
    POPUP_MUTEX,
    backend::{OpenTarget, PreparedChange, SystemBackend, TrayBackend},
    processes::{self, SingleInstance},
    projects::Project,
};

actions!(
    feather_tray,
    [
        /// Moves the focus to the next control.
        FocusNext,
        /// Moves the focus to the previous control.
        FocusPrevious,
        /// Goes back, or closes the window.
        Dismiss
    ]
);

const KEY_CONTEXT: &str = "FeatherTray";
/// At the default size of the interface font. The window grows with the font.
const WINDOW_SIZE: Size<Pixels> = Size {
    width: px(400.),
    height: px(560.),
};
const DEFAULT_FONT_SIZE: Pixels = px(16.);
const LARGEST_SCALE: f32 = 1.5;
const MARGIN: Pixels = px(12.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Tools,
    Projects,
    Settings,
}

/// Shows the popup until it is closed. When one is open already, that one comes to the front.
pub fn run(application: Application, page: Page) -> Result<()> {
    let Some(_instance) = SingleInstance::acquire(POPUP_MUTEX)? else {
        let process_ids = processes::running(&std::env::current_exe()?)?;
        processes::bring_popup_to_front(&process_ids)?;
        return Ok(());
    };
    let backend = Arc::new(SystemBackend::new()?);
    application
        .with_assets(AssetsWithFallback(Assets))
        .run(move |cx| {
            if let Err(error) = open_window(backend, page, cx) {
                log::error!("failed to open the popup: {error:#}");
                cx.quit();
            }
        });
    Ok(())
}

fn open_window(backend: Arc<dyn TrayBackend>, page: Page, cx: &mut App) -> Result<()> {
    let version = release_channel::AppVersion::load(env!("CARGO_PKG_VERSION"), None, None);
    release_channel::init(version, cx);
    Assets.load_fonts(cx)?;
    settings::init(cx);
    read_ide_settings(cx).log_err();
    theme_settings::init(theme::LoadThemes::All(Box::new(Assets)), cx);
    load_custom_theme(cx);
    feather_material::init(cx);
    bind_keys(cx);

    let display = cx.primary_display().context("Windows reports no display")?;
    let font_size = ThemeSettings::get_global(cx).ui_font_size(cx);
    let scale = (font_size / DEFAULT_FONT_SIZE).clamp(1.0, LARGEST_SCALE);
    let bounds = popup_bounds(
        display.bounds(),
        display.visible_bounds(),
        size(WINDOW_SIZE.width * scale, WINDOW_SIZE.height * scale),
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display.id()),
        ..Default::default()
    };
    let window = cx.open_window(options, move |window, cx| {
        window.activate_window();
        cx.new(|cx| TrayPopup::new(backend, page, window, cx))
    });
    cx.spawn(async move |cx| {
        if let Err(error) = window.await {
            log::error!("failed to open the popup: {error:#}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
    Ok(())
}

fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", FocusPrevious, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some(KEY_CONTEXT)),
    ]);
}

fn read_ide_settings(cx: &mut App) -> Result<()> {
    let path = paths::settings_file();
    if !path.is_file() {
        return Ok(());
    }
    let contents =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    SettingsStore::update(cx, |store, cx| store.set_user_settings(&contents, cx))
        .result()
        .context("failed to use the IDE's settings")?;
    Ok(())
}

/// Finds the theme of the settings among the user's own themes and those of extensions, when it
/// is not one that the program contains.
fn load_custom_theme(cx: &mut App) {
    let registry = ThemeRegistry::global(cx);
    let theme_name = ThemeSettings::get_global(cx)
        .theme
        .name(SystemAppearance::global(cx).0);
    if registry.get(&theme_name.0).is_ok() {
        return;
    }
    for path in custom_theme_files() {
        fs::read(&path)
            .with_context(|| format!("failed to read {}", path.display()))
            .and_then(|contents| theme_settings::load_user_theme(&registry, &contents))
            .log_err();
    }
    theme_settings::reload_theme(cx);
}

fn custom_theme_files() -> Vec<PathBuf> {
    let entries = |folder: PathBuf| {
        fs::read_dir(folder)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.log_err()?.path()))
    };
    let extension_folders =
        entries(paths::extensions_dir().join("installed")).map(|folder| folder.join("themes"));
    std::iter::once(paths::themes_dir().clone())
        .chain(extension_folders)
        .flat_map(entries)
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect()
}

/// Places the popup in the corner of the work area that is next to the notification area: the
/// end of the taskbar, on whichever edge of the display that is.
fn popup_bounds(
    display: Bounds<Pixels>,
    work_area: Bounds<Pixels>,
    size: Size<Pixels>,
) -> Bounds<Pixels> {
    let size = Size {
        width: size.width.min(work_area.size.width - MARGIN * 2.),
        height: size.height.min(work_area.size.height - MARGIN * 2.),
    };
    let is_taskbar_left = work_area.left() > display.left();
    let is_taskbar_top = work_area.top() > display.top();
    let left = if is_taskbar_left {
        work_area.left() + MARGIN
    } else {
        work_area.right() - size.width - MARGIN
    };
    let top = if is_taskbar_top {
        work_area.top() + MARGIN
    } else {
        work_area.bottom() - size.height - MARGIN
    };
    Bounds::new(point(left, top), size)
}

enum Loadable<T> {
    Loading,
    Loaded(T),
    Failed(SharedString),
}

impl<T> Loadable<T> {
    fn from_result(result: Result<T>) -> Self {
        match result {
            Ok(value) => Self::Loaded(value),
            Err(error) => {
                log::warn!("{error:#}");
                Self::Failed(format!("{error:#}").into())
            }
        }
    }

    fn loaded(&self) -> Option<&T> {
        match self {
            Self::Loaded(value) => Some(value),
            Self::Loading | Self::Failed(_) => None,
        }
    }
}

/// A change of the installed version that the user has asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct VersionChange {
    release: AvailableRelease,
    is_roll_back: bool,
    /// Whether the IDE is open, so that the user agrees to its closing too.
    closes_ide: bool,
    has_database_copy: bool,
}

#[derive(Debug, PartialEq)]
enum Activity {
    Idle,
    /// Waits for the user's answer.
    Confirm(VersionChange),
    Downloading {
        version: Version,
        fraction: Option<f32>,
    },
    WaitingForIde,
    Starting,
    /// Tells why a change did not happen.
    Stopped(SharedString),
}

/// How the work on a change ended without an error.
#[derive(Debug, PartialEq)]
enum ChangeOutcome {
    Started,
    /// The IDE was opened after the user agreed to a change that did not mention it.
    IdeWasOpened,
    IdeStayedOpen,
}

pub struct TrayPopup {
    backend: Arc<dyn TrayBackend>,
    focus_handle: FocusHandle,
    page: Page,
    installed_version: Loadable<Version>,
    releases: Loadable<Vec<AvailableRelease>>,
    projects: Loadable<Vec<Project>>,
    starts_with_windows: bool,
    activity: Activity,
    /// A failure of something that is not a change of the version.
    problem: Option<SharedString>,
    was_active: bool,
    _change_task: Option<Task<()>>,
    _releases_task: Task<()>,
    _load_task: Task<()>,
    _activation: Subscription,
}

impl Focusable for TrayPopup {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TrayPopup {
    fn new(
        backend: Arc<dyn TrayBackend>,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let activation = cx.observe_window_activation(window, Self::window_activation_changed);
        let load_task = Self::load(backend.clone(), cx);
        let releases_task = Self::fetch_releases(backend.clone(), cx);
        Self {
            backend,
            focus_handle,
            page,
            installed_version: Loadable::Loading,
            releases: Loadable::Loading,
            projects: Loadable::Loading,
            starts_with_windows: false,
            activity: Activity::Idle,
            problem: None,
            was_active: window.is_window_active(),
            _change_task: None,
            _releases_task: releases_task,
            _load_task: load_task,
            _activation: activation,
        }
    }

    fn load(backend: Arc<dyn TrayBackend>, cx: &Context<Self>) -> Task<()> {
        let local_state = cx.background_spawn(async move {
            (
                backend.installed_version(),
                backend.projects(),
                backend.starts_with_windows(),
            )
        });
        cx.spawn(async move |this, cx| {
            let (installed_version, projects, starts_with_windows) = local_state.await;
            this.update(cx, |this, cx| {
                this.installed_version = Loadable::from_result(installed_version);
                this.projects = Loadable::from_result(projects);
                this.starts_with_windows = starts_with_windows;
                cx.notify();
            })
            .log_err();
        })
    }

    fn fetch_releases(backend: Arc<dyn TrayBackend>, cx: &Context<Self>) -> Task<()> {
        let releases = cx.background_spawn(backend.releases());
        cx.spawn(async move |this, cx| {
            let releases = releases.await;
            this.update(cx, |this, cx| {
                this.releases = Loadable::from_result(releases);
                cx.notify();
            })
            .log_err();
        })
    }

    fn fetch_releases_again(&mut self, cx: &mut Context<Self>) {
        self.releases = Loadable::Loading;
        self._releases_task = Self::fetch_releases(self.backend.clone(), cx);
        cx.notify();
    }

    /// The popup closes like a menu, but not while it works on something that would be lost.
    fn window_activation_changed(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        if window.is_window_active() {
            self.was_active = true;
        } else if self.was_active && !self.is_working() {
            window.remove_window();
        }
    }

    fn is_working(&self) -> bool {
        match self.activity {
            Activity::Downloading { .. } | Activity::WaitingForIde | Activity::Starting => true,
            Activity::Idle | Activity::Confirm(_) | Activity::Stopped(_) => false,
        }
    }

    fn focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
    }

    fn focus_previous(&mut self, _: &FocusPrevious, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_prev(cx);
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        match self.activity {
            Activity::Idle => window.remove_window(),
            Activity::Confirm(_)
            | Activity::Stopped(_)
            | Activity::Downloading { .. }
            | Activity::WaitingForIde => self.cancel_change(window, cx),
            // The other process is already on its way.
            Activity::Starting => {}
        }
    }

    fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        self.problem = None;
        cx.notify();
    }

    fn cancel_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._change_task = None;
        self.activity = Activity::Idle;
        // The focused button is gone.
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Opens something outside of the popup, and closes the popup when that worked.
    fn open(&mut self, target: OpenTarget, window: &mut Window, cx: &mut Context<Self>) {
        match self.backend.open(target) {
            Ok(()) => window.remove_window(),
            Err(error) => self.report_problem(&error, cx),
        }
    }

    fn report_problem(&mut self, error: &anyhow::Error, cx: &mut Context<Self>) {
        log::error!("{error:#}");
        self.problem = Some(format!("{error:#}").into());
        cx.notify();
    }

    fn set_starts_with_windows(&mut self, starts: bool, cx: &mut Context<Self>) {
        match self.backend.set_starts_with_windows(starts) {
            Ok(()) => {
                self.starts_with_windows = starts;
                self.problem = None;
                cx.notify();
            }
            Err(error) => self.report_problem(&error, cx),
        }
    }

    fn set_pinned(&mut self, project: &Project, pinned: bool, cx: &mut Context<Self>) {
        let result = self
            .backend
            .set_pinned(project, pinned)
            .and_then(|()| self.backend.projects());
        match result {
            Ok(projects) => {
                self.projects = Loadable::Loaded(projects);
                self.problem = None;
                cx.notify();
            }
            Err(error) => self.report_problem(&error, cx),
        }
    }

    /// Asks before the change of the version, and says what it does to an open IDE.
    fn ask_to_change(
        &mut self,
        release: AvailableRelease,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(installed_version) = self.installed_version.loaded() else {
            return;
        };
        let is_roll_back = release.version < *installed_version;
        match self.backend.ide_is_running() {
            Ok(closes_ide) => {
                self.activity = Activity::Confirm(VersionChange {
                    is_roll_back,
                    closes_ide,
                    has_database_copy: self.backend.has_database_copy(&release.version),
                    release,
                });
                self.problem = None;
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            Err(error) => self.report_problem(&error, cx),
        }
    }

    fn start_change(&mut self, change: VersionChange, window: &mut Window, cx: &mut Context<Self>) {
        self.activity = Activity::Downloading {
            version: change.release.version.clone(),
            fraction: None,
        };
        window.focus(&self.focus_handle, cx);
        let backend = self.backend.clone();
        self._change_task = Some(cx.spawn(async move |this, cx| {
            let result = Self::carry_out(&this, backend, &change, cx).await;
            this.update(cx, |this, cx| this.finish_change(result, change, cx))
                .log_err();
        }));
        cx.notify();
    }

    async fn carry_out(
        this: &WeakEntity<Self>,
        backend: Arc<dyn TrayBackend>,
        change: &VersionChange,
        cx: &mut AsyncApp,
    ) -> Result<ChangeOutcome> {
        let version = &change.release.version;
        let (progress_sender, mut progress) = mpsc::unbounded();
        let download =
            cx.background_spawn(backend.download(change.release.clone(), progress_sender));
        while let Some(fraction) = progress.next().await {
            this.update(cx, |this, cx| {
                this.activity = Activity::Downloading {
                    version: version.clone(),
                    fraction: Some(fraction),
                };
                cx.notify();
            })?;
        }
        let (installer, digest) = download.await?;

        let is_running = cx
            .background_spawn({
                let backend = backend.clone();
                async move { backend.ide_is_running() }
            })
            .await?;
        if is_running {
            if !change.closes_ide {
                return Ok(ChangeOutcome::IdeWasOpened);
            }
            Self::set_activity(this, Activity::WaitingForIde, cx)?;
            let has_closed = cx
                .background_spawn({
                    let backend = backend.clone();
                    async move { backend.close_ide() }
                })
                .await?;
            if !has_closed {
                return Ok(ChangeOutcome::IdeStayedOpen);
            }
        }

        Self::set_activity(this, Activity::Starting, cx)?;
        let prepared = PreparedChange {
            version: version.clone(),
            installer,
            digest,
            restores_database: change.is_roll_back,
            opens_ide: change.closes_ide,
        };
        cx.background_spawn(async move { backend.start_installation(prepared) })
            .await?;
        Ok(ChangeOutcome::Started)
    }

    fn set_activity(this: &WeakEntity<Self>, activity: Activity, cx: &mut AsyncApp) -> Result<()> {
        this.update(cx, |this, cx| {
            this.activity = activity;
            cx.notify();
        })
    }

    fn finish_change(
        &mut self,
        result: Result<ChangeOutcome>,
        change: VersionChange,
        cx: &mut Context<Self>,
    ) {
        self.activity = match result {
            Ok(ChangeOutcome::Started) => {
                cx.quit();
                return;
            }
            Ok(ChangeOutcome::IdeWasOpened) => Activity::Confirm(VersionChange {
                closes_ide: true,
                ..change
            }),
            Ok(ChangeOutcome::IdeStayedOpen) => Activity::Stopped(
                "Feather is still open, so nothing was changed. Close it and try again.".into(),
            ),
            Err(error) => {
                log::error!("failed to change the version: {error:#}");
                Activity::Stopped(format!("Nothing was changed. {error:#}").into())
            }
        };
        cx.notify();
    }
}
