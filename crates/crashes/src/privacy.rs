//! Feather: takes the name of the person using the computer out of a crash report.

use std::path::Path;

use anyhow::{Context as _, Result};

/// A panic message can hold a path, and the home directory names the person using the
/// computer. Debug formatting doubles the backslashes, so that spelling is covered too.
pub fn hide_home_directory(message: &str, home_directory: &Path) -> String {
    let home_directory = home_directory.to_string_lossy();
    if home_directory.is_empty() {
        return message.to_owned();
    }
    [
        home_directory.replace('\\', "\\\\"),
        home_directory.replace('\\', "/"),
        home_directory.into_owned(),
    ]
    .iter()
    .fold(message.to_owned(), |message, spelling| {
        replace_ignoring_ascii_case(&message, spelling, "~")
    })
}

/// A minidump lists the paths of the loaded modules, and Feather is installed below the
/// home directory, so every report would name the account. The name is overwritten in place,
/// because the dump refers to its parts by offset.
pub fn hide_account_name(minidump: Vec<u8>, home_directory: &Path) -> Result<Vec<u8>> {
    let (Some(parent), Some(name)) = (
        home_directory.parent().and_then(Path::to_str),
        home_directory.file_name().and_then(std::ffi::OsStr::to_str),
    ) else {
        anyhow::bail!("not sending a minidump, the account name in it cannot be hidden");
    };
    let mut contents = if minidump.starts_with(b"MDMP") {
        minidump
    } else {
        zstd::stream::decode_all(minidump.as_slice()).context("failed to unpack the minidump")?
    };

    let parent = parent.trim_end_matches(['\\', '/']);
    for separator in ["\\", "\\\\", "/"] {
        let prefix = format!("{parent}\\").replace('\\', separator);
        let wide = |text: &str| {
            text.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        overwrite_after_prefix(&mut contents, prefix.as_bytes(), name.as_bytes(), b"_");
        overwrite_after_prefix(&mut contents, &wide(&prefix), &wide(name), b"_\0");
    }
    zstd::stream::encode_all(contents.as_slice(), 0).context("failed to pack the minidump")
}

fn overwrite_after_prefix(contents: &mut [u8], prefix: &[u8], name: &[u8], filler: &[u8]) {
    let pattern = [prefix, name].concat();
    let mut start = 0;
    while let Some(candidate) = contents.get_mut(start..start + pattern.len()) {
        if !candidate.eq_ignore_ascii_case(&pattern) {
            start += 1;
            continue;
        }
        for (byte, replacement) in candidate
            .iter_mut()
            .skip(prefix.len())
            .zip(filler.iter().cycle())
        {
            *byte = *replacement;
        }
        start += pattern.len();
    }
}

fn replace_ignoring_ascii_case(text: &str, pattern: &str, replacement: &str) -> String {
    // Lowercasing ASCII only keeps every byte offset valid in the original text.
    let lowercase_text = text.to_ascii_lowercase();
    let mut result = String::with_capacity(text.len());
    let mut copied_until = 0;
    for (start, matched) in lowercase_text.match_indices(&pattern.to_ascii_lowercase()) {
        result.push_str(&text[copied_until..start]);
        result.push_str(replacement);
        copied_until = start + matched.len();
    }
    result.push_str(&text[copied_until..]);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hide_home_directory() {
        let home_directory = Path::new(r"C:\Users\Someone");
        for (message, expected) in [
            (
                r"cannot open C:\Users\Someone\code\main.rs",
                r"cannot open ~\code\main.rs",
            ),
            (
                r#"cannot open "c:\\users\\someone\\code""#,
                r#"cannot open "~\\code""#,
            ),
            ("C:/Users/Someone/a and C:/Users/Someone/b", "~/a and ~/b"),
            ("index out of bounds: é", "index out of bounds: é"),
        ] {
            assert_eq!(hide_home_directory(message, home_directory), expected);
        }
    }
    #[test]
    fn test_hide_account_name_in_minidump() -> Result<()> {
        let home_directory = Path::new(r"C:\Users\Someone");
        let wide = |text: &str| {
            text.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        let dump = |module: &str, text: &str| {
            [
                b"MDMP".as_slice(),
                &wide(module),
                &[0xff, 0x00, 0x13],
                text.as_bytes(),
            ]
            .concat()
        };
        let original = dump(
            r"C:\Users\Someone\AppData\feathercode.exe",
            r#"c:/users/someone/a "C:\\Users\\Someone\\b" Someone else"#,
        );
        let expected = dump(
            r"C:\Users\_______\AppData\feathercode.exe",
            r#"c:/users/_______/a "C:\\Users\\_______\\b" Someone else"#,
        );

        let packed = zstd::stream::encode_all(original.as_slice(), 0)?;
        for minidump in [original, packed] {
            let hidden = hide_account_name(minidump, home_directory)?;
            assert_eq!(zstd::stream::decode_all(hidden.as_slice())?, expected);
        }

        assert!(hide_account_name(b"neither a dump nor packed".to_vec(), home_directory).is_err());
        Ok(())
    }
}
