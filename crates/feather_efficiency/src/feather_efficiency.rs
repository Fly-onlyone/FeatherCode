#[cfg(windows)]
mod minimized_windows;
#[cfg(windows)]
pub use minimized_windows::{keep_windows_drawing, window_state};

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use settings::{RegisterSetting, Settings, SettingsStore};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use util::ResultExt as _;

const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// What Feather is doing at one moment, as far as efficiency mode cares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkSnapshot {
    pub running_task: bool,
    pub debug_session: bool,
    /// A user terminal runs a command other than its shell. Terminals created for
    /// an agent's tool calls do not count.
    pub terminal_command: bool,
    pub language_server_work: bool,
    pub agent_turn: bool,
    pub language_servers: Vec<LanguageServerProcess>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanguageServerProcess {
    pub process_id: u32,
    pub has_pending_work: bool,
}

impl WorkSnapshot {
    pub fn blocks_efficiency(&self) -> bool {
        // Language servers re-index while an agent edits files; that work must not keep
        // Feather out of efficiency mode while it sits in the background with an agent working.
        self.running_task
            || self.debug_session
            || self.terminal_command
            || (self.language_server_work && !self.agent_turn)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub struct EfficiencyModeSettings {
    pub enabled: bool,
    pub idle_delay: Duration,
    pub include_agent_processes: bool,
}

impl Settings for EfficiencyModeSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let efficiency_mode = content.efficiency_mode.clone().unwrap_or_default();
        Self {
            enabled: efficiency_mode.enabled.unwrap_or(true),
            idle_delay: Duration::from_secs(efficiency_mode.idle_delay_seconds.unwrap_or(60)),
            include_agent_processes: efficiency_mode.include_agent_processes.unwrap_or(false),
        }
    }
}

struct GlobalEfficiencyController(Entity<EfficiencyController>);

impl Global for GlobalEfficiencyController {}

/// Starts efficiency mode. `work_snapshot` is called on every idle check and must not
/// read the controller itself. Does nothing outside Windows.
pub fn init(work_snapshot: impl Fn(&App) -> WorkSnapshot + 'static, cx: &mut App) {
    if !cfg!(windows) {
        return;
    }
    let settings = *EfficiencyModeSettings::get_global(cx);
    let controller = cx.new(|cx| {
        let mut controller = EfficiencyController::new(
            settings,
            Rc::new(work_snapshot),
            Rc::new(SystemProcessThrottling),
        );
        controller
            .subscriptions
            .push(cx.observe_global::<SettingsStore>(
                |controller: &mut EfficiencyController, cx: &mut Context<EfficiencyController>| {
                    let settings = *EfficiencyModeSettings::get_global(cx);
                    controller.apply_settings(settings, cx);
                },
            ));
        controller.subscriptions.push(cx.on_app_quit(
            |controller: &mut EfficiencyController, _| {
                controller.stop();
                async {}
            },
        ));
        controller
    });
    let any_window_active = cx.active_window().is_some();
    controller.update(cx, |controller, cx| {
        controller.set_any_window_active(any_window_active, cx)
    });
    cx.set_global(GlobalEfficiencyController(controller));
}

/// Called when a window gains or loses activation, or closes. `window_is_active` is the
/// state of the window that changed; the other windows are read from the platform.
pub fn window_activation_changed(window_is_active: bool, cx: &mut App) {
    let Some(controller) = cx
        .try_global::<GlobalEfficiencyController>()
        .map(|global| global.0.clone())
    else {
        return;
    };
    let any_window_active = window_is_active || cx.active_window().is_some();
    controller.update(cx, |controller, cx| {
        controller.set_any_window_active(any_window_active, cx)
    });
}

/// The user asked for something from outside of the windows, such as in the tray. The answer comes
/// at full speed, and efficiency mode starts after its usual delay again.
pub fn user_asked(cx: &mut App) {
    if let Some(controller) = cx
        .try_global::<GlobalEfficiencyController>()
        .map(|global| global.0.clone())
    {
        controller.update(cx, |controller, cx| controller.interrupt(cx));
    }
}

/// Gives another Feather process its usual speed back. A version before 1.1.0 that rests in
/// efficiency mode has idle priority, so on a busy computer it would notice a request only after a
/// long while.
#[cfg(windows)]
pub fn end_efficiency_mode_of(process_id: u32) -> anyhow::Result<()> {
    windows_throttling::set_process_efficiency(process_id, false)
}

/// Whether any of the given processes has a live child process, such as a command
/// running in a terminal's shell.
pub fn any_process_has_children(process_ids: &[u32]) -> bool {
    if process_ids.is_empty() {
        return false;
    }
    let table = ProcessTable::load();
    process_ids
        .iter()
        .any(|process_id| table.has_children(*process_id))
}

/// The given processes that have a live child process, in the same order.
pub fn processes_with_children(process_ids: &[u32]) -> Vec<u32> {
    if process_ids.is_empty() {
        return Vec::new();
    }
    let table = ProcessTable::load();
    process_ids
        .iter()
        .copied()
        .filter(|process_id| table.has_children(*process_id))
        .collect()
}

/// A process that runs right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunningProcess {
    /// Seconds since 1970. 0 when the system does not tell it.
    pub started_at: u64,
    /// Whether Feather started it, or a process that Feather started.
    pub is_below_feather: bool,
}

/// Those of the given processes that run, by their id.
pub fn running_processes(process_ids: &[u32]) -> HashMap<u32, RunningProcess> {
    if process_ids.is_empty() {
        return HashMap::new();
    }
    let below_feather = ProcessTable::load().descendants_of(std::process::id());
    let ids = process_ids
        .iter()
        .map(|process_id| sysinfo::Pid::from_u32(*process_id))
        .collect::<Vec<_>>();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&ids),
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    process_ids
        .iter()
        .filter_map(|process_id| {
            let process = system.process(sysinfo::Pid::from_u32(*process_id))?;
            let running = RunningProcess {
                started_at: process.start_time(),
                is_below_feather: below_feather.contains(process_id),
            };
            Some((*process_id, running))
        })
        .collect()
}

/// Ends the given processes and everything below them.
pub fn end_process_trees(process_ids: &[u32]) {
    if process_ids.is_empty() {
        return;
    }
    let table = ProcessTable::load();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    for process_id in process_ids {
        // The parents go first, so that none of them starts a child again.
        for process_id in std::iter::once(*process_id).chain(table.descendants_of(*process_id)) {
            if let Some(process) = system.process(sysinfo::Pid::from_u32(process_id))
                && !process.kill()
            {
                log::warn!("could not end the process {process_id}");
            }
        }
    }
}

trait ProcessThrottling {
    fn set_current_process_efficiency(&self, efficient: bool) -> anyhow::Result<()>;
    fn set_process_efficiency(&self, process_id: u32, efficient: bool) -> anyhow::Result<()>;
    fn descendant_process_ids(&self) -> Vec<u32>;
}

struct SystemProcessThrottling;

#[cfg(windows)]
impl ProcessThrottling for SystemProcessThrottling {
    fn set_current_process_efficiency(&self, efficient: bool) -> anyhow::Result<()> {
        windows_throttling::set_current_process_efficiency(efficient)
    }

    fn set_process_efficiency(&self, process_id: u32, efficient: bool) -> anyhow::Result<()> {
        windows_throttling::set_process_efficiency(process_id, efficient)
    }

    fn descendant_process_ids(&self) -> Vec<u32> {
        ProcessTable::load().descendants_of(std::process::id())
    }
}

#[cfg(not(windows))]
impl ProcessThrottling for SystemProcessThrottling {
    fn set_current_process_efficiency(&self, _efficient: bool) -> anyhow::Result<()> {
        Ok(())
    }

    fn set_process_efficiency(&self, _process_id: u32, _efficient: bool) -> anyhow::Result<()> {
        Ok(())
    }

    fn descendant_process_ids(&self) -> Vec<u32> {
        ProcessTable::load().descendants_of(std::process::id())
    }
}

struct ProcessTable {
    children_by_parent: HashMap<u32, Vec<u32>>,
}

impl ProcessTable {
    fn load() -> Self {
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
        let processes = system.processes();
        let mut children_by_parent = HashMap::<u32, Vec<u32>>::new();
        for (process_id, process) in processes {
            let Some(parent_id) = process.parent() else {
                continue;
            };
            // Windows keeps the id of a parent that exited, and that id can be reused by a
            // newer, unrelated process.
            let parent_is_older = processes
                .get(&parent_id)
                .is_some_and(|parent| parent.start_time() <= process.start_time());
            if parent_is_older {
                children_by_parent
                    .entry(parent_id.as_u32())
                    .or_default()
                    .push(process_id.as_u32());
            }
        }
        Self { children_by_parent }
    }

    fn has_children(&self, process_id: u32) -> bool {
        self.children_by_parent
            .get(&process_id)
            .is_some_and(|children| !children.is_empty())
    }

    fn descendants_of(&self, process_id: u32) -> Vec<u32> {
        let mut visited = HashSet::from([process_id]);
        let mut descendants = Vec::new();
        let mut pending = vec![process_id];
        while let Some(parent_id) = pending.pop() {
            for child_id in self
                .children_by_parent
                .get(&parent_id)
                .into_iter()
                .flatten()
            {
                if visited.insert(*child_id) {
                    descendants.push(*child_id);
                    pending.push(*child_id);
                }
            }
        }
        descendants
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EfficiencyState {
    /// A window is active, or efficiency mode is disabled.
    Active,
    /// No window is active; waiting for the idle delay, or for blocking work to end.
    Waiting,
    Efficient,
}

struct EfficiencyController {
    state: EfficiencyState,
    any_window_active: bool,
    settings: EfficiencyModeSettings,
    work_snapshot: Rc<dyn Fn(&App) -> WorkSnapshot>,
    throttling: Rc<dyn ProcessThrottling>,
    throttled_language_servers: BTreeSet<u32>,
    throttled_descendants: BTreeSet<u32>,
    // Processes that refused throttling, so the poll does not retry and log them every time.
    refused_process_ids: BTreeSet<u32>,
    timer: Option<Task<()>>,
    subscriptions: Vec<Subscription>,
}

impl EfficiencyController {
    fn new(
        settings: EfficiencyModeSettings,
        work_snapshot: Rc<dyn Fn(&App) -> WorkSnapshot>,
        throttling: Rc<dyn ProcessThrottling>,
    ) -> Self {
        Self {
            state: EfficiencyState::Active,
            any_window_active: true,
            settings,
            work_snapshot,
            throttling,
            throttled_language_servers: BTreeSet::new(),
            throttled_descendants: BTreeSet::new(),
            refused_process_ids: BTreeSet::new(),
            timer: None,
            subscriptions: Vec::new(),
        }
    }

    fn set_any_window_active(&mut self, any_window_active: bool, cx: &mut Context<Self>) {
        self.any_window_active = any_window_active;
        if any_window_active {
            self.stop();
        } else if self.settings.enabled && self.state == EfficiencyState::Active {
            self.start_waiting(self.settings.idle_delay, cx);
        }
    }

    fn apply_settings(&mut self, settings: EfficiencyModeSettings, cx: &mut Context<Self>) {
        if settings == self.settings {
            return;
        }
        self.settings = settings;
        if !settings.enabled {
            self.stop();
        } else if !self.any_window_active && self.state == EfficiencyState::Active {
            self.start_waiting(settings.idle_delay, cx);
        }
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        if self.state == EfficiencyState::Active {
            return;
        }
        if self.state == EfficiencyState::Efficient {
            self.leave();
        }
        self.start_waiting(self.settings.idle_delay, cx);
    }

    fn stop(&mut self) {
        self.timer = None;
        if self.state == EfficiencyState::Efficient {
            self.leave();
        }
        self.state = EfficiencyState::Active;
    }

    fn start_waiting(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.state = EfficiencyState::Waiting;
        self.timer = Some(cx.spawn(async move |this, cx| {
            let mut delay = delay;
            loop {
                cx.background_executor().timer(delay).await;
                match this.update(cx, |this, cx| this.poll(cx)) {
                    Ok(Some(next_delay)) => delay = next_delay,
                    Ok(None) | Err(_) => break,
                }
            }
        }));
    }

    /// Returns the delay until the next poll, or `None` to stop polling.
    fn poll(&mut self, cx: &mut Context<Self>) -> Option<Duration> {
        if !self.settings.enabled || self.any_window_active {
            self.stop();
            return None;
        }
        // Only workspace windows report activation, so another Feather window (such as the
        // settings window) can be active while the controller believes none is.
        if cx.active_window().is_some() {
            if self.state == EfficiencyState::Efficient {
                self.leave();
            }
            self.state = EfficiencyState::Waiting;
            return Some(self.settings.idle_delay);
        }

        let snapshot = (self.work_snapshot)(cx);
        match self.state {
            EfficiencyState::Active => return None,
            EfficiencyState::Waiting => {
                if !snapshot.blocks_efficiency() {
                    self.enter(&snapshot);
                }
            }
            EfficiencyState::Efficient => {
                if snapshot.blocks_efficiency() {
                    self.leave();
                    self.state = EfficiencyState::Waiting;
                } else {
                    self.reconcile(&snapshot);
                }
            }
        }
        Some(POLL_INTERVAL)
    }

    fn enter(&mut self, snapshot: &WorkSnapshot) {
        log::info!("entering efficiency mode");
        self.throttling
            .set_current_process_efficiency(true)
            .log_err();
        self.state = EfficiencyState::Efficient;
        self.reconcile(snapshot);
    }

    fn leave(&mut self) {
        log::info!("leaving efficiency mode");
        self.throttling
            .set_current_process_efficiency(false)
            .log_err();
        let throttled_language_servers = std::mem::take(&mut self.throttled_language_servers);
        let throttled_descendants = std::mem::take(&mut self.throttled_descendants);
        for process_id in throttled_language_servers
            .into_iter()
            .chain(throttled_descendants)
        {
            self.throttling
                .set_process_efficiency(process_id, false)
                .warn_on_err();
        }
        self.refused_process_ids.clear();
    }

    fn reconcile(&mut self, snapshot: &WorkSnapshot) {
        let mut language_servers = BTreeMap::<u32, bool>::new();
        for server in &snapshot.language_servers {
            *language_servers.entry(server.process_id).or_default() |= server.has_pending_work;
        }

        for process_id in language_servers.keys() {
            if self.throttled_descendants.remove(process_id) {
                self.throttled_language_servers.insert(*process_id);
            }
        }
        self.throttled_language_servers
            .retain(|process_id| language_servers.contains_key(process_id));
        for (process_id, has_pending_work) in &language_servers {
            let throttled = self.throttled_language_servers.contains(process_id);
            if *has_pending_work && throttled {
                self.throttling
                    .set_process_efficiency(*process_id, false)
                    .warn_on_err();
                self.throttled_language_servers.remove(process_id);
            } else if !*has_pending_work && !throttled && self.throttle(*process_id) {
                self.throttled_language_servers.insert(*process_id);
            }
        }

        if self.settings.include_agent_processes {
            let descendants = self
                .throttling
                .descendant_process_ids()
                .into_iter()
                .filter(|process_id| !language_servers.contains_key(process_id))
                .collect::<BTreeSet<_>>();
            self.throttled_descendants
                .retain(|process_id| descendants.contains(process_id));
            for process_id in descendants {
                if !self.throttled_descendants.contains(&process_id) && self.throttle(process_id) {
                    self.throttled_descendants.insert(process_id);
                }
            }
        } else {
            for process_id in std::mem::take(&mut self.throttled_descendants) {
                self.throttling
                    .set_process_efficiency(process_id, false)
                    .warn_on_err();
            }
        }
    }

    fn throttle(&mut self, process_id: u32) -> bool {
        if self.refused_process_ids.contains(&process_id) {
            return false;
        }
        let throttled = self
            .throttling
            .set_process_efficiency(process_id, true)
            .warn_on_err()
            .is_some();
        if !throttled {
            self.refused_process_ids.insert(process_id);
        }
        throttled
    }
}

#[cfg(windows)]
mod windows_throttling {
    use anyhow::{Context as _, Result};
    use util::ResultExt as _;
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::Threading::{
            GetCurrentProcess, NORMAL_PRIORITY_CLASS, OpenProcess,
            PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_STATE, PROCESS_SET_INFORMATION, ProcessPowerThrottling,
            SetPriorityClass, SetProcessInformation,
        },
    };

    pub(super) fn set_current_process_efficiency(efficient: bool) -> Result<()> {
        // SAFETY: GetCurrentProcess has no preconditions and returns a pseudo handle that
        // needs no closing.
        let process = unsafe { GetCurrentProcess() };
        set_efficiency(process, efficient).context("failed to change Feather's efficiency mode")
    }

    pub(super) fn set_process_efficiency(process_id: u32, efficient: bool) -> Result<()> {
        // SAFETY: OpenProcess has no memory-safety preconditions; failure is returned as an
        // error.
        let process = unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, process_id) }
            .with_context(|| format!("failed to open process {process_id}"))?;
        let result = set_efficiency(process, efficient)
            .with_context(|| format!("failed to change efficiency mode of process {process_id}"));
        // SAFETY: process was opened above and is closed exactly once.
        unsafe { CloseHandle(process) }.log_err();
        result
    }

    fn set_efficiency(process: HANDLE, efficient: bool) -> Result<()> {
        // Clearing both masks hands the process back to the system's own power management
        // instead of forcing high QoS.
        let throttling_mask = if efficient {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        };
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: throttling_mask,
            StateMask: throttling_mask,
        };
        // SAFETY: process has PROCESS_SET_INFORMATION access, and state outlives this
        // synchronous call with the size passed.
        let throttling_result = unsafe {
            SetProcessInformation(
                process,
                ProcessPowerThrottling,
                std::ptr::from_ref(&state).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }
        .context("failed to set power throttling");
        // The priority class is never lowered, here or for another process: once every processor
        // has other work, a process at idle or below-normal priority waits many seconds for its
        // turn, and it cannot raise itself before that. It is still raised, for a process that an
        // older version of Feather lowered.
        if efficient {
            return throttling_result;
        }
        // SAFETY: process has PROCESS_SET_INFORMATION access.
        let priority_result = unsafe { SetPriorityClass(process, NORMAL_PRIORITY_CLASS) }
            .context("failed to set the priority class");
        throttling_result.and(priority_result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::cell::RefCell;

    const IDLE_DELAY: Duration = Duration::from_secs(60);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ThrottlingCall {
        CurrentProcess(bool),
        Process(u32, bool),
    }

    #[derive(Default)]
    struct RecordingThrottling {
        calls: RefCell<Vec<ThrottlingCall>>,
        descendants: RefCell<Vec<u32>>,
    }

    impl RecordingThrottling {
        fn take_calls(&self) -> Vec<ThrottlingCall> {
            std::mem::take(&mut *self.calls.borrow_mut())
        }
    }

    impl ProcessThrottling for RecordingThrottling {
        fn set_current_process_efficiency(&self, efficient: bool) -> anyhow::Result<()> {
            self.calls
                .borrow_mut()
                .push(ThrottlingCall::CurrentProcess(efficient));
            Ok(())
        }

        fn set_process_efficiency(&self, process_id: u32, efficient: bool) -> anyhow::Result<()> {
            self.calls
                .borrow_mut()
                .push(ThrottlingCall::Process(process_id, efficient));
            Ok(())
        }

        fn descendant_process_ids(&self) -> Vec<u32> {
            self.descendants.borrow().clone()
        }
    }

    struct Harness {
        controller: Entity<EfficiencyController>,
        throttling: Rc<RecordingThrottling>,
        work: Rc<RefCell<WorkSnapshot>>,
    }

    impl Harness {
        fn new(settings: EfficiencyModeSettings, cx: &mut TestAppContext) -> Self {
            let throttling = Rc::new(RecordingThrottling::default());
            let work = Rc::new(RefCell::new(WorkSnapshot::default()));
            let controller = cx.new(|_| {
                let work = work.clone();
                EfficiencyController::new(
                    settings,
                    Rc::new(move |_: &App| work.borrow().clone()),
                    throttling.clone(),
                )
            });
            Self {
                controller,
                throttling,
                work,
            }
        }

        fn set_window_active(&self, active: bool, cx: &mut TestAppContext) {
            self.controller.update(cx, |controller, cx| {
                controller.set_any_window_active(active, cx)
            });
            cx.run_until_parked();
        }

        fn apply_settings(&self, settings: EfficiencyModeSettings, cx: &mut TestAppContext) {
            self.controller
                .update(cx, |controller, cx| controller.apply_settings(settings, cx));
            cx.run_until_parked();
        }

        fn state(&self, cx: &TestAppContext) -> EfficiencyState {
            self.controller
                .read_with(cx, |controller, _| controller.state)
        }

        fn update_work(&self, update: impl FnOnce(&mut WorkSnapshot)) {
            update(&mut self.work.borrow_mut());
        }
    }

    fn settings() -> EfficiencyModeSettings {
        EfficiencyModeSettings {
            enabled: true,
            idle_delay: IDLE_DELAY,
            include_agent_processes: false,
        }
    }

    fn advance(duration: Duration, cx: &mut TestAppContext) {
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
    }

    fn enter_efficiency_mode(harness: &Harness, cx: &mut TestAppContext) {
        harness.set_window_active(false, cx);
        advance(IDLE_DELAY, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Efficient);
    }

    #[test]
    fn test_blocking_rule() {
        assert!(!WorkSnapshot::default().blocks_efficiency());
        for snapshot in [
            WorkSnapshot {
                running_task: true,
                ..Default::default()
            },
            WorkSnapshot {
                debug_session: true,
                ..Default::default()
            },
            WorkSnapshot {
                terminal_command: true,
                agent_turn: true,
                ..Default::default()
            },
            WorkSnapshot {
                language_server_work: true,
                ..Default::default()
            },
        ] {
            assert!(snapshot.blocks_efficiency(), "{snapshot:?}");
        }
        for snapshot in [
            WorkSnapshot {
                agent_turn: true,
                ..Default::default()
            },
            WorkSnapshot {
                language_server_work: true,
                agent_turn: true,
                ..Default::default()
            },
        ] {
            assert!(!snapshot.blocks_efficiency(), "{snapshot:?}");
        }
    }

    #[gpui::test]
    fn test_enters_after_idle_delay(cx: &mut TestAppContext) {
        let harness = Harness::new(settings(), cx);
        harness.set_window_active(false, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Waiting);

        advance(IDLE_DELAY - Duration::from_secs(1), cx);
        assert_eq!(harness.state(cx), EfficiencyState::Waiting);
        assert_eq!(harness.throttling.take_calls(), Vec::new());

        advance(Duration::from_secs(1), cx);
        assert_eq!(harness.state(cx), EfficiencyState::Efficient);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(true)]
        );
    }

    #[gpui::test]
    fn test_blocking_work_prevents_entry(cx: &mut TestAppContext) {
        let harness = Harness::new(settings(), cx);
        harness.update_work(|work| work.running_task = true);
        harness.set_window_active(false, cx);

        advance(IDLE_DELAY + POLL_INTERVAL * 3, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Waiting);
        assert_eq!(harness.throttling.take_calls(), Vec::new());

        harness.update_work(|work| work.running_task = false);
        advance(POLL_INTERVAL, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Efficient);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(true)]
        );
    }

    #[gpui::test]
    fn test_agent_turn_with_language_server_work_does_not_block(cx: &mut TestAppContext) {
        let harness = Harness::new(settings(), cx);
        harness.update_work(|work| {
            work.agent_turn = true;
            work.language_server_work = true;
            work.language_servers = vec![LanguageServerProcess {
                process_id: 10,
                has_pending_work: true,
            }];
        });

        enter_efficiency_mode(&harness, cx);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(true)]
        );

        harness.update_work(|work| work.agent_turn = false);
        advance(POLL_INTERVAL, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Waiting);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(false)]
        );
    }

    #[gpui::test]
    fn test_window_activation_leaves_at_once(cx: &mut TestAppContext) {
        let harness = Harness::new(settings(), cx);
        harness.update_work(|work| {
            work.language_servers = vec![LanguageServerProcess {
                process_id: 10,
                has_pending_work: false,
            }];
        });
        enter_efficiency_mode(&harness, cx);
        harness.throttling.take_calls();

        harness.set_window_active(true, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Active);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![
                ThrottlingCall::CurrentProcess(false),
                ThrottlingCall::Process(10, false),
            ]
        );

        advance(IDLE_DELAY * 2, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Active);
        assert_eq!(harness.throttling.take_calls(), Vec::new());
    }

    #[gpui::test]
    fn test_window_activation_cancels_the_idle_timer(cx: &mut TestAppContext) {
        let harness = Harness::new(settings(), cx);
        harness.set_window_active(false, cx);
        advance(IDLE_DELAY / 2, cx);
        harness.set_window_active(true, cx);
        advance(IDLE_DELAY, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Active);
        assert_eq!(harness.throttling.take_calls(), Vec::new());
    }

    #[gpui::test]
    fn test_a_request_leaves_until_the_idle_delay_is_over_again(cx: &mut TestAppContext) {
        let harness = Harness::new(settings(), cx);
        enter_efficiency_mode(&harness, cx);
        harness.throttling.take_calls();

        harness
            .controller
            .update(cx, |controller, cx| controller.interrupt(cx));
        assert_eq!(harness.state(cx), EfficiencyState::Waiting);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(false)]
        );
        advance(IDLE_DELAY / 2, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Waiting);
        advance(IDLE_DELAY / 2, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Efficient);

        harness.set_window_active(true, cx);
        harness
            .controller
            .update(cx, |controller, cx| controller.interrupt(cx));
        assert_eq!(harness.state(cx), EfficiencyState::Active);
    }

    #[gpui::test]
    fn test_leaves_when_blocking_work_starts(cx: &mut TestAppContext) {
        let harness = Harness::new(settings(), cx);
        enter_efficiency_mode(&harness, cx);
        harness.throttling.take_calls();

        harness.update_work(|work| work.debug_session = true);
        advance(POLL_INTERVAL, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Waiting);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(false)]
        );

        harness.update_work(|work| work.debug_session = false);
        advance(POLL_INTERVAL, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Efficient);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(true)]
        );
    }

    #[gpui::test]
    fn test_language_server_reconcile(cx: &mut TestAppContext) {
        let harness = Harness::new(settings(), cx);
        harness.update_work(|work| {
            work.agent_turn = true;
            work.language_server_work = true;
            work.language_servers = vec![
                LanguageServerProcess {
                    process_id: 10,
                    has_pending_work: false,
                },
                LanguageServerProcess {
                    process_id: 11,
                    has_pending_work: true,
                },
            ];
        });
        enter_efficiency_mode(&harness, cx);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![
                ThrottlingCall::CurrentProcess(true),
                ThrottlingCall::Process(10, true),
            ]
        );

        harness.update_work(|work| {
            work.language_servers = vec![
                LanguageServerProcess {
                    process_id: 10,
                    has_pending_work: true,
                },
                LanguageServerProcess {
                    process_id: 11,
                    has_pending_work: false,
                },
            ];
        });
        advance(POLL_INTERVAL, cx);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![
                ThrottlingCall::Process(10, false),
                ThrottlingCall::Process(11, true),
            ]
        );

        harness.update_work(|work| {
            work.language_servers = vec![LanguageServerProcess {
                process_id: 10,
                has_pending_work: true,
            }];
        });
        advance(POLL_INTERVAL, cx);
        assert_eq!(harness.throttling.take_calls(), Vec::new());

        harness.set_window_active(true, cx);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(false)]
        );
    }

    #[gpui::test]
    fn test_include_agent_processes(cx: &mut TestAppContext) {
        let harness = Harness::new(
            EfficiencyModeSettings {
                include_agent_processes: true,
                ..settings()
            },
            cx,
        );
        harness.update_work(|work| {
            work.language_servers = vec![LanguageServerProcess {
                process_id: 10,
                has_pending_work: false,
            }];
        });
        *harness.throttling.descendants.borrow_mut() = vec![10, 20, 21];
        enter_efficiency_mode(&harness, cx);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![
                ThrottlingCall::CurrentProcess(true),
                ThrottlingCall::Process(10, true),
                ThrottlingCall::Process(20, true),
                ThrottlingCall::Process(21, true),
            ]
        );

        *harness.throttling.descendants.borrow_mut() = vec![10, 21, 22];
        advance(POLL_INTERVAL, cx);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::Process(22, true)]
        );

        harness.apply_settings(settings(), cx);
        advance(POLL_INTERVAL, cx);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![
                ThrottlingCall::Process(21, false),
                ThrottlingCall::Process(22, false),
            ]
        );

        harness.set_window_active(true, cx);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![
                ThrottlingCall::CurrentProcess(false),
                ThrottlingCall::Process(10, false),
            ]
        );
    }

    #[gpui::test]
    fn test_disabled_setting(cx: &mut TestAppContext) {
        let disabled = EfficiencyModeSettings {
            enabled: false,
            ..settings()
        };
        let harness = Harness::new(settings(), cx);
        enter_efficiency_mode(&harness, cx);
        harness.throttling.take_calls();

        harness.apply_settings(disabled, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Active);
        assert_eq!(
            harness.throttling.take_calls(),
            vec![ThrottlingCall::CurrentProcess(false)]
        );
        advance(IDLE_DELAY * 2, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Active);
        assert_eq!(harness.throttling.take_calls(), Vec::new());

        harness.apply_settings(settings(), cx);
        assert_eq!(harness.state(cx), EfficiencyState::Waiting);
        advance(IDLE_DELAY, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Efficient);
    }

    #[gpui::test]
    fn test_disabled_from_the_start(cx: &mut TestAppContext) {
        let harness = Harness::new(
            EfficiencyModeSettings {
                enabled: false,
                ..settings()
            },
            cx,
        );
        harness.set_window_active(false, cx);
        advance(IDLE_DELAY * 2, cx);
        assert_eq!(harness.state(cx), EfficiencyState::Active);
        assert_eq!(harness.throttling.take_calls(), Vec::new());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use anyhow::{Context as _, Result};
    use std::{
        io::{BufRead as _, BufReader, Write as _},
        process::Stdio,
        time::Instant,
    };
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            GetCurrentProcess, GetPriorityClass, GetProcessInformation, IDLE_PRIORITY_CLASS,
            NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, ProcessPowerThrottling,
            SetPriorityClass,
        },
    };

    #[test]
    fn test_efficiency_mode_keeps_normal_priority_and_throttles_power() -> Result<()> {
        // As at Feather's start. A test runner can give the tests another class than normal.
        util::process::reset_to_normal_priority(std::process::id());
        let throttling = SystemProcessThrottling;
        throttling.set_current_process_efficiency(true)?;
        let result = check_efficiency_mode_and_children();
        throttling.set_current_process_efficiency(false)?;
        result?;
        assert_eq!(priority_class(std::process::id())?, NORMAL_PRIORITY_CLASS.0);
        Ok(())
    }

    fn check_efficiency_mode_and_children() -> Result<()> {
        let own_priority_class = priority_class(std::process::id())?;
        anyhow::ensure!(
            own_priority_class == NORMAL_PRIORITY_CLASS.0,
            "the test process does not keep normal priority, its class is {own_priority_class:#x}"
        );
        anyhow::ensure!(
            current_process_is_throttled()?,
            "the test process is not power throttled"
        );

        let mut command = util::command::new_command("ping.exe");
        command
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let child_priority_class = priority_class(child.id());
        child.kill()?;
        anyhow::ensure!(
            child_priority_class? == NORMAL_PRIORITY_CLASS.0,
            "a child started through new_command is not at normal priority"
        );

        let mut std_command = util::command::new_std_command("ping.exe");
        std_command.args(["-n", "30", "127.0.0.1"]);
        let mut std_child =
            util::process::Child::spawn(std_command, Stdio::null(), Stdio::null(), Stdio::null())?;
        let std_child_priority_class = priority_class(std_child.id());
        std_child.kill()?;
        anyhow::ensure!(
            std_child_priority_class? == NORMAL_PRIORITY_CLASS.0,
            "a child started through new_std_command is not at normal priority"
        );
        Ok(())
    }

    #[test]
    fn test_ending_efficiency_mode_raises_a_process_of_an_older_version() -> Result<()> {
        let mut command = util::command::new_command("ping.exe");
        command
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let child = command.spawn()?;
        set_idle_priority(child.id())?;

        end_efficiency_mode_of(child.id())?;

        assert_eq!(priority_class(child.id())?, NORMAL_PRIORITY_CLASS.0);
        Ok(())
    }

    /// Once every processor has other work, a process at idle or below-normal priority runs only
    /// with the boost that Windows gives a thread which has waited for seconds.
    #[test]
    // The answer is read with a time limit on a thread of its own, which needs blocking pipes.
    #[allow(clippy::disallowed_methods)]
    fn test_a_process_in_efficiency_mode_answers_while_every_processor_is_busy() -> Result<()> {
        let mut command = util::command::new_std_command("cmd.exe");
        command
            .args(["/d", "/q"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // The thread that takes the time must not wait for a processor itself.
        util::process::reset_to_normal_priority(std::process::id());
        let mut answering = command.spawn()?;
        let waited = time_an_answer_while_busy(&mut answering);
        answering.kill()?;
        answering.wait()?;

        let waited = waited?;
        assert!(
            waited < Duration::from_secs(1),
            "the answer took {waited:?}"
        );
        Ok(())
    }

    fn time_an_answer_while_busy(answering: &mut std::process::Child) -> Result<Duration> {
        let mut input = answering.stdin.take().context("no input pipe")?;
        let output = answering.stdout.take().context("no output pipe")?;
        let (line_sender, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output)
                .lines()
                .map_while(std::io::Result::ok)
            {
                if line_sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut ask = |word: &str| -> Result<Duration> {
            let limit = Duration::from_secs(60);
            let asked_at = Instant::now();
            input.write_all(format!("echo {word}\r\n").as_bytes())?;
            loop {
                let line = lines
                    .recv_timeout(limit.saturating_sub(asked_at.elapsed()))
                    .with_context(|| format!("no answer within {limit:?}"))?;
                if line.ends_with(word) {
                    return Ok(asked_at.elapsed());
                }
            }
        };
        ask("started")?;
        SystemProcessThrottling.set_process_efficiency(answering.id(), true)?;

        let _busy_processes = (0..std::thread::available_parallelism()?.get())
            .map(|_| {
                util::command::new_command("cmd.exe")
                    .args(["/d", "/q", "/c", "for /l %i in (1,0,2) do @rem"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        std::thread::sleep(Duration::from_secs(2));

        ask("answered")
    }

    fn set_idle_priority(process_id: u32) -> Result<()> {
        // SAFETY: OpenProcess has no memory-safety preconditions; failure is returned as an
        // error.
        let process = unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, process_id) }?;
        // SAFETY: process is a valid handle with the access this call needs.
        let result = unsafe { SetPriorityClass(process, IDLE_PRIORITY_CLASS) };
        // SAFETY: process was opened above and is closed exactly once.
        unsafe { CloseHandle(process) }?;
        Ok(result?)
    }

    fn priority_class(process_id: u32) -> Result<u32> {
        // SAFETY: OpenProcess has no memory-safety preconditions; failure is returned as an
        // error.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }?;
        // SAFETY: process is a valid handle with query access.
        let priority_class = unsafe { GetPriorityClass(process) };
        // SAFETY: process was opened above and is closed exactly once.
        unsafe { CloseHandle(process) }?;
        anyhow::ensure!(
            priority_class != 0,
            "failed to read the priority class of process {process_id}"
        );
        Ok(priority_class)
    }

    fn current_process_is_throttled() -> Result<bool> {
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: 0,
            StateMask: 0,
        };
        // SAFETY: the pseudo handle of the current process has every access right, and state
        // is writable for the size passed during this synchronous call.
        unsafe {
            GetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                std::ptr::from_mut(&mut state).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }?;
        Ok(
            state.ControlMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0
                && state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0,
        )
    }
}
