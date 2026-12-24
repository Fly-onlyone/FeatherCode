//! Reads the output of the test frameworks. Each parser gets whole lines without colors and says
//! which tests started, how they ended and what they wrote. The formats are documented, and none of
//! them needs a change in the project:
//!
//! | Framework | Read from |
//! |---|---|
//! | `cargo test` | the text of libtest, which is stable, unlike its JSON |
//! | `cargo nextest` | its status lines |
//! | pytest | `-vv --durations=0` |
//! | unittest | `-v` |
//! | `node --test` | `--test-reporter=tap` |
//! | Jest | `--verbose` |
//! | Vitest | `--reporter=verbose` |
//! | Mocha | `--reporter=json-stream` |
//! | `bun test` | the XML file of `--reporter=junit`, after the run |
//! | `go test` | `-json`, which `go doc test2json` describes |

mod go;
mod javascript;
mod node_tap;
mod python;
mod rust;

use crate::{
    test_command::Framework,
    test_tree::{TestEvent, TestPath, TestPlace},
};
use std::time::Duration;

/// What the console shows for a line.
#[derive(Debug, PartialEq, Eq)]
pub enum Shown {
    Unchanged,
    Nothing,
    Text(String),
}

pub trait LineParser: Send {
    fn line(&mut self, line: &str, events: &mut Vec<TestEvent>) -> Shown;

    /// There are no more lines.
    fn end(&mut self, _events: &mut Vec<TestEvent>) {}
}

/// For a framework that says nothing that can be read on the way.
struct Unread;

impl LineParser for Unread {
    fn line(&mut self, _: &str, _: &mut Vec<TestEvent>) -> Shown {
        Shown::Unchanged
    }
}

fn parser(framework: Framework) -> Box<dyn LineParser> {
    match framework {
        Framework::CargoTest => Box::new(rust::Libtest::default()),
        Framework::Nextest => Box::new(rust::Nextest::default()),
        Framework::Pytest => Box::new(python::Pytest::default()),
        Framework::Unittest => Box::new(python::Unittest::default()),
        Framework::NodeTest => Box::new(node_tap::Tap::default()),
        Framework::Jest => Box::new(javascript::Jest::default()),
        Framework::Vitest => Box::new(javascript::Vitest::default()),
        Framework::Mocha => Box::new(javascript::Mocha::default()),
        Framework::BunTest => Box::new(Unread),
        Framework::GoTest => Box::new(go::GoTest::default()),
    }
}

/// Cuts the output of a test program into lines for its parser.
pub struct TestOutputReader {
    parser: Box<dyn LineParser>,
    /// The start of a line whose end has not come yet.
    pending: Vec<u8>,
}

impl TestOutputReader {
    pub fn new(framework: Framework) -> Self {
        Self {
            parser: parser(framework),
            pending: Vec::new(),
        }
    }

    /// Takes more output, or the end of it when there is no more. Gives what the console shows.
    pub fn read(&mut self, bytes: &[u8], events: &mut Vec<TestEvent>) -> Vec<u8> {
        let mut shown = Vec::with_capacity(bytes.len());
        if bytes.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            if !rest.is_empty() {
                self.read_line(&rest, events, &mut shown);
            }
            self.parser.end(events);
            return shown;
        }
        self.pending.extend_from_slice(bytes);
        let pending = std::mem::take(&mut self.pending);
        let mut rest = pending.as_slice();
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            let (line, others) = rest.split_at(end + 1);
            self.read_line(line, events, &mut shown);
            rest = others;
        }
        self.pending = rest.to_vec();
        shown
    }

    fn read_line(&mut self, line: &[u8], events: &mut Vec<TestEvent>, shown: &mut Vec<u8>) {
        // A carriage return empties the line, so that of the line end must not get there.
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        let content = content.strip_suffix(b"\r").unwrap_or(content);
        let text = terminal::strip_ansi_text(content);
        match self.parser.line(&text, events) {
            Shown::Unchanged => shown.extend_from_slice(line),
            Shown::Nothing => {}
            Shown::Text(text) => shown.extend_from_slice(text.as_bytes()),
        }
    }
}

fn output(path: &TestPath, line: &str) -> TestEvent {
    TestEvent::Output {
        path: path.clone(),
        text: format!("{line}\n"),
    }
}

/// `path/to/file.ext:12`, also with a column behind it. The path can have a drive letter.
pub fn parse_place(text: &str) -> Option<TestPlace> {
    let mut rest = text.trim();
    let mut numbers = Vec::new();
    while let Some((before, number)) = rest.rsplit_once(':') {
        let Ok(number) = number.parse::<u32>() else {
            break;
        };
        numbers.push(number);
        rest = before;
        if numbers.len() == 2 {
            break;
        }
    }
    let line = *numbers.last()?;
    (!rest.is_empty()).then(|| TestPlace {
        file: rest.to_string(),
        line,
    })
}

fn seconds(text: &str) -> Option<Duration> {
    Duration::try_from_secs_f64(text.trim().parse::<f64>().ok()?).ok()
}

fn milliseconds(text: &str) -> Option<Duration> {
    Duration::try_from_secs_f64(text.trim().parse::<f64>().ok()? / 1000.).ok()
}

/// The title in a line like `======= FAILURES =======`.
fn banner(line: &str, mark: char) -> Option<&str> {
    let inner = line.strip_prefix(mark)?.strip_suffix(mark)?;
    let title = inner.trim_matches(mark);
    let is_banner = title.starts_with(' ') && title.ends_with(' ');
    is_banner.then(|| title.trim())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::test_tree::{TestState, TestTree};

    /// Feeds a whole output in small pieces, as a pipe would give it.
    pub fn read(framework: Framework, output: &str) -> (TestTree, String) {
        let mut reader = TestOutputReader::new(framework);
        let mut tree = TestTree::default();
        let mut shown = Vec::new();
        for piece in output.as_bytes().chunks(7) {
            let mut events = Vec::new();
            shown.extend(reader.read(piece, &mut events));
            tree.apply(events);
        }
        let mut events = Vec::new();
        shown.extend(reader.read(&[], &mut events));
        tree.apply(events);
        tree.end();
        (
            tree,
            String::from_utf8(shown).expect("the console gets valid text"),
        )
    }

    /// Each test as `suite / test: State`, in the order of the tree.
    pub fn summary(tree: &TestTree) -> Vec<String> {
        let mut tests = Vec::new();
        let mut id = 0;
        while let Some(node) = tree.node(id) {
            if node.children.is_empty() {
                tests.push(format!("{}: {:?}", tree.path(id).join(" / "), node.state));
            }
            id += 1;
        }
        tests
    }

    pub fn node<'a>(tree: &'a TestTree, path: &[&str]) -> &'a crate::test_tree::TestNode {
        let path = path.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let id = tree
            .find(&path)
            .unwrap_or_else(|| panic!("no {path:?} in {:?}", summary(tree)));
        tree.node(id).expect("a found node exists")
    }

    #[test]
    fn lines_can_come_in_pieces_and_end_without_a_break() {
        let (tree, shown) = read(
            Framework::CargoTest,
            "\r\nrunning 1 test\r\ntest a::b ... \x1b[32mok\x1b[0m",
        );
        assert_eq!(summary(&tree), ["Tests / a / b: Passed"]);
        assert_eq!(tree.counts().failed, 0);
        assert!(shown.ends_with("\x1b[32mok\x1b[0m"));
        assert_eq!(
            node(&tree, &["Tests", "a"]).state,
            TestState::Passed,
            "a suite passes with its tests"
        );
    }

    #[test]
    fn reads_places_with_drive_letters_and_columns() {
        let place = |text: &str| parse_place(text).map(|place| (place.file, place.line));
        assert_eq!(
            place(r"C:\a b\x.rs:12:5"),
            Some((r"C:\a b\x.rs".into(), 12))
        );
        assert_eq!(place("a.py:3"), Some(("a.py".into(), 3)));
        assert_eq!(place("a.py"), None);
        assert_eq!(place(":3"), None);
    }

    #[test]
    fn finds_titles_between_marks() {
        assert_eq!(banner("==== FAILURES ====", '='), Some("FAILURES"));
        assert_eq!(banner("_ test_x _", '_'), Some("test_x"));
        assert_eq!(banner("__init__", '_'), None);
        assert_eq!(banner("==========", '='), None);
        assert_eq!(banner("=", '='), None);
    }
}
