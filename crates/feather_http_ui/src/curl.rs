//! cURL commands in a request file and on the clipboard.

use feather_http::HttpFile;
use std::ops::Range;

/// Whether the text starts like a cURL command.
pub fn is_command(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let program = words.next().unwrap_or_default();
    (program.eq_ignore_ascii_case("curl") || program.eq_ignore_ascii_case("curl.exe"))
        && words.next().is_some()
}

/// The first cURL command that stands where a request belongs.
pub fn find_command(text: &str, parsed: &HttpFile) -> Option<Range<usize>> {
    let request = parsed.requests.iter().find(|request| {
        let line = text.get(request.request_line.clone()).unwrap_or_default();
        request.method.is_none() && is_command(line)
    })?;
    let line = text.get(request.request_line.start..)?;
    let start = request.request_line.start + (line.len() - line.trim_start().len());
    Some(start..end_of_command(text, start))
}

/// A command goes on behind a line that ends with `\`, `^` or a backtick, and inside quotes.
fn end_of_command(text: &str, start: usize) -> usize {
    let command = text.get(start..).unwrap_or_default();
    let mut quote = None;
    let mut previous = ' ';
    for (index, character) in command.char_indices() {
        match (quote, character) {
            (None, '\n') if !matches!(previous, '\\' | '^' | '`') => {
                return start + command[..index].trim_end().len();
            }
            (None, '"' | '\'') if previous != '\\' => quote = Some(character),
            (Some('\''), '\'') => quote = None,
            (Some('"'), '"') if previous != '\\' => quote = None,
            _ => {}
        }
        // Two backslashes in a row are one that escapes nothing.
        previous = if previous == '\\' && character == '\\' {
            ' '
        } else if character == '\r' {
            previous
        } else {
            character
        };
    }
    start + command.trim_end().len()
}

/// The place for a new request behind an offset, and the separator that it needs.
pub fn insertion(text: &str, parsed: &HttpFile, offset: usize) -> (usize, String) {
    let next_separator = parsed
        .requests
        .iter()
        .filter_map(|request| request.separator.clone())
        .map(|separator| separator.start)
        .find(|start| *start > offset);
    let place = next_separator.unwrap_or(text.len());
    let before = text.get(..place).unwrap_or_default();
    let mut separator = String::new();
    if !before.trim().is_empty() {
        if !before.ends_with('\n') {
            separator.push('\n');
        }
        if !before.ends_with("\n\n") {
            separator.push('\n');
        }
        separator.push_str("###\n");
    }
    (place, separator)
}

#[cfg(test)]
mod tests {
    use super::*;
    use feather_http::parse;

    #[test]
    fn a_command_is_found_with_all_its_lines() {
        let command = "curl -X POST 'https://example.test/a' \\\n  -H \"A: \\\"b\\\"\" \\\n  -d '{\n  \"a\": 1\n}'";
        let text = format!("### one\nGET example.test\n\n### two\n{command}\n\n### three\nGET x\n");
        let range = find_command(&text, &parse(&text)).unwrap();
        assert_eq!(&text[range], command);
        for text in ["GET curl.example.test\n", "curl\n", "# curl example.test\n"] {
            assert_eq!(find_command(text, &parse(text)), None, "{text}");
        }
    }

    #[test]
    fn a_new_request_goes_behind_the_current_one() {
        let text = "GET a\n\n### b\nGET b";
        let place = |offset| insertion(text, &parse(text), offset);
        assert_eq!(place(2), (7, "###\n".to_string()));
        assert_eq!(place(15), (text.len(), "\n\n###\n".to_string()));
        assert_eq!(insertion("\n", &parse("\n"), 0), (1, String::new()));
    }
}
