//! The tests of one run as a tree, with their states, times and outputs. It knows nothing of the
//! user interface and nothing of the frameworks.

use collections::{HashMap, HashSet};
use std::time::Duration;

/// A test that writes more than this has the rest only in the output of the whole run.
const MAX_OUTPUT: usize = 512 * 1024;
const CUT_NOTE: &str = "\n… The rest is in the output of the whole run.\n";

pub type NodeId = usize;

/// The names from the outermost suite to the test.
pub type TestPath = Vec<String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestState {
    Running,
    Passed,
    Failed,
    Ignored,
    /// The run ended before the test did.
    Unfinished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestPlace {
    pub file: String,
    /// Starts at 1.
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub expected: String,
    pub actual: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TestEvent {
    /// So many more tests will run.
    Expected(usize),
    Started {
        path: TestPath,
    },
    Finished {
        path: TestPath,
        state: TestState,
        duration: Option<Duration>,
    },
    SuiteFinished {
        path: TestPath,
        failed: bool,
        duration: Option<Duration>,
    },
    /// Adds to the time of a test that is known already.
    Took {
        path: TestPath,
        duration: Duration,
    },
    /// A line of the output, with its end.
    Output {
        path: TestPath,
        text: String,
    },
    /// Where the test failed.
    Place {
        path: TestPath,
        place: TestPlace,
    },
    Compared {
        path: TestPath,
        comparison: Comparison,
    },
}

#[derive(Debug)]
pub struct TestNode {
    pub name: String,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    is_test: bool,
    /// Its own state. That of a suite follows from its children.
    own_state: Option<TestState>,
    pub state: TestState,
    pub duration: Option<Duration>,
    pub output: String,
    is_output_cut: bool,
    pub place: Option<TestPlace>,
    pub comparison: Option<Comparison>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub running: usize,
    pub unfinished: usize,
    /// How many tests the framework announced, or as many as there are.
    pub expected: usize,
}

impl Counts {
    pub fn finished(&self) -> usize {
        self.passed + self.failed + self.ignored
    }

    pub fn known(&self) -> usize {
        self.finished() + self.running + self.unfinished
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestRow {
    pub node: NodeId,
    pub depth: usize,
    /// `None` for a row without children.
    pub is_expanded: Option<bool>,
}

#[derive(Default)]
pub struct TestTree {
    nodes: Vec<TestNode>,
    roots: Vec<NodeId>,
    by_place: HashMap<(Option<NodeId>, String), NodeId>,
    expected: usize,
    /// What the user opened or closed.
    expansion: HashMap<NodeId, bool>,
    has_ended: bool,
}

impl TestTree {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, id: NodeId) -> Option<&TestNode> {
        self.nodes.get(id)
    }

    pub fn path(&self, id: NodeId) -> TestPath {
        let mut path = Vec::new();
        let mut current = Some(id);
        while let Some(node) = current.and_then(|id| self.nodes.get(id)) {
            path.push(node.name.clone());
            current = node.parent;
        }
        path.reverse();
        path
    }

    pub fn find(&self, path: &[String]) -> Option<NodeId> {
        let mut current = None;
        for name in path {
            current = Some(*self.by_place.get(&(current, name.clone()))?);
        }
        current
    }

    fn find_or_add(&mut self, path: &[String]) -> Option<NodeId> {
        let mut current: Option<NodeId> = None;
        for name in path {
            let key = (current, name.clone());
            let id = match self.by_place.get(&key) {
                Some(id) => *id,
                None => {
                    // A child always comes behind its parent, which `update_states` relies on.
                    let id = self.nodes.len();
                    self.nodes.push(TestNode {
                        name: name.clone(),
                        parent: current,
                        children: Vec::new(),
                        is_test: false,
                        own_state: None,
                        state: TestState::Running,
                        duration: None,
                        output: String::new(),
                        is_output_cut: false,
                        place: None,
                        comparison: None,
                    });
                    match current.and_then(|parent| self.nodes.get_mut(parent)) {
                        Some(parent) => parent.children.push(id),
                        None => self.roots.push(id),
                    }
                    self.by_place.insert(key, id);
                    id
                }
            };
            current = Some(id);
        }
        current
    }

    pub fn apply(&mut self, events: impl IntoIterator<Item = TestEvent>) {
        for event in events {
            self.apply_event(event);
        }
        self.update_states();
    }

    fn apply_event(&mut self, event: TestEvent) {
        match event {
            TestEvent::Expected(count) => self.expected += count,
            TestEvent::Started { path } => {
                if let Some(node) = self
                    .find_or_add(&path)
                    .and_then(|id| self.nodes.get_mut(id))
                {
                    node.is_test = true;
                    node.own_state.get_or_insert(TestState::Running);
                }
            }
            TestEvent::Finished {
                path,
                state,
                duration,
            } => {
                if let Some(node) = self
                    .find_or_add(&path)
                    .and_then(|id| self.nodes.get_mut(id))
                {
                    node.is_test = true;
                    node.own_state = Some(state);
                    node.duration = duration.or(node.duration);
                }
            }
            TestEvent::SuiteFinished {
                path,
                failed,
                duration,
            } => {
                // A package without tests is not worth a row.
                let id = if failed {
                    self.find_or_add(&path)
                } else {
                    self.find(&path)
                };
                if let Some(node) = id.and_then(|id| self.nodes.get_mut(id)) {
                    node.is_test = false;
                    node.own_state = failed.then_some(TestState::Failed);
                    node.duration = duration.or(node.duration);
                }
            }
            TestEvent::Took { path, duration } => {
                if let Some(node) = self.find(&path).and_then(|id| self.nodes.get_mut(id)) {
                    node.duration = Some(node.duration.unwrap_or_default() + duration);
                }
            }
            TestEvent::Output { path, text } => {
                if let Some(node) = self
                    .find_or_add(&path)
                    .and_then(|id| self.nodes.get_mut(id))
                {
                    if node.output.len() + text.len() <= MAX_OUTPUT {
                        node.output.push_str(&text);
                    } else if !node.is_output_cut {
                        node.is_output_cut = true;
                        node.output.push_str(CUT_NOTE);
                    }
                }
            }
            TestEvent::Place { path, place } => {
                if let Some(node) = self.find(&path).and_then(|id| self.nodes.get_mut(id)) {
                    node.place = Some(place);
                }
            }
            TestEvent::Compared { path, comparison } => {
                if let Some(node) = self.find(&path).and_then(|id| self.nodes.get_mut(id)) {
                    node.comparison = Some(comparison);
                }
            }
        }
    }

    /// The program has ended. A test without a result has none anymore.
    pub fn end(&mut self) {
        self.has_ended = true;
        for node in &mut self.nodes {
            if node.own_state == Some(TestState::Running) {
                node.own_state = Some(TestState::Unfinished);
            }
        }
        self.update_states();
    }

    fn update_states(&mut self) {
        for id in (0..self.nodes.len()).rev() {
            let children = match self.nodes.get(id) {
                Some(node) => node
                    .children
                    .iter()
                    .filter_map(|child| Some(self.nodes.get(*child)?.state))
                    .collect::<Vec<_>>(),
                None => continue,
            };
            let has_ended = self.has_ended;
            let Some(node) = self.nodes.get_mut(id) else {
                continue;
            };
            let states = || children.iter().copied().chain(node.own_state);
            let has = |wanted: TestState| states().any(|state| state == wanted);
            node.state = if has(TestState::Failed) {
                TestState::Failed
            } else if has(TestState::Running) {
                TestState::Running
            } else if has(TestState::Unfinished) {
                TestState::Unfinished
            } else if has(TestState::Passed) {
                TestState::Passed
            } else if has(TestState::Ignored) {
                TestState::Ignored
            } else if has_ended {
                TestState::Unfinished
            } else {
                TestState::Running
            };
        }
    }

    /// A test with subtests counts only when it failed by itself.
    fn is_counted(&self, node: &TestNode) -> bool {
        let has_failed_child = || {
            node.children.iter().any(|child| {
                self.nodes
                    .get(*child)
                    .is_some_and(|child| child.state == TestState::Failed)
            })
        };
        if node.children.is_empty() {
            node.is_test || node.own_state == Some(TestState::Failed)
        } else {
            node.own_state == Some(TestState::Failed) && !has_failed_child()
        }
    }

    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for node in self.nodes.iter().filter(|node| self.is_counted(node)) {
            match node.state {
                TestState::Passed => counts.passed += 1,
                TestState::Failed => counts.failed += 1,
                TestState::Ignored => counts.ignored += 1,
                TestState::Running => counts.running += 1,
                TestState::Unfinished => counts.unfinished += 1,
            }
        }
        counts.expected = self.expected.max(counts.known());
        counts
    }

    /// The places of the failed tests, for running them again.
    pub fn failed_tests(&self) -> Vec<TestPath> {
        self.in_order()
            .into_iter()
            .filter(|id| self.is_failed_test(*id))
            .map(|id| self.path(id))
            .collect()
    }

    fn is_failed_test(&self, id: NodeId) -> bool {
        self.nodes
            .get(id)
            .is_some_and(|node| node.state == TestState::Failed && self.is_counted(node))
    }

    fn in_order(&self) -> Vec<NodeId> {
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut pending = self.roots.iter().rev().copied().collect::<Vec<_>>();
        while let Some(id) = pending.pop() {
            order.push(id);
            if let Some(node) = self.nodes.get(id) {
                pending.extend(node.children.iter().rev());
            }
        }
        order
    }

    /// The failed test after or before `from`, around the end.
    pub fn next_failed(&self, from: Option<NodeId>, forward: bool) -> Option<NodeId> {
        let order = self.in_order();
        let position = from.and_then(|from| order.iter().position(|id| *id == from));
        let failed = order
            .iter()
            .enumerate()
            .filter(|(_, id)| self.is_failed_test(**id))
            .collect::<Vec<_>>();
        let found = match (position, forward) {
            (None, true) => failed.first(),
            (None, false) => failed.last(),
            (Some(position), true) => failed
                .iter()
                .find(|(index, _)| *index > position)
                .or(failed.first()),
            (Some(position), false) => failed
                .iter()
                .rev()
                .find(|(index, _)| *index < position)
                .or(failed.last()),
        };
        found.map(|(_, id)| **id)
    }

    pub fn is_expanded(&self, id: NodeId) -> bool {
        self.expansion.get(&id).copied().unwrap_or_else(|| {
            // What went well folds away, unless it is all there is.
            self.nodes
                .get(id)
                .is_some_and(|node| !matches!(node.state, TestState::Passed | TestState::Ignored))
                || self.roots.len() == 1 && self.roots.first() == Some(&id)
        })
    }

    pub fn set_expanded(&mut self, id: NodeId, is_expanded: bool) {
        self.expansion.insert(id, is_expanded);
    }

    pub fn set_all_expanded(&mut self, is_expanded: bool) {
        self.expansion = (0..self.nodes.len())
            .filter(|id| {
                self.nodes
                    .get(*id)
                    .is_some_and(|node| !node.children.is_empty())
            })
            .map(|id| (id, is_expanded))
            .collect();
    }

    /// Opens everything above a test.
    pub fn reveal(&mut self, id: NodeId) {
        let mut parent = self.nodes.get(id).and_then(|node| node.parent);
        while let Some(id) = parent {
            self.expansion.insert(id, true);
            parent = self.nodes.get(id).and_then(|node| node.parent);
        }
    }

    pub fn rows(&self, shows_passed: bool, shows_ignored: bool) -> Vec<TestRow> {
        let is_shown = |node: &TestNode| match node.state {
            TestState::Passed => shows_passed,
            TestState::Ignored => shows_ignored,
            TestState::Running | TestState::Failed | TestState::Unfinished => true,
        };
        // A suite is as visible as the tests in it, whatever its own state is.
        let mut shown = HashSet::default();
        for id in (0..self.nodes.len()).rev() {
            if let Some(node) = self.nodes.get(id)
                && (node.children.iter().any(|child| shown.contains(child))
                    || node.children.is_empty() && is_shown(node))
            {
                shown.insert(id);
            }
        }
        let mut rows = Vec::new();
        let mut pending = self
            .roots
            .iter()
            .rev()
            .map(|id| (*id, 0))
            .collect::<Vec<_>>();
        while let Some((id, depth)) = pending.pop() {
            let Some(node) = self.nodes.get(id).filter(|_| shown.contains(&id)) else {
                continue;
            };
            let is_expanded = (!node.children.is_empty()).then(|| self.is_expanded(id));
            rows.push(TestRow {
                node: id,
                depth,
                is_expanded,
            });
            if is_expanded == Some(true) {
                pending.extend(node.children.iter().rev().map(|child| (*child, depth + 1)));
            }
        }
        rows
    }

    /// The outputs of a test, or of all the tests in a suite.
    pub fn output(&self, id: NodeId) -> String {
        let mut output = String::new();
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            if let Some(node) = self.nodes.get(id) {
                output.push_str(&node.output);
                if let Some(comparison) = &node.comparison {
                    output.push_str(&comparison.text());
                }
                pending.extend(node.children.iter().rev());
            }
        }
        output
    }
}

impl Comparison {
    /// Colored as the difference of two files is.
    fn text(&self) -> String {
        let mut text = String::from("\n");
        for (title, color, value) in [
            ("Expected", "\x1b[32m", &self.expected),
            ("Actual", "\x1b[31m", &self.actual),
        ] {
            let is_long = value.contains('\n');
            text.push_str(&format!(
                "{title}:{}{color}{}\x1b[0m\n",
                if is_long { "\n" } else { " " },
                value.trim_end().replace('\n', &format!("\x1b[0m\n{color}"))
            ));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> TestPath {
        text.split('/').map(str::to_string).collect()
    }

    fn finished(text: &str, state: TestState) -> TestEvent {
        TestEvent::Finished {
            path: path(text),
            state,
            duration: None,
        }
    }

    fn names(tree: &TestTree, shows_passed: bool, shows_ignored: bool) -> Vec<String> {
        tree.rows(shows_passed, shows_ignored)
            .iter()
            .map(|row| {
                format!(
                    "{}{}",
                    "  ".repeat(row.depth),
                    tree.node(row.node).expect("the row has a node").name
                )
            })
            .collect()
    }

    fn sample() -> TestTree {
        let mut tree = TestTree::default();
        tree.apply([
            TestEvent::Expected(5),
            finished("a/one", TestState::Passed),
            finished("a/two", TestState::Failed),
            finished("b/three", TestState::Passed),
            finished("b/four", TestState::Ignored),
            TestEvent::Started {
                path: path("c/five"),
            },
        ]);
        tree
    }

    #[test]
    fn a_suite_has_the_worst_state_of_its_tests() {
        let mut tree = sample();
        let state = |tree: &TestTree, text: &str| {
            let id = tree.find(&path(text)).expect("it exists");
            tree.node(id).expect("it exists").state
        };
        assert_eq!(state(&tree, "a"), TestState::Failed);
        assert_eq!(state(&tree, "b"), TestState::Passed);
        assert_eq!(state(&tree, "c"), TestState::Running);
        assert_eq!(
            tree.counts(),
            Counts {
                passed: 2,
                failed: 1,
                ignored: 1,
                running: 1,
                unfinished: 0,
                expected: 5
            }
        );

        tree.end();
        assert_eq!(state(&tree, "c/five"), TestState::Unfinished);
        assert_eq!(state(&tree, "c"), TestState::Unfinished);
        assert_eq!(tree.counts().finished(), 4);
    }

    #[test]
    fn what_passed_folds_away_and_can_be_hidden() {
        let mut tree = sample();
        assert_eq!(
            names(&tree, true, true),
            ["a", "  one", "  two", "b", "c", "  five"]
        );
        assert_eq!(
            names(&tree, false, true),
            ["a", "  two", "b", "c", "  five"]
        );
        assert_eq!(names(&tree, false, false), ["a", "  two", "c", "  five"]);

        let suite = tree.find(&path("b")).expect("it exists");
        tree.set_expanded(suite, true);
        assert_eq!(
            names(&tree, true, false),
            ["a", "  one", "  two", "b", "  three", "c", "  five"]
        );
        tree.set_all_expanded(false);
        assert_eq!(names(&tree, true, true), ["a", "b", "c"]);
        let test = tree.find(&path("a/two")).expect("it exists");
        tree.reveal(test);
        assert_eq!(names(&tree, true, true), ["a", "  one", "  two", "b", "c"]);
    }

    #[test]
    fn goes_around_the_failed_tests() {
        let mut tree = sample();
        tree.apply([finished("c/six", TestState::Failed)]);
        let two = tree.find(&path("a/two"));
        let six = tree.find(&path("c/six"));
        assert_eq!(tree.next_failed(None, true), two);
        assert_eq!(tree.next_failed(two, true), six);
        assert_eq!(tree.next_failed(six, true), two);
        assert_eq!(tree.next_failed(two, false), six);
        assert_eq!(tree.failed_tests(), [path("a/two"), path("c/six")]);
    }

    #[test]
    fn a_test_with_subtests_counts_once() {
        let mut tree = TestTree::default();
        tree.apply([
            TestEvent::Started { path: path("p/T") },
            finished("p/T/sub", TestState::Failed),
            finished("p/T", TestState::Failed),
        ]);
        assert_eq!(tree.counts().failed, 1);
        assert_eq!(tree.failed_tests(), [path("p/T/sub")]);

        // It can also fail after its subtests went well.
        tree.apply([
            finished("p/U/sub", TestState::Passed),
            finished("p/U", TestState::Failed),
        ]);
        assert_eq!(tree.failed_tests(), [path("p/T/sub"), path("p/U")]);
    }

    #[test]
    fn a_suite_that_cannot_start_counts_as_failed() {
        let mut tree = TestTree::default();
        tree.apply([
            TestEvent::SuiteFinished {
                path: path("empty"),
                failed: false,
                duration: None,
            },
            TestEvent::SuiteFinished {
                path: path("broken"),
                failed: true,
                duration: None,
            },
        ]);
        assert_eq!(names(&tree, true, true), ["broken"]);
        assert_eq!(tree.counts().failed, 1);
    }

    #[test]
    fn keeps_the_output_of_each_test_within_limits() {
        let mut tree = TestTree::default();
        let output = |text: &str| TestEvent::Output {
            path: path("a/one"),
            text: text.to_string(),
        };
        tree.apply([finished("a/one", TestState::Failed), output("first\n")]);
        tree.apply([
            output(&"x".repeat(MAX_OUTPUT)),
            output(&"y".repeat(MAX_OUTPUT)),
        ]);
        let suite = tree.find(&path("a")).expect("it exists");
        assert_eq!(tree.output(suite), format!("first\n{CUT_NOTE}"));

        tree.apply([TestEvent::Compared {
            path: path("a/one"),
            comparison: Comparison {
                expected: "1".to_string(),
                actual: "2".to_string(),
            },
        }]);
        assert!(
            tree.output(suite)
                .ends_with("\nExpected: \x1b[32m1\x1b[0m\nActual: \x1b[31m2\x1b[0m\n")
        );
    }

    #[test]
    fn times_add_up_only_for_known_tests() {
        let mut tree = TestTree::default();
        let took = |text: &str, milliseconds: u64| TestEvent::Took {
            path: path(text),
            duration: Duration::from_millis(milliseconds),
        };
        tree.apply([
            finished("a/one", TestState::Passed),
            took("a/one", 10),
            took("a/one", 5),
            took("other", 5),
        ]);
        let id = tree.find(&path("a/one")).expect("it exists");
        assert_eq!(
            tree.node(id).expect("it exists").duration,
            Some(Duration::from_millis(15))
        );
        assert_eq!(tree.find(&path("other")), None);
    }
}
