//! Writes review comments as one message for an agent.

use std::fmt::Write as _;

use editor::{ReviewComment, ReviewLocation};

/// The message, or `None` without comments.
pub fn review_message(comments: &[ReviewComment]) -> Option<String> {
    if comments.is_empty() {
        return None;
    }
    let mut comments = comments.iter().collect::<Vec<_>>();
    comments.sort_by_key(|comment| (comment.location.path.clone(), comment.location.first_line));

    let mut message = String::from(
        "I reviewed your changes. Each comment below names the file and quotes the lines it is \
         about. In the quotes, + marks new lines and - marks deleted ones. Please work through \
         all comments.\n",
    );
    for comment in comments {
        let quote = comment.location.quote.trim_end_matches('\n');
        let fence = fence_for(quote);
        // Writing to a string does not fail.
        write!(message, "\n{}\n", describe(&comment.location)).ok();
        if !quote.is_empty() {
            write!(message, "{fence}diff\n{quote}\n{fence}\n").ok();
        }
        write!(message, "{}\n", comment.text.trim()).ok();
    }
    Some(message)
}

fn describe(location: &ReviewLocation) -> String {
    let path = if location.path.is_empty() {
        "Unnamed file"
    } else {
        &location.path
    };
    if location.first_line == 0 {
        return format!("{path}:");
    }
    let lines = if location.first_line == location.last_line {
        format!("line {}", location.first_line)
    } else {
        format!("lines {}-{}", location.first_line, location.last_line)
    };
    if location.is_deleted {
        format!("{path}, deleted {lines} of the old version:")
    } else {
        format!("{path}, {lines}:")
    }
}

/// A fence that the quoted lines cannot close.
fn fence_for(quote: &str) -> String {
    let longest = quote
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    "`".repeat(longest.max(2) + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(
        path: &str,
        lines: (u32, u32),
        is_deleted: bool,
        quote: &str,
        text: &str,
    ) -> ReviewComment {
        ReviewComment {
            location: ReviewLocation {
                path: path.into(),
                first_line: lines.0,
                last_line: lines.1,
                is_deleted,
                quote: quote.into(),
            },
            text: text.into(),
            is_sent: false,
        }
    }

    #[test]
    fn test_message_has_file_lines_quote_and_comment() {
        let message = review_message(&[
            comment(
                "src/main.rs",
                (7, 8),
                false,
                "+let a = 1;\n+let b = 2;\n",
                "Use one name.",
            ),
            comment(
                "src/main.rs",
                (3, 3),
                true,
                "-check();\n",
                "Why is this gone?",
            ),
            comment("README.md", (1, 1), false, "+```rust\n", "Add a title."),
        ])
        .unwrap();
        let body = message.split_once("all comments.\n").unwrap().1;
        assert_eq!(
            body,
            "\nREADME.md, line 1:\n````diff\n+```rust\n````\nAdd a title.\n\
             \nsrc/main.rs, deleted line 3 of the old version:\n```diff\n-check();\n```\n\
             Why is this gone?\n\
             \nsrc/main.rs, lines 7-8:\n```diff\n+let a = 1;\n+let b = 2;\n```\nUse one name.\n"
        );
    }

    #[test]
    fn test_no_comments_make_no_message() {
        assert_eq!(review_message(&[]), None);
    }
}
