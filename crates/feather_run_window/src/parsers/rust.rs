//! The outputs of `cargo test` and `cargo nextest`. The first is that of libtest's
//! `PrettyFormatter`, with the lines of Cargo between those of the test programs.

use super::{LineParser, Shown, output, parse_place, seconds};
use crate::test_tree::{Comparison, TestEvent, TestPath, TestState};
use std::time::Duration;

/// The suite of tests that come before any line of Cargo.
const UNNAMED_TARGET: &str = "Tests";

#[derive(Default)]
pub struct Libtest {
    target: Option<String>,
    /// A test that has started, when only one runs at a time.
    current: Option<TestPath>,
    section: Option<TestPath>,
    failure: RustFailure,
}

/// What a panic says about the two sides of an assertion and about its place.
#[derive(Default)]
struct RustFailure {
    left: Option<String>,
}

impl RustFailure {
    fn line(&mut self, path: &TestPath, line: &str, events: &mut Vec<TestEvent>) {
        let trimmed = line.trim();
        // `thread 'a::b' (1234) panicked at src/lib.rs:5:9:`
        if trimmed.starts_with("thread '")
            && let Some((_, place)) = trimmed.split_once(" panicked at ")
        {
            // Older versions write the message first: `panicked at 'text', src/lib.rs:5:9`.
            let place = place.rsplit("', ").next().unwrap_or(place);
            if let Some(place) = parse_place(place.trim_end_matches(':')) {
                events.push(TestEvent::Place {
                    path: path.clone(),
                    place,
                });
            }
        } else if let Some(left) = trimmed.strip_prefix("left: ") {
            self.left = Some(value(left));
        } else if let Some(right) = trimmed.strip_prefix("right: ")
            && let Some(left) = self.left.take()
        {
            events.push(TestEvent::Compared {
                path: path.clone(),
                comparison: Comparison {
                    expected: value(right),
                    actual: left,
                },
            });
        }
    }
}

/// Older versions put the values in backticks and a comma behind the first.
fn value(text: &str) -> String {
    let text = text.trim();
    let text = text.strip_suffix(',').unwrap_or(text);
    text.strip_prefix('`')
        .and_then(|text| text.strip_suffix('`'))
        .unwrap_or(text)
        .to_string()
}

fn test_state(text: &str) -> Option<(TestState, Option<Duration>)> {
    // `ok <0.012s>` with `--report-time`
    let (word, time) = match text.split_once(" <") {
        Some((word, time)) => (word, time.strip_suffix("s>").and_then(seconds)),
        None => (text, None),
    };
    let state = match word.trim() {
        "ok" => TestState::Passed,
        "FAILED" | "FAILED (time limit exceeded)" => TestState::Failed,
        "ignored" => TestState::Ignored,
        word if word.starts_with("ignored, ") => TestState::Ignored,
        word if word.starts_with("bench: ") => TestState::Passed,
        _ => return None,
    };
    Some((state, time))
}

/// `target\debug\deps\demo-0123456789abcdef.exe` belongs to `demo`.
fn program_name(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    match name.rsplit_once('-') {
        Some((stem, hash))
            if hash.len() == 16 && hash.chars().all(|character| character.is_ascii_hexdigit()) =>
        {
            stem
        }
        _ => name,
    }
}

/// The name for `Running unittests src/lib.rs (target/debug/deps/demo-0123456789abcdef)`.
fn target_name(line: &str) -> Option<String> {
    if !line.starts_with(' ') {
        return None;
    }
    let trimmed = line.trim();
    if trimmed.starts_with("Doc-tests ") {
        return Some(trimmed.to_string());
    }
    let running = trimmed.strip_prefix("Running ")?;
    match running
        .strip_suffix(')')
        .and_then(|running| running.rsplit_once(" ("))
    {
        Some((source, program)) if source.ends_with(".rs") => {
            let source = source.strip_prefix("unittests ").unwrap_or(source);
            Some(format!("{} ({source})", program_name(program)))
        }
        Some(_) => None,
        None if running.contains("deps") => Some(program_name(running).to_string()),
        None => None,
    }
}

impl Libtest {
    fn path(&self, name: &str) -> TestPath {
        let target = self.target.as_deref().unwrap_or(UNNAMED_TARGET);
        // How the test has to end is not a part of its name.
        let name = [" - should panic", " - compile fail", " - compile"]
            .iter()
            .find_map(|mode| name.strip_suffix(mode))
            .unwrap_or(name);
        let mut path = vec![target.to_string()];
        // That of a documentation test is a file with a line: `src/lib.rs - add (line 3)`.
        if name.contains(" (line ") {
            path.push(name.to_string());
        } else {
            path.extend(name.split("::").map(str::to_string));
        }
        path
    }

    fn finish(path: TestPath, result: (TestState, Option<Duration>), events: &mut Vec<TestEvent>) {
        let (state, duration) = result;
        events.push(TestEvent::Finished {
            path,
            state,
            duration,
        });
    }

    /// Whether the line is about how a test goes.
    fn test_line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> bool {
        // What a test writes with `--nocapture` can stand before it without a break.
        let Some(start) = line
            .starts_with("test ")
            .then_some(0)
            .or_else(|| line.rfind("test ").filter(|_| line.contains(" ... ")))
        else {
            return false;
        };
        let Some((name, rest)) = line
            .get(start + "test ".len()..)
            .and_then(|line| line.split_once(" ... "))
        else {
            return false;
        };
        let name = name.trim();
        if let Some(result) = test_state(rest) {
            self.current = None;
            Self::finish(self.path(name), result, events);
            return true;
        }
        if start != 0 {
            return false;
        }
        // One test at a time: the result comes behind what the test writes.
        let path = self.path(name);
        events.push(TestEvent::Started { path: path.clone() });
        if !rest.is_empty() {
            events.push(output(&path, rest));
        }
        self.current = Some(path);
        true
    }
}

impl LineParser for Libtest {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        let line = line.trim_end();
        if let Some(target) = target_name(line) {
            self.target = Some(target);
            self.current = None;
            self.section = None;
            return Shown::Unchanged;
        }
        if line == "failures:" || line == "successes:" || line.starts_with("test result: ") {
            self.section = None;
            self.current = None;
            return Shown::Unchanged;
        }
        if let Some(name) = line
            .strip_prefix("---- ")
            .and_then(|line| line.strip_suffix(" stdout ----"))
        {
            self.section = Some(self.path(name));
            self.failure = RustFailure::default();
            return Shown::Unchanged;
        }
        if let Some(path) = &self.section {
            events.push(output(path, line));
            self.failure.line(path, line, events);
            return Shown::Unchanged;
        }
        if let Some(count) = line
            .strip_prefix("running ")
            .and_then(|line| line.split_once(" test"))
            .and_then(|(count, _)| count.parse().ok())
        {
            events.push(TestEvent::Expected(count));
            return Shown::Unchanged;
        }
        if self.test_line(line, events) {
            return Shown::Unchanged;
        }
        if let Some(path) = self.current.clone() {
            // The result can stand behind the last word that the test wrote.
            match test_state(line) {
                Some(result) => {
                    self.current = None;
                    Self::finish(path, result, events);
                }
                None => {
                    events.push(output(&path, line));
                    self.failure.line(&path, line, events);
                }
            }
        }
        Shown::Unchanged
    }
}

#[derive(Default)]
pub struct Nextest {
    /// The test whose output follows its status line.
    section: Option<TestPath>,
    is_in_output: bool,
    failure: RustFailure,
}

struct NextestStatus {
    path: TestPath,
    state: TestState,
    duration: Option<Duration>,
}

/// `        PASS [   0.004s] (1/3) demo tests::works`
fn nextest_status(line: &str) -> Option<NextestStatus> {
    let (status, rest) = line.trim_start().split_once(" [")?;
    let (time, mut rest) = rest.split_once(']')?;
    // `SLOW [> 60.000s]` is about a test that still runs.
    if time.contains('>') {
        return None;
    }
    let duration = match time.trim() {
        "" => None,
        time => Some(seconds(time.strip_suffix('s')?)?),
    };
    rest = rest.trim_start();
    // The number of the test, and that of the run with `--stress-count`.
    loop {
        let end = match rest.chars().next()? {
            '(' => rest.find(')')?,
            '[' => rest.find(']')?,
            _ => break,
        };
        rest = rest.get(end + 1..)?.trim_start();
    }
    let status = match status.strip_prefix("TRY ") {
        Some(retry) => retry.split_once(' ')?.1,
        None => status,
    };
    let state = match status {
        "PASS" | "LEAK" | "SLOW" | "SLOW + LEAK" | "SLOW+TMPASS" | "TIMEOUT-PASS" => {
            TestState::Passed
        }
        "SKIP" => TestState::Ignored,
        status if status.starts_with("FLAKY ") => TestState::Passed,
        status if status.starts_with("SETUP") => return None,
        status
            if status.chars().all(|character| {
                character.is_ascii_uppercase()
                    || character.is_ascii_digit()
                    || matches!(character, '-' | '+')
            }) || status == "FAIL + LEAK"
                || status.starts_with("ABORT SIG") =>
        {
            TestState::Failed
        }
        _ => return None,
    };
    let (program, name) = rest.trim().split_once(' ')?;
    let mut path = vec![program.to_string()];
    path.extend(name.trim().split("::").map(str::to_string));
    Some(NextestStatus {
        path,
        state,
        duration,
    })
}

/// `  stdout ───`, `── stdout ──` and, in older versions, `--- STDOUT: demo tests::works ---`.
fn is_nextest_header(line: &str) -> bool {
    let text = line
        .trim_matches(|character: char| matches!(character, ' ' | '─' | '-'))
        .to_ascii_lowercase();
    let has_mark = line.contains("──") || line.contains("---");
    has_mark
        && ["stdout", "stderr", "output"]
            .iter()
            .any(|name| text == *name || text.starts_with(&format!("{name}:")))
}

impl LineParser for Nextest {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        let line = line.trim_end();
        if let Some(status) = nextest_status(line) {
            self.section = (status.state == TestState::Failed).then(|| status.path.clone());
            self.is_in_output = false;
            self.failure = RustFailure::default();
            events.push(TestEvent::Finished {
                path: status.path,
                state: status.state,
                duration: status.duration,
            });
            return Shown::Unchanged;
        }
        let trimmed = line.trim_start();
        if let Some(count) = trimmed
            .strip_prefix("Starting ")
            .and_then(|line| line.split_once(" test"))
            .and_then(|(count, _)| count.parse().ok())
        {
            events.push(TestEvent::Expected(count));
            return Shown::Unchanged;
        }
        if trimmed.starts_with("Summary [") || trimmed.starts_with("Cancelling ") {
            self.section = None;
            return Shown::Unchanged;
        }
        if let Some(path) = &self.section {
            if is_nextest_header(line) {
                self.is_in_output = true;
            } else if self.is_in_output {
                let line = line.strip_prefix("    ").unwrap_or(line);
                events.push(output(path, line));
                self.failure.line(path, line, events);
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

    // The text is that of `library/test/src/formatters/pretty.rs` and of Cargo's own lines.
    const CARGO_TEST: &str = "   Compiling demo v0.1.0 (/demo)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.52s
     Running unittests src/lib.rs (target/debug/deps/demo-0123456789abcdef)

running 4 tests
test tests::adds ... ok
test tests::later ... ignored, needs a server
test tests::panics - should panic ... ok
test tests::fails ... FAILED
test tests::slow has been running for over 60 seconds

failures:

---- tests::fails stdout ----
some output

thread 'tests::fails' (4711) panicked at src/lib.rs:21:9:
assertion `left == right` failed: a message
  left: 3
 right: 4
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    tests::fails

test result: FAILED. 2 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s

error: test failed, to rerun pass `--lib`
     Running tests/it.rs (target/debug/deps/it-fedcba9876543210)

running 1 test
test works ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

   Doc-tests demo

running 1 test
test src/lib.rs - add (line 3) ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.33s
";

    #[test]
    fn reads_all_programs_of_cargo_test() {
        let (tree, shown) = read(Framework::CargoTest, CARGO_TEST);
        assert_eq!(shown, CARGO_TEST);
        assert_eq!(
            summary(&tree),
            [
                "demo (src/lib.rs) / tests / adds: Passed",
                "demo (src/lib.rs) / tests / later: Ignored",
                "demo (src/lib.rs) / tests / panics: Passed",
                "demo (src/lib.rs) / tests / fails: Failed",
                "it (tests/it.rs) / works: Passed",
                "Doc-tests demo / src/lib.rs - add (line 3): Passed",
            ]
        );
        assert_eq!(tree.counts().expected, 6);
    }

    #[test]
    fn a_failure_has_its_output_place_and_values() {
        let (tree, _) = read(Framework::CargoTest, CARGO_TEST);
        let failed = node(&tree, &["demo (src/lib.rs)", "tests", "fails"]);
        assert!(failed.output.starts_with("some output\n"));
        assert!(!failed.output.contains("test result"));
        let place = failed.place.as_ref().expect("the panic names its place");
        assert_eq!((place.file.as_str(), place.line), ("src/lib.rs", 21));
        assert_eq!(
            failed.comparison,
            Some(Comparison {
                expected: "4".to_string(),
                actual: "3".to_string()
            })
        );
    }

    #[test]
    fn reads_the_forms_of_older_compilers() {
        let (tree, _) = read(
            Framework::CargoTest,
            "     Running target\\debug\\deps\\demo-0123456789abcdef.exe

running 1 test
test fails ... FAILED

failures:

---- fails stdout ----
thread 'fails' panicked at 'assertion failed: `(left == right)`
  left: `\"a\"`,
 right: `\"b\"`', src\\lib.rs:7:5
",
        );
        let failed = node(&tree, &["demo", "fails"]);
        assert_eq!(failed.state, TestState::Failed);
        let comparison = failed.comparison.as_ref().expect("it has both sides");
        assert_eq!(comparison.actual, "\"a\"");
    }

    #[test]
    fn reads_tests_that_run_one_after_the_other_and_write() {
        let (tree, _) = read(
            Framework::CargoTest,
            "running 3 tests
test quiet ... ok
test writes ... first
second
ok
helloand moretest mixed ... FAILED
",
        );
        assert_eq!(
            summary(&tree),
            [
                "Tests / quiet: Passed",
                "Tests / writes: Passed",
                "Tests / mixed: Failed"
            ]
        );
        assert_eq!(node(&tree, &["Tests", "writes"]).output, "first\nsecond\n");
    }

    #[test]
    fn a_program_that_dies_leaves_its_test_unfinished() {
        let (tree, _) = read(
            Framework::CargoTest,
            "running 2 tests
test one ... ok
test two ... error: test failed, to rerun pass `--lib`

Caused by:
  process didn't exit successfully: `demo` (exit code: 0xc0000005)
",
        );
        assert_eq!(
            summary(&tree),
            ["Tests / one: Passed", "Tests / two: Unfinished"]
        );
    }

    #[test]
    fn a_failed_build_has_no_tests() {
        let (tree, _) = read(
            Framework::CargoTest,
            "error[E0425]: cannot find value `x` in this scope\n --> src/lib.rs:2:5\n",
        );
        assert!(tree.is_empty());
    }

    // The lines are those of nextest's own snapshot tests.
    #[test]
    fn reads_the_status_lines_of_nextest() {
        let (tree, _) = read(
            Framework::Nextest,
            "────────────
 Nextest run ID 0f with nextest profile: default
    Starting 6 tests across 2 binaries (1 test skipped)
        PASS [   0.004s] (1/6) demo tests::adds
        SLOW [> 60.000s] (───) demo tests::slow
        PASS [  61.500s] (2/6) demo tests::slow
        FAIL [   0.005s] (3/6) demo::it fails
  stdout ───

    running 1 test
    test fails ... FAILED

  stderr ───

    thread 'fails' panicked at tests/it.rs:3:5:
    assertion `left == right` failed
      left: 1
     right: 2

  TRY 1 FAIL [   0.010s] (───) demo flaky
  TRY 2 PASS [   0.010s] (4/6) demo flaky
     SIGSEGV [   1.000s] (5/6) demo crashes
     TIMEOUT [  60.000s] demo hangs
────────────
     Summary [  61.600s] 6 tests run: 3 passed (1 flaky), 3 failed, 1 skipped
        FAIL [   0.005s] (3/6) demo::it fails
error: test run failed
",
        );
        assert_eq!(
            summary(&tree),
            [
                "demo / tests / adds: Passed",
                "demo / tests / slow: Passed",
                "demo::it / fails: Failed",
                "demo / flaky: Passed",
                "demo / crashes: Failed",
                "demo / hangs: Failed",
            ]
        );
        let failed = node(&tree, &["demo::it", "fails"]);
        assert_eq!(failed.duration, Some(Duration::from_millis(5)));
        assert!(failed.output.contains("\nthread 'fails' panicked"));
        assert_eq!(failed.output.matches("panicked").count(), 1);
        assert!(failed.place.is_some());
        assert!(failed.comparison.is_some());
        assert_eq!(
            node(&tree, &["demo", "tests", "slow"]).duration,
            Some(Duration::from_millis(61500))
        );
    }

    #[test]
    fn knows_the_older_headers_of_nextest() {
        assert!(is_nextest_header(
            "--- STDOUT:              demo tests::a ---"
        ));
        assert!(is_nextest_header("── stderr ──"));
        assert!(!is_nextest_header("stdout of the program"));
        assert!(!is_nextest_header("────────────"));
    }
}
