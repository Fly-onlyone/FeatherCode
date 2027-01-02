//! The window that opens from the icon.

mod page;
mod search;
#[cfg(test)]
mod tests;

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use assets::Assets;
use feather_background::{BackgroundAgentState, BackgroundRequest};
use feather_material::AssetsWithFallback;
use feather_update::{AvailableRelease, UpdateHold};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, Application, AsyncApp, Bounds, ClipboardItem, Context, Entity,
    FocusHandle, Focusable, KeyBinding, Pixels, Point, ScrollHandle, Size, Subscription, Task,
    WeakEntity, Window, WindowBounds, WindowKind, WindowOptions, actions, point, px, size,
};
use semver::Version;
use settings::{Settings as _, SettingsStore};
use theme::{SystemAppearance, ThemeRegistry};
use theme_settings::ThemeSettings;
use ui::SharedString;
use util::ResultExt as _;

use self::search::SearchField;
use crate::{
    POPUP_MUTEX,
    backend::{OpenTarget, PreparedChange, SystemBackend, TrayBackend},
    installation::{CloseStep, CloseWait, IdeState, RunningSession},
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
        /// Closes the menu or the search, goes back, or closes the window.
        Dismiss,
        /// Shows the tools.
        ShowTools,
        /// Shows the projects.
        ShowProjects,
        /// Filters the shown page.
        StartSearch,
        /// Opens the menu of the focused row.
        ShowMenu
    ]
);

const KEY_CONTEXT: &str = "FeatherTray";
/// At the default size of the interface font. The window grows with the font.
const WINDOW_SIZE: Size<Pixels> = Size {
    width: px(440.),
    height: px(700.),
};
const DEFAULT_FONT_SIZE: Pixels = px(16.);
const LARGEST_SCALE: f32 = 2.;
const MARGIN: Pixels = px(12.);
/// How often the list of the running sessions is read again.
const AGENTS_REFRESH: Duration = Duration::from_secs(2);
/// How often a closing IDE is looked at.
const CLOSE_INTERVAL: Duration = Duration::from_millis(250);
/// As above, while it waits for its agents, which can take hours.
const AGENTS_WAIT_INTERVAL: Duration = Duration::from_secs(1);
/// A window of the IDE that opens sooner needs no message about it.
const OPENING_NOTE_DELAY: Duration = Duration::from_millis(400);
/// How long the popup waits for a window of the IDE.
const OPENING_LIMIT: Duration = Duration::from_secs(45);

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
    ThemeSettings::ignore_ide_zoom(cx);
    load_custom_theme(cx);
    feather_material::init(cx);
    bind_keys(cx);

    let display = cx.primary_display().context("Windows reports no display")?;
    let bounds = popup_bounds(display.bounds(), display.visible_bounds(), window_size(cx));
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

fn window_size(cx: &App) -> Size<Pixels> {
    let font_size = ThemeSettings::get_global(cx).ui_font_size(cx);
    let scale = (font_size / DEFAULT_FONT_SIZE).clamp(1.0, LARGEST_SCALE);
    size(WINDOW_SIZE.width * scale, WINDOW_SIZE.height * scale)
}

fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", FocusPrevious, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-1", ShowTools, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-2", ShowProjects, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-f", StartSearch, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-f10", ShowMenu, Some(KEY_CONTEXT)),
        KeyBinding::new("menu", ShowMenu, Some(KEY_CONTEXT)),
        KeyBinding::new("down", menu::SelectNext, Some(KEY_CONTEXT)),
        KeyBinding::new("up", menu::SelectPrevious, Some(KEY_CONTEXT)),
        // The popup does not load the IDE's keymap, which has the keys of the menus.
        KeyBinding::new("down", menu::SelectNext, Some("menu")),
        KeyBinding::new("up", menu::SelectPrevious, Some("menu")),
        KeyBinding::new("tab", menu::SelectNext, Some("menu")),
        KeyBinding::new("shift-tab", menu::SelectPrevious, Some("menu")),
        KeyBinding::new("home", menu::SelectFirst, Some("menu")),
        KeyBinding::new("end", menu::SelectLast, Some("menu")),
        KeyBinding::new("enter", menu::Confirm, Some("menu")),
        KeyBinding::new("space", menu::Confirm, Some("menu")),
        KeyBinding::new("escape", menu::Cancel, Some("menu")),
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
    /// For a roll back, the newest version that there is to turn away from.
    held_through: Option<Version>,
    /// Whether the IDE is open, so that the user agrees to its closing too.
    closes_ide: bool,
    has_database_copy: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Activity {
    Idle,
    /// The IDE was asked for a window. The popup closes when that window takes the focus.
    Opening {
        is_slow: bool,
    },
    /// Waits for the user's answer.
    Confirm(VersionChange),
    Downloading {
        version: Version,
        fraction: Option<f32>,
    },
    WaitingForIde,
    /// The IDE ends when this many agents in closed windows are done.
    WaitingForAgents(usize),
    /// Asks before Feather is closed for the uninstaller, when agents work in closed windows.
    ConfirmUninstall,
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

/// The closing of the IDE that a change waits for.
struct Closing {
    wait: CloseWait,
    /// The title of the button that ends the agents instead of waiting for them.
    now_button: &'static str,
}

struct Search {
    field: Entity<SearchField>,
    _changes: Subscription,
}

pub struct TrayPopup {
    backend: Arc<dyn TrayBackend>,
    focus_handle: FocusHandle,
    page: Page,
    /// Whether the list of the older versions is shown in place of the Tools page.
    shows_older_versions: bool,
    projects_folded: bool,
    search: Option<Search>,
    /// The rows that the last drawing has made focusable, in their order.
    rows: Vec<page::Row>,
    ide_texts: page::RowTexts,
    /// Of the list of the shown page. Only one of them is shown at a time.
    list_scroll: ScrollHandle,
    ide_is_running: bool,
    installed_version: Loadable<Version>,
    releases: Loadable<Vec<AvailableRelease>>,
    update_hold: Option<UpdateHold>,
    projects: Loadable<Vec<Project>>,
    starts_with_windows: bool,
    activity: Activity,
    closing: Option<Closing>,
    /// Those that wait for an answer come first, then those that work.
    running_sessions: Vec<RunningSession>,
    /// Why the sessions could not be read, so that the log says it once and not at every refresh.
    background_problem: Option<String>,
    /// A failure of something that is not a change of the version.
    problem: Option<SharedString>,
    was_active: bool,
    _opening_task: Option<Task<()>>,
    _change_task: Option<Task<()>>,
    /// None until the Tools page is shown: opening another page is no wish to connect.
    releases_task: Option<Task<()>>,
    _load_task: Task<()>,
    _sessions_task: Task<()>,
    _activation: Subscription,
    _focus_lost: Subscription,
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
        let releases_task =
            (page == Page::Tools).then(|| Self::look_for_releases(backend.clone(), cx));
        let sessions_task = Self::watch_running_sessions(backend.clone(), cx);
        // The row of an agent that has finished takes the focus with it.
        let focus_lost = cx.on_focus_lost(window, |this, window, cx| {
            window.focus(&this.focus_handle, cx);
        });
        Self {
            backend,
            focus_handle,
            page,
            shows_older_versions: false,
            projects_folded: false,
            search: None,
            rows: Vec::new(),
            ide_texts: page::RowTexts::default(),
            list_scroll: ScrollHandle::new(),
            ide_is_running: false,
            installed_version: Loadable::Loading,
            releases: Loadable::Loading,
            update_hold: None,
            projects: Loadable::Loading,
            starts_with_windows: false,
            activity: Activity::Idle,
            closing: None,
            running_sessions: Vec::new(),
            background_problem: None,
            problem: None,
            was_active: window.is_window_active(),
            _opening_task: None,
            _change_task: None,
            releases_task,
            _load_task: load_task,
            _sessions_task: sessions_task,
            _activation: activation,
            _focus_lost: focus_lost,
        }
    }

    fn load(backend: Arc<dyn TrayBackend>, cx: &Context<Self>) -> Task<()> {
        let local_state = cx.background_spawn(async move {
            (
                backend.installed_version(),
                backend.projects(),
                backend.starts_with_windows(),
                backend.update_hold(),
            )
        });
        cx.spawn(async move |this, cx| {
            let (installed_version, projects, starts_with_windows, update_hold) = local_state.await;
            this.update(cx, |this, cx| {
                this.installed_version = Loadable::from_result(installed_version);
                this.projects = Loadable::from_result(projects);
                this.starts_with_windows = starts_with_windows;
                this.update_hold = update_hold;
                cx.notify();
            })
            .log_err();
        })
    }

    /// Shows what the last check found, and only asks GitHub when that is old.
    fn look_for_releases(backend: Arc<dyn TrayBackend>, cx: &Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let known = cx
                .background_spawn({
                    let backend = backend.clone();
                    async move { backend.known_releases() }
                })
                .await;
            if let Some(known) = known {
                let is_recent = known.is_recent;
                let shown = this.update(cx, |this, cx| {
                    this.releases = Loadable::Loaded(known.releases);
                    cx.notify();
                });
                if is_recent || shown.is_err() {
                    return;
                }
            }
            let releases = cx.background_spawn(backend.releases()).await;
            this.update(cx, |this, cx| {
                match releases {
                    // What is known stays when the connection fails.
                    Err(error) if this.releases.loaded().is_some() => {
                        log::warn!("failed to check for updates: {error:#}");
                    }
                    releases => this.releases = Loadable::from_result(releases),
                }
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

    /// Runs as long as the popup is open.
    fn watch_running_sessions(backend: Arc<dyn TrayBackend>, cx: &Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let (sessions, ide_is_running) = cx
                    .background_spawn({
                        let backend = backend.clone();
                        async move { (backend.running_sessions(), backend.ide_is_running()) }
                    })
                    .await;
                let shown = this.update(cx, |this, cx| {
                    this.show_running_sessions(sessions, cx);
                    this.show_running(ide_is_running, cx);
                });
                if shown.is_err() {
                    // The popup is gone.
                    return;
                }
                cx.background_executor().timer(AGENTS_REFRESH).await;
            }
        })
    }

    fn show_running_sessions(
        &mut self,
        sessions: Result<Vec<RunningSession>>,
        cx: &mut Context<Self>,
    ) {
        let mut sessions = match sessions {
            Ok(sessions) => {
                self.background_problem = None;
                sessions
            }
            Err(error) => {
                let problem = format!("{error:#}");
                if self.background_problem.as_ref() != Some(&problem) {
                    log::warn!("failed to find the running sessions: {problem}");
                    self.background_problem = Some(problem);
                }
                Vec::new()
            }
        };
        sessions.sort_by_key(|session| match session.agent.state {
            BackgroundAgentState::WaitingForAnswer => 0,
            BackgroundAgentState::Working => 1,
            BackgroundAgentState::CommandsLeft { .. } => 2,
        });
        if self.running_sessions != sessions {
            self.running_sessions = sessions;
            cx.notify();
        }
    }

    fn show_running(&mut self, ide_is_running: Result<bool>, cx: &mut Context<Self>) {
        let ide_is_running = match ide_is_running {
            Ok(ide_is_running) => ide_is_running,
            // Only the dot depends on it, and this is asked every few seconds.
            Err(error) => {
                log::debug!("failed to find out whether Feather is open: {error:#}");
                false
            }
        };
        if self.ide_is_running != ide_is_running {
            self.ide_is_running = ide_is_running;
            cx.notify();
        }
    }

    fn send_to_ide(&mut self, request: BackgroundRequest, cx: &mut Context<Self>) {
        if self.is_opening() {
            return;
        }
        match self.backend.send_to_ide(request) {
            Ok(()) if matches!(request, BackgroundRequest::Open(_)) => self.wait_for_window(cx),
            Ok(()) => {
                self.problem = None;
                cx.notify();
            }
            Err(error) => self.report_problem(&error, cx),
        }
    }

    fn fetch_releases_again(&mut self, cx: &mut Context<Self>) {
        self.releases = Loadable::Loading;
        self.releases_task = Some(Self::fetch_releases(self.backend.clone(), cx));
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
            Activity::Downloading { .. }
            | Activity::WaitingForIde
            | Activity::WaitingForAgents(_)
            | Activity::Starting => true,
            Activity::Idle
            | Activity::Opening { .. }
            | Activity::Confirm(_)
            | Activity::ConfirmUninstall
            | Activity::Stopped(_) => false,
        }
    }

    fn focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
        self.scroll_to_focused_row(window, cx);
    }

    fn focus_previous(&mut self, _: &FocusPrevious, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_prev(cx);
        self.scroll_to_focused_row(window, cx);
    }

    fn focused_row(&self, window: &Window, cx: &App) -> Option<usize> {
        let focused = window.focused(cx)?;
        self.rows.iter().position(|row| row.is_focused_by(&focused))
    }

    fn scroll_to_focused_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let item = self
            .focused_row(window, cx)
            .and_then(|index| self.rows.get(index)?.item());
        if let Some(item) = item {
            self.list_scroll.scroll_to_item(item);
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &menu::SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.focused_row(window, cx) {
            Some(index) => (index + 1).min(self.rows.len().saturating_sub(1)),
            None => 0,
        };
        self.focus_row(next, window, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = match self.focused_row(window, cx) {
            Some(index) => index.saturating_sub(1),
            None => self.rows.len().saturating_sub(1),
        };
        self.focus_row(previous, window, cx);
    }

    fn focus_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(index) {
            window.focus(row.focus_handle(), cx);
            self.scroll_to_focused_row(window, cx);
        }
    }

    fn show_menu(&mut self, _: &ShowMenu, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self
            .focused_row(window, cx)
            .and_then(|index| self.rows.get(index))
        {
            row.show_menu(window, cx);
        }
    }

    /// Returns whether a menu was open.
    fn close_menus(&self, cx: &mut App) -> bool {
        let mut was_open = false;
        for row in &self.rows {
            was_open |= row.close_menu(cx);
        }
        was_open
    }

    fn show_tools(&mut self, _: &ShowTools, _: &mut Window, cx: &mut Context<Self>) {
        if self.activity == Activity::Idle {
            self.show_page(Page::Tools, cx);
        }
    }

    fn show_projects(&mut self, _: &ShowProjects, _: &mut Window, cx: &mut Context<Self>) {
        if self.activity == Activity::Idle {
            self.show_page(Page::Projects, cx);
        }
    }

    fn start_search(&mut self, _: &StartSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.activity != Activity::Idle {
            return;
        }
        // The settings have nothing to filter.
        if self.page == Page::Settings {
            self.show_page(Page::Tools, cx);
        }
        let field = match &self.search {
            Some(search) => search.field.clone(),
            None => {
                let field = cx.new(SearchField::new);
                let changes = cx.observe(&field, |this, _, cx| {
                    this.scroll_to_start();
                    cx.notify();
                });
                self.search = Some(Search {
                    field: field.clone(),
                    _changes: changes,
                });
                field
            }
        };
        window.focus(&field.focus_handle(cx), cx);
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search = None;
        self.scroll_to_start();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// What the shown page is filtered by, or nothing.
    fn query(&self, cx: &App) -> String {
        self.search
            .as_ref()
            .map(|search| search.field.read(cx).text().trim().to_string())
            .unwrap_or_default()
    }

    fn scroll_to_start(&self) {
        self.list_scroll.set_offset(Point::default());
    }

    fn set_shows_older_versions(
        &mut self,
        shows: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shows_older_versions = shows;
        self.scroll_to_start();
        // The focused row or button is gone.
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn toggle_projects_folded(&mut self, cx: &mut Context<Self>) {
        self.projects_folded = !self.projects_folded;
        cx.notify();
    }

    fn copy_path(&self, project: &Project, cx: &App) {
        let paths = project
            .folders
            .iter()
            .map(|folder| folder.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(paths));
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        match self.activity {
            // A menu with the focus takes Escape itself. This is for one that has not got it yet.
            Activity::Idle if self.close_menus(cx) => {}
            Activity::Idle if self.search.is_some() => self.close_search(window, cx),
            Activity::Idle if self.shows_older_versions => {
                self.set_shows_older_versions(false, window, cx);
            }
            Activity::Idle | Activity::Opening { .. } => window.remove_window(),
            Activity::Confirm(_)
            | Activity::ConfirmUninstall
            | Activity::Stopped(_)
            | Activity::Downloading { .. }
            | Activity::WaitingForIde
            | Activity::WaitingForAgents(_) => self.cancel_change(window, cx),
            // The other process is already on its way.
            Activity::Starting => {}
        }
    }

    fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        self.problem = None;
        self.shows_older_versions = false;
        if page == Page::Settings {
            self.search = None;
        }
        self.scroll_to_start();
        if page == Page::Tools && self.releases_task.is_none() {
            self.releases_task = Some(Self::look_for_releases(self.backend.clone(), cx));
        }
        cx.notify();
    }

    fn cancel_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._change_task = None;
        self.closing = None;
        self.activity = Activity::Idle;
        // The focused button is gone.
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Opens something outside of the popup, and closes the popup when that worked.
    fn open(&mut self, target: OpenTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_opening() {
            return;
        }
        let is_shown_by_ide = target.is_shown_by_ide();
        match self.backend.open(target) {
            Ok(()) if is_shown_by_ide => self.wait_for_window(cx),
            Ok(()) => window.remove_window(),
            Err(error) => self.report_problem(&error, cx),
        }
    }

    fn is_opening(&self) -> bool {
        matches!(self.activity, Activity::Opening { .. })
    }

    /// An IDE that has to be read back from the disk takes its time, and a popup that is gone at
    /// once looks like a click that did nothing.
    fn wait_for_window(&mut self, cx: &mut Context<Self>) {
        self.problem = None;
        self.activity = Activity::Opening { is_slow: false };
        cx.notify();
        self._opening_task = Some(cx.spawn(async move |this, cx| {
            for (delay, activity) in [
                (OPENING_NOTE_DELAY, Activity::Opening { is_slow: true }),
                (
                    OPENING_LIMIT,
                    Activity::Stopped(
                        "Feather has not opened a window yet. If it is only slow, the window \
                         still comes."
                            .into(),
                    ),
                ),
            ] {
                cx.background_executor().timer(delay).await;
                let is_shown = this.update(cx, |this, cx| {
                    this.activity = activity;
                    cx.notify();
                });
                if is_shown.is_err() {
                    return;
                }
            }
        }));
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
        let held_through = is_roll_back.then(|| {
            // The newest release may be one that was never installed, and going back turns
            // away from it too. The build metadata of the installed version is not compared.
            let mut left = installed_version.clone();
            left.build = semver::BuildMetadata::EMPTY;
            self.releases
                .loaded()
                .into_iter()
                .flatten()
                .map(|release| release.version.clone())
                .fold(left, Version::max)
        });
        match self.backend.ide_is_running() {
            Ok(closes_ide) => {
                self.activity = Activity::Confirm(VersionChange {
                    is_roll_back,
                    held_through,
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
            let now_button = if change.is_roll_back {
                "Go Back Now"
            } else {
                "Update Now"
            };
            if !Self::close_ide(this, &backend, now_button, cx).await? {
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
            held_through: change.held_through.clone(),
        };
        cx.background_spawn(async move { backend.start_installation(prepared) })
            .await?;
        Ok(ChangeOutcome::Started)
    }

    /// Closes the IDE and waits until it has ended, which takes as long as agents work in
    /// closed windows. Returns `false` when it stays open.
    async fn close_ide(
        this: &WeakEntity<Self>,
        backend: &Arc<dyn TrayBackend>,
        now_button: &'static str,
        cx: &mut AsyncApp,
    ) -> Result<bool> {
        this.update(cx, |this, cx| {
            this.closing = Some(Closing {
                wait: CloseWait::new(cx.background_executor().now()),
                now_button,
            });
            this.activity = Activity::WaitingForIde;
            cx.notify();
        })?;
        cx.background_spawn({
            let backend = backend.clone();
            async move { backend.close_ide_windows() }
        })
        .await?;
        loop {
            let ide = cx
                .background_spawn({
                    let backend = backend.clone();
                    async move { backend.ide_state() }
                })
                .await?;
            let step = this.update(cx, |this, cx| this.follow_close(&ide, cx))??;
            let interval = match step {
                CloseStep::Closed => return Ok(true),
                CloseStep::StayedOpen => return Ok(false),
                CloseStep::Closing => CLOSE_INTERVAL,
                CloseStep::WaitingForAgents(_) => AGENTS_WAIT_INTERVAL,
            };
            cx.background_executor().timer(interval).await;
        }
    }

    fn follow_close(&mut self, ide: &IdeState, cx: &mut Context<Self>) -> Result<CloseStep> {
        let closing = self.closing.as_mut().context("nothing waits for Feather")?;
        let step = closing.wait.step(cx.background_executor().now(), ide);
        let activity = match step {
            CloseStep::WaitingForAgents(count) => Activity::WaitingForAgents(count),
            CloseStep::Closing | CloseStep::Closed | CloseStep::StayedOpen => {
                Activity::WaitingForIde
            }
        };
        if self.activity != activity {
            self.activity = activity;
            cx.notify();
        }
        Ok(step)
    }

    /// Ends the agents that the change waits for. The IDE saves their sessions and exits.
    fn end_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(closing) = self.closing.as_mut() else {
            return;
        };
        closing.wait.end_agents(cx.background_executor().now());
        self.activity = Activity::WaitingForIde;
        // The focused button is gone.
        window.focus(&self.focus_handle, cx);
        // An IDE that does not get this stays open, and the wait then ends as it always does.
        if let Err(error) = self.backend.send_to_ide(BackgroundRequest::ExitNow) {
            log::error!("failed to end the agents: {error:#}");
        }
        cx.notify();
    }

    /// The uninstaller asks the user to close Feather, which nobody can do with a hidden window.
    fn ask_to_uninstall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.backend.background_agents() {
            Ok(agents) if !agents.is_empty() => {
                self.activity = Activity::ConfirmUninstall;
                self.problem = None;
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            Ok(_) => self.open(OpenTarget::Uninstaller, window, cx),
            // A stale or broken status is no reason to keep the user from uninstalling.
            Err(error) => {
                log::warn!("{error:#}");
                self.open(OpenTarget::Uninstaller, window, cx);
            }
        }
    }

    fn start_uninstall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activity = Activity::WaitingForIde;
        window.focus(&self.focus_handle, cx);
        let backend = self.backend.clone();
        self._change_task = Some(cx.spawn(async move |this, cx| {
            let result = Self::uninstall(&this, backend, cx).await;
            this.update(cx, |this, cx| this.finish_uninstall(result, cx))
                .log_err();
        }));
        cx.notify();
    }

    /// Returns `false` when the IDE stays open.
    async fn uninstall(
        this: &WeakEntity<Self>,
        backend: Arc<dyn TrayBackend>,
        cx: &mut AsyncApp,
    ) -> Result<bool> {
        if !Self::close_ide(this, &backend, "Uninstall Now", cx).await? {
            return Ok(false);
        }
        cx.background_spawn(async move { backend.open(OpenTarget::Uninstaller) })
            .await?;
        Ok(true)
    }

    fn finish_uninstall(&mut self, result: Result<bool>, cx: &mut Context<Self>) {
        self.activity = match result {
            Ok(true) => {
                cx.quit();
                return;
            }
            Ok(false) => Activity::Stopped(
                "Feather is still open, so it was not uninstalled. Close it and try again.".into(),
            ),
            Err(error) => {
                log::error!("failed to uninstall: {error:#}");
                Activity::Stopped(format!("Feather was not uninstalled. {error:#}").into())
            }
        };
        cx.notify();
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
