//! Patches: made from changes, applied to the project, and put on the shelf.

use super::{CommitPanel, PanelTab, names_of};
use crate::{
    ApplyPatch, ApplyPatchFromClipboard, CopyAsPatch, CreatePatch, ImportPatches,
    changes::ChosenChanges,
    patch::{self, FilePatch},
    shelf::ShelvedFile,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use gpui::{ClipboardItem, Context, PathPromptOptions, PromptLevel, Task, Window};
use std::path::Path;
use util::ResultExt as _;

impl CommitPanel {
    /// The patches of the selected rows. A row of a list, a group or a file stands for its files, and
    /// ticked lines are not looked at. On the shelf they are the shelved patches.
    fn selected_patches(&mut self, cx: &mut Context<Self>) -> Task<Result<Vec<FilePatch>>> {
        if self.tab != PanelTab::Shelf {
            let paths = self.selected_paths(cx);
            let chosen = self.changes.read(cx).whole_files(&paths);
            return self.patches_of(chosen, cx);
        }
        let patches = self
            .selected_shelved_files(cx)
            .into_iter()
            .map(|file| match file {
                ShelvedFile::Text(patch) => Ok(patch),
                ShelvedFile::Binary(_) => Err(anyhow!(
                    "{} is not text, so a patch cannot hold it.",
                    file.path()
                )),
            })
            .collect::<Result<Vec<_>>>()
            .and_then(|patches| {
                ensure!(
                    !patches.is_empty(),
                    "Select the changes for the patch first."
                );
                Ok(patches)
            });
        Task::ready(patches)
    }

    fn patches_of(
        &mut self,
        chosen: Vec<ChosenChanges>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<FilePatch>>> {
        self.changes
            .update(cx, |changes, cx| changes.patches_of(chosen, cx))
    }

    pub(super) fn create_patch(&mut self, _: &CreatePatch, _: &mut Window, cx: &mut Context<Self>) {
        let patches = self.selected_patches(cx);
        self.save_patch(patches, cx);
    }

    /// For the main menu, where no row is meant: a patch of the ticked files, or without ticks of the
    /// active changelist.
    pub(super) fn create_patch_of_changes(&mut self, cx: &mut Context<Self>) {
        self.set_tab(PanelTab::Commit, cx);
        let paths: Vec<String> = {
            let changes = self.changes.read(cx);
            let ticked: Vec<String> = changes
                .chosen()
                .iter()
                .flat_map(ChosenChanges::files)
                .map(|file| file.path.clone())
                .collect();
            if ticked.is_empty() {
                changes
                    .files_in(&changes.lists().active().id)
                    .map(|file| file.path.clone())
                    .collect()
            } else {
                ticked
            }
        };
        if paths.is_empty() {
            self.show_error("There are no changes for a patch.", cx);
            return;
        }
        let chosen = self.changes.read(cx).whole_files(&paths);
        let patches = self.patches_of(chosen, cx);
        self.save_patch(patches, cx);
    }

    /// Asks for a file and writes the patches into it.
    pub(crate) fn save_patch(
        &mut self,
        patches: Task<Result<Vec<FilePatch>>>,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.changes.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        let fs = self.fs.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let text = patch::write(&patches.await?);
                // The prompt of the system asks before it takes a file that is there already.
                let path = cx.update(|cx| cx.prompt_for_new_path(&root, Some("changes.patch")));
                let Some(path) = path.await?? else {
                    return Ok(None);
                };
                fs.atomic_write(path.clone(), text)
                    .await
                    .with_context(|| format!("{} cannot be written", path.display()))?;
                anyhow::Ok(Some(path))
            }
            .await;
            this.update(cx, |this, cx| match result {
                Ok(Some(path)) => {
                    this.show_success(format!("The patch is in {}", path.display()), cx)
                }
                Ok(None) => {}
                Err(error) => this.show_error(format!("{error:#}"), cx),
            })
            .log_err();
        })
        .detach();
    }

    pub(super) fn copy_as_patch(
        &mut self,
        _: &CopyAsPatch,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let patches = self.selected_patches(cx);
        self.copy_patch(patches, cx);
    }

    pub(crate) fn copy_patch(
        &mut self,
        patches: Task<Result<Vec<FilePatch>>>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let patches = patches.await;
            this.update(cx, |this, cx| match patches {
                Ok(patches) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(patch::write(&patches)));
                    this.show_success("The patch is in the clipboard", cx);
                }
                Err(error) => this.show_error(format!("{error:#}"), cx),
            })
            .log_err();
        })
        .detach();
    }

    pub(super) fn apply_patch(
        &mut self,
        _: &ApplyPatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fs = self.fs.clone();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Apply Patch".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let text = async {
                let Some(path) = paths.await??.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(None);
                };
                let text = fs
                    .load(&path)
                    .await
                    .with_context(|| format!("{} cannot be read", path.display()))?;
                anyhow::Ok(Some(text))
            }
            .await;
            this.update_in(cx, |this, window, cx| match text {
                Ok(Some(text)) => this.ask_to_apply(&text, window, cx),
                Ok(None) => {}
                Err(error) => this.show_error(format!("{error:#}"), cx),
            })
            .log_err();
        })
        .detach();
    }

    pub(super) fn apply_patch_from_clipboard(
        &mut self,
        _: &ApplyPatchFromClipboard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cx.read_from_clipboard().and_then(|item| item.text()) {
            Some(text) => self.ask_to_apply(&text, window, cx),
            None => self.show_error("The clipboard holds no text.", cx),
        }
    }

    /// Finds the files of the patch in the project and names them before anything is written.
    pub(crate) fn ask_to_apply(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let patches = match patch::parse(text) {
            Ok(patches) if patches.is_empty() => {
                self.show_error("There is no patch in this text.", cx);
                return;
            }
            Ok(patches) => patches,
            Err(error) => {
                self.show_error(format!("The patch cannot be applied: {error:#}"), cx);
                return;
            }
        };
        let located = self
            .changes
            .update(cx, |changes, cx| changes.locate_patches(patches, cx));
        cx.spawn_in(window, async move |this, cx| {
            let located = located.await;
            this.update_in(cx, |this, window, cx| {
                let patches = match located {
                    Ok(patches) => patches,
                    Err(error) => {
                        this.show_error(format!("The patch cannot be applied: {error:#}"), cx);
                        return;
                    }
                };
                let answer = window.prompt(
                    PromptLevel::Info,
                    "Apply this patch?",
                    Some(&format!(
                        "It changes these files. When one part has no place, nothing is \
                         changed:\n{}",
                        names_of(patches.iter().map(|patch| patch.after.as_str()))
                    )),
                    &["Apply", "Cancel"],
                    cx,
                );
                this.run_after(answer, move |this, cx| this.apply_patches(patches, cx), cx);
            })
            .log_err();
        })
        .detach();
    }

    pub(crate) fn apply_patches(&mut self, patches: Vec<FilePatch>, cx: &mut Context<Self>) {
        let task = self
            .changes
            .update(cx, |changes, cx| changes.apply(patches, None, cx));
        self.run("Applying the patch…", task, cx);
    }

    pub(super) fn import_patches(
        &mut self,
        _: &ImportPatches,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fs = self.fs.clone();
        let changes = self.changes.clone();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Import Patches".into()),
        });
        let task = cx.spawn(async move |_, cx| {
            let Some(paths) = paths.await?? else {
                return Ok(());
            };
            let mut lists = Vec::new();
            for path in paths {
                let text = fs
                    .load(&path)
                    .await
                    .with_context(|| format!("{} cannot be read", path.display()))?;
                let patches = patch::parse(&text)
                    .with_context(|| format!("{} cannot be read", path.display()))?;
                ensure!(!patches.is_empty(), "{} holds no patch.", path.display());
                let name = path
                    .file_stem()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                lists.push((name, patches));
            }
            changes
                .update(cx, |changes, cx| changes.import_patches(lists, cx))
                .await
        });
        self.run("Importing the patches…", task, cx);
    }
}
