//! The JSON lines of `go test -json`, as `go doc test2json` describes them.

use super::{LineParser, Shown, parse_place};
use crate::test_tree::{Comparison, TestEvent, TestPath, TestState};
use serde::Deserialize;
use std::time::Duration;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Event {
    action: String,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    test: Option<String>,
    #[serde(default)]
    elapsed: Option<f64>,
    #[serde(default)]
    output: Option<String>,
    /// The package of a line about a build.
    #[serde(default)]
    import_path: Option<String>,
}

#[derive(Default)]
pub struct GoTest {
    /// What the assertions of testify expected, until the other side comes.
    expected: Option<(TestPath, String)>,
}

fn test_path(package: &str, test: &str) -> TestPath {
    std::iter::once(package)
        .chain(test.split('/'))
        .map(str::to_string)
        .collect()
}

impl GoTest {
    fn test_output(&mut self, path: TestPath, text: &str, events: &mut Vec<TestEvent>) {
        let trimmed = text.trim();
        // `    demo_test.go:12: got 1, want 2`
        if let Some((place, _)) = trimmed.split_once(": ")
            && place.contains(".go:")
            && !place.contains(char::is_whitespace)
            && let Some(place) = parse_place(place)
        {
            events.push(TestEvent::Place {
                path: path.clone(),
                place,
            });
        }
        if let Some(expected) = trimmed.strip_prefix("expected: ") {
            self.expected = Some((path.clone(), expected.trim().to_string()));
        } else if let Some(actual) = trimmed
            .strip_prefix("actual  : ")
            .or_else(|| trimmed.strip_prefix("actual: "))
            && let Some((_, expected)) = self.expected.take_if(|(other, _)| *other == path)
        {
            events.push(TestEvent::Compared {
                path: path.clone(),
                comparison: Comparison {
                    expected,
                    actual: actual.trim().to_string(),
                },
            });
        }
        events.push(TestEvent::Output {
            path,
            text: text.to_string(),
        });
    }
}

impl LineParser for GoTest {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown {
        if !line.starts_with('{') {
            return Shown::Unchanged;
        }
        let Ok(event) = serde_json::from_str::<Event>(line) else {
            return Shown::Unchanged;
        };
        let duration = event
            .elapsed
            .and_then(|elapsed| Duration::try_from_secs_f64(elapsed).ok());
        if event.action.starts_with("build-") {
            // `demo [demo.test]` is the package as it is built for its tests.
            let package = event.import_path.unwrap_or_default();
            let package = package.split(' ').next().unwrap_or_default().to_string();
            if event.action == "build-fail" {
                events.push(TestEvent::SuiteFinished {
                    path: vec![package.clone()],
                    failed: true,
                    duration: None,
                });
            }
            return match event.output {
                Some(text) => {
                    events.push(TestEvent::Output {
                        path: vec![package],
                        text: text.clone(),
                    });
                    Shown::Text(text)
                }
                None => Shown::Nothing,
            };
        }
        let Some(package) = event.package else {
            return match event.output {
                Some(text) => Shown::Text(text),
                None => Shown::Nothing,
            };
        };
        let path = event.test.as_deref().map(|test| test_path(&package, test));
        match (event.action.as_str(), path) {
            ("run", Some(path)) => events.push(TestEvent::Started { path }),
            ("pass" | "fail" | "skip" | "bench", Some(path)) => {
                events.push(TestEvent::Finished {
                    path,
                    state: match event.action.as_str() {
                        "fail" => TestState::Failed,
                        "skip" => TestState::Ignored,
                        _ => TestState::Passed,
                    },
                    duration,
                });
            }
            ("pass" | "fail" | "skip", None) => events.push(TestEvent::SuiteFinished {
                path: vec![package],
                failed: event.action == "fail",
                duration,
            }),
            ("output", Some(path)) => {
                let text = event.output.unwrap_or_default();
                self.test_output(path, &text, events);
                return Shown::Text(text);
            }
            ("output", None) => return Shown::Text(event.output.unwrap_or_default()),
            _ => {}
        }
        Shown::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{node, read, summary};
    use super::*;
    use crate::test_command::Framework;

    // The events are those that `go doc test2json` describes.
    const GO_TEST: &str = r#"{"Time":"2026-01-02T03:04:05Z","Action":"start","Package":"example.com/demo"}
{"Action":"run","Package":"example.com/demo","Test":"TestAdd"}
{"Action":"output","Package":"example.com/demo","Test":"TestAdd","Output":"=== RUN   TestAdd\n"}
{"Action":"output","Package":"example.com/demo","Test":"TestAdd","Output":"--- PASS: TestAdd (0.01s)\n"}
{"Action":"pass","Package":"example.com/demo","Test":"TestAdd","Elapsed":0.01}
{"Action":"run","Package":"example.com/demo","Test":"TestTable"}
{"Action":"run","Package":"example.com/demo","Test":"TestTable/negative_one"}
{"Action":"output","Package":"example.com/demo","Test":"TestTable/negative_one","Output":"    demo_test.go:14: got -1, want 1\n"}
{"Action":"output","Package":"example.com/demo","Test":"TestTable/negative_one","Output":"        \texpected: 1\n"}
{"Action":"output","Package":"example.com/demo","Test":"TestTable/negative_one","Output":"        \tactual  : -1\n"}
{"Action":"fail","Package":"example.com/demo","Test":"TestTable/negative_one","Elapsed":0}
{"Action":"fail","Package":"example.com/demo","Test":"TestTable","Elapsed":0}
{"Action":"run","Package":"example.com/demo","Test":"TestLater"}
{"Action":"skip","Package":"example.com/demo","Test":"TestLater","Elapsed":0}
{"Action":"output","Package":"example.com/demo","Output":"FAIL\n"}
{"Action":"fail","Package":"example.com/demo","Elapsed":0.25}
{"Action":"output","Package":"example.com/demo/empty","Output":"?   \texample.com/demo/empty\t[no test files]\n"}
{"Action":"skip","Package":"example.com/demo/empty","Elapsed":0}
"#;

    #[test]
    fn reads_tests_with_subtests() {
        let (tree, shown) = read(Framework::GoTest, GO_TEST);
        assert_eq!(
            summary(&tree),
            [
                "example.com/demo / TestAdd: Passed",
                "example.com/demo / TestTable / negative_one: Failed",
                "example.com/demo / TestLater: Ignored",
            ]
        );
        assert_eq!(tree.counts().failed, 1);
        assert_eq!(
            node(&tree, &["example.com/demo"]).duration,
            Some(Duration::from_millis(250))
        );
        let failed = node(&tree, &["example.com/demo", "TestTable", "negative_one"]);
        let place = failed.place.as_ref().expect("the message has a place");
        assert_eq!((place.file.as_str(), place.line), ("demo_test.go", 14));
        assert_eq!(
            failed.comparison,
            Some(Comparison {
                expected: "1".to_string(),
                actual: "-1".to_string()
            })
        );
        // The console shows what `go test -v` would.
        assert!(shown.starts_with("=== RUN   TestAdd\n--- PASS: TestAdd (0.01s)\n"));
        assert!(!shown.contains("Action"));
    }

    #[test]
    fn a_package_that_does_not_build_fails() {
        let (tree, shown) = read(
            Framework::GoTest,
            r##"{"ImportPath":"example.com/demo [example.com/demo.test]","Action":"build-output","Output":"# example.com/demo [example.com/demo.test]\n"}
{"ImportPath":"example.com/demo [example.com/demo.test]","Action":"build-output","Output":"./demo.go:3:1: syntax error\n"}
{"ImportPath":"example.com/demo [example.com/demo.test]","Action":"build-fail"}
{"Action":"start","Package":"example.com/demo"}
{"Action":"output","Package":"example.com/demo","Output":"FAIL\texample.com/demo [build failed]\n"}
{"Action":"fail","Package":"example.com/demo","Elapsed":0,"FailedBuild":"example.com/demo [example.com/demo.test]"}
"##,
        );
        assert_eq!(summary(&tree), ["example.com/demo: Failed"]);
        assert_eq!(tree.counts().failed, 1);
        assert!(shown.contains("syntax error"));
        assert!(
            node(&tree, &["example.com/demo"])
                .output
                .contains("syntax error")
        );
    }

    #[test]
    fn other_lines_stay_as_they_are() {
        let text = "go: downloading example.com/lib v1.2.3\n{not json}\n{\"a\": 1}\n";
        let (tree, shown) = read(Framework::GoTest, text);
        assert!(tree.is_empty());
        assert_eq!(shown, text);
    }
}
