use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::time::Duration;

use crate::source::SourceText;

/// A request file. All ranges are byte offsets in the text that was parsed.
#[derive(Clone, Debug, Default)]
pub struct HttpFile {
    pub requests: Vec<HttpRequest>,
    pub imports: Vec<ImportDirective>,
    pub runs: Vec<RunDirective>,
    /// Requests and `run` lines in the order they are written, which is the order they run in.
    pub steps: Vec<Step>,
    pub variables: Vec<InPlaceVariable>,
    /// `={% ... %}` blocks, whose imports every script of the file can use.
    pub common_scripts: Vec<Script>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// An index into [`HttpFile::requests`].
    Request(usize),
    /// An index into [`HttpFile::runs`].
    Run(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spanned<T> {
    pub value: T,
    pub range: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// The request can't be sent as written.
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub message: String,
    pub range: Range<usize>,
    pub severity: Severity,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RequestKind {
    #[default]
    Http,
    WebSocket,
    Grpc,
    GraphQl,
    /// Known to an extension of the JetBrains IDEs, and not sent here.
    RSocket,
}

impl fmt::Display for RequestKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Http => "HTTP",
            Self::WebSocket => "WebSocket",
            Self::Grpc => "gRPC",
            Self::GraphQl => "GraphQL",
            Self::RSocket => "RSocket",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpVersion {
    Http10,
    Http11,
    Http2,
    /// HTTP/2 at once, without asking the server whether it can.
    Http2PriorKnowledge,
    /// Written, but not one that can be sent.
    Unknown,
}

#[derive(Clone, Debug)]
pub struct HttpRequest {
    /// From the separator above the request to the end of the request.
    pub range: Range<usize>,
    /// The place of the request line, where a run button belongs.
    pub request_line: Range<usize>,
    pub separator: Option<Range<usize>>,
    pub kind: RequestKind,
    /// The name from `###` or `@name`.
    pub name: Option<Spanned<String>>,
    /// The name, or `#n`, made different from the names of the other requests of the file.
    pub unique_name: String,
    /// `None` when the line starts with the address, which means GET.
    pub method: Option<Spanned<String>>,
    pub target: SourceText,
    pub version: Option<Spanned<HttpVersion>>,
    pub headers: Vec<Header>,
    pub body: Option<Body>,
    pub tags: Tags,
    pub pre_request_scripts: Vec<Script>,
    pub response_handlers: Vec<Script>,
    pub output: Option<OutputFile>,
    /// `<> path` lines, links to earlier responses. They have no effect on sending.
    pub references: Vec<SourceText>,
}

impl HttpRequest {
    pub fn method_name(&self) -> &str {
        self.method.as_ref().map_or("GET", |method| &method.value)
    }

    pub fn header(&self, name: &str) -> Option<&Header> {
        self.headers
            .iter()
            .find(|header| header.name.value.eq_ignore_ascii_case(name))
    }
}

#[derive(Clone, Debug)]
pub struct Header {
    pub range: Range<usize>,
    pub name: Spanned<String>,
    pub value: SourceText,
}

#[derive(Clone, Debug)]
pub struct Body {
    pub range: Range<usize>,
    /// Text and files in the order they are written, each on lines of its own.
    pub parts: Vec<BodyPart>,
}

impl Body {
    /// The text of a body without files, for the protocols that need all of it at once.
    pub fn text(&self) -> Option<SourceText> {
        match self.parts.as_slice() {
            [BodyPart::Text(text)] => Some(text.clone()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum BodyPart {
    Text(SourceText),
    File(FileReference),
}

#[derive(Clone, Debug)]
pub struct FileReference {
    pub range: Range<usize>,
    pub path: SourceText,
    /// The name after `<@`, as in `<@latin1 file.txt`.
    pub encoding: Option<Spanned<String>>,
    /// Whether the line starts with `<@`.
    pub at_sign: bool,
}

#[derive(Clone, Debug)]
pub struct Script {
    pub range: Range<usize>,
    pub content: ScriptContent,
}

#[derive(Clone, Debug)]
pub enum ScriptContent {
    /// The code between `{%` and `%}`.
    Inline(SourceText),
    File(SourceText),
}

#[derive(Clone, Debug)]
pub struct OutputFile {
    pub range: Range<usize>,
    pub path: SourceText,
    /// `>>!` replaces the file, `>>` picks a new name.
    pub overwrite: bool,
}

#[derive(Clone, Debug)]
pub struct InPlaceVariable {
    pub range: Range<usize>,
    pub name: Spanned<String>,
    pub value: SourceText,
}

#[derive(Clone, Debug)]
pub struct ImportDirective {
    pub range: Range<usize>,
    pub path: SourceText,
}

#[derive(Clone, Debug)]
pub struct RunDirective {
    pub range: Range<usize>,
    pub target: RunTarget,
    /// The `(@name=value)` list.
    pub overrides: Vec<InPlaceVariable>,
}

#[derive(Clone, Debug)]
pub enum RunTarget {
    Request(Spanned<String>),
    File(SourceText),
}

/// The options written as `# @tag` above a request.
#[derive(Clone, Debug, Default)]
pub struct Tags {
    pub no_redirect: bool,
    pub no_log: bool,
    pub no_cookie_jar: bool,
    pub no_auto_encoding: bool,
    pub use_os_credentials: bool,
    pub timeout: Option<Duration>,
    pub connection_timeout: Option<Duration>,
    /// Every known tag with its place.
    pub written: Vec<Spanned<Tag>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tag {
    Name(String),
    NoRedirect,
    NoLog,
    NoCookieJar,
    NoAutoEncoding,
    UseOsCredentials,
    Timeout(Duration),
    ConnectionTimeout(Duration),
}

const KNOWN_METHODS: &[&str] = &[
    "GET", "HEAD", "POST", "PUT", "DELETE", "CONNECT", "PATCH", "OPTIONS", "TRACE",
];

/// Reads a request file. It never fails: what can't be understood becomes a diagnostic, and the
/// requests around it stay usable.
pub fn parse(text: &str) -> HttpFile {
    let start = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut parser = Parser {
        text,
        lines: split_lines(text, start),
        file: HttpFile::default(),
    };
    parser.parse_file();
    parser.file
}

#[derive(Clone, Copy, Debug)]
struct Line {
    start: usize,
    /// Without the line break.
    end: usize,
}

fn split_lines(text: &str, start: usize) -> Vec<Line> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut line_start = start;
    let mut index = start;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                lines.push(Line {
                    start: line_start,
                    end: index,
                });
                line_start = index + 1;
            }
            b'\r' => {
                lines.push(Line {
                    start: line_start,
                    end: index,
                });
                if bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
                line_start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    if line_start < bytes.len() {
        lines.push(Line {
            start: line_start,
            end: bytes.len(),
        });
    }
    lines
}

struct Parser<'a> {
    text: &'a str,
    lines: Vec<Line>,
    file: HttpFile,
}

/// What stands above a request line and belongs to the request.
#[derive(Default)]
struct Prologue {
    name: Option<Spanned<String>>,
    tags: Tags,
    scripts: Vec<Script>,
}

impl<'a> Parser<'a> {
    fn line_text(&self, line: Line) -> &'a str {
        self.text.get(line.start..line.end).unwrap_or_default()
    }

    fn error(&mut self, message: impl Into<String>, range: Range<usize>) {
        self.file.diagnostics.push(Diagnostic {
            message: message.into(),
            range,
            severity: Severity::Error,
        });
    }

    fn warning(&mut self, message: impl Into<String>, range: Range<usize>) {
        self.file.diagnostics.push(Diagnostic {
            message: message.into(),
            range,
            severity: Severity::Warning,
        });
    }

    fn parse_file(&mut self) {
        let mut index = 0;
        let mut separator = None;
        while index < self.lines.len() {
            let end = (index..self.lines.len())
                .find(|index| self.line_text(self.lines[*index]).starts_with("###"))
                .unwrap_or(self.lines.len());
            self.parse_block(separator, index..end);
            separator = self.lines.get(end).copied();
            index = end + 1;
        }
        // A separator on the last line starts a block without lines, which holds nothing.
        self.make_names_unique();
    }

    fn make_names_unique(&mut self) {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for request in &self.file.requests {
            if let Some(name) = &request.name {
                *counts.entry(name.value.clone()).or_default() += 1;
            }
        }
        for (index, request) in self.file.requests.iter_mut().enumerate() {
            let position = index + 1;
            request.unique_name = match &request.name {
                Some(name) if counts.get(&name.value).copied().unwrap_or_default() > 1 => {
                    format!("{} #{position}", name.value)
                }
                Some(name) => name.value.clone(),
                None => format!("#{position}"),
            };
        }
    }

    fn parse_block(&mut self, separator: Option<Line>, block: Range<usize>) {
        let mut prologue = Prologue::default();
        if let Some(line) = separator {
            let text = self.line_text(line);
            let without_marks = text.trim_start_matches('#');
            let name = without_marks.trim();
            if !name.is_empty() {
                let start = line.start
                    + (text.len() - without_marks.len())
                    + (without_marks.len() - without_marks.trim_start().len());
                prologue.name = Some(Spanned {
                    value: name.to_string(),
                    range: start..start + name.len(),
                });
            }
        }

        let mut index = block.start;
        while index < block.end {
            let line = self.lines[index];
            let text = self.line_text(line);
            let trimmed = text.trim_start();
            let start = line.start + (text.len() - trimmed.len());
            let trimmed = trimmed.trim_end();
            let range = start..start + trimmed.len();
            if trimmed.is_empty() {
                index += 1;
            } else if let Some(comment) = comment_text(trimmed) {
                self.parse_tag(comment, range.end - comment.len(), &mut prologue);
                index += 1;
            } else if trimmed.starts_with('@') {
                self.parse_in_place_variable(trimmed, start);
                index += 1;
            } else if let Some(rest) = keyword(trimmed, "import") {
                let path = SourceText::new(rest, range.end - rest.len());
                if rest.is_empty() {
                    self.error("Write the path of a request file after \"import\".", range);
                } else {
                    self.file.imports.push(ImportDirective { range, path });
                }
                index += 1;
            } else if let Some(rest) = keyword(trimmed, "run") {
                self.parse_run(rest, range.end - rest.len(), range);
                index += 1;
            } else if trimmed.starts_with("={%") {
                let (script, next) = self.parse_inline_script(start, start + 3, index, block.end);
                self.file.common_scripts.push(script);
                index = next;
            } else if trimmed.starts_with('<') {
                index = self.parse_pre_request_script(trimmed, start, index, &block, &mut prologue);
            } else {
                self.parse_request(separator, prologue, index, block);
                return;
            }
        }
        if let Some(script) = prologue.scripts.first() {
            let range = script.range.clone();
            self.warning("There is no request after this script.", range);
        }
    }

    fn parse_tag(&mut self, comment: &str, comment_start: usize, prologue: &mut Prologue) {
        let trimmed = comment.trim_start();
        let start = comment_start + (comment.len() - trimmed.len());
        let Some(rest) = trimmed.strip_prefix('@') else {
            return;
        };
        let word_end = rest
            .find(|character: char| character.is_whitespace() || character == '=')
            .unwrap_or(rest.len());
        let (word, value) = rest.split_at(word_end);
        let range = start..start + trimmed.trim_end().len();
        let tag = match word {
            "name" => {
                let value = value.trim_start();
                let name = value.strip_prefix('=').unwrap_or(value).trim();
                if name.is_empty() {
                    self.warning("The name is missing.", range);
                    return;
                }
                let name_start = range.end - name.len();
                prologue.name = Some(Spanned {
                    value: name.to_string(),
                    range: name_start..range.end,
                });
                Tag::Name(name.to_string())
            }
            "no-redirect" => {
                prologue.tags.no_redirect = true;
                Tag::NoRedirect
            }
            "no-log" => {
                prologue.tags.no_log = true;
                Tag::NoLog
            }
            "no-cookie-jar" => {
                prologue.tags.no_cookie_jar = true;
                Tag::NoCookieJar
            }
            "no-auto-encoding" => {
                prologue.tags.no_auto_encoding = true;
                Tag::NoAutoEncoding
            }
            "use-os-credentials" => {
                prologue.tags.use_os_credentials = true;
                Tag::UseOsCredentials
            }
            "timeout" | "connection-timeout" => {
                let Some(duration) = parse_duration(value) else {
                    self.error(
                        "Write the time as a number with ms, s or m, for example \"@timeout 30 s\".",
                        range,
                    );
                    return;
                };
                if word == "timeout" {
                    prologue.tags.timeout = Some(duration);
                    Tag::Timeout(duration)
                } else {
                    prologue.tags.connection_timeout = Some(duration);
                    Tag::ConnectionTimeout(duration)
                }
            }
            _ => return,
        };
        prologue.tags.written.push(Spanned { value: tag, range });
    }

    fn parse_in_place_variable(&mut self, text: &str, start: usize) {
        match parse_assignment(text, start) {
            Ok(variable) => self.file.variables.push(variable),
            Err(message) => self.error(message, start..start + text.len()),
        }
    }

    fn parse_run(&mut self, rest: &str, rest_start: usize, range: Range<usize>) {
        let (target, list) = split_overrides(rest);
        let mut overrides = Vec::new();
        if let Some((list, offset)) = list {
            for (part, part_offset) in split_override_list(list) {
                let start = rest_start + offset + part_offset;
                match parse_assignment(part, start) {
                    Ok(variable) => overrides.push(variable),
                    Err(message) => self.error(message, start..start + part.len()),
                }
            }
        }
        let target_text = target.trim_end();
        let target = if let Some(name) = target_text.strip_prefix('#') {
            let trimmed = name.trim();
            let name_start = rest_start + 1 + (name.len() - name.trim_start().len());
            if trimmed.is_empty() {
                self.error("Write the name of a request after \"run #\".", range);
                return;
            }
            RunTarget::Request(Spanned {
                value: trimmed.to_string(),
                range: name_start..name_start + trimmed.len(),
            })
        } else if target_text.is_empty() {
            self.error("Write \"run #request name\" or \"run file.http\".", range);
            return;
        } else {
            RunTarget::File(SourceText::new(target_text, rest_start))
        };
        self.file.steps.push(Step::Run(self.file.runs.len()));
        self.file.runs.push(RunDirective {
            range,
            target,
            overrides,
        });
    }

    /// Reads `{% ... %}`. `code_start` is the offset behind `{%`. Returns the index of the line
    /// after the script.
    fn parse_inline_script(
        &mut self,
        start: usize,
        code_start: usize,
        first_line: usize,
        block_end: usize,
    ) -> (Script, usize) {
        let limit = block_end
            .checked_sub(1)
            .and_then(|index| self.lines.get(index))
            .map_or(code_start, |line| line.end.max(code_start));
        let code = self.text.get(code_start..limit).unwrap_or_default();
        let (code_end, end) = match code.find("%}") {
            Some(length) => (code_start + length, code_start + length + 2),
            None => {
                self.error(
                    "This script is not closed. Write %} at its end.",
                    start..code_start,
                );
                (limit, limit)
            }
        };
        let script = Script {
            range: start..end,
            content: ScriptContent::Inline(SourceText::new(
                self.text.get(code_start..code_end).unwrap_or_default(),
                code_start,
            )),
        };
        let mut next = first_line;
        while next < block_end && self.lines[next].end < end {
            next += 1;
        }
        if let Some(line) = self.lines.get(next).copied()
            && next < block_end
        {
            let rest = self.text.get(end..line.end).unwrap_or_default().trim();
            if !rest.is_empty() && comment_text(rest).is_none() {
                self.warning("Text behind a script is ignored.", end..line.end);
            }
        }
        (script, (next + 1).min(block_end).max(first_line + 1))
    }

    fn parse_pre_request_script(
        &mut self,
        trimmed: &str,
        start: usize,
        index: usize,
        block: &Range<usize>,
        prologue: &mut Prologue,
    ) -> usize {
        let rest = &trimmed[1..];
        let argument = rest.trim_start();
        let argument_start = start + 1 + (rest.len() - argument.len());
        if argument.starts_with("{%") {
            let (script, next) =
                self.parse_inline_script(start, argument_start + 2, index, block.end);
            prologue.scripts.push(script);
            return next;
        }
        let range = start..start + trimmed.len();
        if argument.is_empty() || argument.starts_with(['>', '@']) {
            self.error("A script or its path belongs after \"<\".", range);
        } else {
            prologue.scripts.push(Script {
                range,
                content: ScriptContent::File(SourceText::new(argument, argument_start)),
            });
        }
        index + 1
    }

    fn parse_request(
        &mut self,
        separator: Option<Line>,
        prologue: Prologue,
        first_line: usize,
        block: Range<usize>,
    ) {
        let line = self.lines[first_line];
        let request_start = separator.map_or(line.start, |line| line.start);
        let mut request = HttpRequest {
            range: request_start..line.end,
            request_line: line.start..line.end,
            separator: separator.map(|line| line.start..line.end),
            kind: RequestKind::Http,
            name: prologue.name,
            unique_name: String::new(),
            method: None,
            target: SourceText::default(),
            version: None,
            headers: Vec::new(),
            body: None,
            tags: prologue.tags,
            pre_request_scripts: prologue.scripts,
            response_handlers: Vec::new(),
            output: None,
            references: Vec::new(),
        };

        let mut index = self.parse_request_line(&mut request, first_line, block.end);
        index = self.parse_headers(&mut request, index, block.end);
        index = self.parse_body(&mut request, index, block.end);
        self.parse_epilogue(&mut request, index, block.end);

        let last_text = (first_line..block.end)
            .rev()
            .find(|index| !self.line_text(self.lines[*index]).trim().is_empty())
            .unwrap_or(first_line);
        request.range.end = self.lines[last_text].end;
        self.file
            .steps
            .push(Step::Request(self.file.requests.len()));
        self.file.requests.push(request);
    }

    fn parse_request_line(
        &mut self,
        request: &mut HttpRequest,
        first_line: usize,
        block_end: usize,
    ) -> usize {
        let line = self.lines[first_line];
        let text = self.line_text(line);
        let mut offset = text.len() - text.trim_start().len();
        let content = &text[offset..];
        let word_end = content.find(char::is_whitespace).unwrap_or(content.len());
        let word = &content[..word_end];
        let has_more = !content[word_end..].trim().is_empty()
            || self.is_continuation(first_line + 1, block_end);
        let upper = word.to_ascii_uppercase();
        let is_upper = !word.is_empty()
            && word.starts_with(|character: char| character.is_ascii_uppercase())
            && word.chars().all(|character| {
                character.is_ascii_uppercase()
                    || character.is_ascii_digit()
                    || matches!(character, '-' | '_')
            });
        let is_known = KNOWN_METHODS.contains(&upper.as_str());
        if (is_upper && (has_more || is_known)) || (is_known && has_more) {
            let start = line.start + offset;
            let range = start..start + word.len();
            if !is_upper {
                self.warning("Write the method in capital letters.", range.clone());
            }
            request.kind = match word {
                "WEBSOCKET" => RequestKind::WebSocket,
                "GRPC" => RequestKind::Grpc,
                "GRAPHQL" => RequestKind::GraphQl,
                "RSOCKET" => RequestKind::RSocket,
                _ => RequestKind::Http,
            };
            request.method = Some(Spanned {
                value: upper,
                range,
            });
            offset += word_end;
        }

        let mut target = SourceText::default();
        let mut end = line.end;
        let mut index = first_line;
        let mut line_offset = offset;
        loop {
            let line = self.lines[index];
            let text = self.line_text(line);
            let piece = text.get(line_offset..).unwrap_or_default();
            let leading = piece.len() - piece.trim_start().len();
            let piece_start = line.start + line_offset + leading;
            let mut piece = piece.trim();
            // `#name` can be a part of the URL, so only a comment with a space is one here.
            if index > first_line && comment_text(piece).is_some_and(|rest| rest.starts_with(' ')) {
                piece = "";
            } else {
                end = line.end;
            }
            if let Some((version, version_offset)) = find_version(piece) {
                let version_start = piece_start + version_offset;
                let range = version_start..piece_start + piece.len();
                if version == HttpVersion::Unknown {
                    self.error(
                        "Only HTTP/1.1, HTTP/2 and HTTP/2 (Prior Knowledge) can be sent.",
                        range.clone(),
                    );
                }
                request.version = Some(Spanned {
                    value: version,
                    range,
                });
                piece = piece[..version_offset].trim_end();
            }
            if !piece.is_empty() {
                target.push(piece, piece_start);
            }
            index += 1;
            line_offset = 0;
            if !self.is_continuation(index, block_end) {
                break;
            }
        }
        request.request_line.end = end;
        if target.is_empty() {
            self.error("The address is missing.", request.request_line.clone());
        }
        request.target = target;
        index
    }

    /// Whether the line is indented, so that it belongs to the URL or the header above it.
    fn is_continuation(&self, index: usize, block_end: usize) -> bool {
        index < block_end
            && self.lines.get(index).is_some_and(|line| {
                let text = self.line_text(*line);
                text.starts_with([' ', '\t', '\u{c}']) && !text.trim().is_empty()
            })
    }

    fn parse_headers(
        &mut self,
        request: &mut HttpRequest,
        mut index: usize,
        block_end: usize,
    ) -> usize {
        while index < block_end {
            let line = self.lines[index];
            let text = self.line_text(line);
            let trimmed = text.trim();
            if trimmed.is_empty() || is_epilogue_start(text) || is_file_line(text) {
                return index;
            }
            if comment_text(trimmed).is_some() {
                index += 1;
                continue;
            }
            let start = line.start + (text.len() - text.trim_start().len());
            let mut range = start..start + trimmed.len();
            let Some((name, value)) = trimmed.split_once(':') else {
                self.error(
                    "A header needs the form \"Name: value\". The body starts after an empty line.",
                    range,
                );
                index += 1;
                continue;
            };
            let name_length = name.trim_end().len();
            let value_start = range.end - value.trim_start().len();
            let mut value = SourceText::new(value.trim_start(), value_start);
            index += 1;
            while self.is_continuation(index, block_end) {
                let line = self.lines[index];
                let text = self.line_text(line);
                let piece = text.trim();
                let piece_start = line.start + (text.len() - text.trim_start().len());
                if comment_text(piece).is_none() {
                    if !value.is_empty() {
                        value.push(" ", piece_start.saturating_sub(1));
                    }
                    value.push(piece, piece_start);
                    range.end = piece_start + piece.len();
                }
                index += 1;
            }
            let name = Spanned {
                value: name[..name_length].to_string(),
                range: start..start + name_length,
            };
            if !name.value.contains("{{")
                && http::HeaderName::from_bytes(name.value.as_bytes()).is_err()
            {
                self.error(
                    "This is not a possible name of a header.",
                    name.range.clone(),
                );
            }
            request.headers.push(Header { range, name, value });
        }
        index
    }

    fn parse_body(
        &mut self,
        request: &mut HttpRequest,
        mut index: usize,
        block_end: usize,
    ) -> usize {
        while index < block_end && self.line_text(self.lines[index]).trim().is_empty() {
            index += 1;
        }
        let mut parts = Vec::new();
        let mut text_lines: Vec<Line> = Vec::new();
        let mut range: Option<Range<usize>> = None;
        while index < block_end {
            let line = self.lines[index];
            let text = self.line_text(line);
            if is_epilogue_start(text) {
                break;
            }
            index += 1;
            if comment_text(text.trim_start()).is_some() {
                continue;
            }
            if !text.trim().is_empty() {
                range = Some(range.map_or(line.start..line.end, |range| range.start..line.end));
            }
            if is_file_line(text) {
                let content = text.trim_end();
                let argument = content[1..].trim_start();
                if argument.starts_with("{%") {
                    let code_start = line.start + (content.len() - argument.len()) + 2;
                    self.error(
                        "A script that runs before the request belongs above the request line.",
                        line.start..code_start,
                    );
                    let (_, next) =
                        self.parse_inline_script(line.start, code_start, index - 1, block_end);
                    index = next;
                    continue;
                }
                push_text_part(self.text, &mut text_lines, &mut parts, false);
                parts.push(BodyPart::File(parse_file_line(content, line.start)));
            } else {
                text_lines.push(line);
            }
        }
        push_text_part(self.text, &mut text_lines, &mut parts, true);
        if let Some(range) = range
            && !parts.is_empty()
        {
            request.body = Some(Body { range, parts });
        }
        index
    }

    fn parse_epilogue(&mut self, request: &mut HttpRequest, mut index: usize, block_end: usize) {
        while index < block_end {
            let line = self.lines[index];
            let text = self.line_text(line);
            let content = text.trim();
            let start = line.start + (text.len() - text.trim_start().len());
            let range = start..start + content.len();
            if content.is_empty() || comment_text(content).is_some() {
                index += 1;
                continue;
            }
            if let Some(rest) = content.strip_prefix("<>") {
                let path = rest.trim_start();
                request
                    .references
                    .push(SourceText::new(path, range.end - path.len()));
            } else if let Some(rest) = content.strip_prefix(">>") {
                let overwrite = rest.starts_with('!');
                let path = rest.strip_prefix('!').unwrap_or(rest).trim_start();
                let path = SourceText::new(path, range.end - path.len());
                if path.is_empty() {
                    self.error("Write the path of a file after \">>\".", range);
                } else if request.output.is_some() {
                    self.error("Only one file can take the response.", range);
                } else {
                    request.output = Some(OutputFile {
                        range,
                        path,
                        overwrite,
                    });
                }
            } else if let Some(rest) = content.strip_prefix('>') {
                let argument = rest.trim_start();
                let argument_start = range.end - argument.len();
                if argument.starts_with("{%") {
                    let (script, next) =
                        self.parse_inline_script(start, argument_start + 2, index, block_end);
                    request.response_handlers.push(script);
                    index = next;
                    continue;
                }
                if argument.is_empty() {
                    self.error("A script or its path belongs after \">\".", range);
                } else {
                    request.response_handlers.push(Script {
                        range,
                        content: ScriptContent::File(SourceText::new(argument, argument_start)),
                    });
                }
            } else {
                self.warning(
                    "This text comes after the end of the request and is not sent.",
                    range,
                );
            }
            index += 1;
        }
    }
}

fn comment_text(trimmed: &str) -> Option<&str> {
    trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("//"))
}

/// The text after a keyword that is followed by white space or the end of the line.
fn keyword<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(word)?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

/// A line that ends the body: `> script`, `>> file`, `>>! file` or `<> file`.
fn is_epilogue_start(line: &str) -> bool {
    if let Some(rest) = line.strip_prefix("<>") {
        return rest.starts_with(char::is_whitespace);
    }
    let Some(rest) = line.strip_prefix('>') else {
        return false;
    };
    rest.starts_with(char::is_whitespace)
        || rest.starts_with("{%")
        || rest.starts_with(">!")
        || rest
            .strip_prefix('>')
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

/// `< path`, `<@ path` or `<@encoding path`. A tag such as `<html>` has no space after `<`.
fn is_file_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('<') else {
        return false;
    };
    if rest.trim().is_empty() {
        return false;
    }
    match rest.strip_prefix('@') {
        Some(rest) => rest
            .split_once(char::is_whitespace)
            .is_some_and(|(_, path)| !path.trim().is_empty()),
        None => rest.starts_with(char::is_whitespace) || rest.starts_with("{%"),
    }
}

fn parse_file_line(line: &str, start: usize) -> FileReference {
    let end = start + line.len();
    let rest = &line[1..];
    let (encoding, path, at_sign) = match rest.strip_prefix('@') {
        Some(rest) => {
            let (encoding, path) = rest.split_once(char::is_whitespace).unwrap_or(("", rest));
            let encoding = (!encoding.is_empty()).then(|| Spanned {
                value: encoding.to_string(),
                range: start + 2..start + 2 + encoding.len(),
            });
            (encoding, path.trim_start(), true)
        }
        None => (None, rest.trim_start(), false),
    };
    FileReference {
        range: start..end,
        path: SourceText::new(path, end - path.len()),
        encoding,
        at_sign,
    }
}

/// Joins lines to one text without the white space around it.
fn push_text_part(text: &str, lines: &mut Vec<Line>, parts: &mut Vec<BodyPart>, is_last: bool) {
    let is_blank = |line: &Line| {
        text.get(line.start..line.end)
            .unwrap_or_default()
            .trim()
            .is_empty()
    };
    let first = lines.iter().position(|line| !is_blank(line));
    let last = lines.iter().rposition(|line| !is_blank(line));
    if let (Some(first), Some(last)) = (first, last) {
        let mut part = SourceText::default();
        for (index, line) in lines[first..=last].iter().enumerate() {
            let content = text.get(line.start..line.end).unwrap_or_default();
            if index > 0 {
                part.push("\n", line.start.saturating_sub(1));
            }
            let mut start = line.start;
            let mut content = content;
            if index == 0 {
                start += content.len() - content.trim_start().len();
                content = content.trim_start();
            }
            if first + index == last {
                content = content.trim_end();
            }
            part.push(content, start);
        }
        // An empty line before a file ends the headers of a multipart part, so it is kept.
        if !is_last && last + 1 < lines.len() {
            part.push("\n", lines[last].end);
        }
        parts.push(BodyPart::Text(part));
    }
    lines.clear();
}

fn parse_assignment(text: &str, start: usize) -> Result<InPlaceVariable, &'static str> {
    const FORM: &str = "A variable needs the form \"@name = value\".";
    let rest = text.strip_prefix('@').ok_or(FORM)?;
    let (name, value) = rest.split_once('=').ok_or(FORM)?;
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() || trimmed_name.contains(char::is_whitespace) {
        return Err(FORM);
    }
    let name_start = start + 1 + (name.len() - name.trim_start().len());
    let end = start + text.trim_end().len();
    let value = value.trim();
    Ok(InPlaceVariable {
        range: start..end,
        name: Spanned {
            value: trimmed_name.to_string(),
            range: name_start..name_start + trimmed_name.len(),
        },
        value: SourceText::new(value, end - value.len()),
    })
}

/// Splits `name (@a=b, @c=d)` into the target and the list with its offset.
fn split_overrides(text: &str) -> (&str, Option<(&str, usize)>) {
    let trimmed = text.trim_end();
    let Some(without_end) = trimmed.strip_suffix(')') else {
        return (text, None);
    };
    let mut from = 0;
    while let Some(index) = without_end[from..].find('(') {
        let open = from + index;
        let inner = &without_end[open + 1..];
        if inner.trim_start().starts_with('@') {
            return (&text[..open], Some((inner, open + 1)));
        }
        from = open + 1;
    }
    (text, None)
}

/// A comma only separates two variables when `@` follows it, so that a value may hold commas.
fn split_override_list(list: &str) -> Vec<(&str, usize)> {
    let mut parts = Vec::new();
    let mut start = 0;
    let push = |parts: &mut Vec<_>, start: usize, end: usize| {
        let part = &list[start..end];
        let leading = part.len() - part.trim_start().len();
        parts.push((part.trim(), start + leading));
    };
    for (index, _) in list.match_indices(',') {
        if list[index + 1..].trim_start().starts_with('@') {
            push(&mut parts, start, index);
            start = index + 1;
        }
    }
    push(&mut parts, start, list.len());
    parts
}

/// Finds the version at the end of a request line, and where it starts.
fn find_version(text: &str) -> Option<(HttpVersion, usize)> {
    const PRIOR_KNOWLEDGE: &str = "(Prior Knowledge)";
    let (without_suffix, prior_knowledge) = match text.strip_suffix(PRIOR_KNOWLEDGE) {
        Some(rest) => (rest.trim_end(), true),
        None => (text, false),
    };
    let start = without_suffix
        .rfind(char::is_whitespace)
        .map_or(0, |index| {
            index
                + without_suffix[index..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
        });
    let number = without_suffix[start..].strip_prefix("HTTP/")?;
    if number.is_empty()
        || !number
            .chars()
            .all(|character| character.is_ascii_digit() || character == '.')
    {
        return None;
    }
    let version = match (number, prior_knowledge) {
        ("1.0", false) => HttpVersion::Http10,
        ("1.1", false) => HttpVersion::Http11,
        ("2" | "2.0", false) => HttpVersion::Http2,
        ("2" | "2.0", true) => HttpVersion::Http2PriorKnowledge,
        _ => HttpVersion::Unknown,
    };
    Some((version, start))
}

fn parse_duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    let digits = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: u64 = number.parse().ok()?;
    let duration = match unit.trim() {
        "ms" => Duration::from_millis(number),
        "" | "s" => Duration::from_secs(number),
        "m" => Duration::from_secs(number.checked_mul(60)?),
        _ => return None,
    };
    // Far enough for "never", and small enough to be added to a point in time.
    const LONGEST: Duration = Duration::from_secs(365 * 24 * 60 * 60);
    Some(duration.min(LONGEST))
}
