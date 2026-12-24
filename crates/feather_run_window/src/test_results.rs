//! The tree of the tests of one run, with the buttons above it.

use crate::{
    NextFailedTest, PreviousFailedTest, ToggleIgnoredTests, TogglePassedTests,
    test_command::Framework,
    test_report::HistoryEntry,
    test_tree::{
        Counts, NodeId, ReportNode, SortOrder, TestEvent, TestPath, TestPlace, TestRow, TestState,
        TestTree,
    },
};
use gpui::{
    Action, AnyElement, App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, Render,
    ScrollStrategy, UniformListScrollHandle, Window, uniform_list,
};
use menu::{
    Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use std::{ops::Range, path::PathBuf, time::Duration};
use ui::{
    ContextMenu, Disclosure, Metrics, PopoverMenu, ToolWindowHeader, Tooltip, WithScrollbar as _,
    prelude::*,
};
use util::ResultExt as _;

const ROOT_LABEL: &str = "Test Results";

pub enum TestResultsEvent {
    /// Another row, or the output of the chosen one has grown.
    ShownOutputChanged,
    Open(TestTarget),
    SortChanged(SortOrder),
    Export(ExportFormat),
    Import,
    OpenFromHistory(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Html,
    Xml,
    Text,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Xml => "xml",
            Self::Text => "txt",
        }
    }
}

/// What a double click on a test leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestTarget {
    /// `None` for results from a file that does not say which.
    pub framework: Option<Framework>,
    pub path: TestPath,
    /// Where it failed.
    pub place: Option<TestPlace>,
}

pub struct TestResults {
    framework: Option<Framework>,
    /// The kept runs of the project, the newest first.
    history: Vec<HistoryEntry>,
    tree: TestTree,
    /// `None` is the row of the whole run.
    selected: Option<NodeId>,
    rows: Vec<TestRow>,
    is_root_expanded: bool,
    shows_passed: bool,
    shows_ignored: bool,
    is_running: bool,
    was_stopped: bool,
    elapsed: Option<Duration>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
}

impl EventEmitter<TestResultsEvent> for TestResults {}

impl Focusable for TestResults {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TestResults {
    pub fn new(framework: impl Into<Option<Framework>>, cx: &mut Context<Self>) -> Self {
        Self {
            framework: framework.into(),
            history: Vec::new(),
            tree: TestTree::default(),
            selected: None,
            rows: Vec::new(),
            is_root_expanded: true,
            // As in JetBrains IDEs: what went well is only a number until it is asked for.
            shows_passed: false,
            shows_ignored: true,
            is_running: true,
            was_stopped: false,
            elapsed: None,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
        }
    }

    pub fn apply(&mut self, events: Vec<TestEvent>, cx: &mut Context<Self>) {
        if events.is_empty() {
            return;
        }
        let selected = self.selected;
        let output_length = |tree: &TestTree| selected.map(|id| tree.output(id).len());
        let previous = output_length(&self.tree);
        self.tree.apply(events);
        self.update_rows(cx);
        if output_length(&self.tree) != previous {
            cx.emit(TestResultsEvent::ShownOutputChanged);
        }
    }

    pub fn end(
        &mut self,
        was_stopped: bool,
        elapsed: impl Into<Option<Duration>>,
        cx: &mut Context<Self>,
    ) {
        self.is_running = false;
        self.was_stopped = was_stopped;
        self.elapsed = elapsed.into();
        self.tree.end();
        self.update_rows(cx);
    }

    pub fn framework(&self) -> Option<Framework> {
        self.framework
    }

    pub fn elapsed(&self) -> Option<Duration> {
        self.elapsed
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }

    /// All the tests with their outputs, for a file.
    pub fn report(&self) -> Vec<ReportNode> {
        self.tree.report()
    }

    pub fn set_history(&mut self, history: Vec<HistoryEntry>, cx: &mut Context<Self>) {
        self.history = history;
        cx.notify();
    }

    pub fn set_sort(&mut self, sort: SortOrder, cx: &mut Context<Self>) {
        self.tree.set_sort(sort);
        self.update_rows(cx);
    }

    /// Checks an order in the menu, or unchecks it and goes back to that of the runner.
    fn choose_sort(&mut self, sort: SortOrder, cx: &mut Context<Self>) {
        let sort = if self.tree.sort() == sort {
            SortOrder::Declared
        } else {
            sort
        };
        self.set_sort(sort, cx);
        cx.emit(TestResultsEvent::SortChanged(sort));
    }

    pub fn counts(&self) -> Counts {
        self.tree.counts()
    }

    pub fn failed_tests(&self) -> Vec<TestPath> {
        self.tree.failed_tests()
    }

    /// The text of the chosen test. `None` for the whole run, whose output the console has.
    pub fn selected_output(&self) -> Option<String> {
        self.selected.map(|id| self.tree.output(id))
    }

    /// The state of the whole run for its icon and its progress bar.
    pub fn state(&self) -> TestState {
        let counts = self.tree.counts();
        if counts.failed > 0 {
            TestState::Failed
        } else if self.is_running {
            TestState::Running
        } else if self.was_stopped || counts.unfinished > 0 || self.tree.is_empty() {
            TestState::Unfinished
        } else if counts.passed == 0 {
            TestState::Ignored
        } else {
            TestState::Passed
        }
    }

    /// The line above the output, such as `Tests failed: 1, passed: 3 of 4 tests – 12 ms`.
    pub fn summary(&self) -> String {
        let counts = self.tree.counts();
        if self.tree.is_empty() {
            return if self.is_running {
                "Instantiating tests…".to_string()
            } else if self.was_stopped {
                "Stopped".to_string()
            } else {
                "No tests were found".to_string()
            };
        }
        let mut parts = Vec::new();
        for (label, count) in [
            ("failed", counts.failed),
            ("passed", counts.passed),
            ("ignored", counts.ignored),
        ] {
            if count > 0 {
                parts.push(format!("{label}: {count}"));
            }
        }
        let mut text = if parts.is_empty() {
            "Running tests…".to_string()
        } else {
            format!("Tests {}", parts.join(", "))
        };
        let noun = if counts.expected == 1 {
            "test"
        } else {
            "tests"
        };
        text.push_str(&format!(" of {} {noun}", counts.expected));
        if let Some(elapsed) = self.elapsed {
            text.push_str(&format!(" – {}", describe_time(elapsed)));
        }
        if self.was_stopped {
            text = format!("Stopped. {text}");
        }
        text
    }

    fn update_rows(&mut self, cx: &mut Context<Self>) {
        self.rows = if self.is_root_expanded {
            self.tree.rows(self.shows_passed, self.shows_ignored)
        } else {
            Vec::new()
        };
        cx.notify();
    }

    /// The position in the list, where the whole run is first.
    fn selected_row(&self) -> Option<usize> {
        match self.selected {
            None => Some(0),
            Some(id) => self
                .rows
                .iter()
                .position(|row| row.node == id)
                .map(|row| row + 1),
        }
    }

    fn node_of_row(&self, row: usize) -> Option<NodeId> {
        self.rows.get(row.checked_sub(1)?).map(|row| row.node)
    }

    fn select(&mut self, node: Option<NodeId>, cx: &mut Context<Self>) {
        if self.selected != node {
            self.selected = node;
            cx.emit(TestResultsEvent::ShownOutputChanged);
        }
        if let Some(row) = self.selected_row() {
            self.scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let row = row.min(self.rows.len());
        self.select(self.node_of_row(row), cx);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select_row(self.selected_row().map_or(0, |row| row + 1), cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.select_row(self.selected_row().unwrap_or(0).saturating_sub(1), cx);
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select_row(0, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.select_row(self.rows.len(), cx);
    }

    fn select_child(&mut self, _: &SelectChild, window: &mut Window, cx: &mut Context<Self>) {
        let is_open = match self.selected {
            None => self.is_root_expanded,
            Some(id) => match self.tree.node(id) {
                Some(node) if !node.children.is_empty() => self.tree.is_expanded(id),
                _ => return,
            },
        };
        if is_open {
            self.select_next(&SelectNext, window, cx);
        } else {
            self.set_expanded(self.selected, true, cx);
        }
    }

    fn select_parent(&mut self, _: &SelectParent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            self.set_expanded(None, false, cx);
            return;
        };
        let Some(node) = self.tree.node(id) else {
            return;
        };
        if !node.children.is_empty() && self.tree.is_expanded(id) {
            self.set_expanded(Some(id), false, cx);
        } else {
            self.select(node.parent, cx);
        }
    }

    fn set_expanded(&mut self, node: Option<NodeId>, is_expanded: bool, cx: &mut Context<Self>) {
        match node {
            Some(id) => self.tree.set_expanded(id, is_expanded),
            None => self.is_root_expanded = is_expanded,
        }
        self.update_rows(cx);
        // A row that is folded away cannot stay the chosen one.
        if self.selected_row().is_none() {
            self.select(node, cx);
        }
    }

    fn set_all_expanded(&mut self, is_expanded: bool, cx: &mut Context<Self>) {
        self.is_root_expanded = true;
        self.tree.set_all_expanded(is_expanded);
        self.update_rows(cx);
        if self.selected_row().is_none() {
            self.select(None, cx);
        }
    }

    pub fn go_to_failed(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(id) = self.tree.next_failed(self.selected, forward) {
            self.is_root_expanded = true;
            self.tree.reveal(id);
            self.update_rows(cx);
            self.select(Some(id), cx);
        }
    }

    pub fn toggle_passed(&mut self, cx: &mut Context<Self>) {
        self.shows_passed = !self.shows_passed;
        self.after_filter_change(cx);
    }

    pub fn toggle_ignored(&mut self, cx: &mut Context<Self>) {
        self.shows_ignored = !self.shows_ignored;
        self.after_filter_change(cx);
    }

    fn after_filter_change(&mut self, cx: &mut Context<Self>) {
        self.update_rows(cx);
        if self.selected_row().is_none() {
            self.select(None, cx);
        }
    }

    fn open_selected(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            return;
        };
        cx.emit(TestResultsEvent::Open(TestTarget {
            framework: self.framework,
            path: self.tree.path(id),
            place: self.tree.node(id).and_then(|node| node.place.clone()),
        }));
    }

    fn render_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        range
            .filter_map(|row| {
                if row == 0 {
                    return Some(self.render_row(
                        row,
                        None,
                        0,
                        Some(self.is_root_expanded),
                        ROOT_LABEL.into(),
                        self.state(),
                        self.elapsed,
                        cx,
                    ));
                }
                let row_of_tree = self.rows.get(row - 1)?;
                let node = self.tree.node(row_of_tree.node)?;
                Some(self.render_row(
                    row,
                    Some(row_of_tree.node),
                    row_of_tree.depth + 1,
                    row_of_tree.is_expanded,
                    node.name.clone().into(),
                    node.state,
                    node.duration,
                    cx,
                ))
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_row(
        &self,
        row: usize,
        node: Option<NodeId>,
        depth: usize,
        is_expanded: Option<bool>,
        name: SharedString,
        state: TestState,
        duration: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let metrics = Metrics::get(cx);
        let is_selected = self.selected == node;
        let (icon, color) = state_icon(state);
        h_flex()
            .id(("test-row", row))
            .w_full()
            .h(metrics.row_height.rems())
            .pl(metrics.tree_inset.rems() + metrics.tree_indent.rems() * depth as f32)
            .pr(metrics.tree_inset.rems())
            .gap(metrics.row_icon_gap.rems())
            .when(is_selected, |this| {
                this.bg(cx.theme().colors().ghost_element_selected)
            })
            .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
            .child(
                div()
                    .w(IconSize::Medium.rems())
                    .flex_none()
                    .children(is_expanded.map(|is_expanded| {
                        Disclosure::new(("test-disclosure", row), is_expanded).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_expanded(node, !is_expanded, cx);
                            }),
                        )
                    })),
            )
            .child(Icon::new(icon).size(IconSize::Small).color(color))
            .child(
                // About eight letters of a name stay. The time gives way first.
                div().flex_1().min_w(rems_from_px(56_f32)).child(
                    Label::new(name)
                        .size(LabelSize::Small)
                        .single_line()
                        .truncate(),
                ),
            )
            .children(duration.map(|duration| {
                Label::new(describe_time(duration))
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate()
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus_handle.clone(), cx);
                this.select(node, cx);
                if event.click_count() > 1 {
                    match (node, is_expanded) {
                        (None, _) => {
                            this.set_expanded(None, is_expanded != Some(true), cx);
                        }
                        (Some(_), _) => this.open_selected(&Confirm, window, cx),
                    }
                }
            }))
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let has_failed = self.tree.counts().failed > 0;
        let focus_handle = self.focus_handle.clone();
        let button = |id: &'static str, icon: IconName, label: &'static str| {
            ToolWindowHeader::button(id, icon)
                .aria_label(label)
                .tab_index(0isize)
        };
        let with_action = |button: IconButton, label: &'static str, action: Box<dyn Action>| {
            let focus_handle = focus_handle.clone();
            button.tooltip(move |_, cx| {
                Tooltip::for_action_in(label, action.as_ref(), &focus_handle, cx)
            })
        };
        h_flex()
            .debug_selector(|| "test-results-toolbar".into())
            .flex_none()
            .flex_wrap()
            .w_full()
            .px(metrics.panel_toolbar_inset_x.rems())
            .py(metrics.panel_toolbar_inset_y.rems())
            .gap(metrics.action_gap.rems())
            .child(
                with_action(
                    button("show-passed", IconName::Check, "Show Passed"),
                    "Show Passed",
                    TogglePassedTests.boxed_clone(),
                )
                .toggle_state(self.shows_passed)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_passed(cx))),
            )
            .child(
                with_action(
                    button("show-ignored", IconName::EyeOff, "Show Ignored"),
                    "Show Ignored",
                    ToggleIgnoredTests.boxed_clone(),
                )
                .toggle_state(self.shows_ignored)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_ignored(cx))),
            )
            .child(
                button("expand-tests", IconName::ExpandVertical, "Expand All")
                    .tooltip(Tooltip::text("Expand All"))
                    .on_click(cx.listener(|this, _, _, cx| this.set_all_expanded(true, cx))),
            )
            .child(
                button("collapse-tests", IconName::ListCollapse, "Collapse All")
                    .tooltip(Tooltip::text("Collapse All"))
                    .on_click(cx.listener(|this, _, _, cx| this.set_all_expanded(false, cx))),
            )
            .child(
                with_action(
                    button("previous-failed", IconName::ArrowUp, "Previous Failed Test"),
                    "Previous Failed Test",
                    PreviousFailedTest.boxed_clone(),
                )
                .disabled(!has_failed)
                .on_click(cx.listener(|this, _, _, cx| this.go_to_failed(false, cx))),
            )
            .child(
                with_action(
                    button("next-failed", IconName::ArrowDown, "Next Failed Test"),
                    "Next Failed Test",
                    NextFailedTest.boxed_clone(),
                )
                .disabled(!has_failed)
                .on_click(cx.listener(|this, _, _, cx| this.go_to_failed(true, cx))),
            )
            .child(self.render_sort_menu(cx))
            .child(self.render_history_menu(cx))
            .child(self.render_export_menu(cx))
    }

    fn render_sort_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let results = cx.entity().downgrade();
        let sort = self.tree.sort();
        let has_durations = self.tree.has_durations();
        PopoverMenu::new("sort-tests")
            .trigger_with_tooltip(
                ToolWindowHeader::button("sort-tests-button", IconName::Filter)
                    .aria_label("Sort")
                    .tab_index(0isize),
                Tooltip::text("Sort"),
            )
            .menu(move |window, cx| {
                let results = results.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    let choose = |order: SortOrder| {
                        let results = results.clone();
                        move |_: &mut Window, cx: &mut App| {
                            results
                                .update(cx, |results, cx| results.choose_sort(order, cx))
                                .log_err();
                        }
                    };
                    menu = menu.toggleable_entry(
                        "Sort Alphabetically",
                        sort == SortOrder::Name,
                        IconPosition::Start,
                        None,
                        choose(SortOrder::Name),
                    );
                    menu = menu.toggleable_entry_disabled_when(
                        "Sort by Duration",
                        sort == SortOrder::Duration,
                        !has_durations,
                        IconPosition::Start,
                        None,
                        choose(SortOrder::Duration),
                    );
                    if !has_durations {
                        menu = menu.label("The test runner gave no times");
                    }
                    menu
                }))
            })
    }

    fn render_history_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let results = cx.entity().downgrade();
        let history = self.history.clone();
        PopoverMenu::new("test-history")
            .trigger_with_tooltip(
                ToolWindowHeader::button("test-history-button", IconName::Clock)
                    .aria_label("Test History")
                    .tab_index(0isize),
                Tooltip::text("Test History and Import"),
            )
            .menu(move |window, cx| {
                let results = results.clone();
                let history = history.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    menu = menu.header("Test History");
                    if history.is_empty() {
                        menu = menu.label("No earlier test runs");
                    }
                    for entry in history {
                        let results = results.clone();
                        let label = entry.label();
                        menu = menu.entry(label, None, move |_, cx| {
                            let path = entry.path.clone();
                            results
                                .update(cx, |_, cx| {
                                    cx.emit(TestResultsEvent::OpenFromHistory(path))
                                })
                                .log_err();
                        });
                    }
                    menu.separator()
                        .entry("Import Tests from File…", None, move |_, cx| {
                            results
                                .update(cx, |_, cx| cx.emit(TestResultsEvent::Import))
                                .log_err();
                        })
                }))
            })
    }

    fn render_export_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let results = cx.entity().downgrade();
        let is_empty = self.tree.is_empty();
        PopoverMenu::new("export-tests")
            .trigger_with_tooltip(
                ToolWindowHeader::button("export-tests-button", IconName::Share)
                    .aria_label("Export Test Results")
                    .disabled(is_empty)
                    .tab_index(0isize),
                Tooltip::text("Export Test Results"),
            )
            .menu(move |window, cx| {
                let results = results.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for (label, format) in [
                        ("Export as HTML…", ExportFormat::Html),
                        ("Export as XML…", ExportFormat::Xml),
                        ("Export as Text…", ExportFormat::Text),
                    ] {
                        let results = results.clone();
                        menu = menu.entry(label, None, move |_, cx| {
                            results
                                .update(cx, |_, cx| cx.emit(TestResultsEvent::Export(format)))
                                .log_err();
                        });
                    }
                    menu
                }))
            })
    }

    #[cfg(test)]
    pub fn history_labels(&self) -> Vec<String> {
        self.history.iter().map(HistoryEntry::label).collect()
    }

    #[cfg(test)]
    pub fn labels(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter_map(|row| Some(self.tree.node(row.node)?.name.clone()))
            .collect()
    }

    #[cfg(test)]
    pub fn selected_path(&self) -> Option<TestPath> {
        self.selected.map(|id| self.tree.path(id))
    }
}

pub fn state_icon(state: TestState) -> (IconName, Color) {
    match state {
        TestState::Running => (IconName::LoadCircle, Color::Accent),
        TestState::Passed => (IconName::Check, Color::Success),
        TestState::Failed => (IconName::XCircle, Color::Error),
        TestState::Ignored => (IconName::EyeOff, Color::Warning),
        TestState::Unfinished => (IconName::Stop, Color::Muted),
    }
}

pub fn describe_time(duration: Duration) -> String {
    let milliseconds = duration.as_millis();
    if milliseconds < 1000 {
        return format!("{milliseconds} ms");
    }
    let seconds = duration.as_secs();
    if seconds < 60 {
        format!("{seconds} sec {} ms", milliseconds % 1000)
    } else {
        format!("{} min {} sec", seconds / 60, seconds % 60)
    }
}

impl Render for TestResults {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = uniform_list(
            "tests",
            self.rows.len() + 1,
            cx.processor(|this, range: Range<usize>, _, cx| this.render_rows(range, cx)),
        )
        .size_full()
        .track_scroll(&self.scroll_handle);
        v_flex()
            .key_context("RunTestTree")
            .size_full()
            .overflow_hidden()
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .id("test-tree")
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(Self::select_next))
                    .on_action(cx.listener(Self::select_previous))
                    .on_action(cx.listener(Self::select_first))
                    .on_action(cx.listener(Self::select_last))
                    .on_action(cx.listener(Self::select_child))
                    .on_action(cx.listener(Self::select_parent))
                    .on_action(cx.listener(Self::open_selected))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(list)
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn finished(path: &[&str], state: TestState) -> TestEvent {
        TestEvent::Finished {
            path: path.iter().map(|name| name.to_string()).collect(),
            state,
            duration: None,
        }
    }

    #[gpui::test]
    fn shows_only_what_needs_attention_at_first(cx: &mut TestAppContext) {
        let results = cx.new(|cx| TestResults::new(Framework::CargoTest, cx));
        results.update(cx, |results, cx| {
            assert_eq!(results.summary(), "Instantiating tests…");
            results.apply(
                vec![
                    TestEvent::Expected(4),
                    finished(&["demo", "one"], TestState::Passed),
                    finished(&["demo", "two"], TestState::Failed),
                    finished(&["demo", "three"], TestState::Ignored),
                ],
                cx,
            );
            assert_eq!(
                results.summary(),
                "Tests failed: 1, passed: 1, ignored: 1 of 4 tests"
            );
            assert_eq!(results.labels(), ["demo", "two", "three"]);

            results.toggle_passed(cx);
            results.toggle_ignored(cx);
            assert_eq!(results.labels(), ["demo", "one", "two"]);

            results.end(false, Duration::from_millis(1200), cx);
            assert_eq!(results.state(), TestState::Failed);
            assert!(results.summary().ends_with("– 1 sec 200 ms"));
        });
    }

    #[gpui::test]
    fn a_hidden_test_cannot_stay_chosen(cx: &mut TestAppContext) {
        let results = cx.new(|cx| TestResults::new(Framework::CargoTest, cx));
        results.update(cx, |results, cx| {
            results.apply(
                vec![
                    finished(&["demo", "one"], TestState::Ignored),
                    finished(&["demo", "two"], TestState::Failed),
                ],
                cx,
            );
            results.go_to_failed(true, cx);
            assert_eq!(
                results.selected_path(),
                Some(vec!["demo".to_string(), "two".to_string()])
            );
            results.select_row(2, cx);
            assert_eq!(
                results
                    .selected_path()
                    .and_then(|path| path.last().cloned()),
                Some("one".to_string())
            );
            results.toggle_ignored(cx);
            assert_eq!(results.selected_path(), None);
        });
    }

    #[gpui::test]
    fn a_run_without_tests_says_so(cx: &mut TestAppContext) {
        let results = cx.new(|cx| TestResults::new(Framework::GoTest, cx));
        results.update(cx, |results, cx| {
            results.end(false, Duration::ZERO, cx);
            assert_eq!(results.summary(), "No tests were found");
            assert_eq!(results.state(), TestState::Unfinished);
        });
    }
}
