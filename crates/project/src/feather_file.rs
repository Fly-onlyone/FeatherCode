//! Feather: writes `.idea/feather.xml`. Every change reads the file again and goes through its open
//! buffer, so that it can be undone, keeps edits that are not saved yet, and works for a project on
//! another machine.

use crate::{
    Project, ProjectPath,
    idea::{IDEA_FOLDER, feather_file_path, relative},
};
use anyhow::{Context as _, Result, ensure};
use collections::HashSet;
pub use feather_idea::feather::FeatherComponent;
use feather_idea::{IdeaDocument, NEW_FOLDER_GITIGNORE, feather};
use fs::RemoveOptions;
use futures::StreamExt as _;
use gpui::{AsyncApp, Entity};
use language::{Buffer, LineEnding};
use std::{ops::Range, path::PathBuf, sync::Arc};
use util::rel_path::RelPath;
use worktree::Worktree;

const GITIGNORE_FILE: &str = ".gitignore";

pub fn path() -> Arc<RelPath> {
    feather_file_path()
}

/// The JSON text of a component in the text of a project file, `None` without one.
pub fn component_json(text: &str, component: FeatherComponent) -> Result<Option<String>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    feather::json(&IdeaDocument::parse(text.to_string())?, component)
}

/// The component that takes the place of a file of the `.zed` folder.
pub fn component_of_zed_file(path: &RelPath) -> Option<FeatherComponent> {
    zed_files()
        .into_iter()
        .find_map(|(file, component)| (file == path).then_some(component))
}

fn zed_files() -> [(&'static RelPath, FeatherComponent); 3] {
    [
        (
            paths::local_settings_file_relative_path(),
            FeatherComponent::Settings,
        ),
        (
            paths::local_tasks_file_relative_path(),
            FeatherComponent::Tasks,
        ),
        (
            paths::local_debug_file_relative_path(),
            FeatherComponent::Debug,
        ),
    ]
}

/// The file as it is now, together with the changes that are not written yet.
pub struct FeatherFile {
    project: Entity<Project>,
    worktree: Entity<Worktree>,
    buffer: Entity<Buffer>,
    buffer_text: String,
    is_on_disk: bool,
    document: IdeaDocument,
    is_changed: bool,
}

pub struct SavedFile {
    /// `None` when the file did not exist.
    pub previous_text: Option<String>,
    pub text: String,
    pub created_directory: bool,
}

impl FeatherFile {
    /// Creates nothing: a missing file is only written by [`Self::save`] and
    /// [`Self::edit_without_saving`]. Fails for a file that cannot be parsed, and for one with
    /// unsaved edits that was also changed on disk.
    pub async fn open(
        project: &Entity<Project>,
        worktree: &Entity<Worktree>,
        cx: &mut AsyncApp,
    ) -> Result<Self> {
        let path = feather_file_path();
        let buffer = open_buffer(project, worktree, path.clone(), cx).await?;
        let (is_dirty, has_conflict, saved_time) = buffer.read_with(cx, |buffer, _| {
            (
                buffer.is_dirty(),
                buffer.has_conflict(),
                buffer.saved_mtime(),
            )
        });
        let (is_on_disk, changed_on_disk) = match local_path(worktree, &path, cx) {
            Some(path) => {
                let fs = project.read_with(cx, |project, _| project.fs().clone());
                let metadata = fs
                    .metadata(&path)
                    .await?
                    .filter(|metadata| !metadata.is_dir);
                // The buffer learns of a change on disk only when the watcher tells it.
                let changed = metadata
                    .as_ref()
                    .is_some_and(|metadata| Some(metadata.mtime) != saved_time);
                (metadata.is_some(), Some(changed))
            }
            // Only the other machine can compare the times.
            None => (is_on_disk(&buffer, cx), None),
        };
        // Neither version may be thrown away for a change that the user made elsewhere.
        ensure!(
            !(is_on_disk && is_dirty && (has_conflict || changed_on_disk == Some(true))),
            "{} has edits that are not saved, and it was changed on disk. Save or reload it first.",
            path.as_unix_str()
        );
        // The watcher can lag behind the disk, and Git or another program can change this file. A
        // reload cancels the one that another reader waits for, so a current buffer is left alone.
        if is_on_disk && !is_dirty && changed_on_disk != Some(false) {
            reload_buffer(project, &buffer, cx).await?;
        }

        let buffer_text = buffer.read_with(cx, |buffer, _| buffer.text());
        // A clean buffer of a file that was deleted still shows the old text.
        let is_empty = buffer_text.trim().is_empty() || !is_on_disk && !is_dirty;
        let document = if is_empty {
            IdeaDocument::new_project()?
        } else {
            IdeaDocument::parse(buffer_text.clone())
                .with_context(|| format!("{} cannot be changed", path.as_unix_str()))?
        };
        Ok(Self {
            project: project.clone(),
            worktree: worktree.clone(),
            buffer,
            buffer_text,
            is_on_disk,
            document,
            is_changed: false,
        })
    }

    pub fn buffer(&self) -> &Entity<Buffer> {
        &self.buffer
    }

    pub fn is_changed(&self) -> bool {
        self.is_changed
    }

    pub fn json(&self, component: FeatherComponent) -> Result<Option<String>> {
        feather::json(&self.document, component)
    }

    pub fn set_json(&mut self, component: FeatherComponent, json: &str) -> Result<()> {
        let previous_text = self.document.text().to_string();
        feather::set_json(&mut self.document, component, json)
            .with_context(|| format!("{} cannot be changed", feather_file_path().as_unix_str()))?;
        self.is_changed |= self.document.text() != previous_text;
        Ok(())
    }

    /// Where a position of a component's JSON text is in the buffer after the change.
    pub fn position(&self, component: FeatherComponent, json_offset: usize) -> Result<usize> {
        Ok(feather::json_position(&self.document, component, json_offset)?.unwrap_or(0))
    }

    pub async fn save(self, cx: &mut AsyncApp) -> Result<SavedFile> {
        let created_directory = self.create_directory(cx).await?;
        self.edit_buffer(&self.buffer_text, self.document.text(), cx)?;
        self.save_buffer(cx).await?;
        Ok(SavedFile {
            previous_text: self.is_on_disk.then_some(self.buffer_text),
            text: self.document.into_text(),
            created_directory,
        })
    }

    /// Leaves the change to the user to save. Only an empty project file is written when there is
    /// none, because the folder and its `.gitignore` have to be there before the user saves.
    pub async fn edit_without_saving(&self, cx: &mut AsyncApp) -> Result<()> {
        if self.is_on_disk {
            return self.edit_buffer(&self.buffer_text, self.document.text(), cx);
        }
        let empty = IdeaDocument::new_project()?;
        self.create_directory(cx).await?;
        self.edit_buffer(&self.buffer_text, empty.text(), cx)?;
        self.save_buffer(cx).await?;
        self.edit_buffer(empty.text(), self.document.text(), cx)
    }

    fn edit_buffer(&self, previous_text: &str, text: &str, cx: &mut AsyncApp) -> Result<()> {
        self.buffer.update(cx, |buffer, cx| {
            ensure!(
                buffer.text() == previous_text,
                "{} was edited at the same time, try again",
                feather_file_path().as_unix_str()
            );
            if !self.is_on_disk && buffer.line_ending() != LineEnding::Unix {
                buffer.set_line_ending(LineEnding::Unix, cx);
            }
            if let Some(edit) = difference(previous_text, text) {
                buffer.edit([edit], None, cx);
            }
            Ok(())
        })
    }

    async fn save_buffer(&self, cx: &mut AsyncApp) -> Result<()> {
        // Not the editor's own save, which can format the file and so change what is not ours.
        let buffer_store = self
            .project
            .read_with(cx, |project, _| project.buffer_store().clone());
        buffer_store
            .update(cx, |store, cx| store.save_buffer(self.buffer.clone(), cx))
            .await
            .with_context(|| format!("Failed to save {}", feather_file_path().as_unix_str()))
    }

    /// Returns whether `.idea` was missing.
    async fn create_directory(&self, cx: &mut AsyncApp) -> Result<bool> {
        if self.is_on_disk {
            return Ok(false);
        }
        let directory = relative(IDEA_FOLDER);
        let gitignore = gitignore_path();
        let exists = match local_path(&self.worktree, &directory, cx) {
            Some(path) => {
                let fs = self
                    .project
                    .read_with(cx, |project, _| project.fs().clone());
                fs.is_dir(&path).await
            }
            // The folder can be there and still be excluded from the worktree.
            None => {
                self.worktree.read_with(cx, |worktree, _| {
                    worktree.entry_for_path(&directory).is_some()
                }) || is_on_disk(
                    &open_buffer(&self.project, &self.worktree, gitignore.clone(), cx).await?,
                    cx,
                )
            }
        };
        if exists {
            return Ok(false);
        }
        self.worktree
            .update(cx, |worktree, cx| {
                worktree.create_entry(
                    gitignore,
                    false,
                    Some(NEW_FOLDER_GITIGNORE.as_bytes().to_vec()),
                    cx,
                )
            })
            .await
            .context("Failed to create the .idea folder")?;
        Ok(true)
    }
}

/// Takes back the `.gitignore` of a folder that [`FeatherFile::save`] created, unless something
/// else is in the folder by now.
pub async fn remove_created_gitignore(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let Some(directory) = local_path(worktree, &relative(IDEA_FOLDER), cx) else {
        return Ok(());
    };
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let gitignore = directory.join(GITIGNORE_FILE);
    let mut children = fs.read_dir(&directory).await?;
    while let Some(child) = children.next().await {
        if child?.file_name() != gitignore.file_name() {
            return Ok(());
        }
    }
    if fs.is_file(&gitignore).await && fs.load(&gitignore).await? == NEW_FOLDER_GITIGNORE {
        let options = RemoveOptions {
            recursive: false,
            ignore_if_not_exists: true,
        };
        fs.remove_file(&gitignore, options).await?;
    }
    Ok(())
}

/// The files of the root's `.zed` folder for which `.idea/feather.xml` has no component yet.
pub async fn importable_zed_files(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    cx: &mut AsyncApp,
) -> Result<Vec<(FeatherComponent, String)>> {
    let directory = relative(paths::local_settings_folder_name());
    if worktree.read_with(cx, |worktree, _| {
        worktree.entry_for_path(&directory).is_none()
    }) {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for (path, component) in zed_files() {
        let buffer = open_buffer(project, worktree, path.into_arc(), cx).await?;
        if is_on_disk(&buffer, cx) {
            let text = buffer.read_with(cx, |buffer, _| buffer.text());
            if !text.trim().is_empty() {
                files.push((component, text));
            }
        }
    }
    if files.is_empty() {
        return Ok(files);
    }
    let feather_file = FeatherFile::open(project, worktree, cx).await?;
    let mut importable = Vec::new();
    for (component, text) in files {
        if feather_file.json(component)?.is_none() {
            importable.push((component, text));
        }
    }
    Ok(importable)
}

pub async fn reload_buffer(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let reload = |cx: &mut AsyncApp| {
        project.update(cx, |project, cx| {
            project.reload_buffers(HashSet::from_iter([buffer.clone()]), true, cx)
        })
    };
    // A reload that the watcher starts in the meantime cancels this one.
    if reload(cx).await.is_err() {
        reload(cx)
            .await
            .context("Failed to reload the settings file")?;
    }
    Ok(())
}

fn gitignore_path() -> Arc<RelPath> {
    relative(&format!("{IDEA_FOLDER}/{GITIGNORE_FILE}"))
}

/// `None` for a folder on another machine.
fn local_path(worktree: &Entity<Worktree>, path: &RelPath, cx: &AsyncApp) -> Option<PathBuf> {
    worktree.read_with(cx, |worktree, _| {
        worktree.is_local().then(|| worktree.absolutize(path))
    })
}

fn is_on_disk(buffer: &Entity<Buffer>, cx: &AsyncApp) -> bool {
    buffer.read_with(cx, |buffer, _| {
        buffer.file().is_some_and(|file| file.disk_state().exists())
    })
}

async fn open_buffer(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    path: Arc<RelPath>,
    cx: &mut AsyncApp,
) -> Result<Entity<Buffer>> {
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
    let name = path.clone();
    project
        .update(cx, |project, cx| {
            project.open_buffer(ProjectPath { worktree_id, path }, cx)
        })
        .await
        .with_context(|| format!("Failed to open {}", name.as_unix_str()))
}

/// The one edit between two texts. It leaves cursors and folds outside the change where they are.
fn difference(old: &str, new: &str) -> Option<(Range<usize>, String)> {
    if old == new {
        return None;
    }
    let start = equal_length(old.chars().zip(new.chars()));
    let (old, new) = (old.get(start..)?, new.get(start..)?);
    let end = equal_length(old.chars().rev().zip(new.chars().rev()));
    let replacement = new.get(..new.len() - end)?.to_string();
    Some((start..start + old.len() - end, replacement))
}

fn equal_length(pairs: impl Iterator<Item = (char, char)>) -> usize {
    pairs
        .take_while(|(old, new)| old == new)
        .map(|(character, _)| character.len_utf8())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_difference_is_one_edit() {
        for (old, new, range) in [
            ("abcd", "abXcd", 2..2),
            ("abXcd", "abcd", 2..3),
            ("aé", "aè", 1..3),
            ("aaa", "aaaa", 3..3),
            ("", "abc", 0..0),
            ("abc", "", 0..3),
        ] {
            let (edited, text) = difference(old, new).unwrap();
            assert_eq!(edited, range, "{old} to {new}");
            let mut result = old.to_string();
            result.replace_range(edited, &text);
            assert_eq!(result, new);
        }
        assert_eq!(difference("same", "same"), None);
    }
}
