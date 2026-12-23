//! The outputs of `pytest -vv --durations=0` and of `python -m unittest -v`.

use super::{LineParser, Shown, banner, output, parse_place, seconds};
use crate::test_tree::{Comparison, TestEvent, TestPath, TestPlace, TestState};

#[derive(Default)]
pub struct Pytest {
    /// The test whose name stands on the last line, when it writes something before its result.
    current: Option<TestPath>,
    /// The failed tests in the order of their results, which is that of the failures.
    failed: Vec<TestPath>,
    part: PytestPart,
    section: Option<TestPath>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PytestPart {
    #[default]
    Tests,
    Failures,
    Errors,
    Durations,
    Other,
}

/// `tests/test_a.py::TestA::test_x[a::b]`
fn pytest_path(id: &str) -> Option<TestPath> {
    // With `-vv` a test that another file defines names that one too.
    let id = id.split(" <- ").next().unwrap_or(id).trim();
    let (names, parameters) = match id.find('[') {
        Some(start) => id.split_at(start),
        None => (id, ""),
    };
    let mut path = names.split("::").map(str::to_string).collect::<Vec<_>>();
    if path.len() < 2 || path.iter().any(String::is_empty) {
        return None;
    }
    if let Some(last) = path.last_mut() {
        last.push_str(parameters);
    }
    Some(path)
}

fn pytest_state(word: &str) -> Option<TestState> {
    Some(match word {
        "PASSED" | "XPASS" => TestState::Passed,
        "FAILED" | "ERROR" => TestState::Failed,
        "SKIPPED" | "XFAIL" => TestState::Ignored,
        _ => return None,
    })
}

/// The text before the result, and the result.
fn split_result(line: &str) -> Option<(&str, TestState)> {
    let mut line = line.trim_end();
    // `[ 50%]`, or `[ 3/12]` by a setting.
    if line.ends_with(']')
        && let Some(start) = line.rfind('[')
        && line.get(start + 1..line.len() - 1).is_some_and(|progress| {
            progress
                .chars()
                .all(|character| character.is_ascii_digit() || matches!(character, ' ' | '%' | '/'))
        })
    {
        line = line.get(..start)?.trim_end();
    }
    if let Some((before, word)) = line.rsplit_once(' ')
        && let Some(state) = pytest_state(word)
    {
        return Some((before, state));
    }
    if let Some(state) = pytest_state(line) {
        return Some(("", state));
    }
    // A reason stands behind these.
    ["SKIPPED (", "XFAIL (", "XPASS ("].iter().find_map(|word| {
        let start = line.find(word)?;
        let state = pytest_state(word.trim_end_matches(" ("))?;
        Some((line.get(..start)?, state))
    })
}

impl Pytest {
    fn finish(&mut self, path: TestPath, state: TestState, events: &mut Vec<TestEvent>) {
        if state == TestState::Failed && !self.failed.contains(&path) {
            self.failed.push(path.clone());
        }
        self.current = None;
        events.push(TestEvent::Finished {
            path,
            state,
            duration: None,
        });
    }

    fn test_line(&mut self, line: &str, events: &mut Vec<TestEvent>) {
        // `[gw0] [ 50%] PASSED tests/test_a.py::test_x` with pytest-xdist
        if line.starts_with("[gw")
            && let Some((state, id)) = line.split_whitespace().find_map(|word| {
                let state = pytest_state(word)?;
                let (_, id) = line.split_once(&format!("{word} "))?;
                Some((state, id))
            })
        {
            if let Some(path) = pytest_path(id) {
                self.finish(path, state, events);
            }
            return;
        }
        if let Some(count) = line
            .split_once("collected ")
            .filter(|(before, _)| before.is_empty() || before.starts_with("collecting"))
            .map(|(_, line)| line)
        {
            let count = count
                .rsplit_once(" / ")
                .and_then(|(_, last)| last.strip_suffix(" selected"))
                .or_else(|| count.split(' ').next())
                .and_then(|count| count.trim().parse().ok());
            events.extend(count.map(TestEvent::Expected));
            return;
        }
        if let Some((before, state)) = split_result(line) {
            match (pytest_path(before), self.current.take()) {
                (Some(path), _) => self.finish(path, state, events),
                (None, Some(path)) => {
                    if !before.trim().is_empty() {
                        events.push(output(&path, before));
                    }
                    self.finish(path, state, events);
                }
                (None, None) => {}
            }
            return;
        }
        // With `-s` the output of a test comes between its name and its result.
        if let Some((id, text)) = line.split_once(' ')
            && id.contains(".py::")
            && let Some(path) = pytest_path(id)
        {
            events.push(TestEvent::Started { path: path.clone() });
            if !text.trim().is_empty() {
                events.push(output(&path, text));
            }
            self.current = Some(path);
        } else if let Some(path) = &self.current {
            events.push(output(path, line));
        }
    }

    /// The headline of a failure has the names of the test with points, and not its file.
    fn failed_test(&mut self, headline: &str) -> Option<TestPath> {
        let position = self.failed.iter().position(|path| {
            path.get(1..)
                .is_some_and(|names| names.join(".") == headline)
        })?;
        Some(self.failed.remove(position))
    }

    fn failure_line(path: &TestPath, line: &str, events: &mut Vec<TestEvent>) {
        events.push(output(path, line));
        if let Some(message) = line.strip_prefix("E ") {
            let message = message.trim();
            let assertion = message
                .strip_prefix("AssertionError: ")
                .unwrap_or(message)
                .strip_prefix("assert ");
            if let Some((actual, expected)) =
                assertion.and_then(|assertion| assertion.split_once(" == "))
            {
                events.push(TestEvent::Compared {
                    path: path.clone(),
                    comparison: Comparison {
                        expected: expected.to_string(),
                        actual: actual.to_string(),
                    },
                });
            }
        } else if !line.starts_with(char::is_whitespace)
            // `tests/test_a.py:5: AssertionError`. The last one is where the test failed.
            && let Some((place, _)) = line.split_once(": ")
            && place.contains(".py:")
            && let Some(place) = parse_place(place)
        {
            events.push(TestEvent::Place {
                path: path.clone(),
                place,
            });
        }
    }
}

impl LineParser for Pytest {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        if let Some(title) = banner(line, '=') {
            self.section = None;
            self.part = match title {
                "FAILURES" => PytestPart::Failures,
                "ERRORS" => PytestPart::Errors,
                "test session starts" => PytestPart::Tests,
                title if title.starts_with("slowest ") => PytestPart::Durations,
                _ => PytestPart::Other,
            };
            return Shown::Unchanged;
        }
        match self.part {
            PytestPart::Tests => self.test_line(line, events),
            PytestPart::Failures | PytestPart::Errors => {
                if let Some(title) = banner(line, '_') {
                    self.section = if let Some(file) = title.strip_prefix("ERROR collecting ") {
                        let path = vec![file.to_string()];
                        events.push(TestEvent::SuiteFinished {
                            path: path.clone(),
                            failed: true,
                            duration: None,
                        });
                        Some(path)
                    } else {
                        // `ERROR at setup of test_x`
                        let name = title
                            .strip_prefix("ERROR at ")
                            .and_then(|title| title.split_once(" of "))
                            .map_or(title, |(_, name)| name);
                        self.failed_test(name)
                    };
                } else if let Some(path) = &self.section {
                    Self::failure_line(path, line, events);
                }
            }
            // `0.01s call     tests/test_a.py::test_x`
            PytestPart::Durations => {
                if let Some((time, rest)) = line.split_once("s ")
                    && let Some(duration) = seconds(time)
                    && let Some((_, id)) = rest.trim_start().split_once(' ')
                    && let Some(path) = pytest_path(id)
                {
                    events.push(TestEvent::Took { path, duration });
                }
            }
            PytestPart::Other => {}
        }
        Shown::Unchanged
    }
}

#[derive(Default)]
pub struct Unittest {
    /// The test that the last line named.
    current: Option<TestPath>,
    section: Option<TestPath>,
    is_after_mark: bool,
}

/// `test_x (tests.test_a.TestA.test_x)`, and in older versions `test_x (tests.test_a.TestA)`.
/// Behind it can be the parameters of a subtest: `(i=1)`.
fn unittest_path(text: &str) -> Option<TestPath> {
    let (method, rest) = text.trim().split_once(" (")?;
    let (class, parameters) = rest.split_once(')')?;
    if method.is_empty()
        || method.contains(char::is_whitespace)
        || class.contains(char::is_whitespace)
        || !class.contains('.')
    {
        return None;
    }
    let class = class.strip_suffix(&format!(".{method}")).unwrap_or(class);
    let (module, class) = class.rsplit_once('.')?;
    let mut path = vec![module.to_string(), class.to_string(), method.to_string()];
    let parameters = parameters.trim();
    if !parameters.is_empty() {
        path.push(parameters.to_string());
    }
    Some(path)
}

fn unittest_state(text: &str) -> Option<TestState> {
    Some(match text.trim() {
        "ok" => TestState::Passed,
        "FAIL" | "ERROR" | "unexpected success" => TestState::Failed,
        "expected failure" => TestState::Ignored,
        text if text.starts_with("skipped ") => TestState::Ignored,
        _ => return None,
    })
}

impl Unittest {
    fn failure_line(path: &TestPath, line: &str, events: &mut Vec<TestEvent>) {
        events.push(output(path, line));
        let trimmed = line.trim();
        // `File "C:\demo\tests\test_a.py", line 12, in test_x`
        if let Some((file, rest)) = trimmed
            .strip_prefix("File \"")
            .and_then(|line| line.split_once("\", line "))
            && let Some((line, function)) = rest.split_once(", in ")
            // The frames of the assertions themselves come after it.
            && path.contains(&function.to_string())
            && let Ok(line) = line.parse()
        {
            events.push(TestEvent::Place {
                path: path.clone(),
                place: TestPlace {
                    file: file.to_string(),
                    line,
                },
            });
        }
        if let Some((actual, expected)) = trimmed
            .strip_prefix("AssertionError: ")
            .and_then(|message| message.split_once(" != "))
        {
            events.push(TestEvent::Compared {
                path: path.clone(),
                comparison: Comparison {
                    // A message of the test itself stands behind them.
                    expected: expected.split(" : ").next().unwrap_or(expected).to_string(),
                    actual: actual.to_string(),
                },
            });
        }
    }
}

impl LineParser for Unittest {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        let is_mark = |mark: &str| line.len() >= 70 && line.replace(mark, "").is_empty();
        if is_mark("=") {
            self.section = None;
            self.is_after_mark = true;
            return Shown::Unchanged;
        }
        if std::mem::take(&mut self.is_after_mark) {
            self.section = ["FAIL: ", "ERROR: ", "UNEXPECTED SUCCESS: "]
                .iter()
                .find_map(|word| line.strip_prefix(word))
                .and_then(|name| {
                    unittest_path(name).or_else(|| {
                        // `setUpClass (tests.test_a.TestA)` and modules that cannot be loaded.
                        Some(vec![name.trim().to_string()])
                    })
                });
            if let Some(path) = &self.section {
                events.push(TestEvent::Finished {
                    path: path.clone(),
                    state: TestState::Failed,
                    duration: None,
                });
            }
            return Shown::Unchanged;
        }
        if let Some(path) = &self.section {
            if line.starts_with("Ran ") {
                self.section = None;
            } else if !is_mark("-") {
                Self::failure_line(path, line, events);
            }
            return Shown::Unchanged;
        }
        let (name, result) = match line.rsplit_once(" ... ") {
            Some((name, result)) => (name, Some(result)),
            None => (line, None),
        };
        if let Some(path) = unittest_path(name) {
            events.push(TestEvent::Started { path: path.clone() });
            self.current = Some(path);
        }
        let state = match result {
            Some(result) => unittest_state(result),
            // The result can come behind what the test writes.
            None => self.current.as_ref().and_then(|_| unittest_state(line)),
        };
        if let Some(state) = state {
            if let Some(path) = self.current.take() {
                events.push(TestEvent::Finished {
                    path,
                    state,
                    duration: None,
                });
            }
        } else if let Some(path) = &self.current {
            match result {
                Some(text) if !text.trim().is_empty() => events.push(output(path, text)),
                None if unittest_path(line).is_none() => events.push(output(path, line)),
                _ => {}
            }
        }
        Shown::Unchanged
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{node, read, summary};
    use super::*;
    use crate::test_command::Framework;
    use std::time::Duration;

    // The lines are those of `src/_pytest/terminal.py`.
    const PYTEST: &str =
        "============================= test session starts ==============================
platform win32 -- Python 3.14.0, pytest-9.0.0, pluggy-1.6.0 -- C:\\demo\\.venv\\python.exe
cachedir: .pytest_cache
rootdir: C:\\demo
collecting ... collected 6 items

tests/test_a.py::test_adds PASSED                                        [ 16%]
tests/test_a.py::TestTable::test_x[a::b 1] FAILED                        [ 33%]
tests/test_a.py::test_later SKIPPED (no server)                          [ 50%]
tests/test_a.py::test_known XFAIL (a known bug)                          [ 66%]
tests/test_a.py::test_setup ERROR                                        [ 83%]
tests/test_b.py::test_x[a::b 1] FAILED                                   [100%]

==================================== ERRORS ====================================
_________________________ ERROR at setup of test_setup _________________________
E   fixture 'server' not found
C:\\demo\\tests\\test_a.py:20
=================================== FAILURES ===================================
__________________________ TestTable.test_x[a::b 1] ___________________________

self = <test_a.TestTable object at 0x01>

    def test_x(self, value):
>       assert helper() == 4
E       assert 3 == 4
E        +  where 3 = helper()

tests/test_a.py:12: AssertionError
----------------------------- Captured stdout call -----------------------------
hello
________________________________ test_x[a::b 1] ________________________________
tests/test_b.py:3: ValueError
============================= slowest durations ================================
0.25s call     tests/test_a.py::test_adds
0.01s setup    tests/test_a.py::test_adds
0.00s call     tests/test_b.py::test_x[a::b 1]
=========================== short test summary info ============================
FAILED tests/test_a.py::TestTable::test_x[a::b 1] - assert 3 == 4
========= 2 failed, 1 passed, 1 skipped, 1 xfailed, 1 error in 0.31s ==========
";

    #[test]
    fn reads_the_results_of_pytest() {
        let (tree, shown) = read(Framework::Pytest, PYTEST);
        assert_eq!(shown, PYTEST);
        assert_eq!(
            summary(&tree),
            [
                "tests/test_a.py / test_adds: Passed",
                "tests/test_a.py / TestTable / test_x[a::b 1]: Failed",
                "tests/test_a.py / test_later: Ignored",
                "tests/test_a.py / test_known: Ignored",
                "tests/test_a.py / test_setup: Failed",
                "tests/test_b.py / test_x[a::b 1]: Failed",
            ]
        );
        assert_eq!(tree.counts().expected, 6);
        assert_eq!(
            node(&tree, &["tests/test_a.py", "test_adds"]).duration,
            Some(Duration::from_millis(260))
        );
    }

    #[test]
    fn each_failure_of_pytest_goes_to_its_test() {
        let (tree, _) = read(Framework::Pytest, PYTEST);
        let failed = node(&tree, &["tests/test_a.py", "TestTable", "test_x[a::b 1]"]);
        assert!(failed.output.contains("hello\n"));
        let place = failed.place.as_ref().expect("the failure has a place");
        assert_eq!((place.file.as_str(), place.line), ("tests/test_a.py", 12));
        assert_eq!(
            failed.comparison,
            Some(Comparison {
                expected: "4".to_string(),
                actual: "3".to_string()
            })
        );
        let other = node(&tree, &["tests/test_b.py", "test_x[a::b 1]"]);
        assert_eq!(other.output, "tests/test_b.py:3: ValueError\n");
        let setup = node(&tree, &["tests/test_a.py", "test_setup"]);
        assert!(setup.output.contains("fixture 'server' not found"));
    }

    #[test]
    fn reads_pytest_with_workers_with_output_and_with_a_broken_file() {
        let (tree, _) = read(
            Framework::Pytest,
            "============================= test session starts ==============================
collected 12 items / 9 deselected / 3 selected

[gw0] [ 33%] PASSED tests/test_a.py::test_one
tests/test_a.py::test_two first
second
PASSED
==================================== ERRORS ====================================
_______________________ ERROR collecting tests/test_c.py _______________________
E   ModuleNotFoundError: No module named 'missing'
!!!!!!!!!!!!!!!!!!!! Interrupted: 1 error during collection !!!!!!!!!!!!!!!!!!!!
=============================== 1 error in 0.05s ===============================
",
        );
        assert_eq!(
            summary(&tree),
            [
                "tests/test_a.py / test_one: Passed",
                "tests/test_a.py / test_two: Passed",
                "tests/test_c.py: Failed"
            ]
        );
        assert_eq!(tree.counts().expected, 3);
        assert_eq!(
            node(&tree, &["tests/test_a.py", "test_two"]).output,
            "first\nsecond\n"
        );
    }

    // The lines are those of `Lib/unittest/runner.py`.
    const UNITTEST: &str = "test_adds (tests.test_a.TestA.test_adds) ... ok
test_fails (tests.test_a.TestA.test_fails)
What the test is about. ... FAIL
test_later (tests.test_a.TestA.test_later) ... skipped 'no server'
test_old (tests.test_a.TestA) ... some output
ok
test_parts (tests.test_a.TestA.test_parts) ... 
  test_parts (tests.test_a.TestA.test_parts) (i=1) ... FAIL

======================================================================
FAIL: test_fails (tests.test_a.TestA.test_fails)
What the test is about.
----------------------------------------------------------------------
Traceback (most recent call last):
  File \"C:\\demo\\tests\\test_a.py\", line 12, in test_fails
    self.assertEqual(add(1, 2), 4)
  File \"C:\\Python\\Lib\\unittest\\case.py\", line 873, in assertEqual
    assertion_func(first, second, msg=msg)
AssertionError: 3 != 4 : a message

======================================================================
FAIL: test_parts (tests.test_a.TestA.test_parts) (i=1)
----------------------------------------------------------------------
Traceback (most recent call last):
AssertionError: False is not true

----------------------------------------------------------------------
Ran 5 tests in 0.002s

FAILED (failures=2, skipped=1)
";

    #[test]
    fn reads_the_results_of_unittest() {
        let (tree, _) = read(Framework::Unittest, UNITTEST);
        assert_eq!(
            summary(&tree),
            [
                "tests.test_a / TestA / test_adds: Passed",
                "tests.test_a / TestA / test_fails: Failed",
                "tests.test_a / TestA / test_later: Ignored",
                "tests.test_a / TestA / test_old: Passed",
                "tests.test_a / TestA / test_parts / (i=1): Failed",
            ]
        );
        let failed = node(&tree, &["tests.test_a", "TestA", "test_fails"]);
        let place = failed.place.as_ref().expect("the trace has a place");
        assert_eq!(
            (place.file.as_str(), place.line),
            (r"C:\demo\tests\test_a.py", 12)
        );
        assert_eq!(
            failed.comparison,
            Some(Comparison {
                expected: "4".to_string(),
                actual: "3".to_string()
            })
        );
        assert!(!failed.output.contains("Ran 5 tests"));
    }

    #[test]
    fn a_module_that_cannot_be_loaded_is_a_failure() {
        let mark = "=".repeat(70);
        let line = "-".repeat(70);
        let (tree, _) = read(
            Framework::Unittest,
            &format!(
                "test_a (unittest.loader._FailedTest.test_a) ... ERROR\n\n{mark}\n\
                 ERROR: test_a (unittest.loader._FailedTest.test_a)\n{line}\n\
                 ImportError: Failed to import test module: test_a\n\n{line}\n\
                 Ran 1 test in 0.000s\n"
            ),
        );
        assert_eq!(
            summary(&tree),
            ["unittest.loader / _FailedTest / test_a: Failed"]
        );
    }
}
