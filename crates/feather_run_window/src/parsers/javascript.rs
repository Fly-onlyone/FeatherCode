//! The outputs of `jest --verbose`, `vitest --reporter=verbose` and `mocha --reporter=json-stream`.

use super::{LineParser, Shown, milliseconds, output, parse_place, seconds};
use crate::test_tree::{Comparison, TestEvent, TestPath, TestPlace, TestState};
use serde::Deserialize;
use std::time::Duration;

/// The end of a line such as `… (12 ms)`, `… 12ms` or `… (1.5 s)`.
fn split_time(text: &str) -> (&str, Option<Duration>) {
    let text = text.trim_end();
    let Some((name, time)) = text.rsplit_once(" (") else {
        return (text, None);
    };
    let Some(time) = time.strip_suffix(')') else {
        return (text, None);
    };
    let duration = time
        .strip_suffix(" ms")
        .and_then(milliseconds)
        .or_else(|| time.strip_suffix(" s").and_then(seconds));
    match duration {
        Some(duration) => (name, Some(duration)),
        None => (text, None),
    }
}

/// The place in the file of the test that a line of a stack names.
fn stack_place(line: &str, file: &str) -> Option<TestPlace> {
    let place = line.rsplit(['(', ' ']).next()?.trim_end_matches(')');
    let place = parse_place(place)?;
    let is_same = place.file.replace('\\', "/").ends_with(
        file.replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches("../"),
    );
    is_same.then_some(place)
}

#[derive(Default)]
pub struct Jest {
    file: Option<String>,
    /// The suites around the current line of the list of tests.
    suites: Vec<String>,
    is_in_list: bool,
    section: Option<TestPath>,
    has_place: bool,
    expected: Option<String>,
    /// The failures are repeated at the end of a long run.
    is_in_summary: bool,
}

fn jest_state(icon: char) -> Option<TestState> {
    // Windows gets other characters.
    Some(match icon {
        '✓' | '√' => TestState::Passed,
        '✕' | '×' => TestState::Failed,
        '○' | '✎' => TestState::Ignored,
        _ => return None,
    })
}

impl Jest {
    fn list_line(&mut self, line: &str, events: &mut Vec<TestEvent>) {
        let Some(file) = &self.file else {
            return;
        };
        let content = line.trim_start();
        let level = (line.len() - content.len()) / 2;
        let mut characters = content.chars();
        let state = characters.next().and_then(jest_state);
        let parents = level.saturating_sub(1).min(self.suites.len());
        self.suites.truncate(parents);
        let Some(state) = state else {
            self.suites.push(content.trim_end().to_string());
            return;
        };
        let (name, duration) = split_time(characters.as_str().trim_start());
        let name = if state == TestState::Ignored {
            name.strip_prefix("skipped ")
                .or_else(|| name.strip_prefix("todo "))
                .unwrap_or(name)
        } else {
            name
        };
        let mut path = vec![file.clone()];
        path.extend(self.suites.iter().cloned());
        path.push(name.to_string());
        events.push(TestEvent::Finished {
            path,
            state,
            duration,
        });
    }

    fn failure_line(&mut self, path: &TestPath, line: &str, events: &mut Vec<TestEvent>) {
        events.push(output(path, line.strip_prefix("    ").unwrap_or(line)));
        let trimmed = line.trim();
        if let Some(expected) = trimmed.strip_prefix("Expected: ") {
            self.expected = Some(expected.to_string());
        } else if let Some(actual) = trimmed.strip_prefix("Received: ")
            && let Some(expected) = self.expected.take()
        {
            events.push(TestEvent::Compared {
                path: path.clone(),
                comparison: Comparison {
                    expected,
                    actual: actual.to_string(),
                },
            });
        } else if !self.has_place
            && trimmed.starts_with("at ")
            && let Some(file) = &self.file
            && let Some(place) = stack_place(trimmed, file)
        {
            self.has_place = true;
            events.push(TestEvent::Place {
                path: path.clone(),
                place,
            });
        }
    }
}

/// The file in `PASS src/a.test.js (5.2 s)` and `FAIL project src/a.test.js`.
fn jest_file(line: &str) -> Option<&str> {
    let line = line.trim();
    let rest = line
        .strip_prefix("PASS ")
        .or_else(|| line.strip_prefix("FAIL "))?;
    // The time and the memory stand in brackets behind it.
    let rest = match rest.rsplit_once(" (") {
        Some((file, details)) if details.ends_with(')') => file,
        _ => rest,
    };
    let name = rest.trim();
    let name = name.rsplit(' ').next().unwrap_or(name);
    name.contains('.').then_some(name)
}

impl LineParser for Jest {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        if line.starts_with("Summary of all failing tests") {
            self.is_in_summary = true;
            self.section = None;
        }
        if self.is_in_summary {
            return Shown::Unchanged;
        }
        if let Some(file) = jest_file(line) {
            self.file = Some(file.strip_prefix("./").unwrap_or(file).to_string());
            self.suites.clear();
            self.is_in_list = true;
            self.section = None;
            return Shown::Unchanged;
        }
        if let Some(title) = line.strip_prefix("  ● ") {
            self.is_in_list = false;
            self.has_place = false;
            self.expected = None;
            self.section = match (&self.file, title.trim()) {
                (_, "Console") | (None, _) => None,
                (Some(file), "Test suite failed to run") => {
                    let path = vec![file.clone()];
                    events.push(TestEvent::SuiteFinished {
                        path: path.clone(),
                        failed: true,
                        duration: None,
                    });
                    Some(path)
                }
                (Some(file), title) => {
                    let mut path = vec![file.clone()];
                    path.extend(title.split(" › ").map(str::to_string));
                    Some(path)
                }
            };
            return Shown::Unchanged;
        }
        if self.is_in_list {
            if line.trim().is_empty() {
                self.is_in_list = false;
            } else {
                self.list_line(line, events);
            }
        } else if line.starts_with("Test Suites: ") {
            self.section = None;
        } else if let Some(path) = self.section.clone() {
            self.failure_line(&path, line, events);
        }
        Shown::Unchanged
    }
}

#[derive(Default)]
pub struct Vitest {
    /// Several tests can fail for the same reason.
    section: Vec<TestPath>,
    is_in_titles: bool,
    has_place: bool,
    difference: Option<Difference>,
}

#[derive(Default)]
struct Difference {
    is_open: bool,
    expected: Vec<String>,
    actual: Vec<String>,
}

const VITEST_SEPARATOR: &str = " > ";

/// `src/a.test.ts > suite > test`, with a line behind the file when the configuration asks for it.
fn vitest_path(title: &str) -> Option<TestPath> {
    // The name of a project stands before the file, as `|name|` or in colors as `name`.
    let title = title.trim();
    let title = match title.strip_prefix('|') {
        Some(rest) => rest.split_once('|')?.1.trim_start(),
        None => title,
    };
    let mut names = title.split(VITEST_SEPARATOR);
    let file = names.next()?;
    let file = file.rsplit(' ').next().unwrap_or(file);
    let file = match file.rsplit_once(':') {
        Some((name, line)) if line.parse::<u32>().is_ok() => name,
        _ => file,
    };
    if !file.contains('.') {
        return None;
    }
    let mut path = vec![file.to_string()];
    path.extend(names.map(|name| name.trim().to_string()));
    Some(path)
}

/// ` ✓ src/a.test.ts > suite > test 12ms (retry x1)`
fn vitest_result(line: &str) -> Option<(TestPath, TestState, Option<Duration>)> {
    let mut characters = line.strip_prefix(' ')?.chars();
    let state = match characters.next()? {
        '✓' | '√' => TestState::Passed,
        '×' | '✗' | '❌' => TestState::Failed,
        '↓' | '□' | '·' => TestState::Ignored,
        _ => return None,
    };
    let mut title = characters.as_str().strip_prefix(' ')?.trim_end();
    while title.ends_with(')')
        && let Some((name, note)) = title.rsplit_once(" (")
        && (note.starts_with("retry x") || note.starts_with("repeat x"))
    {
        title = name;
    }
    let mut duration = None;
    if let Some((name, time)) = title.rsplit_once(' ')
        && let Some(time) = time.strip_suffix("ms").and_then(milliseconds)
    {
        title = name;
        duration = Some(time);
    }
    let path = vitest_path(title).filter(|path| path.len() > 1)?;
    Some((path, state, duration))
}

impl Vitest {
    fn failure_line(&mut self, line: &str, events: &mut Vec<TestEvent>) {
        for path in &self.section {
            events.push(output(path, line));
        }
        let trimmed = line.trim();
        if trimmed == "- Expected" {
            self.difference = Some(Difference::default());
            return;
        }
        if let Some(difference) = &mut self.difference {
            if trimmed == "+ Received" {
                difference.is_open = true;
                return;
            }
            if difference.is_open && !trimmed.starts_with('❯') {
                difference.read(line);
                return;
            }
        }
        self.finish_difference(events);
        if !self.has_place
            && let Some(place) = trimmed.strip_prefix("❯ ")
        {
            for path in &self.section {
                if let Some(file) = path.first()
                    && let Some(place) = stack_place(place, file)
                {
                    self.has_place = true;
                    events.push(TestEvent::Place {
                        path: path.clone(),
                        place,
                    });
                }
            }
        }
    }

    fn finish_difference(&mut self, events: &mut Vec<TestEvent>) {
        let Some(difference) = self.difference.take() else {
            return;
        };
        if difference.expected.is_empty() && difference.actual.is_empty() {
            return;
        }
        for path in &self.section {
            events.push(TestEvent::Compared {
                path: path.clone(),
                comparison: Comparison {
                    expected: difference.expected.join("\n"),
                    actual: difference.actual.join("\n"),
                },
            });
        }
    }
}

impl Difference {
    fn read(&mut self, line: &str) {
        if let Some(expected) = line.strip_prefix('-') {
            self.expected.push(without_space(expected));
        } else if let Some(actual) = line.strip_prefix('+') {
            self.actual.push(without_space(actual));
        } else if let Some(both) = line.strip_prefix("  ") {
            self.expected.push(both.to_string());
            self.actual.push(both.to_string());
        }
    }
}

fn without_space(text: &str) -> String {
    text.strip_prefix(' ').unwrap_or(text).to_string()
}

impl LineParser for Vitest {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        if let Some(title) = line.strip_prefix(" FAIL  ") {
            if !std::mem::replace(&mut self.is_in_titles, true) {
                self.section.clear();
            }
            self.has_place = false;
            self.difference = None;
            // A file that cannot be loaded: ` FAIL  src/b.test.ts [ src/b.test.ts ]`
            let title = title.split(" [ ").next().unwrap_or(title);
            if let Some(path) = vitest_path(title) {
                if path.len() == 1 {
                    events.push(TestEvent::SuiteFinished {
                        path: path.clone(),
                        failed: true,
                        duration: None,
                    });
                }
                self.section.push(path);
            }
            return Shown::Unchanged;
        }
        self.is_in_titles = false;
        if self.section.is_empty() {
            if let Some((path, state, duration)) = vitest_result(line) {
                events.push(TestEvent::Finished {
                    path,
                    state,
                    duration,
                });
            }
            return Shown::Unchanged;
        }
        // `⎯⎯⎯⎯⎯⎯⎯⎯[1/2]⎯` closes a failure, and ` Test Files  1 failed (1)` all of them.
        if line.starts_with('⎯') || line.trim_start().starts_with("Test Files ") {
            self.finish_difference(events);
            self.section.clear();
            return Shown::Unchanged;
        }
        self.failure_line(line, events);
        Shown::Unchanged
    }
}

/// How many lines that the tests wrote are kept until the next test ends.
const MAX_WRITTEN_LINES: usize = 2000;

/// An event of `json-stream`, a list of its name and what it says.
#[derive(Deserialize)]
struct MochaEvent(String, MochaData);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MochaData {
    #[serde(default)]
    total: Option<usize>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    full_title: Option<String>,
    #[serde(default)]
    file: Option<String>,
    /// In milliseconds.
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    err: Option<String>,
    #[serde(default)]
    stack: Option<String>,
    #[serde(default)]
    passes: Option<usize>,
    #[serde(default)]
    failures: Option<usize>,
    #[serde(default)]
    pending: Option<usize>,
}

#[derive(Default)]
pub struct Mocha {
    has_started: bool,
    /// What was written since the last test ended, which the next one that ends has written.
    written: Vec<String>,
}

impl Mocha {
    fn finish(&mut self, data: MochaData, state: TestState, events: &mut Vec<TestEvent>) -> Shown {
        let (Some(title), Some(full_title)) = (data.title, data.full_title) else {
            return Shown::Unchanged;
        };
        let file = data.file.unwrap_or_default();
        let name = file.rsplit(['/', '\\']).next().unwrap_or_default();
        let name = if name.is_empty() { "Tests" } else { name };
        let suite = full_title
            .strip_suffix(title.as_str())
            .unwrap_or_default()
            .trim_end();
        let mut path = vec![name.to_string()];
        if !suite.is_empty() {
            path.push(suite.to_string());
        }
        path.push(title);
        let duration = data
            .duration
            .and_then(|duration| Duration::try_from_secs_f64(duration / 1000.).ok());
        events.push(TestEvent::Finished {
            path: path.clone(),
            state,
            duration,
        });
        for line in self.written.drain(..) {
            events.push(output(&path, &line));
        }

        let mut shown = match state {
            TestState::Failed => format!("  \x1b[31m✗\x1b[0m {full_title}"),
            _ => format!("  \x1b[32m✓\x1b[0m {full_title}"),
        };
        if let Some(duration) = data.duration {
            shown.push_str(&format!(" ({duration} ms)"));
        }
        shown.push('\n');
        if state == TestState::Failed {
            let stack = data.stack.or(data.err).unwrap_or_default();
            for line in stack.lines() {
                events.push(output(&path, line));
                shown.push_str(&format!("      {line}\n"));
            }
            if let Some(place) = stack
                .lines()
                .filter(|line| line.trim_start().starts_with("at "))
                .find_map(|line| stack_place(line.trim(), name))
            {
                events.push(TestEvent::Place { path, place });
            }
        }
        Shown::Text(shown)
    }
}

impl LineParser for Mocha {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        let event = line
            .starts_with("[\"")
            .then(|| serde_json::from_str::<MochaEvent>(line).ok())
            .flatten();
        let Some(MochaEvent(kind, data)) = event else {
            if self.has_started && self.written.len() < MAX_WRITTEN_LINES {
                self.written.push(line.to_string());
            }
            return Shown::Unchanged;
        };
        match kind.as_str() {
            "start" => {
                self.has_started = true;
                events.extend(data.total.map(TestEvent::Expected));
                Shown::Nothing
            }
            "pass" => self.finish(data, TestState::Passed, events),
            "fail" => self.finish(data, TestState::Failed, events),
            "end" => {
                let mut shown = format!(
                    "\n{} passing, {} failing\n",
                    data.passes.unwrap_or_default(),
                    data.failures.unwrap_or_default()
                );
                // The reporter says nothing about each of them.
                if let Some(pending) = data.pending.filter(|pending| *pending > 0) {
                    shown.push_str(&format!(
                        "{pending} pending, which the reporter does not name\n"
                    ));
                }
                Shown::Text(shown)
            }
            _ => Shown::Unchanged,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{node, read, summary};
    use super::*;
    use crate::test_command::Framework;

    // The lines are those of `packages/jest-reporters/src/VerboseReporter.ts`.
    const JEST: &str = "  console.log
    hello

      at Object.log (src/math.test.js:2:9)

FAIL src/math.test.js (5.21 s)
  ✓ stands alone (3 ms)
  math
    ✓ adds (1 ms)
    ○ skipped multiplies
    division
      ✕ by zero (1.5 s)
    ✎ todo roots

  ● math › division › by zero

    expect(received).toBe(expected) // Object.is equality

    Expected: 3
    Received: 2

      4 |   it('by zero', () => {
    > 5 |     expect(half(4)).toBe(3);
        |                     ^

      at half (src/math.js:9:1)
      at Object.<anonymous> (src/math.test.js:5:21)

PASS ./src/other.test.js
  √ works
FAIL src/broken.test.js
  ● Test suite failed to run

    Cannot find module './missing' from 'src/broken.test.js'

Summary of all failing tests
FAIL src/math.test.js
  ● math › division › by zero

    expect(received).toBe(expected) // Object.is equality

Test Suites: 2 failed, 1 passed, 3 total
Tests:       1 failed, 1 skipped, 1 todo, 3 passed, 6 total
";

    #[test]
    fn reads_the_results_of_jest() {
        let (tree, shown) = read(Framework::Jest, JEST);
        assert_eq!(shown, JEST);
        assert_eq!(
            summary(&tree),
            [
                "src/math.test.js / stands alone: Passed",
                "src/math.test.js / math / adds: Passed",
                "src/math.test.js / math / multiplies: Ignored",
                "src/math.test.js / math / division / by zero: Failed",
                "src/math.test.js / math / roots: Ignored",
                "src/other.test.js / works: Passed",
                "src/broken.test.js: Failed",
            ]
        );
        let failed = node(&tree, &["src/math.test.js", "math", "division", "by zero"]);
        assert_eq!(failed.duration, Some(Duration::from_millis(1500)));
        assert_eq!(failed.output.matches("Object.is equality").count(), 1);
        let place = failed.place.as_ref().expect("the stack has a place");
        assert_eq!((place.file.as_str(), place.line), ("src/math.test.js", 5));
        assert_eq!(
            failed.comparison,
            Some(Comparison {
                expected: "3".to_string(),
                actual: "2".to_string()
            })
        );
        assert!(
            node(&tree, &["src/broken.test.js"])
                .output
                .contains("Cannot find module")
        );
    }

    // The lines are those of `packages/vitest/src/node/reporters/verbose.ts` and `base.ts`.
    const VITEST: &str = "
 RUN  v4.0.0 C:/demo

 ✓ src/math.test.ts > math > adds 2ms
 ✓ src/math.test.ts > math > 5 > 3 1ms (retry x2)
 × src/math.test.ts:12 > math > divides 5ms
   → expected 2 to be 3 // Object.is equality
 ↓ src/math.test.ts > later
stdout | src/math.test.ts > math > adds
hello

⎯⎯⎯⎯⎯⎯⎯ Failed Suites 1 ⎯⎯⎯⎯⎯⎯⎯

 FAIL  src/broken.test.ts [ src/broken.test.ts ]
Error: Cannot find module './missing'
⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[1/2]⎯

⎯⎯⎯⎯⎯⎯⎯ Failed Tests 1 ⎯⎯⎯⎯⎯⎯⎯

 FAIL  src/math.test.ts:12 > math > divides
AssertionError: expected 2 to be 3 // Object.is equality

- Expected
+ Received

- 3
+ 2

 ❯ half src/math.ts:3:9
 ❯ src/math.test.ts:13:21
     12|   it('divides', () => {
     13|     expect(half(4)).toBe(3)
⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[2/2]⎯

 Test Files  2 failed (2)
      Tests  1 failed | 2 passed | 1 skipped (4)
";

    #[test]
    fn reads_the_results_of_vitest() {
        let (tree, shown) = read(Framework::Vitest, VITEST);
        assert_eq!(shown, VITEST);
        assert_eq!(
            summary(&tree),
            [
                "src/math.test.ts / math / adds: Passed",
                "src/math.test.ts / math / 5 / 3: Passed",
                "src/math.test.ts / math / divides: Failed",
                "src/math.test.ts / later: Ignored",
                "src/broken.test.ts: Failed",
            ]
        );
        let failed = node(&tree, &["src/math.test.ts", "math", "divides"]);
        assert_eq!(failed.duration, Some(Duration::from_millis(5)));
        let place = failed.place.as_ref().expect("the stack has a place");
        assert_eq!((place.file.as_str(), place.line), ("src/math.test.ts", 13));
        assert_eq!(
            failed.comparison,
            Some(Comparison {
                expected: "3".to_string(),
                actual: "2".to_string()
            })
        );
        assert!(
            node(&tree, &["src/broken.test.ts"])
                .output
                .contains("Cannot find module")
        );
    }

    // The events are those that `lib/reporters/json-stream.js` writes.
    const MOCHA: &str = r#"["start",{"total":4}]
reading the file
["pass",{"title":"adds","fullTitle":"math adds","file":"C:\\demo\\test\\math.js","duration":3,"currentRetry":0,"speed":"fast"}]
["fail",{"title":"divides","fullTitle":"math divides","file":"C:\\demo\\test\\math.js","duration":1,"err":"expected 2","stack":"AssertionError: expected 2\n    at Context.<anonymous> (C:\\demo\\test\\math.js:9:5)"}]
["pass",{"title":"works","fullTitle":"works","file":"C:\\demo\\test\\math.js","duration":0}]
["end",{"suites":1,"tests":3,"passes":2,"pending":1,"failures":1}]
"#;

    #[test]
    fn reads_the_events_of_mocha() {
        let (tree, shown) = read(Framework::Mocha, MOCHA);
        assert_eq!(
            summary(&tree),
            [
                "math.js / math / adds: Passed",
                "math.js / math / divides: Failed",
                "math.js / works: Passed",
            ]
        );
        assert_eq!(tree.counts().expected, 4);
        let adds = node(&tree, &["math.js", "math", "adds"]);
        assert_eq!(adds.duration, Some(Duration::from_millis(3)));
        assert_eq!(adds.output, "reading the file\n");
        let failed = node(&tree, &["math.js", "math", "divides"]);
        assert!(failed.output.starts_with("AssertionError: expected 2\n"));
        let place = failed.place.as_ref().expect("the stack has a place");
        assert_eq!(
            (place.file.as_str(), place.line),
            (r"C:\demo\test\math.js", 9)
        );
        assert!(shown.contains("reading the file\n"), "{shown}");
        assert!(shown.contains("2 passing, 1 failing"), "{shown}");
        assert!(shown.contains("1 pending"), "{shown}");
        assert!(!shown.contains("fullTitle"), "{shown}");
    }

    #[test]
    fn a_name_that_looks_like_a_time_stays_a_name() {
        assert_eq!(split_time("waits (long)"), ("waits (long)", None));
        assert_eq!(
            split_time("waits (long) (2 ms)"),
            ("waits (long)", Some(Duration::from_millis(2)))
        );
    }
}
