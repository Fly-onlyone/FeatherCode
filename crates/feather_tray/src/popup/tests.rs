use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::anyhow;
use feather_background::BackgroundAgentState;
use feather_update::{InstallerChecksum, Sha256Digest};
use futures::{FutureExt as _, channel::mpsc::UnboundedSender, future::BoxFuture};
use gpui::{Entity, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext};

use super::*;

#[derive(Default)]
struct FakeState {
    ide_is_running: bool,
    ide_refuses_to_close: bool,
    /// Agents that keep the IDE running without a window once it is asked to close.
    agents: Vec<BackgroundAgent>,
    /// An IDE from before the requests, or one that does not answer them.
    ide_ignores_requests: bool,
    requests: Vec<BackgroundRequest>,
    status_error: Option<&'static str>,
    download_error: Option<&'static str>,
    releases_error: Option<&'static str>,
    pinned: Vec<Project>,
    starts_with_windows: bool,
    opened: Vec<OpenTarget>,
    started: Vec<PreparedChange>,
    release_requests: usize,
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
        let mut projects = self.state().pinned.clone();
        projects.push(project("recent project", false));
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

fn press_enter(cx: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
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
    backend.state().agents = vec![agent(
        1,
        BackgroundAgentState::CommandsLeft {
            commands: vec!["npm run dev".into()],
        },
    )];
    pass_time(2, cx);
    popup.read_with(cx, |popup, _| assert_eq!(popup.background_agents.len(), 1));
    for activity in [
        Activity::WaitingForAgents(2),
        Activity::ConfirmUninstall,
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

    // The page buttons come first: Tools, then Projects.
    cx.simulate_keystrokes("tab tab");
    press_enter(cx);
    popup.read_with(cx, |popup, _| assert_eq!(popup.page, Page::Projects));

    // Settings, then the first project.
    cx.simulate_keystrokes("tab tab");
    press_enter(cx);
    assert_eq!(
        backend.state().opened,
        [OpenTarget::Project(vec![PathBuf::from(
            r"D:\recent project"
        )])]
    );
    assert!(
        cx.windows().is_empty(),
        "opening a project closes the popup"
    );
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
    popup.read_with(cx, |popup, _| assert!(popup.background_agents.is_empty()));

    backend.state().agents = vec![agent(7, BackgroundAgentState::Working)];
    pass_time(2, cx);
    popup.read_with(cx, |popup, _| {
        assert_eq!(
            popup.background_agents,
            [agent(7, BackgroundAgentState::Working)]
        );
    });

    backend.state().status_error = Some("the file is broken");
    pass_time(2, cx);
    popup.read_with(cx, |popup, _| {
        assert!(popup.background_agents.is_empty());
        assert_eq!(popup.problem, None);
    });
}

#[gpui::test]
fn the_keyboard_opens_and_stops_an_agent(cx: &mut TestAppContext) {
    let backend = backend_with_hidden_agents();
    let (_popup, cx) = open_popup(&backend, Page::Tools, cx);

    // Three page buttons, the button that opens the IDE, the first agent and its Stop button.
    cx.simulate_keystrokes("tab tab tab tab tab tab");
    press_enter(cx);
    assert_eq!(backend.state().requests, [BackgroundRequest::Stop(1)]);

    cx.simulate_keystrokes("shift-tab");
    press_enter(cx);
    assert_eq!(
        backend.state().requests,
        [BackgroundRequest::Stop(1), BackgroundRequest::Open(1)]
    );
    assert!(cx.windows().is_empty(), "opening an agent closes the popup");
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

    let small = bounds(0., 0., 300., 400.);
    assert_eq!(
        popup_bounds(small, small, popup),
        bounds(12., 12., 276., 376.)
    );
}
