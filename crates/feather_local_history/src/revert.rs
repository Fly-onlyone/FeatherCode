//! Brings files back to an older version, byte for byte.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use collections::HashSet;
use encoding_rs::Encoding;
use gpui::{App, AppContext as _, AsyncApp, Entity, Task};
use language::{Buffer, LineEnding};
use project::Project;

use crate::{LocalHistory, recorder::encode};

const ATTEMPTS: usize = 3;

pub(crate) struct FileRevert {
    pub path: PathBuf,
    /// `None` when the file was not there.
    pub content: Option<Vec<u8>>,
}

pub(crate) struct DecodedText {
    /// With line feeds only.
    pub text: String,
    line_ending: LineEnding,
    encoding: &'static Encoding,
    has_bom: bool,
}

/// Returns `None` for a binary file.
pub(crate) fn decode(content: Vec<u8>) -> Option<DecodedText> {
    let decoded = file_content::decode_text(content).ok()?;
    let line_ending = LineEnding::detect(&decoded.text);
    let mut text = decoded.text;
    LineEnding::normalize(&mut text);
    Some(DecodedText {
        text,
        line_ending,
        encoding: decoded.encoding,
        has_bom: decoded.has_bom,
    })
}

/// Returns `None` when a buffer could not write the same bytes, as for mixed line endings.
fn decode_exactly(content: &[u8]) -> Option<DecodedText> {
    let decoded = decode(content.to_vec())?;
    let encoded = encode(
        &decoded.text,
        decoded.line_ending,
        decoded.encoding,
        decoded.has_bom,
    );
    (encoded == content).then_some(decoded)
}

/// Keeps what the files are now, unsaved edits included, and then reverts them. The task returns
/// a sentence for each file that could not be reverted.
pub(crate) fn revert(
    project: Entity<Project>,
    files: Vec<FileRevert>,
    label: String,
    cx: &mut App,
) -> Task<Vec<String>> {
    let history = LocalHistory::global(cx);
    let kept = match &history {
        Some(history) => {
            let paths = files.iter().map(|file| file.path.clone()).collect();
            history.update(cx, |history, cx| {
                history.keep_before(&project, format!("Before: {label}").into(), paths, cx)
            })
        }
        None => Task::ready(()),
    };
    cx.spawn(async move |cx| {
        kept.await;
        let mut problems = Vec::new();
        let mut reverted = Vec::new();
        for file in files {
            let path = file.path.clone();
            match revert_file(&project, file, cx).await {
                Ok(()) => reverted.push(path),
                Err(error) => {
                    problems.push(format!("{} was not reverted: {error:#}", path.display()))
                }
            }
        }
        if let Some(history) = history {
            history.update(cx, |history, cx| {
                history.keep_reverted(&project, reverted, label, cx);
            });
        }
        problems
    })
}

async fn revert_file(project: &Entity<Project>, file: FileRevert, cx: &mut AsyncApp) -> Result<()> {
    let project_path = project
        .read_with(cx, |project, cx| project.find_project_path(&file.path, cx))
        .context("the project does not contain it")?;
    let Some(content) = file.content else {
        let deletion = project.update(cx, |project, cx| {
            let entry_id = project.entry_for_path(&project_path, cx)?.id;
            project.trash_entry(entry_id, cx)
        });
        if let Some(deletion) = deletion {
            deletion.await?;
        }
        return Ok(());
    };

    let (fs, buffer) = project.read_with(cx, |project, cx| {
        (
            project.fs().clone(),
            project.get_open_buffer(&project_path, cx),
        )
    });
    let Some(buffer) = buffer else {
        return fs.write(&file.path, &content).await;
    };

    let (content, decoded) = cx
        .background_spawn(async move {
            let decoded = decode_exactly(&content);
            (content, decoded)
        })
        .await;
    if let Some(decoded) = decoded {
        set_text(&buffer, decoded, cx).await?;
        // Not the editor's own save, which can format the text.
        return project
            .update(cx, |project, cx| project.save_buffer(buffer, cx))
            .await;
    }

    fs.write(&file.path, &content).await?;
    for _ in 0..ATTEMPTS {
        let reload = project.update(cx, |project, cx| {
            project.reload_buffers(HashSet::from_iter([buffer.clone()]), true, cx)
        });
        // The report of the watcher reloads the buffer as well, and that cancels this one.
        if reload.await.is_ok() {
            return Ok(());
        }
    }
    anyhow::bail!("the file is written, but the editor could not reload it")
}

/// One step for the undo of the editor.
async fn set_text(buffer: &Entity<Buffer>, decoded: DecodedText, cx: &mut AsyncApp) -> Result<()> {
    for _ in 0..ATTEMPTS {
        let diff = buffer
            .read_with(cx, |buffer, cx| buffer.diff(decoded.text.clone(), cx))
            .await;
        let is_set = buffer.update(cx, |buffer, cx| {
            // Text that was typed in between would be mixed with the older version.
            if buffer.version() != diff.base_version {
                return false;
            }
            buffer.finalize_last_transaction();
            buffer.apply_diff(diff, cx);
            buffer.finalize_last_transaction();
            buffer.set_line_ending(decoded.line_ending, cx);
            buffer.set_encoding(decoded.encoding);
            buffer.set_has_bom(decoded.has_bom);
            true
        });
        if is_set {
            return Ok(());
        }
    }
    anyhow::bail!("it is being edited, try again")
}
