//! Text with one row on each line and separators between the values, as a CSV file and the
//! clipboard of a spreadsheet hold it.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub text: String,
    /// Tells an empty text apart from no value.
    pub is_quoted: bool,
}

pub fn parse_delimited(text: &str, separator: char) -> Vec<Vec<Field>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut rest = text;
    loop {
        if rest.is_empty() && row.is_empty() {
            break;
        }
        let (field, length) = quoted_field(rest, separator).unwrap_or_else(|| {
            let end = rest
                .find(|character| character == separator || character == '\n')
                .unwrap_or(rest.len());
            let mut value = rest.get(..end).unwrap_or("");
            if rest.get(end..).is_some_and(|after| after.starts_with('\n')) || end == rest.len() {
                value = value.strip_suffix('\r').unwrap_or(value);
            }
            (
                Field {
                    text: value.to_string(),
                    is_quoted: false,
                },
                end,
            )
        });
        row.push(field);
        rest = rest.get(length..).unwrap_or("");
        if let Some(after) = rest.strip_prefix(separator) {
            rest = after;
            // A separator at the very end leaves one empty value behind it.
            if rest.is_empty() {
                row.push(Field {
                    text: String::new(),
                    is_quoted: false,
                });
                rows.push(std::mem::take(&mut row));
            }
            continue;
        }
        rest = rest.strip_prefix('\r').unwrap_or(rest);
        rest = rest.strip_prefix('\n').unwrap_or(rest);
        rows.push(std::mem::take(&mut row));
    }
    rows
}

/// A field in quotes and its length in the text. `None` when it is no such field, and then the
/// quote is a character like any other.
fn quoted_field(text: &str, separator: char) -> Option<(Field, usize)> {
    let mut rest = text.strip_prefix('"')?;
    let mut value = String::new();
    loop {
        let quote = rest.find('"')?;
        value.push_str(rest.get(..quote)?);
        rest = rest.get(quote + 1..)?;
        match rest.strip_prefix('"') {
            Some(after) => {
                value.push('"');
                rest = after;
            }
            None => break,
        }
    }
    let ends = rest.is_empty()
        || rest.starts_with(separator)
        || rest.starts_with('\n')
        || rest.starts_with("\r\n");
    ends.then(|| {
        (
            Field {
                text: value,
                is_quoted: true,
            },
            text.len() - rest.len(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(text: &str, separator: char) -> Vec<Vec<String>> {
        parse_delimited(text, separator)
            .into_iter()
            .map(|row| row.into_iter().map(|field| field.text).collect())
            .collect()
    }

    #[test]
    fn quotes_line_ends_and_empty_values() {
        assert_eq!(
            texts("a,\"b,\"\"c\"\"\r\nd\",\r\ne,,f\n", ','),
            [vec!["a", "b,\"c\"\r\nd", ""], vec!["e", "", "f"]]
        );
        assert_eq!(texts("\u{feff}a;b", ';'), [vec!["a", "b"]]);
        assert_eq!(
            texts("\"hello\" world\tx", '\t'),
            [vec!["\"hello\" world", "x"]]
        );
        assert_eq!(texts("a,", ','), [vec!["a", ""]]);
        assert!(texts("", ',').is_empty());
        let row = &parse_delimited("\"\",", ',')[0];
        assert!(row[0].is_quoted && !row[1].is_quoted);
    }
}
