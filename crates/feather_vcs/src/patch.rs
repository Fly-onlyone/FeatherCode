//! The patch format of a JetBrains shelf: a unified diff with Git's file headers and with lines of
//! "IDEA additional info". The text is always UTF-8 with `\n`, whatever the files use.

use crate::file_text::{
    FileText, Line, encoding_named, split_lines, uses_windows_line_breaks, with_unix_line_breaks,
};
use anyhow::{Context as _, Result, bail, ensure};
use encoding_rs::{UTF_8, UTF_16BE, UTF_16LE};
use imara_diff::{Algorithm, Diff, InternedInput};
use std::{fmt::Write as _, ops::Range};

const CONTEXT_LINES: usize = 3;
const ADDITIONAL_INFO: &str = "IDEA additional info:";
const SUBSYSTEM: &str = "Subsystem: ";
const ADDITIONAL_LINE: &str = "<+>";
const CHARSET_SUBSYSTEM: &str = "com.intellij.openapi.diff.impl.patch.CharsetEP";
/// JetBrains skips a subsystem it does not know.
const FORM_SUBSYSTEM: &str = "feathercode.FileForm";
const WINDOWS_LINE_BREAKS: &str = "CRLF";
const UNIX_LINE_BREAKS: &str = "LF";
const BYTE_ORDER_MARK: &str = "BOM";
const HEADER_SEPARATOR: &str =
    "===================================================================";
const NO_NEWLINE: &str = "\\ No newline at end of file";
const NOTHING: &str = "/dev/null";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchKind {
    Added,
    Deleted,
    Modified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePatch {
    /// Paths from the project folder, with forward slashes. Both are set for every kind.
    pub before: String,
    pub after: String,
    pub kind: PatchKind,
    pub is_executable: bool,
    pub charset: Option<String>,
    /// How a new file looks, which only Feather writes. Other files keep their form.
    pub form: Option<FileForm>,
    pub hunks: Vec<PatchHunk>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileForm {
    pub windows_line_breaks: bool,
    pub has_bom: bool,
}

/// Line numbers start at zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchHunk {
    pub old_start: usize,
    pub new_start: usize,
    pub lines: Vec<PatchLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchLine {
    pub kind: PatchLineKind,
    pub text: String,
    /// False for the last line of a file without a line break at its end.
    pub has_break: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchLineKind {
    Context,
    Added,
    Removed,
}

/// A hunk that has no place in the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedHunk {
    /// The first changed line, counted from one.
    pub line: usize,
    pub text: String,
}

impl PatchHunk {
    fn count(&self, without: PatchLineKind) -> usize {
        self.lines
            .iter()
            .filter(|line| line.kind != without)
            .count()
    }

    fn old_lines(&self) -> Vec<&PatchLine> {
        self.lines
            .iter()
            .filter(|line| line.kind != PatchLineKind::Added)
            .collect()
    }

    fn new_lines(&self) -> Vec<&PatchLine> {
        self.lines
            .iter()
            .filter(|line| line.kind != PatchLineKind::Removed)
            .collect()
    }

    pub fn failure(&self) -> FailedHunk {
        let before = self
            .lines
            .iter()
            .take_while(|line| line.kind == PatchLineKind::Context)
            .count();
        FailedHunk {
            line: self.old_start + before + 1,
            text: self
                .lines
                .get(before)
                .map(|line| line.text.trim().to_string())
                .unwrap_or_default(),
        }
    }
}

impl FilePatch {
    /// Compares two texts. The texts must not hold a carriage return of its own, which the format
    /// cannot tell from a line break.
    pub fn between(before: &str, after: &str, old: Option<&str>, new: Option<&str>) -> Self {
        let kind = match (old, new) {
            (None, _) => PatchKind::Added,
            (_, None) => PatchKind::Deleted,
            _ => PatchKind::Modified,
        };
        Self {
            before: before.to_string(),
            after: after.to_string(),
            kind,
            is_executable: false,
            charset: None,
            form: None,
            hunks: hunks_between(
                &with_unix_line_breaks(old.unwrap_or_default()),
                &with_unix_line_breaks(new.unwrap_or_default()),
            ),
        }
    }

    pub fn is_rename(&self) -> bool {
        self.before != self.after
    }

    /// The file after the patch, `None` when the patch deletes it. `current` is the file as it is
    /// now, at the path the patch starts from. A hunk that is already in the file counts as applied.
    pub fn apply(&self, current: Option<&[u8]>) -> Result<Option<Vec<u8>>, Vec<FailedHunk>> {
        let failures = |text: &str| {
            Err(vec![FailedHunk {
                line: 0,
                text: text.to_string(),
            }])
        };
        match (self.kind, current) {
            (PatchKind::Added, current) => {
                let content = match self.new_file() {
                    Ok(content) => content,
                    Err(error) => return failures(&format!("{error:#}")),
                };
                match current {
                    Some(current) if current != content => failures("The file already exists."),
                    _ => Ok(Some(content)),
                }
            }
            (PatchKind::Deleted, None) => Ok(None),
            (PatchKind::Deleted, Some(current)) => {
                let Some(text) = FileText::decode(current, self.charset.as_deref()) else {
                    return failures("The file is not text.");
                };
                let text = with_unix_line_breaks(&text.text);
                if text == self.text_of(PatchLineKind::Added) {
                    Ok(None)
                } else {
                    failures("The file has other content than the shelf deletes.")
                }
            }
            (PatchKind::Modified, None) => failures("The file does not exist."),
            (PatchKind::Modified, Some(current)) => {
                if self.hunks.is_empty() {
                    return Ok(Some(current.to_vec()));
                }
                let Some(file) = FileText::decode(current, self.charset.as_deref()) else {
                    return failures("The file is not text.");
                };
                let text = apply_hunks(&file.text, &self.hunks)?;
                match file.with_text(text).encode() {
                    Ok(content) => Ok(Some(content)),
                    Err(error) => failures(&format!("{error:#}")),
                }
            }
        }
    }

    fn new_file(&self) -> Result<Vec<u8>> {
        let encoding = match &self.charset {
            Some(charset) => encoding_named(charset)?,
            None => UTF_8,
        };
        // JetBrains always starts a UTF-16 file with a byte order mark.
        let form = self.form.unwrap_or(FileForm {
            windows_line_breaks: false,
            has_bom: encoding == UTF_16LE || encoding == UTF_16BE,
        });
        let text = self.text_of(PatchLineKind::Removed);
        FileText {
            text: if form.windows_line_breaks {
                text.replace('\n', "\r\n")
            } else {
                text
            },
            encoding,
            has_bom: form.has_bom,
        }
        .encode()
    }

    fn text_of(&self, without: PatchLineKind) -> String {
        let mut text = String::new();
        for line in self.hunks.iter().flat_map(|hunk| &hunk.lines) {
            if line.kind != without {
                text.push_str(&line.text);
                if line.has_break {
                    text.push('\n');
                }
            }
        }
        text
    }
}

/// The lines that differ, as ranges of line numbers in both texts.
pub fn changed_ranges(old: &str, new: &str) -> Vec<(Range<usize>, Range<usize>)> {
    let input = InternedInput::new(old, new);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    diff.hunks()
        .map(|hunk| {
            (
                hunk.before.start as usize..hunk.before.end as usize,
                hunk.after.start as usize..hunk.after.end as usize,
            )
        })
        .collect()
}

fn hunks_between(old: &str, new: &str) -> Vec<PatchHunk> {
    let old_lines = split_lines(old);
    let new_lines = split_lines(new);
    let mut groups: Vec<Vec<(Range<usize>, Range<usize>)>> = Vec::new();
    for change in changed_ranges(old, new) {
        match groups.last_mut() {
            Some(group)
                if group
                    .last()
                    .is_some_and(|last| change.0.start - last.0.end <= 2 * CONTEXT_LINES) =>
            {
                group.push(change);
            }
            _ => groups.push(vec![change]),
        }
    }
    groups
        .into_iter()
        .filter_map(|group| {
            let (first_old, first_new) = group.first()?;
            let context = first_old.start.min(CONTEXT_LINES);
            let old_start = first_old.start - context;
            let new_start = first_new.start - context;
            let mut lines = Vec::new();
            let mut position = old_start;
            for (old_range, new_range) in group {
                push_lines(
                    &mut lines,
                    PatchLineKind::Context,
                    &old_lines,
                    position..old_range.start,
                );
                position = old_range.end;
                push_lines(&mut lines, PatchLineKind::Removed, &old_lines, old_range);
                push_lines(&mut lines, PatchLineKind::Added, &new_lines, new_range);
            }
            let end = (position + CONTEXT_LINES).min(old_lines.len());
            push_lines(
                &mut lines,
                PatchLineKind::Context,
                &old_lines,
                position..end,
            );
            Some(PatchHunk {
                old_start,
                new_start,
                lines,
            })
        })
        .collect()
}

fn push_lines(
    target: &mut Vec<PatchLine>,
    kind: PatchLineKind,
    lines: &[Line],
    range: Range<usize>,
) {
    target.extend(
        lines
            .get(range)
            .unwrap_or_default()
            .iter()
            .map(|line| PatchLine {
                kind,
                text: line.text.to_string(),
                has_break: !line.ending.is_empty(),
            }),
    );
}

/// Puts every hunk where its lines are, closest to where they were. Gives all hunks that have no
/// place, and never a part of the result.
fn apply_hunks(text: &str, hunks: &[PatchHunk]) -> Result<String, Vec<FailedHunk>> {
    let lines = split_lines(text);
    let ending = if uses_windows_line_breaks(text) {
        "\r\n"
    } else {
        "\n"
    };
    let mut result = String::with_capacity(text.len());
    let mut failed = Vec::new();
    let mut position = 0;
    let mut offset = 0isize;
    for hunk in hunks {
        let old_lines = hunk.old_lines();
        let expected = hunk.old_start.saturating_add_signed(offset);
        if let Some(start) = find_lines(&lines, hunk, &old_lines, position, expected) {
            offset = start as isize - hunk.old_start as isize;
            copy_lines(&mut result, &lines, position..start);
            position = start;
            for line in &hunk.lines {
                match line.kind {
                    PatchLineKind::Context => {
                        copy_lines(&mut result, &lines, position..position + 1);
                        position += 1;
                    }
                    PatchLineKind::Removed => position += 1,
                    PatchLineKind::Added => {
                        result.push_str(&line.text);
                        if line.has_break {
                            result.push_str(ending);
                        }
                    }
                }
            }
        } else if let Some(start) = find_applied(&lines, hunk, position, expected) {
            let end = start + hunk.new_lines().len();
            copy_lines(&mut result, &lines, position..end);
            position = end;
            offset = end as isize - (hunk.old_start + old_lines.len()) as isize;
        } else {
            failed.push(hunk.failure());
        }
    }
    if !failed.is_empty() {
        return Err(failed);
    }
    copy_lines(&mut result, &lines, position..lines.len());
    Ok(result)
}

fn copy_lines(result: &mut String, lines: &[Line], range: Range<usize>) {
    for line in lines.get(range).unwrap_or_default() {
        result.push_str(line.text);
        result.push_str(line.ending);
    }
}

fn find_applied(
    lines: &[Line],
    hunk: &PatchHunk,
    minimum: usize,
    expected: usize,
) -> Option<usize> {
    let has_addition = hunk
        .lines
        .iter()
        .any(|line| line.kind == PatchLineKind::Added && !line.text.trim().is_empty());
    let new_lines = hunk.new_lines();
    // Without a line of its own, the context alone proves little anywhere else.
    find_lines(lines, hunk, &new_lines, minimum, expected)
        .filter(|&start| !new_lines.is_empty() && (has_addition || start == expected))
}

fn find_lines(
    lines: &[Line],
    hunk: &PatchHunk,
    searched: &[&PatchLine],
    minimum: usize,
    expected: usize,
) -> Option<usize> {
    if searched.is_empty() {
        // Nothing says where the new lines belong, except in an empty file.
        return (lines.is_empty() && minimum == 0).then_some(0);
    }
    let last = lines.len().checked_sub(searched.len())?;
    // Only the first and the last line of a file have no context on one side. Without this rule,
    // lines added at the end would be added a second time.
    let is_context =
        |line: Option<&PatchLine>| line.is_some_and(|line| line.kind == PatchLineKind::Context);
    let at_start = !is_context(hunk.lines.first());
    let at_end = !is_context(hunk.lines.last());
    let expected = expected.min(last);
    (0..=last).find_map(|distance| {
        let above = expected.checked_sub(distance);
        let below = expected.checked_add(distance);
        [above, below].into_iter().flatten().find(|&start| {
            start >= minimum
                && start <= last
                && (!at_start || start == 0)
                && (!at_end || start == last)
                && matches_at(lines, searched, start)
        })
    })
}

fn matches_at(lines: &[Line], searched: &[&PatchLine], start: usize) -> bool {
    lines
        .get(start..start + searched.len())
        .is_some_and(|lines| {
            lines.iter().zip(searched).all(|(line, searched)| {
                line.text == searched.text && line.ending.is_empty() != searched.has_break
            })
        })
}

pub fn write(patches: &[FilePatch]) -> String {
    let mut text = String::new();
    // JetBrains cannot read a patch with content after one without.
    let (with_content, without_content): (Vec<_>, Vec<_>) =
        patches.iter().partition(|patch| !patch.hunks.is_empty());
    for patch in with_content {
        write_line(&mut text, format_args!("Index: {}", patch.before));
        let form = patch.form.map(|form| {
            let mut words = vec![if form.windows_line_breaks {
                WINDOWS_LINE_BREAKS
            } else {
                UNIX_LINE_BREAKS
            }];
            if form.has_bom {
                words.push(BYTE_ORDER_MARK);
            }
            words.join(" ")
        });
        let additional_info: Vec<(&str, &str)> = [
            (CHARSET_SUBSYSTEM, patch.charset.as_deref()),
            (FORM_SUBSYSTEM, form.as_deref()),
        ]
        .into_iter()
        .filter_map(|(subsystem, value)| {
            let value = value.filter(|value| !value.is_empty())?;
            Some((subsystem, value))
        })
        .collect();
        if !additional_info.is_empty() {
            write_line(&mut text, format_args!("{ADDITIONAL_INFO}"));
            for (subsystem, value) in additional_info {
                write_line(&mut text, format_args!("{SUBSYSTEM}{subsystem}"));
                write_line(&mut text, format_args!("{ADDITIONAL_LINE}{value}"));
            }
        }
        write_line(&mut text, format_args!("{HEADER_SEPARATOR}"));
        write_git_header(&mut text, patch);
        // Without something behind a tab, JetBrains ends a name at its first space.
        if patch.kind == PatchKind::Added {
            write_line(&mut text, format_args!("--- {NOTHING}\t(revision HEAD)"));
        } else {
            write_line(
                &mut text,
                format_args!("--- a/{}\t(revision HEAD)", patch.before),
            );
        }
        if patch.kind == PatchKind::Deleted {
            write_line(&mut text, format_args!("+++ {NOTHING}\t(revision HEAD)"));
        } else {
            write_line(
                &mut text,
                format_args!("+++ b/{}\t(revision shelved)", patch.after),
            );
        }
        for hunk in &patch.hunks {
            write_hunk(&mut text, patch.kind, hunk);
        }
    }
    for patch in without_content {
        write_git_header(&mut text, patch);
    }
    text
}

/// A patch file without these patches. The others stay as they are written, because a JetBrains IDE
/// puts more into them than Feather reads.
pub fn without(text: &str, removed: &[FilePatch]) -> Result<String> {
    const FIRST_LINE: &str = "Index: ";
    const GIT_HEADER: &str = "diff --git ";

    let kept: Vec<FilePatch> = parse(text)?
        .into_iter()
        .filter(|patch| !removed.contains(patch))
        .collect();
    let mut parts: Vec<String> = Vec::new();
    for line in text.split_inclusive('\n') {
        let is_start = line.starts_with(FIRST_LINE)
            || line.starts_with(GIT_HEADER)
                && parts
                    .last()
                    .is_some_and(|part| part.lines().any(|line| line.starts_with(GIT_HEADER)));
        match parts.last_mut() {
            Some(part) if !is_start => part.push_str(line),
            _ => parts.push(line.to_string()),
        }
    }
    let is_kept = |part: &String| {
        parse(part).is_ok_and(|patches| !patches.iter().any(|patch| removed.contains(patch)))
    };
    let result: String = parts.into_iter().filter(is_kept).collect();
    if parse(&result).is_ok_and(|patches| patches == kept) {
        return Ok(result);
    }
    let result = write(&kept);
    ensure!(
        parse(&result)? == kept,
        "the other changes of the patch file cannot be written again"
    );
    Ok(result)
}

fn write_line(text: &mut String, line: std::fmt::Arguments) {
    // Writing to a string does not fail.
    text.write_fmt(line).ok();
    text.push('\n');
}

fn write_git_header(text: &mut String, patch: &FilePatch) {
    write_line(
        text,
        format_args!("diff --git a/{} b/{}", patch.before, patch.after),
    );
    let mode = if patch.is_executable {
        "100755"
    } else {
        "100644"
    };
    match patch.kind {
        PatchKind::Added => write_line(text, format_args!("new file mode {mode}")),
        PatchKind::Deleted => write_line(text, format_args!("deleted file mode {mode}")),
        PatchKind::Modified if patch.is_rename() => {
            write_line(text, format_args!("rename from {}", patch.before));
            write_line(text, format_args!("rename to {}", patch.after));
        }
        PatchKind::Modified => {}
    }
}

fn write_hunk(text: &mut String, kind: PatchKind, hunk: &PatchHunk) {
    let old_start = hunk.old_start + usize::from(kind != PatchKind::Added);
    let new_start = hunk.new_start + usize::from(kind != PatchKind::Deleted);
    write_line(
        text,
        format_args!(
            "@@ -{old_start},{} +{new_start},{} @@",
            hunk.count(PatchLineKind::Added),
            hunk.count(PatchLineKind::Removed)
        ),
    );
    for line in &hunk.lines {
        let sign = match line.kind {
            PatchLineKind::Context => ' ',
            PatchLineKind::Added => '+',
            PatchLineKind::Removed => '-',
        };
        write_line(text, format_args!("{sign}{}", line.text));
        if !line.has_break {
            write_line(text, format_args!("{NO_NEWLINE}"));
        }
    }
}

#[derive(Default)]
struct AdditionalInfo {
    charset: Option<String>,
    form: Option<FileForm>,
}

struct GitHeader {
    before: Option<String>,
    after: Option<String>,
    kind: Option<PatchKind>,
    is_executable: bool,
    is_rename: bool,
}

pub fn parse(text: &str) -> Result<Vec<FilePatch>> {
    let lines: Vec<&str> = text.lines().collect();
    let mut patches = Vec::new();
    let mut additional_info = AdditionalInfo::default();
    let mut position = 0;
    while let Some(line) = lines.get(position) {
        if line.contains(ADDITIONAL_INFO) {
            position += 1;
            additional_info = parse_additional_info(&lines, &mut position);
        } else if line.starts_with("diff --git ") || line.starts_with("--- ") {
            let start = position;
            let patch = parse_file(&lines, &mut position, std::mem::take(&mut additional_info))
                .with_context(|| format!("the patch cannot be read near line {}", start + 1))?;
            patches.push(patch);
        } else {
            position += 1;
        }
    }
    Ok(patches)
}

fn parse_additional_info(lines: &[&str], position: &mut usize) -> AdditionalInfo {
    let mut info = AdditionalInfo::default();
    while let Some((_, subsystem)) = lines
        .get(*position)
        .and_then(|line| line.split_once(SUBSYSTEM))
    {
        *position += 1;
        let mut value = Vec::new();
        while let Some(line) = lines
            .get(*position)
            .and_then(|line| line.strip_prefix(ADDITIONAL_LINE))
        {
            value.push(line);
            *position += 1;
        }
        let value = value.join("\n");
        match subsystem.trim() {
            CHARSET_SUBSYSTEM => info.charset = Some(value.trim().to_string()),
            FORM_SUBSYSTEM => {
                let words: Vec<&str> = value.split_whitespace().collect();
                info.form = Some(FileForm {
                    windows_line_breaks: words.contains(&WINDOWS_LINE_BREAKS),
                    has_bom: words.contains(&BYTE_ORDER_MARK),
                });
            }
            _ => {}
        }
    }
    info
}

fn parse_file(lines: &[&str], position: &mut usize, info: AdditionalInfo) -> Result<FilePatch> {
    let mut header = GitHeader {
        before: None,
        after: None,
        kind: None,
        is_executable: false,
        is_rename: false,
    };
    if lines
        .get(*position)
        .is_some_and(|line| line.starts_with("diff --git "))
    {
        parse_git_header(lines, position, &mut header)?;
    }

    let mut hunks = Vec::new();
    let mut is_added = false;
    let mut is_deleted = false;
    if let Some(name) = lines
        .get(*position)
        .and_then(|line| line.strip_prefix("--- "))
    {
        *position += 1;
        let after = lines
            .get(*position)
            .and_then(|line| line.strip_prefix("+++ "))
            .context("the second file name is missing")?;
        *position += 1;
        let before = file_name(name, "a/");
        let after = file_name(after, "b/");
        is_added = before.is_none();
        is_deleted = after.is_none();
        if !header.is_rename {
            header.before = before.or(header.before);
            header.after = after.or(header.after);
        }
        while let Some(hunk) = parse_hunk(lines, position)? {
            hunks.push(hunk);
        }
        // Old patches have no other sign of a new or a deleted file.
        if header.kind.is_none()
            && let [(hunk, old_is_nothing, new_is_nothing)] = hunks.as_slice()
        {
            is_added |= *old_is_nothing && hunk.count(PatchLineKind::Added) == 0;
            is_deleted |= *new_is_nothing && hunk.count(PatchLineKind::Removed) == 0;
        }
    }

    let kind = header.kind.unwrap_or(if is_added {
        PatchKind::Added
    } else if is_deleted {
        PatchKind::Deleted
    } else {
        PatchKind::Modified
    });
    let (before, after) = match (header.before, header.after) {
        (Some(before), Some(after)) => (before, after),
        (Some(name), None) | (None, Some(name)) => (name.clone(), name),
        (None, None) => bail!("the patch names no file"),
    };
    Ok(FilePatch {
        before,
        after,
        kind,
        is_executable: header.is_executable,
        charset: info.charset,
        form: info.form,
        hunks: hunks.into_iter().map(|(hunk, _, _)| hunk).collect(),
    })
}

fn parse_git_header(lines: &[&str], position: &mut usize, header: &mut GitHeader) -> Result<()> {
    let names = lines
        .get(*position)
        .and_then(|line| line.strip_prefix("diff --git "))
        .context("the file names are missing")?;
    *position += 1;
    if let Some((before, after)) = names_of_git_header(names) {
        header.before = Some(before);
        header.after = Some(after);
    }
    while let Some(line) = lines.get(*position) {
        if line.starts_with("--- ")
            || line.starts_with("diff --git ")
            || line.contains(ADDITIONAL_INFO)
            || line.starts_with("Index: ")
        {
            break;
        }
        ensure!(
            !line.starts_with("GIT binary patch") && !line.starts_with("Binary files "),
            "Feather cannot read a binary file inside a patch"
        );
        *position += 1;
        if let Some(mode) = line.strip_prefix("new file mode ") {
            header.kind = Some(PatchKind::Added);
            header.is_executable = mode.trim() == "100755";
        } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
            header.kind = Some(PatchKind::Deleted);
            header.is_executable = mode.trim() == "100755";
        } else if let Some(name) = line.strip_prefix("rename from ") {
            header.before = Some(unquoted(name.trim()));
            header.is_rename = true;
        } else if let Some(name) = line.strip_prefix("rename to ") {
            header.after = Some(unquoted(name.trim()));
            header.is_rename = true;
        }
    }
    Ok(())
}

fn names_of_git_header(names: &str) -> Option<(String, String)> {
    let without_prefix = |name: &str, prefix: &str| {
        let name = unquoted(name);
        name.strip_prefix(prefix)
            .map(str::to_string)
            .unwrap_or(name)
    };
    if let Some(rest) = names.strip_prefix('"') {
        let (before, after) = rest.split_once("\" ")?;
        return Some((
            without_prefix(&format!("\"{before}\""), "a/"),
            without_prefix(after, "b/"),
        ));
    }
    let candidates: Vec<(&str, &str)> = names
        .match_indices(' ')
        .filter_map(|(position, _)| Some((names.get(..position)?, names.get(position + 1..)?)))
        .filter(|(_, after)| after.starts_with("b/") || after.starts_with("\"b/"))
        .collect();
    // A name can hold ` b/` itself. The names are equal in every patch that is not a rename.
    let (before, after) = candidates
        .iter()
        .find(|(before, after)| before.strip_prefix("a/") == after.strip_prefix("b/"))
        .or(candidates.first())
        .copied()
        .or_else(|| names.split_once(' '))?;
    Some((without_prefix(before, "a/"), without_prefix(after, "b/")))
}

/// `None` for `/dev/null`.
fn file_name(name: &str, prefix: &str) -> Option<String> {
    let name = match name.split_once('\t') {
        Some((name, _)) => name,
        None if name.starts_with('"') => name.trim_end(),
        None => name.split_once(' ').map_or(name, |(name, _)| name),
    };
    let name = unquoted(name);
    if name == NOTHING {
        return None;
    }
    Some(
        name.strip_prefix(prefix)
            .map(str::to_string)
            .unwrap_or(name),
    )
}

/// Git writes a name with unusual characters in quotes, with C escapes.
fn unquoted(name: &str) -> String {
    let Some(inner) = name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
    else {
        return name.to_string();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut rest = inner.bytes().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match rest.next() {
            Some(digit @ b'0'..=b'3') => {
                let mut value = digit - b'0';
                for _ in 0..2 {
                    if let Some(digit) = rest.next_if(|byte| (b'0'..=b'7').contains(byte)) {
                        value = value.wrapping_mul(8).wrapping_add(digit - b'0');
                    }
                }
                bytes.push(value);
            }
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(other) => bytes.push(other),
            None => {}
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|_| inner.to_string())
}

/// The next hunk of the same file, and whether its header says that a side is no file at all.
fn parse_hunk(lines: &[&str], position: &mut usize) -> Result<Option<(PatchHunk, bool, bool)>> {
    while let Some(line) = lines.get(*position) {
        if line.starts_with("@@ ") {
            break;
        }
        if line.starts_with("--- ")
            || line.starts_with("diff --git ")
            || line.contains(ADDITIONAL_INFO)
        {
            return Ok(None);
        }
        *position += 1;
    }
    let Some(line) = lines.get(*position) else {
        return Ok(None);
    };
    let mut parts = line.split(' ').skip(1);
    let mut side = |sign: char| {
        let part = parts.next()?.strip_prefix(sign)?;
        let (start, count) = part.split_once(',').unwrap_or((part, "1"));
        Some((start.parse::<usize>().ok()?, count.parse::<usize>().ok()?))
    };
    let (Some((old_start, old_count)), Some((new_start, new_count))) = (side('-'), side('+'))
    else {
        bail!("the position of a hunk cannot be read");
    };
    *position += 1;

    let mut hunk = PatchHunk {
        old_start: old_start.saturating_sub(1),
        new_start: new_start.saturating_sub(1),
        lines: Vec::new(),
    };
    let mut remaining_old = old_count;
    let mut remaining_new = new_count;
    while let Some(line) = lines.get(*position) {
        if line.starts_with(NO_NEWLINE) {
            if let Some(last) = hunk.lines.last_mut() {
                last.has_break = false;
            }
            *position += 1;
            continue;
        }
        if remaining_old == 0 && remaining_new == 0 {
            break;
        }
        let (kind, text) = if let Some(text) = line.strip_prefix('+') {
            (PatchLineKind::Added, text)
        } else if let Some(text) = line.strip_prefix('-') {
            (PatchLineKind::Removed, text)
        } else if let Some(text) = line.strip_prefix(' ') {
            (PatchLineKind::Context, text)
        } else if line.is_empty() {
            (PatchLineKind::Context, "")
        } else {
            break;
        };
        for (remaining, is_counted) in [
            (&mut remaining_old, kind != PatchLineKind::Added),
            (&mut remaining_new, kind != PatchLineKind::Removed),
        ] {
            if is_counted {
                *remaining = remaining
                    .checked_sub(1)
                    .context("a hunk has more lines than its header says")?;
            }
        }
        hunk.lines.push(PatchLine {
            kind,
            text: text.to_string(),
            has_break: true,
        });
        *position += 1;
    }
    ensure!(
        remaining_old == 0 && remaining_new == 0,
        "a hunk has fewer lines than its header says"
    );
    Ok(Some((hunk, old_start == 0, new_start == 0)))
}

#[cfg(test)]
mod tests;
