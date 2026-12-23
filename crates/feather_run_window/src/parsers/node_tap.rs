//! The output of `node --test --test-reporter=tap`: the Test Anything Protocol with a block of YAML
//! behind each result. Subtests are four spaces further to the right.

use super::{LineParser, Shown, milliseconds, parse_place};
use crate::test_tree::{Comparison, TestEvent, TestPath, TestState};
use std::time::Duration;

const INDENT: usize = 4;

#[derive(Default)]
pub struct Tap {
    /// The names of the tests around the current line.
    open: Vec<String>,
    result: Option<TapResult>,
}

struct TapResult {
    path: TestPath,
    state: TestState,
    nesting: usize,
    details: Vec<(String, String)>,
    /// The lines of a longer text follow, two spaces further to the right.
    is_in_block: bool,
    is_in_details: bool,
}

fn unescape(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match (character, characters.peek()) {
            ('\\', Some(next @ ('\\' | '#'))) => {
                unescaped.push(*next);
                characters.next();
            }
            _ => unescaped.push(character),
        }
    }
    unescaped
}

/// Values are written as JavaScript would show them.
fn value(text: &str) -> String {
    let text = text.trim();
    for quote in ['\'', '"', '`'] {
        if let Some(inner) = text
            .strip_prefix(quote)
            .and_then(|text| text.strip_suffix(quote))
        {
            return inner
                .replace("\\n", "\n")
                .replace(&format!("\\{quote}"), &quote.to_string())
                .replace("\\\\", "\\");
        }
    }
    text.to_string()
}

impl TapResult {
    fn add_to_block(&mut self, line: &str) {
        if let Some((_, text)) = self.details.last_mut() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
        }
    }

    /// Reads a line of the details. `false` when it is none.
    fn read(&mut self, line: &str) -> bool {
        if self.is_in_block && line.trim().is_empty() {
            self.add_to_block("");
            return true;
        }
        let indent = " ".repeat(self.nesting * INDENT + 2);
        let Some(content) = line.strip_prefix(&indent) else {
            return false;
        };
        if !self.is_in_details {
            self.is_in_details = content == "---";
            return self.is_in_details;
        }
        let is_indented = content.starts_with(' ');
        if self.is_in_block
            && let Some(text) = content.strip_prefix("  ")
        {
            self.add_to_block(text);
            return true;
        }
        self.is_in_block = false;
        if !is_indented && let Some((key, text)) = content.split_once(':') {
            let text = text.trim();
            if text == "|-" || text.is_empty() {
                self.is_in_block = true;
                self.details.push((key.to_string(), String::new()));
            } else {
                self.details.push((key.to_string(), value(text)));
            }
        }
        true
    }

    fn detail(&self, name: &str) -> Option<&str> {
        self.details
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn finish(self, events: &mut Vec<TestEvent>) {
        let duration: Option<Duration> = self.detail("duration_ms").and_then(milliseconds);
        let path = self.path.clone();
        if self.detail("type") == Some("suite") {
            events.push(TestEvent::SuiteFinished {
                path,
                failed: self.state == TestState::Failed,
                duration,
            });
        } else {
            events.push(TestEvent::Finished {
                path,
                state: self.state,
                duration,
            });
        }
        if self.state != TestState::Failed {
            return;
        }
        // A suite only repeats that a test in it failed.
        if self.detail("failureType") == Some("subtestsFailed") {
            return;
        }
        let mut text = String::new();
        for name in ["error", "stack"] {
            if let Some(detail) = self.detail(name) {
                for line in detail.lines() {
                    // Shown as Node.js itself writes a stack.
                    if name == "stack" {
                        text.push_str("    at ");
                    }
                    text.push_str(line);
                    text.push('\n');
                }
            }
        }
        if !text.is_empty() {
            events.push(TestEvent::Output {
                path: self.path.clone(),
                text,
            });
        }
        // The stack names the assertion, and the location the start of the test.
        let place = self
            .detail("stack")
            .into_iter()
            .flat_map(str::lines)
            .filter(|line| !line.contains("node:"))
            .find_map(|line| {
                let place = line.rsplit('(').next()?.trim_end_matches(')');
                parse_place(place.trim_start_matches("file:///"))
            })
            .or_else(|| self.detail("location").and_then(parse_place));
        if let Some(place) = place {
            events.push(TestEvent::Place {
                path: self.path.clone(),
                place,
            });
        }
        if let (Some(expected), Some(actual)) = (self.detail("expected"), self.detail("actual")) {
            events.push(TestEvent::Compared {
                path: self.path.clone(),
                comparison: Comparison {
                    expected: expected.to_string(),
                    actual: actual.to_string(),
                },
            });
        }
    }
}

impl LineParser for Tap {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        if let Some(mut result) = self.result.take() {
            let end = format!("{}  ...", " ".repeat(result.nesting * INDENT));
            // What went well has nothing to say behind its line.
            let shown = if result.state == TestState::Failed {
                Shown::Unchanged
            } else {
                Shown::Nothing
            };
            if line == end {
                result.finish(events);
                return shown;
            }
            if result.read(line) {
                self.result = Some(result);
                return shown;
            }
            result.finish(events);
        }

        let content = line.trim_start();
        let spaces = line.len() - content.len();
        if !spaces.is_multiple_of(INDENT) {
            return Shown::Unchanged;
        }
        let nesting = spaces / INDENT;
        if let Some(name) = content.strip_prefix("# Subtest: ") {
            self.open.truncate(nesting);
            self.open.push(unescape(name));
            events.push(TestEvent::Started {
                path: self.open.clone(),
            });
            return Shown::Unchanged;
        }
        let (is_ok, rest) = match (content.strip_prefix("ok "), content.strip_prefix("not ok ")) {
            (Some(rest), _) => (true, rest),
            (None, Some(rest)) => (false, rest),
            (None, None) => return Shown::Unchanged,
        };
        let (number, name) = rest.split_once(" - ").unwrap_or((rest, ""));
        if number.trim().parse::<usize>().is_err() {
            return Shown::Unchanged;
        }
        // A `#` in the name itself has a backslash before it.
        let (name, directive) = match name.rsplit_once(" # ") {
            Some((name, directive)) => (name, directive),
            None => (name, ""),
        };
        let state = if directive.starts_with("SKIP") || directive.starts_with("TODO") {
            TestState::Ignored
        } else if is_ok {
            TestState::Passed
        } else {
            TestState::Failed
        };
        self.open.truncate(nesting);
        let mut path = self.open.clone();
        path.push(if name.is_empty() {
            format!("Test {}", number.trim())
        } else {
            unescape(name)
        });
        self.result = Some(TapResult {
            path,
            state,
            nesting,
            details: Vec::new(),
            is_in_block: false,
            is_in_details: false,
        });
        Shown::Unchanged
    }

    fn end(&mut self, events: &mut Vec<TestEvent>) {
        if let Some(result) = self.result.take() {
            result.finish(events);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{node, read, summary};
    use super::*;
    use crate::test_command::Framework;

    // The form is that of `lib/internal/test_runner/reporter/tap.js`.
    const TAP: &str = "TAP version 13
# Subtest: math
    # Subtest: adds \\#1
    ok 1 - adds \\#1
      ---
      duration_ms: 1.25
      type: 'test'
      ...
    # Subtest: divides
    not ok 2 - divides
      ---
      duration_ms: 2
      type: 'test'
      location: '/demo/math.test.js:9:3'
      failureType: 'testCodeFailure'
      error: |-
        Expected values to be strictly equal:

        1 !== 2

      code: 'ERR_ASSERTION'
      name: 'AssertionError'
      expected: 2
      actual: 1
      operator: 'strictEqual'
      stack: |-
        TestContext.<anonymous> (/demo/math.test.js:10:12)
        Test.runInAsyncScope (node:async_hooks:214:14)
      ...
    1..2
not ok 1 - math
  ---
  duration_ms: 5.5
  type: 'suite'
  location: '/demo/math.test.js:3:1'
  failureType: 'subtestsFailed'
  error: '1 subtest failed'
  code: 'ERR_TEST_FAILURE'
  ...
# Subtest: later
ok 2 - later # SKIP no time
  ---
  duration_ms: 0.1
  type: 'test'
  ...
# hello from the test
1..2
# tests 3
# pass 1
";

    #[test]
    fn reads_nested_tests_with_their_details() {
        let (tree, shown) = read(Framework::NodeTest, TAP);
        assert_eq!(
            summary(&tree),
            [
                "math / adds #1: Passed",
                "math / divides: Failed",
                "later: Ignored"
            ]
        );
        assert_eq!(tree.counts().failed, 1);
        assert_eq!(
            node(&tree, &["math"]).duration,
            Some(Duration::from_micros(5500))
        );
        let failed = node(&tree, &["math", "divides"]);
        assert!(
            failed
                .output
                .starts_with("Expected values to be strictly equal:\n\n1 !== 2\n"),
            "{:?}",
            failed.output
        );
        assert!(
            failed
                .output
                .contains("    at TestContext.<anonymous> (/demo/math.test.js:10:12)\n")
        );
        let place = failed.place.as_ref().expect("the stack has a place");
        assert_eq!(
            (place.file.as_str(), place.line),
            ("/demo/math.test.js", 10)
        );
        assert_eq!(
            failed.comparison,
            Some(Comparison {
                expected: "2".to_string(),
                actual: "1".to_string()
            })
        );
        assert!(!shown.contains("duration_ms: 1.25"));
        assert!(shown.contains("duration_ms: 2"));
    }

    #[test]
    fn a_result_can_be_the_last_line() {
        let (tree, _) = read(
            Framework::NodeTest,
            "# Subtest: a\nnot ok 1 - a\n# Subtest: b\n# Subtest: c\nok 3 - c",
        );
        assert_eq!(summary(&tree), ["a: Failed", "b: Unfinished", "c: Passed"]);
    }

    #[test]
    fn reads_values_with_quotes() {
        assert_eq!(value("'a\\nb'"), "a\nb");
        assert_eq!(value("\"it's\""), "it's");
        assert_eq!(value("[ 1, 2 ]"), "[ 1, 2 ]");
    }
}
