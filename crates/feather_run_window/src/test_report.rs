//! A test run as a file: exported as HTML, as XML in the form of JUnit or as text, imported from
//! such an XML file, and kept for the history of the last runs.
//!
//! An imported file is somebody else's: its size and depth are limited, a document type with its
//! entities is refused, and nothing that it names is read.

use crate::{
    test_command::Framework,
    test_results::describe_time,
    test_tree::{Comparison, MAX_OUTPUT, ReportNode, TestPlace, TestState},
};
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashMap;
use fs::{Fs, RemoveOptions};
use futures::StreamExt as _;
use roxmltree::{Document, Node, ParsingOptions};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const MAX_IMPORT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_XML_NODES: u32 = 1_000_000;
const MAX_DEPTH: usize = 64;
const MAX_TESTS: usize = 100_000;
const MAX_NAME_CHARACTERS: usize = 1000;
/// How much output a run of the history keeps, for one test and for all of them.
const HISTORY_OUTPUT_PER_TEST: usize = 16 * 1024;
const HISTORY_OUTPUT: usize = 1024 * 1024;
/// How many runs of a configuration the history keeps.
const KEPT_RUNS: usize = 10;
const SHORTENED_NOTE: &str = "\n… The rest was not kept.\n";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TestReport {
    /// The name of the run configuration.
    pub name: String,
    pub framework: Option<Framework>,
    /// The local time, as `2026-12-24T10:15:00`.
    pub started_at: String,
    pub duration: Option<Duration>,
    pub tests: Vec<ReportNode>,
}

/// A run in the history of the project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub path: PathBuf,
    pub name: String,
    pub started_at: String,
}

impl HistoryEntry {
    pub fn label(&self) -> String {
        format!("{} – {}", self.name, readable_time(&self.started_at))
    }
}

pub fn readable_time(started_at: &str) -> String {
    started_at.replace('T', " ")
}

fn framework_name(framework: Framework) -> &'static str {
    match framework {
        Framework::CargoTest => "cargo-test",
        Framework::Nextest => "nextest",
        Framework::Pytest => "pytest",
        Framework::Unittest => "unittest",
        Framework::NodeTest => "node-test",
        Framework::Jest => "jest",
        Framework::Vitest => "vitest",
        Framework::Mocha => "mocha",
        Framework::BunTest => "bun-test",
        Framework::GoTest => "go-test",
    }
}

fn framework_of_name(name: &str) -> Option<Framework> {
    [
        Framework::CargoTest,
        Framework::Nextest,
        Framework::Pytest,
        Framework::Unittest,
        Framework::NodeTest,
        Framework::Jest,
        Framework::Vitest,
        Framework::Mocha,
        Framework::BunTest,
        Framework::GoTest,
    ]
    .into_iter()
    .find(|framework| framework_name(*framework) == name)
}

/// Without colors and without the characters that XML does not allow.
fn clean(text: &str) -> String {
    // A carriage return alone empties a line, so those of line ends must go first.
    terminal::strip_ansi_text(text.replace("\r\n", "\n").as_bytes())
        .chars()
        .filter(|character| {
            matches!(character, '\t' | '\n' | '\r')
                || *character >= ' ' && !matches!(character, '\u{fffe}' | '\u{ffff}')
        })
        .collect()
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in clean(text).chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            '\r' => escaped.push_str("&#13;"),
            character => escaped.push(character),
        }
    }
    escaped
}

/// In an attribute a line break would be read back as a space.
fn attribute(name: &str, value: &str) -> String {
    format!(
        " {name}=\"{}\"",
        escape(value).replace('\n', "&#10;").replace('\t', "&#9;")
    )
}

fn seconds(duration: Duration) -> String {
    format!("{:.3}", duration.as_secs_f64())
}

#[derive(Clone, Copy, Default)]
struct Totals {
    tests: usize,
    failures: usize,
    skipped: usize,
    errors: usize,
    passed: usize,
}

impl Totals {
    fn of(nodes: &[ReportNode]) -> Self {
        let mut totals = Self::default();
        for node in nodes {
            totals.add(node);
        }
        totals
    }

    fn add(&mut self, node: &ReportNode) {
        if node.is_suite {
            // A suite that could not start holds no test and still is a failure.
            if node.state == Some(TestState::Failed) && node.children.is_empty() {
                self.tests += 1;
                self.failures += 1;
            }
            for child in &node.children {
                self.add(child);
            }
            return;
        }
        self.tests += 1;
        match node.state {
            Some(TestState::Passed) => self.passed += 1,
            Some(TestState::Failed) => self.failures += 1,
            Some(TestState::Ignored) => self.skipped += 1,
            Some(TestState::Running | TestState::Unfinished) | None => self.errors += 1,
        }
    }

    fn attributes(&self) -> String {
        format!(
            " tests=\"{}\" failures=\"{}\" errors=\"{}\" skipped=\"{}\"",
            self.tests, self.failures, self.errors, self.skipped
        )
    }
}

pub fn to_junit_xml(report: &TestReport) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites");
    xml.push_str(&attribute("name", &report.name));
    xml.push_str(&Totals::of(&report.tests).attributes());
    if let Some(duration) = report.duration {
        xml.push_str(&attribute("time", &seconds(duration)));
    }
    if !report.started_at.is_empty() {
        xml.push_str(&attribute("timestamp", &report.started_at));
    }
    if let Some(framework) = report.framework {
        xml.push_str(&attribute("framework", framework_name(framework)));
    }
    xml.push_str(">\n");
    for node in &report.tests {
        write_node(&mut xml, node, "", 1);
    }
    xml.push_str("</testsuites>\n");
    xml
}

fn write_node(xml: &mut String, node: &ReportNode, suite: &str, depth: usize) {
    let indent = "  ".repeat(depth);
    let element = if node.is_suite {
        "testsuite"
    } else {
        "testcase"
    };
    xml.push_str(&format!("{indent}<{element}"));
    xml.push_str(&attribute("name", &node.name));
    if node.is_suite {
        xml.push_str(&Totals::of(std::slice::from_ref(node)).attributes());
        if node.state == Some(TestState::Failed) {
            xml.push_str(" status=\"failed\"");
        }
    } else if !suite.is_empty() {
        xml.push_str(&attribute("classname", suite));
    }
    if let Some(duration) = node.duration {
        xml.push_str(&attribute("time", &seconds(duration)));
    }
    if let Some(place) = &node.place {
        xml.push_str(&attribute("file", &place.file));
        xml.push_str(&format!(" line=\"{}\"", place.line));
    }

    let mut content = String::new();
    let inner = "  ".repeat(depth + 1);
    let mut has_output_element = !node.output.is_empty();
    match node.state {
        Some(TestState::Failed) if !node.is_suite => {
            content.push_str(&format!("{inner}<failure"));
            let message = node.output.lines().next().unwrap_or_default();
            content.push_str(&attribute("message", message));
            if let Some(comparison) = &node.comparison {
                content.push_str(&attribute("expected", &comparison.expected));
                content.push_str(&attribute("actual", &comparison.actual));
            }
            content.push_str(&format!(">{}</failure>\n", escape(&node.output)));
            has_output_element = false;
        }
        Some(TestState::Ignored) if !node.is_suite => {
            content.push_str(&format!("{inner}<skipped />\n"));
        }
        Some(TestState::Running | TestState::Unfinished) if !node.is_suite => {
            content.push_str(&format!(
                "{inner}<error type=\"unfinished\" message=\"The run ended before this test did.\" \
                 />\n"
            ));
        }
        _ => {}
    }
    if has_output_element {
        content.push_str(&format!(
            "{inner}<system-out>{}</system-out>\n",
            escape(&node.output)
        ));
    }
    for child in &node.children {
        write_node(&mut content, child, &node.name, depth + 1);
    }
    if content.is_empty() {
        xml.push_str(" />\n");
    } else {
        xml.push_str(&format!(">\n{content}{indent}</{element}>\n"));
    }
}

fn state_word(node: &ReportNode) -> &'static str {
    let state = if node.is_suite {
        let totals = Totals::of(std::slice::from_ref(node));
        if node.state == Some(TestState::Failed) || totals.failures > 0 {
            Some(TestState::Failed)
        } else if totals.errors > 0 {
            Some(TestState::Unfinished)
        } else if totals.passed > 0 {
            Some(TestState::Passed)
        } else {
            Some(TestState::Ignored)
        }
    } else {
        node.state
    };
    match state {
        Some(TestState::Passed) => "passed",
        Some(TestState::Failed) => "failed",
        Some(TestState::Ignored) => "ignored",
        Some(TestState::Running | TestState::Unfinished) | None => "unfinished",
    }
}

fn summary(report: &TestReport) -> String {
    let totals = Totals::of(&report.tests);
    let mut summary = format!(
        "{} tests, {} passed, {} failed, {} ignored",
        totals.tests, totals.passed, totals.failures, totals.skipped
    );
    if totals.errors > 0 {
        summary.push_str(&format!(", {} unfinished", totals.errors));
    }
    if let Some(duration) = report.duration {
        summary.push_str(&format!(" – {}", describe_time(duration)));
    }
    summary
}

/// The output of a test with the values that it compared.
fn full_output(node: &ReportNode) -> String {
    let mut output = node.output.clone();
    if let Some(comparison) = &node.comparison {
        output.push_str(&format!(
            "Expected: {}\nActual: {}\n",
            comparison.expected, comparison.actual
        ));
    }
    clean(&output)
}

pub fn to_text(report: &TestReport) -> String {
    let mut text = format!("{}\n{}\n", clean(&report.name), summary(report));
    if !report.started_at.is_empty() {
        text.push_str(&format!(
            "Started {}\n",
            readable_time(&clean(&report.started_at))
        ));
    }
    text.push('\n');
    let mut pending = report
        .tests
        .iter()
        .rev()
        .map(|node| (node, 0))
        .collect::<Vec<_>>();
    while let Some((node, depth)) = pending.pop() {
        let indent = "  ".repeat(depth);
        text.push_str(&format!(
            "{indent}[{}] {}",
            state_word(node),
            clean(&node.name)
        ));
        if let Some(duration) = node.duration {
            text.push_str(&format!(" – {}", describe_time(duration)));
        }
        text.push('\n');
        for line in full_output(node).lines() {
            text.push_str(&format!("{indent}    {line}\n"));
        }
        pending.extend(node.children.iter().rev().map(|child| (child, depth + 1)));
    }
    text
}

pub fn to_html(report: &TestReport) -> String {
    let name = escape(&report.name);
    let mut html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src \
         'unsafe-inline'\">\n<title>Test Results – {name}</title>\n<style>\n\
         body {{ font-family: sans-serif; margin: 24px; }}\n\
         ul {{ list-style: none; padding-left: 20px; }}\n\
         pre {{ background: #f4f4f4; padding: 8px; overflow-x: auto; }}\n\
         .state {{ font-weight: bold; margin-right: 8px; }}\n\
         .passed > details > summary .state {{ color: #2e7d32; }}\n\
         .failed > details > summary .state {{ color: #c62828; }}\n\
         .ignored > details > summary .state, .unfinished > details > summary .state \
         {{ color: #9e6a00; }}\n\
         .time {{ color: #666; margin-left: 8px; }}\n\
         </style>\n</head>\n<body>\n<h1>{name}</h1>\n<p>{}</p>\n",
        escape(&summary(report))
    );
    if !report.started_at.is_empty() {
        html.push_str(&format!(
            "<p>Started {}</p>\n",
            escape(&readable_time(&report.started_at))
        ));
    }
    html.push_str("<ul>\n");
    for node in &report.tests {
        write_html_node(&mut html, node);
    }
    html.push_str("</ul>\n</body>\n</html>\n");
    html
}

fn write_html_node(html: &mut String, node: &ReportNode) {
    let state = state_word(node);
    let open = if state == "failed" { " open" } else { "" };
    html.push_str(&format!(
        "<li class=\"{state}\"><details{open}><summary><span class=\"state\">{state}</span>{}",
        escape(&node.name)
    ));
    if let Some(duration) = node.duration {
        html.push_str(&format!(
            "<span class=\"time\">{}</span>",
            describe_time(duration)
        ));
    }
    html.push_str("</summary>\n");
    let output = full_output(node);
    if !output.is_empty() {
        html.push_str(&format!("<pre>{}</pre>\n", escape(&output)));
    }
    if !node.children.is_empty() {
        html.push_str("<ul>\n");
        for child in &node.children {
            write_html_node(html, child);
        }
        html.push_str("</ul>\n");
    }
    html.push_str("</details></li>\n");
}

/// Reads an XML file in the form of JUnit. With `groups_by_class`, tests of a suite that name
/// another class get a suite of that name, as some tools put all classes into one suite.
pub fn parse_junit_xml(text: &str, groups_by_class: bool) -> Result<TestReport> {
    ensure!(
        u64::try_from(text.len()).unwrap_or(u64::MAX) <= MAX_IMPORT_BYTES,
        "The file is larger than {} MB.",
        MAX_IMPORT_BYTES / 1024 / 1024
    );
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_XML_NODES,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(text.trim_start_matches('\u{feff}'), options)
        .context("The file cannot be read as XML")?;
    let root = document.root_element();
    let mut reader = Reader {
        tests: 0,
        groups_by_class,
    };
    let tests = match root.tag_name().name() {
        "testsuites" => reader.children(root, 1)?.0,
        "testsuite" => vec![reader.suite(root, 1)?],
        _ => bail!("The file holds no test results in the form of JUnit."),
    };
    let name = root.attribute("name").map(name_of).unwrap_or_default();
    Ok(TestReport {
        name,
        framework: root.attribute("framework").and_then(framework_of_name),
        started_at: root.attribute("timestamp").map(name_of).unwrap_or_default(),
        duration: root.attribute("time").and_then(duration_of),
        tests,
    })
}

fn name_of(text: &str) -> String {
    clean(text)
        .replace(['\n', '\r', '\t'], " ")
        .chars()
        .take(MAX_NAME_CHARACTERS)
        .collect()
}

fn duration_of(text: &str) -> Option<Duration> {
    Duration::try_from_secs_f64(text.trim().replace(',', "").parse().ok()?).ok()
}

/// The text up to `limit` bytes, with a note when it is cut.
fn shortened(mut text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit.saturating_sub(SHORTENED_NOTE.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    if limit >= SHORTENED_NOTE.len() {
        text.push_str(SHORTENED_NOTE);
    }
    text
}

fn text_of(element: Node) -> String {
    element
        .children()
        .filter(|child| child.is_text())
        .filter_map(|child| child.text())
        .collect()
}

fn place_of(element: Node) -> Option<TestPlace> {
    let file = element.attribute("file")?.to_string();
    let line = element
        .attribute("line")
        .and_then(|line| line.parse().ok())
        .unwrap_or(1);
    (!file.is_empty()).then_some(TestPlace { file, line })
}

/// Gives each of the siblings a name of its own, as the tree tells them apart by their names.
fn name_apart(nodes: &mut [ReportNode]) {
    let mut taken: HashMap<String, usize> = HashMap::default();
    for node in nodes {
        if node.name.is_empty() {
            node.name = "(unnamed)".to_string();
        }
        let original = node.name.clone();
        while let Some(count) = taken.get_mut(&node.name) {
            *count += 1;
            node.name = format!("{original} ({count})");
        }
        taken.insert(node.name.clone(), 1);
    }
}

struct Reader {
    tests: usize,
    groups_by_class: bool,
}

impl Reader {
    fn count(&mut self) -> Result<()> {
        self.tests += 1;
        ensure!(
            self.tests <= MAX_TESTS,
            "The file holds more than {MAX_TESTS} tests."
        );
        Ok(())
    }

    /// The suites and tests in an element, and whether the element itself reports a failure.
    fn children(&mut self, element: Node, depth: usize) -> Result<(Vec<ReportNode>, bool)> {
        ensure!(
            depth <= MAX_DEPTH,
            "The suites of the file are nested too deeply."
        );
        let suite_name = element.attribute("name").map(name_of).unwrap_or_default();
        let mut nodes: Vec<ReportNode> = Vec::new();
        // The suites made for classes, by their places in `nodes`.
        let mut classes: HashMap<String, usize> = HashMap::default();
        let mut has_failed = false;
        for child in element.children().filter(Node::is_element) {
            match child.tag_name().name() {
                "testsuite" => nodes.push(self.suite(child, depth + 1)?),
                "testcase" => {
                    let case = self.case(child)?;
                    let class = child.attribute("classname").map(name_of).filter(|class| {
                        self.groups_by_class && !class.is_empty() && *class != suite_name
                    });
                    let Some(class) = class else {
                        nodes.push(case);
                        continue;
                    };
                    let index = *classes.entry(class.clone()).or_insert_with(|| {
                        nodes.push(ReportNode {
                            name: class,
                            is_suite: true,
                            ..ReportNode::default()
                        });
                        nodes.len() - 1
                    });
                    if let Some(class) = nodes.get_mut(index) {
                        class.children.push(case);
                    }
                }
                "failure" | "error" => has_failed = true,
                _ => {}
            }
        }
        for node in &mut nodes {
            name_apart(&mut node.children);
        }
        name_apart(&mut nodes);
        Ok((nodes, has_failed))
    }

    fn suite(&mut self, element: Node, depth: usize) -> Result<ReportNode> {
        self.count()?;
        let (children, has_failed) = self.children(element, depth)?;
        let output = element
            .children()
            .filter(|child| {
                matches!(
                    child.tag_name().name(),
                    "failure" | "error" | "system-out" | "system-err"
                )
            })
            .map(text_of)
            .collect::<String>();
        let has_failed = has_failed || element.attribute("status") == Some("failed");
        Ok(ReportNode {
            name: element.attribute("name").map(name_of).unwrap_or_default(),
            is_suite: true,
            state: has_failed.then_some(TestState::Failed),
            duration: element.attribute("time").and_then(duration_of),
            output: shortened(clean(&output), MAX_OUTPUT),
            place: place_of(element),
            comparison: None,
            children,
        })
    }

    fn case(&mut self, element: Node) -> Result<ReportNode> {
        self.count()?;
        let mut state = TestState::Passed;
        let mut output = String::new();
        let mut comparison = None;
        for child in element.children().filter(Node::is_element) {
            match child.tag_name().name() {
                "failure" | "error" => {
                    state = if child.attribute("type") == Some("unfinished") {
                        TestState::Unfinished
                    } else {
                        TestState::Failed
                    };
                    let text = text_of(child);
                    if !text.trim().is_empty() {
                        output.push_str(&text);
                    } else if state == TestState::Failed
                        && let Some(message) = child.attribute("message")
                    {
                        output.push_str(message);
                        output.push('\n');
                    }
                    if let (Some(expected), Some(actual)) =
                        (child.attribute("expected"), child.attribute("actual"))
                    {
                        comparison = Some(Comparison {
                            expected: shortened(clean(expected), MAX_OUTPUT),
                            actual: shortened(clean(actual), MAX_OUTPUT),
                        });
                    }
                }
                "skipped" => state = TestState::Ignored,
                "system-out" | "system-err" => output.push_str(&text_of(child)),
                _ => {}
            }
        }
        Ok(ReportNode {
            name: element.attribute("name").map(name_of).unwrap_or_default(),
            is_suite: false,
            state: Some(state),
            duration: element.attribute("time").and_then(duration_of),
            output: shortened(clean(&output), MAX_OUTPUT),
            place: place_of(element),
            comparison,
            children: Vec::new(),
        })
    }
}

/// The report with no more output than the history keeps.
fn for_history(report: &TestReport) -> TestReport {
    fn shorten(node: &mut ReportNode, left: &mut usize) {
        let limit = HISTORY_OUTPUT_PER_TEST.min(*left);
        node.output = shortened(std::mem::take(&mut node.output), limit);
        *left = left.saturating_sub(node.output.len());
        if let Some(comparison) = &mut node.comparison {
            let limit = HISTORY_OUTPUT_PER_TEST.min(*left);
            comparison.expected = shortened(std::mem::take(&mut comparison.expected), limit);
            comparison.actual = shortened(std::mem::take(&mut comparison.actual), limit);
            *left = left.saturating_sub(comparison.expected.len() + comparison.actual.len());
        }
        for child in &mut node.children {
            shorten(child, left);
        }
    }
    let mut report = report.clone();
    let mut left = HISTORY_OUTPUT;
    for node in &mut report.tests {
        shorten(node, &mut left);
    }
    report
}

/// FNV-1a, which gives the same for the same text in every version of Feather.
fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Where the runs of a project are kept, in Feather's own data folder.
pub fn history_folder(project_root: &Path) -> PathBuf {
    paths::data_dir().join("test_history").join(format!(
        "{:016x}",
        fingerprint(&project_root.to_string_lossy())
    ))
}

/// The files of the history, the newest first. Their names start with the time.
async fn history_files(fs: &dyn Fs, folder: &Path) -> Result<Vec<PathBuf>> {
    if !fs.is_dir(folder).await {
        return Ok(Vec::new());
    }
    let mut entries = fs.read_dir(folder).await?;
    let mut files = Vec::new();
    while let Some(entry) = entries.next().await {
        let path = entry?;
        if path.extension().is_some_and(|extension| extension == "xml") {
            files.push(path);
        }
    }
    files.sort();
    files.reverse();
    Ok(files)
}

/// Keeps a run, and drops the oldest ones of the same configuration beyond the last ten.
pub async fn save_run(fs: &dyn Fs, folder: &Path, report: &TestReport) -> Result<()> {
    fs.create_dir(folder).await?;
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let ending = format!("-{:016x}.xml", fingerprint(&report.name));
    let file = folder.join(format!("{time:016}{ending}"));
    fs.atomic_write(file, to_junit_xml(&for_history(report)))
        .await?;
    let older = history_files(fs, folder)
        .await?
        .into_iter()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(&ending))
        })
        .skip(KEPT_RUNS);
    for path in older {
        let options = RemoveOptions {
            recursive: false,
            ignore_if_not_exists: true,
        };
        fs.remove_file(&path, options).await?;
    }
    Ok(())
}

/// The name and the time, which the start tag of the file holds.
fn history_entry(path: PathBuf, text: &str) -> Option<HistoryEntry> {
    let start = text.find("<testsuites")?;
    // Every `>` inside of a value is written as `&gt;`.
    let end = start + text.get(start..)?.find('>')?;
    let tag = format!("{}/>", text.get(start..end)?.trim_end_matches('/'));
    let document = Document::parse(&tag).ok()?;
    let root = document.root_element();
    Some(HistoryEntry {
        path,
        name: root.attribute("name").map(name_of).unwrap_or_default(),
        started_at: root.attribute("timestamp").map(name_of).unwrap_or_default(),
    })
}

/// The kept runs of a project, the newest first. A file that cannot be read is left out.
pub async fn list_runs(fs: &dyn Fs, folder: &Path) -> Result<Vec<HistoryEntry>> {
    let mut runs = Vec::new();
    for path in history_files(fs, folder).await? {
        match fs.load(&path).await {
            Ok(text) => runs.extend(history_entry(path, &text)),
            Err(error) => log::warn!("a kept test run cannot be read: {error:#}"),
        }
    }
    Ok(runs)
}

/// Reads a file of results after looking at its size.
pub async fn read_report(fs: &dyn Fs, path: &Path, groups_by_class: bool) -> Result<TestReport> {
    let metadata = fs
        .metadata(path)
        .await?
        .with_context(|| format!("{} does not exist.", path.display()))?;
    ensure!(!metadata.is_dir, "{} is a folder.", path.display());
    ensure!(
        metadata.len <= MAX_IMPORT_BYTES,
        "The file is larger than {} MB.",
        MAX_IMPORT_BYTES / 1024 / 1024
    );
    let text = fs.load(path).await?;
    parse_junit_xml(&text, groups_by_class)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_tree::{TestEvent, TestPath, TestTree};
    use gpui::TestAppContext;

    fn path(text: &str) -> TestPath {
        text.split('/').map(str::to_string).collect()
    }

    fn sample() -> TestReport {
        let mut tree = TestTree::default();
        tree.apply([
            TestEvent::Finished {
                path: path("a/inner/one"),
                state: TestState::Passed,
                duration: Some(Duration::from_millis(1500)),
            },
            TestEvent::Finished {
                path: path("a/two"),
                state: TestState::Failed,
                duration: None,
            },
            TestEvent::Output {
                path: path("a/two"),
                text: "\x1b[31m<left> & \"right\"\x1b[0m\r\nsecond ]]> line\n".to_string(),
            },
            TestEvent::Place {
                path: path("a/two"),
                place: TestPlace {
                    file: "src/a b.rs".to_string(),
                    line: 7,
                },
            },
            TestEvent::Compared {
                path: path("a/two"),
                comparison: Comparison {
                    expected: "1\n2".to_string(),
                    actual: "3".to_string(),
                },
            },
            TestEvent::Finished {
                path: path("a/three"),
                state: TestState::Ignored,
                duration: None,
            },
            TestEvent::Started {
                path: path("b/four"),
            },
            TestEvent::SuiteFinished {
                path: path("broken"),
                failed: true,
                duration: None,
            },
        ]);
        tree.end();
        TestReport {
            name: "tests <of> \"demo\"".to_string(),
            framework: Some(Framework::CargoTest),
            started_at: "2026-12-24T10:15:00".to_string(),
            duration: Some(Duration::from_millis(2500)),
            tests: tree.report(),
        }
    }

    fn tree_of(report: &TestReport) -> TestTree {
        let mut tree = TestTree::default();
        tree.apply(ReportNode::events(&report.tests));
        tree.end();
        tree
    }

    #[test]
    fn what_is_written_is_read_back() -> Result<()> {
        let report = sample();
        let xml = to_junit_xml(&report);
        assert!(!xml.contains('\x1b'), "{xml}");
        let read = parse_junit_xml(&xml, true)?;
        assert_eq!(read.name, report.name);
        assert_eq!(read.framework, report.framework);
        assert_eq!(read.started_at, report.started_at);
        assert_eq!(read.duration, report.duration);

        let mut expected = report.tests.clone();
        let two = expected
            .first_mut()
            .and_then(|suite| suite.children.get_mut(1))
            .context("there is one")?;
        two.output = "<left> & \"right\"\nsecond ]]> line\n".to_string();
        assert_eq!(read.tests, expected);
        assert_eq!(tree_of(&read).report(), expected);
        assert_eq!(tree_of(&read).counts(), tree_of(&report).counts());
        Ok(())
    }

    #[test]
    fn reads_the_file_of_another_tool() -> Result<()> {
        let report = parse_junit_xml(
            r#"<testsuite name="pytest">
                 <testcase classname="tests.test_a.TestA" name="test_x" time="0.5"/>
                 <testcase classname="tests.test_a.TestB" name="test_x">
                   <failure message="assert 1 == 2"/>
                 </testcase>
                 <testcase classname="tests.test_a.TestB" name="test_x"><skipped/></testcase>
                 <testcase name="test_x"><error message="m">trace</error></testcase>
               </testsuite>"#,
            true,
        )?;
        let tree = tree_of(&report);
        let state = |text: &str| {
            tree.find(&path(text))
                .and_then(|id| tree.node(id))
                .map(|node| node.state)
        };
        assert_eq!(
            state("pytest/tests.test_a.TestA/test_x"),
            Some(TestState::Passed)
        );
        assert_eq!(
            state("pytest/tests.test_a.TestB/test_x"),
            Some(TestState::Failed)
        );
        assert_eq!(
            state("pytest/tests.test_a.TestB/test_x (2)"),
            Some(TestState::Ignored)
        );
        assert_eq!(state("pytest/test_x"), Some(TestState::Failed));
        assert_eq!(report.framework, None);
        Ok(())
    }

    #[test]
    fn refuses_what_could_harm() {
        let entities = r#"<?xml version="1.0"?>
            <!DOCTYPE testsuites [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;">]>
            <testsuites><testsuite name="&b;"/></testsuites>"#;
        assert!(parse_junit_xml(entities, true).is_err());
        let outside = r#"<!DOCTYPE testsuites [<!ENTITY secret SYSTEM "file:///etc/passwd">]>
            <testsuites><testsuite name="&secret;"/></testsuites>"#;
        assert!(parse_junit_xml(outside, true).is_err());

        let deep = format!(
            "<testsuites>{}{}</testsuites>",
            "<testsuite name=\"s\">".repeat(100_000),
            "</testsuite>".repeat(100_000)
        );
        assert!(parse_junit_xml(&deep, true).is_err());
        assert!(parse_junit_xml("<project/>", true).is_err());
        assert!(parse_junit_xml("not XML", true).is_err());
        let large = " ".repeat(MAX_IMPORT_BYTES as usize + 1);
        assert!(parse_junit_xml(&large, true).is_err());
    }

    #[test]
    fn exports_escape_what_the_tests_wrote() {
        let mut report = sample();
        report.name = "<script>alert(1)</script>".to_string();
        let html = to_html(&report);
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("&lt;left&gt; &amp;"), "{html}");

        let text = to_text(&sample());
        assert!(text.contains("  [failed] two\n"), "{text}");
        assert!(text.contains("Expected: 1\n"), "{text}");
        assert!(
            text.contains("5 tests, 1 passed, 2 failed, 1 ignored, 1 unfinished"),
            "{text}"
        );
    }

    #[gpui::test]
    async fn keeps_the_last_ten_runs_of_each_configuration(cx: &mut TestAppContext) {
        let fs = fs::FakeFs::new(cx.executor());
        let folder = history_folder(Path::new("project"));
        let mut report = sample();
        for number in 0..12 {
            report.name = "one".to_string();
            report.started_at = format!("2026-12-24T10:00:{number:02}");
            save_run(fs.as_ref(), &folder, &report)
                .await
                .expect("it is kept");
            // The names of the files have the time in them.
            std::thread::sleep(Duration::from_millis(2));
        }
        report.name = "two".to_string();
        report.tests = vec![ReportNode {
            name: "large".to_string(),
            state: Some(TestState::Passed),
            output: "x".repeat(HISTORY_OUTPUT_PER_TEST * 2),
            ..ReportNode::default()
        }];
        save_run(fs.as_ref(), &folder, &report)
            .await
            .expect("it is kept");

        let runs = list_runs(fs.as_ref(), &folder)
            .await
            .expect("they are listed");
        assert_eq!(runs.len(), KEPT_RUNS + 1);
        assert_eq!(
            runs.iter().filter(|run| run.name == "one").count(),
            KEPT_RUNS
        );
        assert!(
            runs.iter()
                .all(|run| run.started_at != "2026-12-24T10:00:00")
        );
        let newest = runs.first().expect("there are runs");
        assert_eq!(newest.name, "two");
        let read = read_report(fs.as_ref(), &newest.path, true)
            .await
            .expect("it is read");
        let output = &read.tests.first().expect("it has a test").output;
        assert!(output.len() <= HISTORY_OUTPUT_PER_TEST);
        assert!(output.ends_with(SHORTENED_NOTE), "{output}");
    }
}
