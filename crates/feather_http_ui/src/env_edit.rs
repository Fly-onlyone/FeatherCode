//! Adds a variable or a sign-in configuration to an environment file without touching what is in
//! it already, comments included.

use std::ops::Range;

/// What to type into the file: edits in the order of the text, and where the name of the new
/// member is once they are made.
#[derive(Debug, PartialEq, Eq)]
pub struct Insertion {
    pub edits: Vec<(Range<usize>, String)>,
    pub name: Range<usize>,
}

struct ObjectPlace {
    /// The closing brace.
    brace: usize,
    /// Behind the last token in the object, so that a comma does not end up in a comment.
    last_end: usize,
    names: Vec<String>,
}

struct Frame {
    is_object: bool,
    key: Option<String>,
    names: Vec<String>,
}

/// The object that is reached through these names, from the outermost object on.
fn find_object(text: &str, path: &[&str]) -> Option<ObjectPlace> {
    let bytes = text.as_bytes();
    let mut frames: Vec<Frame> = Vec::new();
    let mut last_string: Option<String> = None;
    let mut last_end = 0;
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let start = index;
        match byte {
            b'"' => {
                index += 1;
                while let Some(&byte) = bytes.get(index)
                    && byte != b'"'
                {
                    index += if byte == b'\\' { 2 } else { 1 };
                }
                let end = (index + 1).min(bytes.len());
                last_string = Some(serde_json::from_str(text.get(start..end)?).ok()?);
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while bytes.get(index).is_some_and(|byte| *byte != b'\n') {
                    index += 1;
                }
                continue;
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2 + text.get(index + 2..)?.find("*/")? + 2;
                continue;
            }
            b':' => {
                if let Some(name) = last_string.take()
                    && let Some(frame) = frames.last_mut()
                {
                    frame.names.push(name.clone());
                    frame.key = Some(name);
                }
            }
            b'{' | b'[' => frames.push(Frame {
                is_object: byte == b'{',
                key: None,
                names: Vec::new(),
            }),
            b'}' | b']' => {
                let frame = frames.pop()?;
                let is_wanted = frame.is_object
                    && byte == b'}'
                    && frames.len() == path.len()
                    && frames
                        .iter()
                        .zip(path)
                        .all(|(outer, name)| outer.key.as_deref() == Some(*name));
                if is_wanted {
                    return Some(ObjectPlace {
                        brace: start,
                        last_end,
                        names: frame.names,
                    });
                }
            }
            byte if byte.is_ascii_whitespace() => {
                index += 1;
                continue;
            }
            _ => {}
        }
        index += 1;
        last_end = index.min(bytes.len());
    }
    None
}

/// `"name": value` inside the objects that are missing, indented for a line at `indent`.
fn member(missing: &[&str], name: &str, value: &str, indent: &str) -> String {
    match missing.split_first() {
        Some((outer, rest)) => {
            let inner = format!("{indent}  ");
            format!(
                "{}: {{\n{inner}{}\n{indent}}}",
                serde_json::Value::from(*outer),
                member(rest, name, value, &inner)
            )
        }
        None => format!(
            "{}: {}",
            serde_json::Value::from(name),
            value.replace('\n', &format!("\n{indent}"))
        ),
    }
}

/// Where a new member of the object at `path` goes. A name that is taken gets a number. `None`
/// when the file has another shape than that of an environment file.
pub fn insertion(text: &str, path: &[&str], name: &str, value: &str) -> Option<Insertion> {
    let (depth, place) = (0..=path.len())
        .rev()
        .find_map(|depth| Some((depth, find_object(text, path.get(..depth)?)?)))?;
    let missing = path.get(depth..)?;
    // The name is there with a value that is no object, and a second one would hide it.
    if let Some(next) = missing.first()
        && place.names.iter().any(|known| known == next)
    {
        return None;
    }
    let mut unique = name.to_string();
    let mut number = 1;
    while missing.is_empty() && place.names.contains(&unique) {
        number += 1;
        unique = format!("{name}{number}");
    }

    let before_brace = text.get(..place.brace)?;
    let indent: String = before_brace
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .take_while(|character| matches!(character, ' ' | '\t'))
        .collect();
    let child = format!("{indent}  ");
    let line_end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut block =
        format!("\n{child}{}", member(missing, &unique, value, &child)).replace('\n', line_end);

    let start = before_brace.trim_end().len().max(place.last_end);
    let needs_comma = !matches!(
        text.get(..place.last_end)?.chars().next_back(),
        Some('{' | ',')
    );
    if !text.get(start..place.brace)?.contains('\n') {
        block.push_str(line_end);
        block.push_str(&indent);
    }
    let name_in_block = block.rfind(&format!("{}:", serde_json::Value::from(unique.as_str())))? + 1;
    let mut edits = Vec::new();
    let mut offset = start;
    if needs_comma {
        if start == place.last_end {
            block.insert(0, ',');
            offset += 1;
        } else {
            edits.push((place.last_end..place.last_end, ",".to_string()));
            offset += 1;
        }
    }
    let name_start = offset + name_in_block;
    edits.push((start..start, block));
    Some(Insertion {
        edits,
        name: name_start..name_start + unique.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(text: &str, path: &[&str], name: &str, value: &str) -> (String, String) {
        let insertion = insertion(text, path, name, value).unwrap();
        let mut result = text.to_string();
        for (range, new) in insertion.edits.iter().rev() {
            result.replace_range(range.clone(), new);
        }
        let name = result[insertion.name].to_string();
        (result, name)
    }

    #[test]
    fn a_variable_goes_behind_the_others_and_keeps_the_comments() {
        let text = "{\n  \"dev\": {\n    \"host\": \"a\" // here\n  }\n}\n";
        assert_eq!(
            applied(text, &["dev"], "variable", "\"\""),
            (
                "{\n  \"dev\": {\n    \"host\": \"a\", // here\n    \"variable\": \"\"\n  }\n}\n"
                    .to_string(),
                "variable".to_string()
            )
        );
        let (result, name) = applied("{\"dev\": {\"variable\": 1}}", &["dev"], "variable", "2");
        assert_eq!(
            result,
            "{\"dev\": {\"variable\": 1,\n  \"variable2\": 2\n}}"
        );
        assert_eq!(name, "variable2");
    }

    #[test]
    fn what_is_missing_is_made_around_it() {
        assert_eq!(
            applied("{\n}\n", &["dev"], "variable", "\"\"").0,
            "{\n  \"dev\": {\n    \"variable\": \"\"\n  }\n}\n"
        );
        let text = "{\r\n  \"dev\": {\r\n    \"a\": 1,\r\n  }\r\n}\r\n";
        let (result, name) = applied(text, &["dev", "Security", "Auth"], "my-auth", "{}");
        assert_eq!(name, "my-auth");
        assert_eq!(
            result,
            "{\r\n  \"dev\": {\r\n    \"a\": 1,\r\n    \"Security\": {\r\n      \"Auth\": {\r\n        \"my-auth\": {}\r\n      }\r\n    }\r\n  }\r\n}\r\n"
        );
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert!(parsed["dev"]["Security"]["Auth"]["my-auth"].is_object());
    }

    #[test]
    fn a_file_of_another_shape_is_left_alone() {
        assert_eq!(insertion("", &["dev"], "a", "1"), None);
        assert_eq!(insertion("[1]", &["dev"], "a", "1"), None);
        assert_eq!(insertion("{\"dev\": \"text\"}", &["dev"], "a", "1"), None);
        assert_eq!(insertion("{\"dev\": {", &["dev"], "a", "1"), None);
    }
}
