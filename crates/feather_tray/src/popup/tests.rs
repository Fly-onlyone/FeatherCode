use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::anyhow;
use feather_background::{BackgroundAgent, BackgroundAgentState, UNKNOWN_JOBS};
use feather_update::{InstallerChecksum, Sha256Digest};
use futures::{FutureExt as _, channel::mpsc::UnboundedSender, future::BoxFuture};
use gpui::{
    Entity, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext,
};
use std::{cell::Cell, rc::Rc};

use super::{
    page::{RowKey, note_of_roll_back, notes_while_waiting, state_in_words},
    *,
};
use crate::releases::KnownReleases;

#[derive(Default)]
struct FakeState {
    ide_is_running: bool,
    ide_refuses_to_close: bool,
    /// Agents that keep the IDE running without a window once it is asked to close.
    agents: Vec<BackgroundAgent>,
    /// Agents of windows that are open.
    open_agents: Vec<BackgroundAgent>,
    /// An IDE from before the requests, or one that does not answer them.
    ide_ignores_requests: bool,
    requests: Vec<BackgroundRequest>,
    status_error: Option<&'static str>,
    download_error: Option<&'static str>,
    releases_error: Option<&'static str>,
    pinned: Vec<Project>,
    /// Recent projects besides the one that there always is.
    more_recent: Vec<&'static str>,
    starts_with_windows: bool,
    opened: Vec<OpenTarget>,
    started: Vec<PreparedChange>,
    release_requests: usize,
    /// Whether the last check is recent. `None` when there was none.
    last_check_is_recent: Option<bool>,
    held_through: Option<&'static str>,
}

struct FakeBackend {
    installed_version: &'static str,
    state: Mutex<FakeState>,
}

impl FakeBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            installed_version: "0.1.0-pre.3+stable.abc",
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn release(version: &str) -> AvailableRelease {
    AvailableRelease {
        version: Version::parse(version).unwrap(),
        installer_name: "FeatherCode-x86_64.exe".to_string(),
        installer_url: format!("https://test.example/{version}.exe"),
        checksum: InstallerChecksum::Digest(digest()),
    }
}

fn digest() -> Sha256Digest {
    Sha256Digest::of(b"installer")
}

fn project(name: &str, pinned: bool) -> Project {
    Project {
        folders: vec![PathBuf::from(format!(r"D:\{name}"))],
        pinned,
    }
}

impl TrayBackend for FakeBackend {
    fn installed_version(&self) -> Result<Version> {
        Ok(self.installed_version.parse()?)
    }

    fn known_releases(&self) -> Option<KnownReleases> {
        let is_recent = self.state().last_check_is_recent?;
        Some(KnownReleases {
            releases: vec![release("0.1.0-pre.3")],
            is_recent,
        })
    }

    fn releases(&self) -> BoxFuture<'static, Result<Vec<AvailableRelease>>> {
        let mut state = self.state();
        state.release_requests += 1;
        let result = match state.releases_error {
            Some(error) => Err(anyhow!(error)),
            None => Ok(["0.1.0-pre.4", "0.1.0-pre.3", "0.1.0-pre.2"]
                .map(release)
                .to_vec()),
        };
        async move { result }.boxed()
    }

    fn download(
        &self,
        release: AvailableRelease,
        progress: UnboundedSender<f32>,
    ) -> BoxFuture<'static, Result<(PathBuf, Sha256Digest)>> {
        let error = self.state().download_error;
        async move {
            progress.unbounded_send(0.5)?;
            match error {
                Some(error) => Err(anyhow!(error)),
                None => Ok((PathBuf::from(format!("{}.exe", release.version)), digest())),
            }
        }
        .boxed()
    }

    fn ide_is_running(&self) -> Result<bool> {
        Ok(self.state().ide_is_running)
    }

    fn close_ide_windows(&self) -> Result<()> {
        let mut state = self.state();
        state.ide_is_running = state.ide_refuses_to_close || !state.agents.is_empty();
        Ok(())
    }

    fn ide_state(&self) -> Result<IdeState> {
        let state = self.state();
        Ok(IdeState {
            is_running: state.ide_is_running,
            has_window: state.ide_refuses_to_close,
            is_asking: false,
            hidden_agents: state.agents.len(),
        })
    }

    fn background_agents(&self) -> Result<Vec<BackgroundAgent>> {
        let state = self.state();
        match state.status_error {
            Some(error) => Err(anyhow!(error)),
            None => Ok(state.agents.clone()),
        }
    }

    fn running_sessions(&self) -> Result<Vec<RunningSession>> {
        let state = self.state();
        if let Some(error) = state.status_error {
            return Err(anyhow!(error));
        }
        let closed = state
            .agents
            .iter()
            .map(|agent| running(agent.clone(), true));
        let open = state
            .open_agents
            .iter()
            .map(|agent| running(agent.clone(), false));
        Ok(closed.chain(open).collect())
    }

    fn send_to_ide(&self, request: BackgroundRequest) -> Result<()> {
        let mut state = self.state();
        state.requests.push(request);
        if request == BackgroundRequest::ExitNow && !state.ide_ignores_requests {
            state.agents.clear();
            state.ide_is_running = false;
        }
        Ok(())
    }

    fn has_database_copy(&self, version: &Version) -> bool {
        version.to_string() == "0.1.0-pre.2"
    }

    fn update_hold(&self) -> Option<UpdateHold> {
        let through = Version::parse(self.state().held_through?).unwrap();
        Some(UpdateHold { through })
    }

    fn start_installation(&self, change: PreparedChange) -> Result<()> {
        self.state().started.push(change);
        Ok(())
    }

    fn projects(&self) -> Result<Vec<Project>> {
        let state = self.state();
        let mut projects = state.pinned.clone();
        for name in std::iter::once("recent project").chain(state.more_recent.iter().copied()) {
            let recent = project(name, false);
            if !state
                .pinned
                .iter()
                .any(|pinned| pinned.folders == recent.folders)
            {
                projects.push(recent);
            }
        }
        Ok(projects)
    }

    fn set_pinned(&self, project: &Project, pinned: bool) -> Result<()> {
        let mut state = self.state();
        state
            .pinned
            .retain(|other| other.folders != project.folders);
        if pinned {
            state.pinned.push(Project {
                pinned: true,
                ..project.clone()
            });
        }
        Ok(())
    }

    fn open(&self, target: OpenTarget) -> Result<()> {
        self.state().opened.push(target);
        Ok(())
    }

    fn starts_with_windows(&self) -> bool {
        self.state().starts_with_windows
    }

    fn set_starts_with_windows(&self, starts: bool) -> Result<()> {
        self.state().starts_with_windows = starts;
        Ok(())
    }
}

fn agent(id: u64, state: BackgroundAgentState) -> BackgroundAgent {
    BackgroundAgent {
        id,
        agent: "Claude Code".into(),
        session: format!("Session {id}"),
        project: "shop".into(),
        state,
    }
}

fn running(agent: BackgroundAgent, is_window_closed: bool) -> RunningSession {
    RunningSession {
        agent,
        is_window_closed,
    }
}

/// An IDE with two agents that work in closed windows.
fn backend_with_hidden_agents() -> Arc<FakeBackend> {
    let backend = FakeBackend::new();
    {
        let mut state = backend.state();
        state.ide_is_running = true;
        state.agents = vec![
            agent(1, BackgroundAgentState::Working),
            agent(2, BackgroundAgentState::WaitingForAnswer),
        ];
    }
    backend
}

fn pass_time(seconds: u64, cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(seconds));
    cx.run_until_parked();
}

fn assert_waits_for_agents(popup: &Entity<TrayPopup>, count: usize, cx: &mut VisualTestContext) {
    popup.read_with(cx, |popup, _| {
        assert_eq!(popup.activity, Activity::WaitingForAgents(count));
    });
}

fn open_popup<'a>(
    backend: &Arc<FakeBackend>,
    page: Page,
    cx: &'a mut TestAppContext,
) -> (Entity<TrayPopup>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        feather_material::init(cx);
        bind_keys(cx);
    });
    let backend: Arc<dyn TrayBackend> = backend.clone();
    let (popup, cx) = cx.add_window_view(|window, cx| TrayPopup::new(backend, page, window, cx));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (popup, cx)
}

#[gpui::test]
fn the_zoom_of_the_ide_does_not_change_the_popup(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (_, cx) = open_popup(&backend, Page::Tools, cx);
    let mut sizes_at = |zoom: u32, font_size: f32| {
        cx.update(|_, cx| {
            SettingsStore::update(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.ide_zoom = Some(zoom);
                    settings.theme.ui_font_size = Some(font_size.into());
                });
            });
            ThemeSettings::ignore_ide_zoom(cx);
            cx.refresh_windows();
        });
        cx.run_until_parked();
        cx.update(|window, cx| (window_size(cx), window.rem_size()))
    };

    for zoom in [75, 100, 200] {
        assert_eq!(sizes_at(zoom, 16.), (WINDOW_SIZE, px(16.)), "{zoom}");
    }
    assert_eq!(sizes_at(200, 20.), (size(px(550.), px(875.)), px(20.)));
}

fn press_enter(cx: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
}

fn row_keys(popup: &Entity<TrayPopup>, cx: &mut VisualTestContext) -> Vec<RowKey> {
    popup.read_with(cx, |popup, _| {
        popup.rows.iter().map(|row| row.key().clone()).collect()
    })
}

fn project_key(name: &str) -> RowKey {
    RowKey::Project(project(name, false).folders)
}

fn opened_project(name: &str) -> OpenTarget {
    OpenTarget::Project(project(name, false).folders)
}

/// A menu takes the focus in the second frame after it opens.
fn draw_menu(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
        });
        cx.run_until_parked();
    }
}

fn menu_is_open(popup: &Entity<TrayPopup>, cx: &mut VisualTestContext) -> bool {
    popup.update(cx, |popup, _| {
        popup.rows.iter().any(page::Row::is_menu_open)
    })
}

fn ask_to_change(popup: &Entity<TrayPopup>, version: &str, cx: &mut VisualTestContext) {
    popup.update_in(cx, |popup, window, cx| {
        popup.ask_to_change(release(version), window, cx);
    });
    cx.run_until_parked();
}

/// Answers the open question the way its button does.
fn accept(popup: &Entity<TrayPopup>, cx: &mut VisualTestContext) {
    popup.update_in(cx, |popup, window, cx| {
        let Activity::Confirm(change) = &popup.activity else {
            panic!("no question is open: {:?}", popup.activity);
        };
        popup.start_change(change.clone(), window, cx);
    });
    cx.run_until_parked();
}

fn prepared(version: &str, restores_database: bool, opens_ide: bool) -> PreparedChange {
    PreparedChange {
        version: Version::parse(version).unwrap(),
        installer: PathBuf::from(format!("{version}.exe")),
        digest: digest(),
        restores_database,
        opens_ide,
        // Going back turns away from the newest release there is.
        held_through: restores_database.then(|| Version::parse("0.1.0-pre.4").unwrap()),
    }
}

#[gpui::test]
fn every_page_can_be_drawn(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().pinned = vec![project("pinned project", true)];
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    popup.read_with(cx, |popup, _| {
        assert_eq!(
            popup.installed_version.loaded().map(Version::to_string),
            Some("0.1.0-pre.3+stable.abc".to_string())
        );
        assert_eq!(popup.releases.loaded().map(Vec::len), Some(3));
        assert_eq!(popup.projects.loaded().map(Vec::len), Some(2));
    });
    for page in [Page::Projects, Page::Settings, Page::Tools] {
        popup.update(cx, |popup, cx| popup.show_page(page, cx));
        cx.run_until_parked();
    }
    popup.update_in(cx, |popup, window, cx| {
        popup.set_shows_older_versions(true, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        row_keys(&popup, cx),
        [RowKey::OlderVersion(release("0.1.0-pre.2").version)]
    );
    popup.update(cx, |popup, cx| popup.show_page(Page::Tools, cx));
    backend.state().agents = vec![agent(
        1,
        BackgroundAgentState::CommandsLeft {
            commands: vec!["npm run dev".into()],
            jobs: vec!["Check the build, every hour at :23".into()],
            kept: Vec::new(),
        },
    )];
    pass_time(2, cx);
    popup.read_with(cx, |popup, _| assert_eq!(popup.running_sessions.len(), 1));
    for activity in [
        Activity::WaitingForAgents(2),
        Activity::ConfirmUninstall,
        Activity::Opening { is_slow: false },
        Activity::Opening { is_slow: true },
        Activity::Downloading {
            version: Version::new(1, 0, 0),
            fraction: Some(0.5),
        },
        Activity::WaitingForIde,
        Activity::Starting,
        Activity::Stopped("A reason".into()),
    ] {
        popup.update(cx, |popup, cx| {
            popup.activity = activity;
            cx.notify();
        });
        cx.run_until_parked();
    }
}

#[gpui::test]
fn the_keyboard_reaches_the_buttons(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    // The gear comes first, then the pages: Tools, then Projects.
    cx.simulate_keystrokes("tab tab tab");
    press_enter(cx);
    popup.read_with(cx, |popup, _| assert_eq!(popup.page, Page::Projects));

    // The search, the head of the section, then the first project.
    cx.simulate_keystrokes("tab tab tab");
    press_enter(cx);
    assert_eq!(backend.state().opened, [opened_project("recent project")]);
    assert_closes_for_the_window_that_opens(cx);
}

fn assert_closes_for_the_window_that_opens(cx: &mut VisualTestContext) {
    assert_eq!(cx.windows().len(), 1, "the user sees that something opens");
    cx.deactivate_window();
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn a_slow_ide_is_said_to_open_and_a_silent_one_not_to_answer(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);
    cx.simulate_keystrokes("down down");
    press_enter(cx);
    popup.read_with(cx, |popup, _| {
        assert_eq!(popup.activity, Activity::Opening { is_slow: false });
    });

    // Another click meanwhile does not open it twice.
    popup.update_in(cx, |popup, window, cx| {
        popup.open(OpenTarget::Ide, window, cx);
        popup.send_to_ide(BackgroundRequest::Open(1), cx);
    });
    assert_eq!(backend.state().opened, [opened_project("recent project")]);
    assert!(backend.state().requests.is_empty());

    pass_time(1, cx);
    popup.read_with(cx, |popup, _| {
        assert_eq!(popup.activity, Activity::Opening { is_slow: true });
    });
    pass_time(OPENING_LIMIT.as_secs(), cx);
    popup.read_with(cx, |popup, _| {
        assert!(matches!(popup.activity, Activity::Stopped(_)));
    });
    cx.simulate_keystrokes("escape");
    popup.read_with(cx, |popup, _| assert_eq!(popup.activity, Activity::Idle));
}

#[gpui::test]
fn a_folder_in_explorer_closes_the_popup_at_once(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    popup.update_in(cx, |popup, window, cx| {
        popup.open(OpenTarget::InstallFolder, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn escape_goes_back_and_then_closes(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    ask_to_change(&popup, "0.1.0-pre.4", cx);

    cx.simulate_keystrokes("escape");
    popup.read_with(cx, |popup, _| assert_eq!(popup.activity, Activity::Idle));
    assert!(backend.state().started.is_empty());

    cx.simulate_keystrokes("escape");
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn the_popup_closes_when_it_loses_the_focus(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (_popup, cx) = open_popup(&backend, Page::Tools, cx);
    cx.deactivate_window();
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn the_popup_stays_open_while_it_works(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    popup.update(cx, |popup, _| popup.activity = Activity::WaitingForIde);
    cx.deactivate_window();
    assert_eq!(cx.windows().len(), 1);
}

#[gpui::test]
fn an_update_is_downloaded_and_started(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    ask_to_change(&popup, "0.1.0-pre.4", cx);
    popup.read_with(cx, |popup, _| {
        assert_eq!(
            popup.activity,
            Activity::Confirm(VersionChange {
                release: release("0.1.0-pre.4"),
                is_roll_back: false,
                held_through: None,
                closes_ide: false,
                has_database_copy: false,
            })
        );
    });
    assert!(backend.state().started.is_empty());

    accept(&popup, cx);
    assert_eq!(
        backend.state().started,
        [prepared("0.1.0-pre.4", false, false)]
    );
}

#[gpui::test]
fn a_roll_back_closes_the_ide_and_restores_its_database(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().ide_is_running = true;
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    ask_to_change(&popup, "0.1.0-pre.2", cx);
    popup.read_with(cx, |popup, _| {
        assert_eq!(
            popup.activity,
            Activity::Confirm(VersionChange {
                release: release("0.1.0-pre.2"),
                is_roll_back: true,
                held_through: Some(Version::parse("0.1.0-pre.4").unwrap()),
                closes_ide: true,
                has_database_copy: true,
            })
        );
    });
    assert!(
        backend.state().ide_is_running,
        "the user has not agreed yet"
    );

    accept(&popup, cx);
    assert!(!backend.state().ide_is_running);
    assert_eq!(
        backend.state().started,
        [prepared("0.1.0-pre.2", true, true)]
    );
}

#[gpui::test]
fn nothing_is_installed_when_the_ide_stays_open(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    {
        let mut state = backend.state();
        state.ide_is_running = true;
        state.ide_refuses_to_close = true;
    }
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    ask_to_change(&popup, "0.1.0-pre.4", cx);
    accept(&popup, cx);
    pass_time(31, cx);

    assert!(backend.state().started.is_empty());
    popup.read_with(cx, |popup, _| {
        assert!(matches!(popup.activity, Activity::Stopped(_)));
    });
}

#[gpui::test]
fn an_ide_that_opens_during_the_download_is_not_closed_unasked(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    ask_to_change(&popup, "0.1.0-pre.4", cx);
    backend.state().ide_is_running = true;

    accept(&popup, cx);
    assert!(backend.state().ide_is_running);
    assert!(backend.state().started.is_empty());

    // The question is asked again, and now mentions the IDE.
    accept(&popup, cx);
    assert!(!backend.state().ide_is_running);
    assert_eq!(
        backend.state().started,
        [prepared("0.1.0-pre.4", false, true)]
    );
}

#[gpui::test]
fn a_rejected_download_is_reported(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().download_error = Some("the download does not match its checksum");
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    ask_to_change(&popup, "0.1.0-pre.4", cx);
    accept(&popup, cx);

    assert!(backend.state().started.is_empty());
    popup.read_with(cx, |popup, _| {
        let Activity::Stopped(reason) = &popup.activity else {
            panic!("unexpected activity: {:?}", popup.activity);
        };
        assert!(reason.contains("does not match its checksum"), "{reason}");
    });
}

#[gpui::test]
fn a_failed_check_can_be_repeated(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().releases_error = Some("no connection");
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    popup.read_with(cx, |popup, _| {
        assert!(matches!(popup.releases, Loadable::Failed(_)));
    });

    backend.state().releases_error = None;
    popup.update(cx, |popup, cx| popup.fetch_releases_again(cx));
    cx.run_until_parked();

    popup.read_with(cx, |popup, _| assert!(popup.releases.loaded().is_some()));
    assert_eq!(backend.state().release_requests, 2);
}

#[gpui::test]
fn opening_the_window_does_not_ask_github_every_time(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().last_check_is_recent = Some(true);
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    let count = |popup: &TrayPopup, _: &App| popup.releases.loaded().map(Vec::len);
    assert_eq!(popup.read_with(cx, count), Some(1));
    assert_eq!(backend.state().release_requests, 0);

    // The user asks for it.
    popup.update(cx, |popup, cx| popup.fetch_releases_again(cx));
    cx.run_until_parked();
    assert_eq!(popup.read_with(cx, count), Some(3));
    assert_eq!(backend.state().release_requests, 1);
}

#[gpui::test]
fn an_old_check_is_shown_until_the_new_one_has_an_answer(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    {
        let mut state = backend.state();
        state.last_check_is_recent = Some(false);
        state.releases_error = Some("no connection");
    }
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    assert_eq!(backend.state().release_requests, 1);
    popup.read_with(cx, |popup, _| {
        assert_eq!(popup.releases.loaded().map(Vec::len), Some(1));
    });
}

#[gpui::test]
fn only_the_tools_page_asks_github(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Settings, cx);
    popup.update(cx, |popup, cx| popup.show_page(Page::Projects, cx));
    cx.run_until_parked();
    assert_eq!(backend.state().release_requests, 0);

    for page in [Page::Tools, Page::Settings, Page::Tools] {
        popup.update(cx, |popup, cx| popup.show_page(page, cx));
        cx.run_until_parked();
    }
    assert_eq!(backend.state().release_requests, 1);
    popup.read_with(cx, |popup, _| assert!(popup.releases.loaded().is_some()));
}

#[gpui::test]
fn the_tools_page_knows_what_going_back_holds_back(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().held_through = Some("0.1.0-pre.4");
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    popup.read_with(cx, |popup, _| {
        let hold = popup.update_hold.as_ref().unwrap();
        assert!(hold.holds_back(&release("0.1.0-pre.4").version));
        assert!(!hold.holds_back(&release("0.1.0-pre.5").version));
    });
}

#[gpui::test]
fn projects_can_be_pinned(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);
    popup.update(cx, |popup, cx| {
        popup.set_pinned(&project("recent project", false), true, cx);
    });
    cx.run_until_parked();

    assert_eq!(backend.state().pinned, [project("recent project", true)]);
    popup.read_with(cx, |popup, _| {
        assert_eq!(
            popup
                .projects
                .loaded()
                .and_then(|projects| projects.first()),
            Some(&project("recent project", true))
        );
    });
}

#[gpui::test]
fn the_start_with_windows_follows_the_switch(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Settings, cx);
    popup.update(cx, |popup, cx| popup.set_starts_with_windows(true, cx));
    cx.run_until_parked();

    assert!(backend.state().starts_with_windows);
    popup.read_with(cx, |popup, _| assert!(popup.starts_with_windows));
}

#[gpui::test]
fn an_update_waits_until_the_agents_finish(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    ask_to_change(&popup, "0.1.0-pre.4", cx);
    accept(&popup, cx);
    assert_waits_for_agents(&popup, 2, cx);

    // Longer than a closing may take otherwise.
    pass_time(600, cx);
    backend.state().agents.pop();
    pass_time(1, cx);
    assert_waits_for_agents(&popup, 1, cx);
    assert!(backend.state().started.is_empty());

    {
        let mut state = backend.state();
        state.agents.clear();
        state.ide_is_running = false;
    }
    pass_time(1, cx);
    assert_eq!(
        backend.state().started,
        [prepared("0.1.0-pre.4", false, true)]
    );
    assert!(backend.state().requests.is_empty());
}

#[gpui::test]
fn an_update_says_that_kept_sessions_hold_it_back(cx: &mut TestAppContext) {
    let kept = |id| {
        let text = "Kept running by you".to_string();
        let state = BackgroundAgentState::CommandsLeft {
            commands: Vec::new(),
            jobs: vec![text.clone()],
            kept: vec![text],
        };
        agent(id, state)
    };
    let backend = backend_with_hidden_agents();
    backend.state().agents.push(kept(3));
    // Its window closes with Feather, so nothing waits for it.
    backend.state().open_agents = vec![kept(4)];
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    ask_to_change(&popup, "0.1.0-pre.4", cx);
    accept(&popup, cx);
    assert_waits_for_agents(&popup, 3, cx);
    popup.read_with(cx, |popup, _| assert_eq!(popup.kept_sessions(), 1));

    assert_eq!(
        notes_while_waiting(1, "Update Now"),
        [
            "1 session is kept running. Feather does not close by itself while a session is kept.",
            "“Update Now” ends all agents in closed windows, the kept ones too. Their \
             conversations are saved first.",
        ]
    );
    assert!(notes_while_waiting(2, "Go Back Now")[0].starts_with("2 sessions are kept running."));
    assert!(!notes_while_waiting(0, "Update Now")[0].contains("kept"));
}

#[test]
fn going_back_says_what_the_copy_of_the_database_replaces() {
    for has_copy in [true, false] {
        let note = note_of_roll_back(has_copy);
        for part in ["agent sessions", "recent projects", "window layouts"] {
            assert!(note.contains(part), "no {part} in: {note}");
        }
    }
    // The copy is from the download of the update, which can be days before the restart.
    assert!(note_of_roll_back(true).contains("before the update"));
}

#[gpui::test]
fn update_now_ends_the_agents_and_goes_on(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    ask_to_change(&popup, "0.1.0-pre.4", cx);
    accept(&popup, cx);

    popup.update_in(cx, |popup, window, cx| popup.end_agents(window, cx));
    pass_time(1, cx);

    assert_eq!(backend.state().requests, [BackgroundRequest::ExitNow]);
    assert_eq!(
        backend.state().started,
        [prepared("0.1.0-pre.4", false, true)]
    );
}

#[gpui::test]
fn cancel_stops_waiting_for_the_agents(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    ask_to_change(&popup, "0.1.0-pre.4", cx);
    accept(&popup, cx);

    cx.simulate_keystrokes("escape");
    {
        let mut state = backend.state();
        state.agents.clear();
        state.ide_is_running = false;
    }
    pass_time(5, cx);

    popup.read_with(cx, |popup, _| assert_eq!(popup.activity, Activity::Idle));
    assert!(backend.state().started.is_empty());
    assert!(backend.state().requests.is_empty());
}

#[gpui::test]
fn an_ide_that_ignores_the_request_ends_the_wait(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    backend.state().ide_ignores_requests = true;
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    ask_to_change(&popup, "0.1.0-pre.4", cx);
    accept(&popup, cx);

    popup.update_in(cx, |popup, window, cx| popup.end_agents(window, cx));
    pass_time(31, cx);

    assert!(backend.state().started.is_empty());
    popup.read_with(cx, |popup, _| {
        assert!(matches!(popup.activity, Activity::Stopped(_)));
    });
}

#[gpui::test]
fn the_uninstaller_waits_for_the_agents(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    popup.update_in(cx, |popup, window, cx| popup.ask_to_uninstall(window, cx));
    popup.read_with(cx, |popup, _| {
        assert_eq!(popup.activity, Activity::ConfirmUninstall);
    });
    popup.update_in(cx, |popup, window, cx| popup.start_uninstall(window, cx));
    cx.run_until_parked();
    assert_waits_for_agents(&popup, 2, cx);
    assert!(backend.state().opened.is_empty());

    popup.update_in(cx, |popup, window, cx| popup.end_agents(window, cx));
    pass_time(1, cx);
    assert_eq!(backend.state().opened, [OpenTarget::Uninstaller]);
}

#[gpui::test]
fn the_uninstaller_starts_at_once_without_hidden_agents(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().ide_is_running = true;
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    popup.update_in(cx, |popup, window, cx| popup.ask_to_uninstall(window, cx));
    cx.run_until_parked();

    assert_eq!(backend.state().opened, [OpenTarget::Uninstaller]);
    assert!(backend.state().ide_is_running);
}

#[gpui::test]
fn the_list_of_agents_follows_the_ide(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    popup.read_with(cx, |popup, _| assert!(popup.running_sessions.is_empty()));

    backend.state().agents = vec![agent(7, BackgroundAgentState::Working)];
    pass_time(2, cx);
    popup.read_with(cx, |popup, _| {
        assert_eq!(
            popup.running_sessions,
            [running(agent(7, BackgroundAgentState::Working), true)]
        );
    });

    backend.state().status_error = Some("the file is broken");
    pass_time(2, cx);
    popup.read_with(cx, |popup, _| {
        assert!(popup.running_sessions.is_empty());
        assert_eq!(popup.problem, None);
    });
}

#[test]
fn an_idle_session_with_unknown_jobs_is_not_said_to_wait_for_a_run() {
    let in_words = |commands: &[&str], jobs: &[&str]| {
        state_in_words(&BackgroundAgentState::CommandsLeft {
            commands: commands.iter().map(ToString::to_string).collect(),
            jobs: jobs.iter().map(ToString::to_string).collect(),
            kept: Vec::new(),
        })
    };
    assert_eq!(
        in_words(&[], &[UNKNOWN_JOBS]),
        "Idle. It may have scheduled jobs."
    );
    assert_eq!(
        in_words(&["npm run dev"], &[UNKNOWN_JOBS]),
        "Still running: npm run dev. It may have scheduled jobs."
    );
    assert_eq!(
        in_words(&[], &["Check the build, every hour at :23"]),
        "Waits for its next scheduled run: Check the build, every hour at :23"
    );
    let pause = "Goes on when the usage limit resets, today at 23:45";
    assert_eq!(in_words(&[], &[pause]), pause);
    assert_eq!(
        in_words(
            &["npm run dev"],
            &["Check the build, every hour at :23", pause]
        ),
        format!(
            "Still running: npm run dev. {pause}. Waits for its next scheduled run: Check the \
             build, every hour at :23"
        )
    );
}

#[test]
fn a_kept_session_is_shown_in_its_own_words() {
    let in_words = |commands: &[&str], jobs: &[&str], kept: &[&str]| {
        let texts = |texts: &[&str]| texts.iter().map(ToString::to_string).collect::<Vec<_>>();
        state_in_words(&BackgroundAgentState::CommandsLeft {
            commands: texts(commands),
            // The IDE writes them in both places.
            jobs: [texts(jobs), texts(kept)].concat(),
            kept: texts(kept),
        })
    };
    let by_agent = "Kept running by Claude Code until 18:40: waits for a message";
    assert_eq!(
        in_words(&[], &[], &["Kept running by you"]),
        "Kept running by you"
    );
    assert_eq!(
        in_words(&["npm run dev"], &[], &["Kept running by you", by_agent]),
        format!("Still running: npm run dev. Kept running by you. {by_agent}")
    );
    assert_eq!(
        in_words(&[], &["Check the build, every hour at :23"], &[by_agent]),
        format!("Waits for its next scheduled run: Check the build, every hour at :23. {by_agent}")
    );
    assert_eq!(
        in_words(&[], &[UNKNOWN_JOBS], &["Kept running by you"]),
        "Kept running by you. It may have scheduled jobs."
    );
}

#[gpui::test]
fn sessions_of_open_and_closed_windows_are_listed_by_what_they_need(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let done = BackgroundAgentState::CommandsLeft {
        commands: vec!["npm run dev".into()],
        jobs: Vec::new(),
        kept: Vec::new(),
    };
    {
        let mut state = backend.state();
        state.ide_is_running = true;
        state.agents = vec![
            agent(1, done.clone()),
            agent(2, BackgroundAgentState::Working),
        ];
        state.open_agents = vec![
            agent(3, BackgroundAgentState::Working),
            agent(4, BackgroundAgentState::WaitingForAnswer),
        ];
    }
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    assert_eq!(
        row_keys(&popup, cx),
        [
            RowKey::Ide,
            RowKey::Agent(4),
            RowKey::Agent(2),
            RowKey::Agent(3),
            RowKey::Agent(1),
        ]
    );
    popup.read_with(cx, |popup, _| {
        assert_eq!(
            popup.running_sessions,
            [
                running(agent(4, BackgroundAgentState::WaitingForAnswer), false),
                running(agent(2, BackgroundAgentState::Working), true),
                running(agent(3, BackgroundAgentState::Working), false),
                running(agent(1, done), true),
            ]
        );
    });
}

#[gpui::test]
fn agents_of_open_windows_hold_up_neither_an_uninstall_nor_an_update(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    {
        let mut state = backend.state();
        state.ide_is_running = true;
        state.open_agents = vec![agent(1, BackgroundAgentState::Working)];
    }
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    let ide = backend.ide_state().unwrap();
    assert_eq!(ide.hidden_agents, 0);
    popup.update_in(cx, |popup, window, cx| popup.ask_to_uninstall(window, cx));
    cx.run_until_parked();
    assert_eq!(backend.state().opened, [OpenTarget::Uninstaller]);
}

#[gpui::test]
fn the_keyboard_opens_and_stops_an_agent(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    let (_popup, cx) = open_popup(&backend, Page::Tools, cx);

    // The gear, two pages and the search, then the IDE's row with its update and its menu,
    // then the first agent, which waits for an answer, and its Stop button.
    cx.simulate_keystrokes("tab tab tab tab tab tab tab tab tab");
    press_enter(cx);
    assert_eq!(backend.state().requests, [BackgroundRequest::Stop(2)]);

    cx.simulate_keystrokes("shift-tab");
    press_enter(cx);
    assert_eq!(
        backend.state().requests,
        [BackgroundRequest::Stop(2), BackgroundRequest::Open(2)]
    );
    assert_closes_for_the_window_that_opens(cx);
}

#[test]
fn the_popup_opens_next_to_the_taskbar() {
    let bounds = |left: f32, top: f32, width: f32, height: f32| {
        Bounds::new(point(px(left), px(top)), size(px(width), px(height)))
    };
    let display = bounds(0., 0., 1920., 1080.);
    let popup = size(px(400.), px(560.));

    // Bottom, top, left, right.
    for (work_area, left, top) in [
        (bounds(0., 0., 1920., 1032.), 1508., 460.),
        (bounds(0., 48., 1920., 1032.), 1508., 60.),
        (bounds(60., 0., 1860., 1080.), 72., 508.),
        (bounds(0., 0., 1860., 1080.), 1448., 508.),
    ] {
        assert_eq!(
            popup_bounds(display, work_area, popup),
            bounds(left, top, 400., 560.)
        );
    }

    // A screen of 1920 by 1080 at 200 percent is lower than the popup's own height.
    let scaled = bounds(0., 0., 960., 540.);
    assert_eq!(
        popup_bounds(scaled, bounds(0., 0., 960., 516.), WINDOW_SIZE),
        bounds(508., 12., 440., 492.)
    );

    let small = bounds(0., 0., 300., 400.);
    assert_eq!(
        popup_bounds(small, small, popup),
        bounds(12., 12., 276., 376.)
    );
}

#[gpui::test]
fn the_keyboard_switches_the_pages_and_the_arrows_walk_the_list(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().more_recent = vec!["second project"];
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    cx.simulate_keystrokes("ctrl-2");
    popup.read_with(cx, |popup, _| assert_eq!(popup.page, Page::Projects));
    cx.simulate_keystrokes("ctrl-1");
    popup.read_with(cx, |popup, _| assert_eq!(popup.page, Page::Tools));

    // The head, the first project, the second one, which is also the last, and back up.
    cx.simulate_keystrokes("ctrl-2 down down down down up down");
    press_enter(cx);
    assert_eq!(backend.state().opened, [opened_project("second project")]);
}

#[gpui::test]
fn pinned_projects_are_listed_first_and_the_focus_stays_with_its_project(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().more_recent = vec!["second project"];
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);
    assert_eq!(
        row_keys(&popup, cx),
        [
            RowKey::Section,
            project_key("recent project"),
            project_key("second project")
        ]
    );

    // Open, Open in New Window, Pin.
    cx.simulate_keystrokes("down down down shift-f10");
    draw_menu(cx);
    cx.simulate_keystrokes("down down enter");
    draw_menu(cx);

    assert_eq!(backend.state().pinned, [project("second project", true)]);
    assert_eq!(
        row_keys(&popup, cx),
        [
            RowKey::Section,
            project_key("second project"),
            project_key("recent project")
        ]
    );
    press_enter(cx);
    assert_eq!(backend.state().opened, [opened_project("second project")]);
}

#[gpui::test]
fn a_search_filters_the_projects(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    backend.state().pinned = vec![project("Pinned Shop", true)];
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);

    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("shopx");
    assert!(row_keys(&popup, cx).is_empty(), "nothing matches");

    cx.simulate_keystrokes("backspace");
    assert_eq!(row_keys(&popup, cx), [project_key("Pinned Shop")]);

    cx.simulate_keystrokes("down");
    press_enter(cx);
    assert_eq!(backend.state().opened, [opened_project("Pinned Shop")]);
}

#[gpui::test]
fn escape_closes_the_search_before_the_window(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("nothing like it");

    cx.simulate_keystrokes("escape");
    popup.read_with(cx, |popup, _| assert!(popup.search.is_none()));
    assert_eq!(
        row_keys(&popup, cx),
        [RowKey::Section, project_key("recent project")]
    );

    cx.simulate_keystrokes("escape");
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn a_search_filters_the_tools(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("session 2");
    assert_eq!(row_keys(&popup, cx), [RowKey::Agent(2)]);

    cx.simulate_keystrokes("ctrl-backspace");
    cx.simulate_input("feath");
    assert_eq!(row_keys(&popup, cx), [RowKey::Ide]);
}

#[gpui::test]
fn the_section_of_the_projects_folds(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);

    cx.simulate_keystrokes("down");
    press_enter(cx);
    assert_eq!(row_keys(&popup, cx), [RowKey::Section]);

    // A search shows what it finds all the same.
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("recent");
    assert_eq!(row_keys(&popup, cx), [project_key("recent project")]);

    cx.simulate_keystrokes("escape down");
    press_enter(cx);
    assert_eq!(
        row_keys(&popup, cx),
        [RowKey::Section, project_key("recent project")]
    );
}

#[gpui::test]
fn escape_closes_the_menu_before_the_window(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);

    cx.simulate_keystrokes("down down menu");
    draw_menu(cx);
    assert!(menu_is_open(&popup, cx));

    cx.simulate_keystrokes("escape");
    draw_menu(cx);
    assert!(!menu_is_open(&popup, cx));
    assert_eq!(cx.windows().len(), 1);

    cx.simulate_keystrokes("escape");
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn the_menu_of_a_project_opens_it_in_a_new_window(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (_popup, cx) = open_popup(&backend, Page::Projects, cx);

    cx.simulate_keystrokes("down down shift-f10");
    draw_menu(cx);
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();

    assert_eq!(
        backend.state().opened,
        [OpenTarget::ProjectInNewWindow(
            project("recent project", false).folders
        )]
    );
    assert_closes_for_the_window_that_opens(cx);
}

#[gpui::test]
fn the_menu_of_a_project_copies_its_path(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (_popup, cx) = open_popup(&backend, Page::Projects, cx);

    cx.simulate_keystrokes("down down shift-f10");
    draw_menu(cx);
    cx.simulate_keystrokes("end enter");
    draw_menu(cx);

    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(r"D:\recent project".to_string())
    );
    assert_eq!(cx.windows().len(), 1);
}

#[gpui::test]
fn the_menu_of_the_ide_leads_to_the_older_versions(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);

    // Open, IDE Settings, Show in Explorer, Check for Updates, Older Versions.
    cx.simulate_keystrokes("down shift-f10");
    draw_menu(cx);
    cx.simulate_keystrokes("down down down down enter");
    draw_menu(cx);
    assert_eq!(
        row_keys(&popup, cx),
        [RowKey::OlderVersion(release("0.1.0-pre.2").version)]
    );

    cx.simulate_keystrokes("down");
    press_enter(cx);
    popup.read_with(cx, |popup, _| {
        assert!(matches!(
            &popup.activity,
            Activity::Confirm(change) if change.is_roll_back
        ));
    });

    // Back from the question to the versions, from there to the tools, then away.
    cx.simulate_keystrokes("escape escape");
    popup.read_with(cx, |popup, _| assert!(!popup.shows_older_versions));
    cx.simulate_keystrokes("escape");
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn the_dot_follows_whether_the_ide_runs(cx: &mut TestAppContext) {
    let backend = FakeBackend::new();
    let (popup, cx) = open_popup(&backend, Page::Tools, cx);
    popup.read_with(cx, |popup, _| assert!(!popup.ide_is_running));

    backend.state().ide_is_running = true;
    pass_time(2, cx);
    popup.read_with(cx, |popup, _| assert!(popup.ide_is_running));
}

/// Where the texts of the rows stand, in their order.
fn rows_with_texts(popup: &Entity<TrayPopup>, cx: &mut VisualTestContext) -> Vec<Bounds<Pixels>> {
    popup.read_with(cx, |popup, _| {
        popup
            .rows
            .iter()
            .map(|row| row.text_bounds())
            .filter(|bounds| bounds.size.width > px(0.))
            .collect()
    })
}

fn move_pointer(position: Point<Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_mouse_move(position, None, Modifiers::none());
}

#[gpui::test]
fn a_row_lights_up_as_soon_as_the_pointer_is_over_it(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    backend.state().more_recent = vec!["shop", "blog"];
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);
    let drawings = Rc::new(Cell::new(0));
    let _drawings = cx.update(|_, cx| {
        let drawings = drawings.clone();
        cx.observe(&popup, move |_, _| drawings.set(drawings.get() + 1))
    });
    for (page, count) in [(Page::Projects, 3), (Page::Tools, 2)] {
        popup.update(cx, |popup, cx| popup.show_page(page, cx));
        cx.run_until_parked();
        let rows = rows_with_texts(&popup, cx);
        assert_eq!(rows.len(), count);
        for row in rows {
            move_pointer(point(px(1.), px(1.)), cx);
            let before = drawings.get();
            // No time passes, so that no tip draws the window again.
            move_pointer(row.center(), cx);
            assert!(drawings.get() > before, "{page:?}: {row:?}");
        }
    }
}

#[gpui::test]
fn a_tip_shows_only_texts_that_are_cut_off(cx: &mut TestAppContext) {
    const LONG: &str =
        "a project with a name that is much too long for the small window of the tray";
    let backend = FakeBackend::new();
    backend.state().more_recent = vec![LONG, "shop"];
    let (popup, cx) = open_popup(&backend, Page::Projects, cx);
    cx.simulate_resize(WINDOW_SIZE);
    cx.run_until_parked();
    let rows = rows_with_texts(&popup, cx);
    assert_eq!(rows.len(), 3);
    for (row, has_tip) in rows.iter().zip([false, true, false]) {
        move_pointer(row.center(), cx);
        move_pointer(row.center() + point(px(1.), px(0.)), cx);
        pass_time(1, cx);
        let tip = cx.debug_bounds("whole-texts");
        assert_eq!(tip.is_some(), has_tip, "{row:?}");
        if let Some(tip) = tip {
            assert!(
                tip.contains(&row.origin),
                "over its own row: {tip:?}, {row:?}"
            );
        }
    }
}
