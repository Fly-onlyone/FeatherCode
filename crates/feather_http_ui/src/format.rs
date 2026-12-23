//! What a body is, and how it is laid out for reading. Only white space between the parts of a
//! document changes. Numbers, texts and the order of the keys stay as the server sent them.

use gpui::ImageFormat;
use http::StatusCode;
use std::time::Duration;

/// An editor becomes slow with a longer line.
const MAXIMUM_LINE: usize = 10_000;
/// Deeper documents are shown as they are.
const MAXIMUM_DEPTH: usize = 500;
const PROBE_LENGTH: usize = 4096;
/// How far the end of an element with text is looked for.
const MAXIMUM_ELEMENT_PARTS: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    Json,
    Xml,
    Html,
    /// Some other text, with the language that colours it.
    Text(Option<&'static str>),
    Image(ImageFormat),
    Binary,
}

impl BodyKind {
    /// Goes by the content type. Without one that says something, the first bytes decide.
    pub fn of(mime_type: Option<&str>, start: &[u8]) -> Self {
        let mime_type = mime_type.unwrap_or_default();
        let start = &start[..start.len().min(PROBE_LENGTH)];
        if let Some(format) = ImageFormat::from_mime_type(mime_type) {
            return Self::Image(format);
        }
        let subtype = mime_type.split('/').nth(1).unwrap_or_default();
        match mime_type {
            "application/json" | "text/json" | "application/graphql-response+json" => Self::Json,
            "text/html" | "application/xhtml+xml" => Self::Html,
            "application/xml" | "text/xml" => Self::Xml,
            "text/css" => Self::Text(Some("css")),
            "text/javascript" | "application/javascript" | "application/x-javascript" => {
                Self::Text(Some("javascript"))
            }
            "application/yaml" | "text/yaml" | "application/x-yaml" => Self::Text(Some("yaml")),
            "text/markdown" => Self::Text(Some("markdown")),
            "application/x-www-form-urlencoded"
            | "application/x-ndjson"
            | "application/jsonl"
            | "application/sql" => Self::Text(None),
            _ if subtype.ends_with("+json") => Self::Json,
            _ if subtype.ends_with("+xml") => Self::Xml,
            _ if is_binary(start) => Self::Binary,
            "" | "text/plain" | "application/octet-stream" => Self::guess(start),
            _ => Self::Text(None),
        }
    }

    fn guess(start: &[u8]) -> Self {
        let text = String::from_utf8_lossy(start);
        let text = text.trim_start_matches('\u{feff}').trim_start();
        if text.starts_with(['{', '[']) {
            Self::Json
        } else {
            Self::Text(None)
        }
    }

    pub fn language(self) -> Option<&'static str> {
        match self {
            Self::Json => Some("json"),
            Self::Xml => Some("xml"),
            Self::Html => Some("html"),
            Self::Text(language) => language,
            Self::Image(_) | Self::Binary => None,
        }
    }

    pub fn is_text(self) -> bool {
        !matches!(self, Self::Image(_) | Self::Binary)
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Xml => "xml",
            Self::Html => "html",
            Self::Text(Some("css")) => "css",
            Self::Text(Some("javascript")) => "js",
            Self::Text(Some("yaml")) => "yaml",
            Self::Text(Some("markdown")) => "md",
            Self::Text(_) => "txt",
            Self::Image(format) => format.extension(),
            Self::Binary => "bin",
        }
    }

    /// `None` when the text can't be laid out, or is laid out well already.
    pub fn formatted(self, text: &str) -> Option<String> {
        match self {
            Self::Json => format_json(text),
            Self::Xml => format_markup(text, false),
            Self::Html => format_markup(text, true),
            _ => None,
        }
    }
}

fn is_binary(probe: &[u8]) -> bool {
    if probe.contains(&0) {
        // UTF-16 with its mark is text.
        return !(probe.starts_with(&[0xff, 0xfe]) || probe.starts_with(&[0xfe, 0xff]));
    }
    match std::str::from_utf8(probe) {
        Ok(_) => false,
        // The probe can end inside a character.
        Err(error) if error.error_len().is_none() => false,
        Err(_) => {
            let odd = probe
                .iter()
                .filter(|byte| **byte < 0x20 && !matches!(**byte, b'\t' | b'\n' | b'\r' | 0x0c))
                .count();
            odd * 20 > probe.len()
        }
    }
}

fn new_line(formatted: &mut String, depth: usize) {
    formatted.push('\n');
    formatted.extend(std::iter::repeat_n("  ", depth));
}

fn format_json(text: &str) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}');
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    let mut formatted = String::with_capacity(text.len() * 2);
    let mut depth = 0_usize;
    let mut is_in_string = false;
    let mut is_escaped = false;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if is_in_string {
            formatted.push(character);
            if is_escaped {
                is_escaped = false;
            } else if character == '\\' {
                is_escaped = true;
            } else if character == '"' {
                is_in_string = false;
            }
            continue;
        }
        match character {
            '"' => {
                is_in_string = true;
                formatted.push(character);
            }
            '{' | '[' => {
                formatted.push(character);
                while characters
                    .next_if(|next| next.is_ascii_whitespace())
                    .is_some()
                {}
                if let Some(end) = characters.next_if(|next| matches!(next, '}' | ']')) {
                    formatted.push(end);
                } else {
                    depth += 1;
                    if depth > MAXIMUM_DEPTH {
                        return None;
                    }
                    new_line(&mut formatted, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                new_line(&mut formatted, depth);
                formatted.push(character);
            }
            ',' => {
                formatted.push(character);
                new_line(&mut formatted, depth);
            }
            ':' => formatted.push_str(": "),
            character if character.is_ascii_whitespace() => {}
            character => formatted.push(character),
        }
    }
    Some(formatted)
}

#[derive(Debug)]
enum Markup<'a> {
    Open(&'a str),
    Close(&'a str),
    /// A comment, a declaration, or a tag without an end.
    Single(&'a str),
    Text(&'a str),
}

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
/// White space matters in these, or their content is no markup.
const VERBATIM_ELEMENTS: &[&str] = &["pre", "script", "style", "textarea"];
/// An element inside a line of text stays there.
const INLINE_ELEMENTS: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "cite", "code", "em", "i", "kbd", "mark", "q", "s", "samp",
    "small", "span", "strong", "sub", "sup", "time", "u", "var",
];

fn tag_name(tag: &str) -> &str {
    let name = tag.trim_start_matches(['<', '/']);
    let end = name
        .find(|character: char| character.is_whitespace() || matches!(character, '>' | '/'))
        .unwrap_or(name.len());
    &name[..end]
}

/// The offset behind the `>` that ends a tag. A `>` in an attribute does not count.
fn end_of_tag(text: &str) -> Option<usize> {
    let mut quote = None;
    for (index, character) in text.char_indices() {
        match (quote, character) {
            (None, '>') => return Some(index + 1),
            (None, '"' | '\'') => quote = Some(character),
            (Some(open), _) if open == character => quote = None,
            _ => {}
        }
    }
    None
}

fn split_markup(text: &str, is_html: bool) -> Option<Vec<Markup<'_>>> {
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let Some(start) = rest.find('<') else {
            parts.push(Markup::Text(rest));
            break;
        };
        if start > 0 {
            parts.push(Markup::Text(&rest[..start]));
            rest = &rest[start..];
        }
        let end = if rest.starts_with("<!--") {
            rest.find("-->")? + 3
        } else if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>")? + 3;
            parts.push(Markup::Text(&rest[..end]));
            rest = &rest[end..];
            continue;
        } else if rest.starts_with("<?") {
            rest.find("?>")? + 2
        } else {
            end_of_tag(rest)?
        };
        let tag = &rest[..end];
        rest = &rest[end..];
        let name = tag_name(tag).to_ascii_lowercase();
        if tag.starts_with("<!") || tag.starts_with("<?") || tag.ends_with("/>") {
            parts.push(Markup::Single(tag));
        } else if tag.starts_with("</") {
            parts.push(Markup::Close(tag));
        } else if is_html && VOID_ELEMENTS.contains(&name.as_str()) {
            parts.push(Markup::Single(tag));
        } else if is_html && VERBATIM_ELEMENTS.contains(&name.as_str()) {
            // With its content and its end in one piece.
            let start = text.len() - rest.len() - tag.len();
            let close = format!("</{name}");
            let end = find_ignoring_case(rest, &close)
                .and_then(|index| Some(index + end_of_tag(&rest[index..])?))
                .unwrap_or(rest.len());
            rest = &rest[end..];
            parts.push(Markup::Single(&text[start..text.len() - rest.len()]));
        } else {
            parts.push(Markup::Open(tag));
        }
    }
    Some(parts)
}

fn find_ignoring_case(text: &str, pattern: &str) -> Option<usize> {
    text.as_bytes()
        .windows(pattern.len())
        .position(|window| window.eq_ignore_ascii_case(pattern.as_bytes()))
}

/// Puts each element on a line of its own. An element that holds text stays as it is, because
/// white space there can belong to the text.
fn format_markup(text: &str, is_html: bool) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if !text.starts_with('<') {
        return None;
    }
    let parts = split_markup(text, is_html)?;
    let mut formatted = String::with_capacity(text.len() + text.len() / 2);
    let mut depth = 0_usize;
    let mut index = 0;
    let begin_line = |formatted: &mut String, depth: usize| {
        if !formatted.is_empty() {
            new_line(formatted, depth);
        }
    };
    while let Some(part) = parts.get(index) {
        match part {
            Markup::Text(content) => {
                if !content.trim().is_empty() {
                    begin_line(&mut formatted, depth);
                    formatted.push_str(content.trim());
                }
                index += 1;
            }
            Markup::Single(tag) => {
                begin_line(&mut formatted, depth);
                formatted.push_str(tag);
                index += 1;
            }
            Markup::Close(tag) => {
                depth = depth.saturating_sub(1);
                begin_line(&mut formatted, depth);
                formatted.push_str(tag);
                index += 1;
            }
            Markup::Open(tag) => {
                begin_line(&mut formatted, depth);
                if let Some(end) = end_of_text_element(&parts, index, is_html) {
                    for part in &parts[index..=end] {
                        formatted.push_str(match part {
                            Markup::Open(text)
                            | Markup::Close(text)
                            | Markup::Single(text)
                            | Markup::Text(text) => text,
                        });
                    }
                    index = end + 1;
                } else {
                    formatted.push_str(tag);
                    depth += 1;
                    if depth > MAXIMUM_DEPTH {
                        return None;
                    }
                    index += 1;
                }
            }
        }
    }
    Some(formatted)
}

/// The end of an element that has text of its own, or nothing at all.
fn end_of_text_element(parts: &[Markup<'_>], start: usize, is_html: bool) -> Option<usize> {
    let mut depth = 0_usize;
    let mut has_text = false;
    let mut has_only_inline = true;
    let nearby = parts.iter().enumerate().skip(start);
    for (index, part) in nearby.take(MAXIMUM_ELEMENT_PARTS) {
        match part {
            Markup::Open(tag) => {
                if depth > 0 {
                    let name = tag_name(tag).to_ascii_lowercase();
                    has_only_inline &= is_html && INLINE_ELEMENTS.contains(&name.as_str());
                }
                depth += 1;
            }
            Markup::Close(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (has_text || index == start + 1).then_some(index);
                }
            }
            Markup::Text(text) => has_text |= depth == 1 && !text.trim().is_empty(),
            Markup::Single(_) => {}
        }
        if !has_only_inline && !has_text {
            // An element with elements. What comes later in it can still be text, which then
            // gets a line of its own.
            return None;
        }
    }
    None
}

/// Breaks lines that would make the editor slow. `None` when there is none.
pub fn break_long_lines(text: &str) -> Option<String> {
    if text.lines().all(|line| line.len() <= MAXIMUM_LINE) {
        return None;
    }
    let mut broken = String::with_capacity(text.len() + text.len() / MAXIMUM_LINE + 1);
    let mut length = 0;
    for character in text.chars() {
        if character == '\n' {
            length = 0;
        } else if length >= MAXIMUM_LINE {
            broken.push('\n');
            length = 0;
        }
        broken.push(character);
        length += character.len_utf8();
    }
    Some(broken)
}

/// A size as people read it.
pub fn describe_size(bytes: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)];
    for (unit, size) in UNITS {
        if bytes >= size {
            return format!("{:.1} {unit}", bytes as f64 / size as f64);
        }
    }
    if bytes == 1 {
        "1 byte".to_string()
    } else {
        format!("{bytes} bytes")
    }
}

/// "Response code: 200 (OK); Time: 1052ms (1 s 52 ms); Content length: 1240 bytes (1.24 kB)",
/// as JetBrains IDEs write it under a response.
pub fn status_line(status: StatusCode, time: Duration, length: u64) -> String {
    let reason = status
        .canonical_reason()
        .map(|reason| format!(" ({reason})"))
        .unwrap_or_default();
    let milliseconds = time.as_millis();
    let spelled = match (
        milliseconds / 60_000,
        milliseconds / 1000 % 60,
        milliseconds % 1000,
    ) {
        (0, 0, milliseconds) => format!("{milliseconds} ms"),
        (0, seconds, milliseconds) => format!("{seconds} s {milliseconds} ms"),
        (minutes, seconds, _) => format!("{minutes} m {seconds} s"),
    };
    let bytes = if length == 1 { "byte" } else { "bytes" };
    let short = [("GB", 1_000_000_000), ("MB", 1_000_000), ("kB", 1000)]
        .into_iter()
        .find(|(_, size)| length >= *size)
        .map_or_else(
            || format!("{length} B"),
            |(unit, size)| {
                let amount = format!("{:.2}", length as f64 / size as f64);
                let amount = amount.trim_end_matches('0').trim_end_matches('.');
                format!("{amount} {unit}")
            },
        );
    format!(
        "Response code: {}{reason}; Time: {milliseconds}ms ({spelled}); Content length: {length} {bytes} ({short})",
        status.as_u16()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_keeps_its_numbers_and_texts() {
        assert_eq!(
            BodyKind::Json
                .formatted(r#"{"b":1.50,"a":[ ],"c":["x, {y}\"",12345678901234567890]}"#)
                .as_deref(),
            Some(
                "{\n  \"b\": 1.50,\n  \"a\": [],\n  \"c\": [\n    \"x, {y}\\\"\",\n    12345678901234567890\n  ]\n}"
            )
        );
        assert_eq!(BodyKind::Json.formatted("{no"), None);
        let deep = "[".repeat(100_000) + &"]".repeat(100_000);
        assert_eq!(BodyKind::Json.formatted(&deep), None);
    }

    #[test]
    fn markup_gets_lines_and_keeps_its_text() {
        assert_eq!(
            BodyKind::Xml
                .formatted("<?xml version='1.0'?><a x='>'><b> text </b><c/><d></d><e><f>1</f></e><!-- n --></a>")
                .as_deref(),
            Some(
                "<?xml version='1.0'?>\n<a x='>'>\n  <b> text </b>\n  <c/>\n  <d></d>\n  <e>\n    <f>1</f>\n  </e>\n  <!-- n -->\n</a>"
            )
        );
        assert_eq!(
            BodyKind::Html
                .formatted(
                    "<!DOCTYPE html><html><head><meta charset=utf-8><script>if (a<b) { c() }</script></head><body><p>One <b>two</b> three</p><br><pre> x\n  y</pre></body></html>"
                )
                .as_deref(),
            Some(
                "<!DOCTYPE html>\n<html>\n  <head>\n    <meta charset=utf-8>\n    <script>if (a<b) { c() }</script>\n  </head>\n  <body>\n    <p>One <b>two</b> three</p>\n    <br>\n    <pre> x\n  y</pre>\n  </body>\n</html>"
            )
        );
        for broken in ["text", "<a", "<!-- open", ""] {
            assert_eq!(BodyKind::Xml.formatted(broken), None, "{broken}");
        }
    }

    #[test]
    fn a_body_is_recognized() {
        let kind = |mime_type: &str, start: &[u8]| BodyKind::of(Some(mime_type), start);
        assert_eq!(kind("application/problem+json", b""), BodyKind::Json);
        assert_eq!(kind("image/png", b""), BodyKind::Image(ImageFormat::Png));
        assert_eq!(kind("application/zip", b"PK\x03\x04\0\0"), BodyKind::Binary);
        assert_eq!(kind("text/plain", b"  [1]"), BodyKind::Json);
        assert_eq!(kind("text/csv", "ä;b".as_bytes()), BodyKind::Text(None));
        assert_eq!(
            BodyKind::of(None, "ü".as_bytes().split_at(1).0),
            BodyKind::Text(None)
        );
    }

    #[test]
    fn the_status_line_reads_like_that_of_jetbrains() {
        assert_eq!(
            status_line(StatusCode::OK, Duration::from_millis(1052), 1240),
            "Response code: 200 (OK); Time: 1052ms (1 s 52 ms); Content length: 1240 bytes (1.24 kB)"
        );
        assert_eq!(
            status_line(StatusCode::NOT_FOUND, Duration::from_millis(7), 1),
            "Response code: 404 (Not Found); Time: 7ms (7 ms); Content length: 1 byte (1 B)"
        );
        assert_eq!(
            status_line(StatusCode::OK, Duration::from_secs(62), 2000),
            "Response code: 200 (OK); Time: 62000ms (1 m 2 s); Content length: 2000 bytes (2 kB)"
        );
    }

    #[test]
    fn long_lines_are_broken_for_the_view() {
        assert_eq!(break_long_lines("short\nlines"), None);
        let text = "ä".repeat(MAXIMUM_LINE);
        let broken = break_long_lines(&text).unwrap();
        assert_eq!(broken.lines().count(), 2);
        assert_eq!(broken.replace('\n', ""), text);
    }
}
