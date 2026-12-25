//! The shelf as a JetBrains IDE keeps it in `.idea/shelf`: for each shelved list an XML file that
//! describes it, and a folder with one patch and with the binary files.

use crate::{
    file_text::{FileText, Line, split_lines, with_unix_line_breaks},
    patch::{self, FailedHunk, FileForm, FilePatch, PatchKind, changed_ranges},
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use feather_idea::{
    ElementPath, IdeaDocument, NEW_FOLDER_GITIGNORE, NewElement,
    document::{element_children, find_component},
    paths::PathMacros,
    roxmltree::Node,
};
use fs::{Fs, RemoveOptions};
use futures::StreamExt as _;
use git::repository::HunkPart;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    ops::Range,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use util::{ResultExt as _, paths::normalize_path};

mod merge;

const SHELF_FOLDER: &str = ".idea/shelf";
const PATCH_FILE: &str = "shelved.patch";
const MAXIMUM_NAME_LENGTH: usize = 90;
const MAXIMUM_LEFT_OUT_FOLDERS: usize = 4;
const PATH: &str = "PATH";
const DESCRIPTION: &str = "DESCRIPTION";
const BEFORE_PATH: &str = "BEFORE_PATH";
const AFTER_PATH: &str = "AFTER_PATH";
const SHELVED_PATH: &str = "SHELVED_PATH";

/// Where a project keeps its shelf, and what the paths in it mean.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shelf {
    project_root: PathBuf,
    folder: PathBuf,
    macros: PathMacros,
    /// The project folder and the folders of its repositories. Nothing outside is written.
    roots: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct ShelvedList {
    pub file: PathBuf,
    pub description: String,
    /// Milliseconds since 1970.
    pub date: u64,
    /// Unshelved before. A JetBrains IDE shows such a list only when it is asked to.
    pub is_unshelved: bool,
    /// A JetBrains IDE removes a deleted list for good after a week.
    pub is_deleted: bool,
    patch_file: PathBuf,
    pub files: Vec<ShelvedFile>,
    /// Why the files cannot be listed.
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShelvedFile {
    Text(FilePatch),
    Binary(ShelvedBinary),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShelvedBinary {
    /// Paths from the project folder.
    pub before: Option<String>,
    pub after: Option<String>,
    /// `None` when the file was deleted.
    pub content: Option<PathBuf>,
}

impl ShelvedFile {
    /// The path that the user knows the file by.
    pub fn path(&self) -> &str {
        match self {
            Self::Text(patch) if patch.kind == PatchKind::Deleted => &patch.before,
            Self::Text(patch) => &patch.after,
            Self::Binary(binary) => binary
                .after
                .as_deref()
                .or(binary.before.as_deref())
                .unwrap_or_default(),
        }
    }

    pub fn kind(&self) -> PatchKind {
        match self {
            Self::Text(patch) => patch.kind,
            Self::Binary(binary) => match (&binary.before, &binary.content) {
                (_, None) => PatchKind::Deleted,
                (None, _) => PatchKind::Added,
                _ => PatchKind::Modified,
            },
        }
    }
}

/// A file that goes to the shelf, with everything that is needed to take it out of the working
/// tree afterwards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileToShelve {
    /// `None` for a new file.
    pub before: Option<VersionToShelve>,
    /// The file in the working tree, `None` for a deleted file.
    pub after: Option<VersionToShelve>,
    /// Whether Git changes line breaks or other things of this file at a checkout. They are not
    /// part of the change then.
    pub is_converted: bool,
    /// The chosen lines of a file that is shelved in part, as positions among `ranges`.
    pub chosen_lines: Option<ChosenLines>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionToShelve {
    pub path: PathBuf,
    pub content: Vec<u8>,
    pub is_executable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenLines {
    pub ranges: Vec<(Range<usize>, Range<usize>)>,
    pub chosen: BTreeMap<usize, HunkPart>,
}

struct PlannedFile {
    patch: Option<FilePatch>,
    /// The working tree without the shelved change.
    rest: Option<Vec<u8>>,
}

/// Why nothing was unshelved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflicts(pub Vec<Conflict>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub path: String,
    pub hunks: Vec<FailedHunk>,
}

impl fmt::Display for Conflicts {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(
            formatter,
            "Nothing was changed, because these changes have no place in the files:"
        )?;
        for conflict in &self.0 {
            for hunk in &conflict.hunks {
                if hunk.line == 0 {
                    write!(formatter, "\n{}: {}", conflict.path, hunk.text)?;
                } else {
                    write!(
                        formatter,
                        "\n{}, line {}: {}",
                        conflict.path, hunk.line, hunk.text
                    )?;
                }
            }
        }
        Ok(())
    }
}

impl std::error::Error for Conflicts {}

impl Shelf {
    /// `workspace` is `.idea/workspace.xml`, which can name another folder for the shelf.
    pub fn new(
        project_root: &Path,
        repositories: Vec<PathBuf>,
        macros: PathMacros,
        workspace: Option<&IdeaDocument>,
    ) -> Self {
        let mut roots = repositories;
        roots.push(project_root.to_path_buf());
        let custom_folder = workspace
            .and_then(custom_shelf_folder)
            .map(|folder| PathBuf::from(macros.expand(&folder)));
        Self {
            folder: custom_folder.unwrap_or_else(|| project_root.join(SHELF_FOLDER)),
            project_root: project_root.to_path_buf(),
            macros,
            roots,
        }
    }

    /// The newest list first. A list that cannot be read is there with its problem.
    pub async fn load(&self, fs: &dyn Fs) -> Result<Vec<ShelvedList>> {
        if !fs.is_dir(&self.folder).await {
            return Ok(Vec::new());
        }
        let mut lists = Vec::new();
        let mut entries = fs.read_dir(&self.folder).await?;
        while let Some(path) = entries.next().await {
            let path = path?;
            if path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("xml"))
            {
                match self.load_list(fs, &path).await {
                    Ok(Some(list)) => lists.push(list),
                    Ok(None) => {}
                    Err(error) => lists.push(ShelvedList {
                        description: path
                            .file_stem()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        file: path,
                        date: 0,
                        is_unshelved: false,
                        is_deleted: false,
                        patch_file: PathBuf::new(),
                        files: Vec::new(),
                        problem: Some(format!("{error:#}")),
                    }),
                }
            }
        }
        lists.sort_by(|one, other| {
            other
                .date
                .cmp(&one.date)
                .then_with(|| one.file.cmp(&other.file))
        });
        Ok(lists)
    }

    async fn load_list(&self, fs: &dyn Fs, file: &Path) -> Result<Option<ShelvedList>> {
        let document = IdeaDocument::parse(fs.load(file).await?)?;
        let tree = document.tree()?;
        let root = tree.root_element();
        if !root.has_tag_name("changelist") {
            return Ok(None);
        }
        let patch_file = field(root, PATH)
            .map(|path| self.absolute(&path))
            .context("the file does not say where the patch is")?;
        let mut list = ShelvedList {
            file: file.to_path_buf(),
            description: field(root, DESCRIPTION)
                .or_else(|| root.attribute("name").map(str::to_string))
                .unwrap_or_default(),
            date: root
                .attribute("date")
                .and_then(|date| date.parse().ok())
                .unwrap_or_default(),
            is_unshelved: root.attribute("recycled") == Some("true"),
            is_deleted: root.attribute("deleted") == Some("true"),
            files: Vec::new(),
            problem: None,
            patch_file,
        };
        match self.load_patches(fs, &list.patch_file).await {
            Ok(patches) => list
                .files
                .extend(patches.into_iter().map(ShelvedFile::Text)),
            Err(error) => list.problem = Some(format!("{error:#}")),
        }
        for binary in element_children(root).filter(|child| child.has_tag_name("binary")) {
            let path = |name| field(binary, name).map(|path| self.macros.expand(&path));
            list.files.push(ShelvedFile::Binary(ShelvedBinary {
                before: path(BEFORE_PATH),
                after: path(AFTER_PATH),
                content: field(binary, SHELVED_PATH).map(|path| self.absolute(&path)),
            }));
        }
        Ok(Some(list))
    }

    async fn load_patches(&self, fs: &dyn Fs, file: &Path) -> Result<Vec<FilePatch>> {
        let text = fs
            .load(file)
            .await
            .with_context(|| format!("{} cannot be read", file.display()))?;
        patch::parse(&text)
    }

    fn absolute(&self, path: &str) -> PathBuf {
        self.project_root.join(self.macros.expand(path))
    }

    /// The path as it stands in a patch.
    fn relative(&self, path: &Path) -> String {
        let forward_slashes = |path: &Path| path.to_string_lossy().replace('\\', "/");
        let root = forward_slashes(&self.project_root);
        let path = forward_slashes(path);
        let mut root_parts = root.trim_end_matches('/').split('/').peekable();
        let mut path_parts = path.split('/').peekable();
        while let (Some(one), Some(other)) = (root_parts.peek(), path_parts.peek())
            && one == other
        {
            root_parts.next();
            path_parts.next();
        }
        let above = root_parts.map(|_| "..");
        above.chain(path_parts).collect::<Vec<_>>().join("/")
    }

    /// Writes the chosen changes to the shelf and reads them back. Gives the new list, and for each
    /// file what stays in the working tree. The caller changes the working tree only after this.
    pub async fn write(
        &self,
        fs: &dyn Fs,
        description: &str,
        files: &[FileToShelve],
    ) -> Result<(ShelvedList, Vec<Option<Vec<u8>>>)> {
        ensure!(!files.is_empty(), "Choose the changes to shelve first.");
        let planned = files
            .iter()
            .map(|file| self.plan(file))
            .collect::<Result<Vec<_>>>()?;

        self.ensure_folder(fs).await?;
        let (name, folder) = self.free_name(fs, description).await?;
        fs.create_dir(&folder)
            .await
            .with_context(|| format!("{} cannot be created", folder.display()))?;
        let list_file = self.folder.join(format!("{name}.xml"));
        let result = self
            .write_files(fs, description, &name, &folder, &list_file, files, &planned)
            .await;
        match result {
            Ok(list) => Ok((
                list,
                planned.into_iter().map(|planned| planned.rest).collect(),
            )),
            Err(error) => {
                // Half a list would look like a shelved change.
                self.remove_files(fs, &list_file, &folder).await.log_err();
                Err(error.context("The changes were not shelved, and nothing was changed"))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_files(
        &self,
        fs: &dyn Fs,
        description: &str,
        name: &str,
        folder: &Path,
        list_file: &Path,
        files: &[FileToShelve],
        planned: &[PlannedFile],
    ) -> Result<ShelvedList> {
        let patches: Vec<FilePatch> = planned
            .iter()
            .filter_map(|planned| planned.patch.clone())
            .collect();
        let patch_file = folder.join(PATCH_FILE);
        fs.write(&patch_file, patch::write(&patches).as_bytes())
            .await?;

        let mut root = self.list_element(name, description, &patch_file, false);
        for (file, _) in files
            .iter()
            .zip(planned)
            .filter(|(_, planned)| planned.patch.is_none())
        {
            let mut binary = NewElement::new("binary");
            if let Some(before) = &file.before {
                binary = binary.child(option(BEFORE_PATH, &self.relative(&before.path)));
            }
            if let Some(after) = &file.after {
                let content_file = free_file(fs, folder, &after.path).await;
                fs.write(&content_file, &after.content).await?;
                binary = binary
                    .child(option(AFTER_PATH, &self.relative(&after.path)))
                    .child(option(SHELVED_PATH, &self.collapsed(&content_file)));
            }
            root = root.child(binary);
        }
        fs.write(
            list_file,
            IdeaDocument::create(&root)?.into_text().as_bytes(),
        )
        .await?;

        let list = self
            .load_list(fs, list_file)
            .await?
            .context("the new list cannot be read")?;
        ensure!(
            list.problem.is_none(),
            "the new list cannot be read: {}",
            list.problem.as_deref().unwrap_or_default()
        );
        for (file, planned) in files.iter().zip(planned) {
            self.check(fs, &list, file, planned).await?;
        }
        Ok(list)
    }

    /// Unshelves one file of the list that was just written, in memory.
    async fn check(
        &self,
        fs: &dyn Fs,
        list: &ShelvedList,
        file: &FileToShelve,
        planned: &PlannedFile,
    ) -> Result<()> {
        let version = file.after.as_ref().or(file.before.as_ref());
        let path = version
            .map(|version| self.relative(&version.path))
            .unwrap_or_default();
        let shelved = list
            .files
            .iter()
            .find(|shelved| shelved.path() == path)
            .with_context(|| format!("{path} is missing in the new list"))?;
        let is_complete = match shelved {
            ShelvedFile::Text(patch) => restores(patch, file, planned.rest.as_deref()),
            ShelvedFile::Binary(binary) => match (&binary.content, &file.after) {
                (Some(content), Some(after)) => fs.load_bytes(content).await? == after.content,
                (None, None) => true,
                _ => false,
            },
        };
        ensure!(is_complete, "{path} is not complete in the new list");
        Ok(())
    }

    /// Text goes into the patch when the patch gives back every byte, everything else is stored as
    /// it is.
    fn plan(&self, file: &FileToShelve) -> Result<PlannedFile> {
        let before = file.before.as_ref();
        let after = file.after.as_ref();
        let name = after
            .or(before)
            .map(|version| self.relative(&version.path))
            .unwrap_or_default();
        if let (Some(before), Some(after)) = (before, after) {
            ensure!(
                before.is_executable == after.is_executable,
                "{name} has another mode than in the last commit, which a shelf cannot hold. \
                 Change it back first."
            );
            ensure!(
                before.path != after.path || before.content != after.content,
                "{name} has no changes that a shelf can hold."
            );
        }

        if let Some(lines) = &file.chosen_lines {
            return self.plan_lines(file, lines).with_context(|| {
                format!("{name} cannot be shelved in part, choose the whole file")
            });
        }
        let rest = before.map(|before| before.content.clone());
        let patch = self
            .text_patch(before, after)
            .filter(|patch| restores(patch, file, rest.as_deref()));
        Ok(PlannedFile { patch, rest })
    }

    fn plan_lines(&self, file: &FileToShelve, lines: &ChosenLines) -> Result<PlannedFile> {
        let (Some(before), Some(after)) = (&file.before, &file.after) else {
            bail!("the file is new or deleted");
        };
        let new = FileText::decode(&after.content, None).context("the file is not text")?;
        let old = FileText::decode(&before.content, Some(new.encoding.name()))
            .context("the file is not text in the last commit")?;
        let old_lines = split_lines(&old.text);
        let new_lines = split_lines(&new.text);
        let line_break = if new.uses_windows_line_breaks() {
            "\r\n"
        } else {
            "\n"
        };
        let mut rest = String::new();
        let mut old_position = 0;
        let mut new_position = 0;
        let mut copy = |lines: &[Line], range: Range<usize>| -> Result<()> {
            for line in lines
                .get(range)
                .context("the file has changed, try again")?
            {
                // The last line of a file can lack its line break, and here it may no longer be the
                // last one.
                if !rest.is_empty() && !rest.ends_with('\n') {
                    rest.push_str(line_break);
                }
                rest.push_str(line.text);
                rest.push_str(line.ending);
            }
            Ok(())
        };
        for (index, (old_range, new_range)) in lines.ranges.iter().enumerate() {
            // The same lines as in the working tree, whose line breaks can differ from the commit.
            copy(&new_lines, new_position..new_range.start)?;
            ensure!(
                old_range.start.checked_sub(old_position)
                    == new_range.start.checked_sub(new_position),
                "the file has changed, try again"
            );
            match lines.chosen.get(&index) {
                Some(HunkPart::Whole) => copy(&old_lines, old_range.clone())?,
                None => copy(&new_lines, new_range.clone())?,
                Some(HunkPart::Lines { old, new }) => {
                    // The same order as in a commit of single lines.
                    for position in 0..old_range.len().max(new_range.len()) {
                        let old_line = old_range.start + position;
                        if old.contains(&position) && old_range.contains(&old_line) {
                            copy(&old_lines, old_line..old_line + 1)?;
                        }
                        let new_line = new_range.start + position;
                        if !new.contains(&position) && new_range.contains(&new_line) {
                            copy(&new_lines, new_line..new_line + 1)?;
                        }
                    }
                }
            }
            old_position = old_range.end;
            new_position = new_range.end;
        }
        ensure!(
            old_lines.len().checked_sub(old_position) == new_lines.len().checked_sub(new_position),
            "the file has changed, try again"
        );
        copy(&new_lines, new_position..new_lines.len())?;

        let rest = new.with_text(rest).encode()?;
        ensure!(
            rest != after.content,
            "the chosen lines have no changes that a shelf can hold"
        );
        let without_chosen = VersionToShelve {
            content: rest.clone(),
            ..after.clone()
        };
        let patch = self
            .text_patch(Some(&without_chosen), Some(after))
            .filter(|patch| restores(patch, file, Some(&rest)))
            .context(
                "a patch cannot hold these lines, for example because the file mixes two kinds of \
                 line breaks",
            )?;
        Ok(PlannedFile {
            patch: Some(patch),
            rest: Some(rest),
        })
    }

    /// The changes as patches. A patch holds only text.
    pub fn patches_of(&self, files: &[FileToShelve]) -> Result<Vec<FilePatch>> {
        files
            .iter()
            .map(|file| {
                if let Some(patch) = self.plan(file)?.patch {
                    return Ok(patch);
                }
                let name = file
                    .after
                    .as_ref()
                    .or(file.before.as_ref())
                    .map(|version| self.relative(&version.path))
                    .unwrap_or_default();
                // The shelf must give back every byte. A patch need not: between two kinds of line
                // break it still says what has changed in the text.
                let patch = self
                    .text_patch(file.before.as_ref(), file.after.as_ref())
                    .with_context(|| format!("{name} is not text, so a patch cannot hold it."))?;
                ensure!(
                    patch.kind != PatchKind::Modified
                        || patch.is_rename()
                        || !patch.hunks.is_empty(),
                    "Only the line breaks of {name} have changed, which a patch cannot hold."
                );
                Ok(patch)
            })
            .collect()
    }

    pub fn patch_between(
        &self,
        path: &Path,
        before: Option<Vec<u8>>,
        after: Option<Vec<u8>>,
    ) -> Result<FilePatch> {
        let name = self.relative(path);
        ensure!(before != after, "This commit has not changed {name}.");
        let version = |content: Option<Vec<u8>>| {
            content.map(|content| VersionToShelve {
                path: path.to_path_buf(),
                content,
                is_executable: false,
            })
        };
        self.text_patch(version(before).as_ref(), version(after).as_ref())
            .with_context(|| format!("{name} is not text, so a patch cannot hold it."))
    }

    /// The files that a change of these shelved files writes or removes.
    pub fn paths_of(&self, files: &[ShelvedFile]) -> Result<Vec<PathBuf>> {
        let mut paths = BTreeSet::new();
        for file in files {
            let (before, after) = match file {
                ShelvedFile::Text(patch) => (Some(&patch.before), Some(&patch.after)),
                ShelvedFile::Binary(binary) => (binary.before.as_ref(), binary.after.as_ref()),
            };
            for path in [before, after].into_iter().flatten() {
                paths.insert(self.path_in_project(path)?);
            }
        }
        Ok(paths.into_iter().collect())
    }

    /// Finds the folder and the number of leading folders to leave out with which the paths of the
    /// patches fit to the files of the project. Gives the patches with paths from the project folder.
    pub async fn locate(&self, fs: &dyn Fs, patches: Vec<FilePatch>) -> Result<Vec<FilePatch>> {
        ensure!(!patches.is_empty(), "There is no patch in this text.");
        let mut best: Option<(usize, usize, &PathBuf)> = None;
        // The project folder is the last root and the one that a JetBrains IDE starts from.
        for left_out in 0..=MAXIMUM_LEFT_OUT_FOLDERS {
            for root in self.roots.iter().rev() {
                let mut found = 0;
                for patch in &patches {
                    let is_new = patch.kind == PatchKind::Added;
                    let Some(path) = without_folders(&patch.before, left_out) else {
                        continue;
                    };
                    let path = normalize_path(&root.join(path));
                    let is_there = if is_new {
                        path.parent().is_some_and(|folder| fs.path_exists(folder))
                    } else {
                        fs.path_exists(&path)
                    };
                    found += usize::from(is_there);
                }
                if found > best.map_or(0, |(found, _, _)| found) {
                    best = Some((found, left_out, root));
                }
            }
        }
        let is_all_new = patches.iter().all(|patch| patch.kind == PatchKind::Added);
        let (left_out, root) = match best {
            Some((_, left_out, root)) => (left_out, root),
            None if is_all_new => (0, &self.project_root),
            None => bail!(
                "None of the files of this patch is in the project, for example {}.",
                patches
                    .first()
                    .map(|patch| patch.before.as_str())
                    .unwrap_or_default()
            ),
        };
        patches
            .into_iter()
            .map(|mut patch| {
                for path in [&mut patch.before, &mut patch.after] {
                    let located = without_folders(path, left_out)
                        .with_context(|| format!("{path} does not fit to the other files"))?;
                    let located = self.relative(&normalize_path(&root.join(located)));
                    self.path_in_project(&located)?;
                    *path = located;
                }
                Ok(patch)
            })
            .collect()
    }

    /// Puts patches on the shelf as they are, without looking at the working tree.
    pub async fn import(
        &self,
        fs: &dyn Fs,
        description: &str,
        patches: &[FilePatch],
    ) -> Result<()> {
        ensure!(!patches.is_empty(), "There is no patch in this file.");
        self.ensure_folder(fs).await?;
        let (name, folder) = self.free_name(fs, description).await?;
        fs.create_dir(&folder)
            .await
            .with_context(|| format!("{} cannot be created", folder.display()))?;
        let list_file = self.folder.join(format!("{name}.xml"));
        let result = self
            .write_import(fs, description, &name, &folder, &list_file, patches)
            .await;
        if result.is_err() {
            self.remove_files(fs, &list_file, &folder).await.log_err();
        }
        result
    }

    async fn write_import(
        &self,
        fs: &dyn Fs,
        description: &str,
        name: &str,
        folder: &Path,
        list_file: &Path,
        patches: &[FilePatch],
    ) -> Result<()> {
        let patch_file = folder.join(PATCH_FILE);
        fs.write(&patch_file, patch::write(patches).as_bytes())
            .await?;
        let root = self.list_element(name, description, &patch_file, false);
        fs.write(
            list_file,
            IdeaDocument::create(&root)?.into_text().as_bytes(),
        )
        .await?;
        let list = self
            .load_list(fs, list_file)
            .await?
            .context("the new list cannot be read")?;
        ensure!(
            list.files.len() == patches.len(),
            "the new list is not complete"
        );
        Ok(())
    }

    fn list_element(
        &self,
        name: &str,
        description: &str,
        patch_file: &Path,
        is_unshelved: bool,
    ) -> NewElement {
        NewElement::new("changelist")
            .attribute("name", name)
            .attribute("date", now().to_string())
            .attribute("recycled", is_unshelved.to_string())
            .child(option(PATH, &self.collapsed(patch_file)))
            .child(option(DESCRIPTION, &description.replace('\n', " ")))
    }

    async fn ensure_folder(&self, fs: &dyn Fs) -> Result<()> {
        let idea_folder = self.project_root.join(".idea");
        if self.folder.starts_with(&idea_folder) && !fs.is_dir(&idea_folder).await {
            fs.create_dir(&idea_folder).await?;
            // Otherwise Git would show the shelf as new files.
            fs.write(
                &idea_folder.join(".gitignore"),
                NEW_FOLDER_GITIGNORE.as_bytes(),
            )
            .await?;
        }
        Ok(())
    }

    fn text_patch(
        &self,
        before: Option<&VersionToShelve>,
        after: Option<&VersionToShelve>,
    ) -> Option<FilePatch> {
        let new = match after {
            Some(after) => Some(FileText::decode(&after.content, None)?),
            None => None,
        };
        let charset = new.as_ref().map(|new| new.encoding.name());
        let old = match before {
            Some(before) => Some(FileText::decode(&before.content, charset)?),
            None => None,
        };
        let main = new.as_ref().or(old.as_ref())?;
        for text in [&old, &new].into_iter().flatten() {
            // JetBrains would break the line at such a character.
            if with_unix_line_breaks(&text.text).contains('\r') || text.encoding != main.encoding {
                return None;
            }
        }
        let path =
            |version: Option<&VersionToShelve>| version.map(|version| self.relative(&version.path));
        let before_path = path(before.or(after))?;
        let after_path = path(after.or(before))?;
        if [&before_path, &after_path]
            .into_iter()
            .any(|path| path.contains(['\t', '\n', '\r', '"']))
        {
            return None;
        }
        let mut patch = FilePatch::between(
            &before_path,
            &after_path,
            old.as_ref().map(|old| old.text.as_str()),
            new.as_ref().map(|new| new.text.as_str()),
        );
        patch.charset = Some(main.encoding.name().to_string());
        patch.is_executable = after
            .or(before)
            .is_some_and(|version| version.is_executable);
        if patch.kind == PatchKind::Added {
            patch.form = Some(FileForm {
                windows_line_breaks: main.uses_windows_line_breaks(),
                has_bom: main.has_bom,
            });
        }
        Some(patch)
    }

    fn collapsed(&self, path: &Path) -> String {
        self.macros.collapse(&path.to_string_lossy())
    }

    async fn free_name(&self, fs: &dyn Fs, description: &str) -> Result<(String, PathBuf)> {
        let base = file_name_for(description);
        for number in 0..10_000 {
            let name = if number == 0 {
                base.clone()
            } else {
                format!("{base}{number}")
            };
            let folder = self.folder.join(&name);
            if fs.metadata(&folder).await?.is_none()
                && fs
                    .metadata(&self.folder.join(format!("{name}.xml")))
                    .await?
                    .is_none()
            {
                return Ok((name, folder));
            }
        }
        bail!("the shelf has too many lists with this name")
    }

    async fn remove_files(&self, fs: &dyn Fs, list_file: &Path, folder: &Path) -> Result<()> {
        // The path of the folder can come from the file of a list, so it is not trusted.
        ensure!(
            folder.parent() == Some(self.folder.as_path()),
            "{} is not in the shelf",
            folder.display()
        );
        fs.remove_file(
            list_file,
            RemoveOptions {
                recursive: false,
                ignore_if_not_exists: true,
            },
        )
        .await?;
        fs.remove_dir(
            folder,
            RemoveOptions {
                recursive: true,
                ignore_if_not_exists: true,
            },
        )
        .await
    }

    pub async fn rename(&self, fs: &dyn Fs, list: &ShelvedList, description: &str) -> Result<()> {
        let description = description.trim();
        ensure!(!description.is_empty(), "A shelved list needs a name.");
        self.edit(fs, list, |document| {
            let existing = {
                let tree = document.tree()?;
                option_element(tree.root_element(), DESCRIPTION).map(ElementPath::of)
            };
            match existing {
                Some(element) => document.set_attribute(&element, "value", description),
                None => document
                    .add_element(&ElementPath::root(), &option(DESCRIPTION, description))
                    .map(|_| ()),
            }
        })
        .await
    }

    /// Marks the list as deleted, like a JetBrains IDE does. It can be restored.
    pub async fn set_deleted(
        &self,
        fs: &dyn Fs,
        list: &ShelvedList,
        is_deleted: bool,
    ) -> Result<()> {
        self.edit(fs, list, |document| {
            let root = ElementPath::root();
            if is_deleted {
                document.set_attribute(&root, "deleted", "true")?;
            } else {
                document.remove_attribute(&root, "deleted")?;
                document.set_attribute(&root, "recycled", "false")?;
            }
            document.set_attribute(&root, "date", &now().to_string())
        })
        .await
    }

    pub async fn set_unshelved(&self, fs: &dyn Fs, list: &ShelvedList) -> Result<()> {
        self.edit(fs, list, |document| {
            document.set_attribute(&ElementPath::root(), "recycled", "true")
        })
        .await
    }

    /// Takes these files out of a list after they were unshelved. They get a list of their own among
    /// those that were unshelved before, like in a JetBrains IDE, so that nothing leaves the shelf for
    /// good.
    pub async fn keep_rest(
        &self,
        fs: &dyn Fs,
        list: &ShelvedList,
        unshelved: &[ShelvedFile],
    ) -> Result<()> {
        if list.is_unshelved || list.is_deleted {
            return Ok(());
        }
        let current = self
            .load_list(fs, &list.file)
            .await?
            .context("the list is not on the shelf any more")?;
        ensure!(
            current.problem.is_none() && current.files == list.files,
            "the list was changed at the same time"
        );
        let (taken, rest): (Vec<_>, Vec<_>) = list
            .files
            .iter()
            .cloned()
            .partition(|file| unshelved.contains(file));
        if rest.is_empty() {
            return self.set_unshelved(fs, list).await;
        }
        ensure!(!taken.is_empty(), "the files are not in the list any more");
        let list_folder = list
            .patch_file
            .parent()
            .filter(|folder| folder.parent() == Some(self.folder.as_path()))
            .context("the list has no folder in the shelf")?;

        let patches_in = |files: &[ShelvedFile]| -> Vec<FilePatch> {
            files
                .iter()
                .filter_map(|file| match file {
                    ShelvedFile::Text(patch) => Some(patch.clone()),
                    ShelvedFile::Binary(_) => None,
                })
                .collect()
        };
        let taken_patches = patches_in(&taken);
        let text = fs.load(&list.patch_file).await?;
        let copied_text = patch::without(&text, &patches_in(&rest))?;

        // The copy comes first. When something fails after it, the files are there twice.
        self.write_unshelved_copy(fs, &list.description, &taken, &copied_text)
            .await?;
        let taken_binaries: Vec<PathBuf> = taken
            .iter()
            .filter_map(|file| match file {
                ShelvedFile::Binary(binary) => binary.content.clone(),
                ShelvedFile::Text(_) => None,
            })
            .filter(|content| {
                !rest.iter().any(|file| match file {
                    ShelvedFile::Binary(binary) => binary.content.as_ref() == Some(content),
                    ShelvedFile::Text(_) => false,
                })
            })
            .collect();
        self.edit(fs, list, |document| {
            let elements = {
                let tree = document.tree()?;
                // The binary files are listed in the order of these elements.
                let binaries = list
                    .files
                    .iter()
                    .filter(|file| matches!(file, ShelvedFile::Binary(_)));
                element_children(tree.root_element())
                    .filter(|child| child.has_tag_name("binary"))
                    .zip(binaries)
                    .filter(|(_, file)| taken.contains(file))
                    .map(|(element, _)| ElementPath::of(element))
                    .collect::<Vec<_>>()
            };
            if elements.is_empty() {
                return Ok(());
            }
            document.remove_elements(&elements)
        })
        .await?;
        if !taken_patches.is_empty() {
            let text = patch::without(&fs.load(&list.patch_file).await?, &taken_patches)?;
            fs.atomic_write(list.patch_file.clone(), text)
                .await
                .with_context(|| format!("{} cannot be written", list.patch_file.display()))?;
        }
        for content in taken_binaries {
            // The path comes from the file of the list, so it is not trusted.
            if content.parent() == Some(list_folder) {
                fs.remove_file(
                    &content,
                    RemoveOptions {
                        recursive: false,
                        ignore_if_not_exists: true,
                    },
                )
                .await
                .log_err();
            }
        }
        Ok(())
    }

    async fn write_unshelved_copy(
        &self,
        fs: &dyn Fs,
        description: &str,
        files: &[ShelvedFile],
        // Of the files with text, as they were written, because a JetBrains IDE puts more into a patch
        // than Feather reads.
        patch_text: &str,
    ) -> Result<()> {
        let (name, folder) = self.free_name(fs, description).await?;
        fs.create_dir(&folder)
            .await
            .with_context(|| format!("{} cannot be created", folder.display()))?;
        let list_file = self.folder.join(format!("{name}.xml"));
        let result: Result<()> = async {
            let patch_file = folder.join(PATCH_FILE);
            let mut root = self.list_element(&name, description, &patch_file, true);
            for file in files {
                let ShelvedFile::Binary(binary) = file else {
                    continue;
                };
                let mut element = NewElement::new("binary");
                if let Some(before) = &binary.before {
                    element = element.child(option(BEFORE_PATH, before));
                }
                if let Some(after) = &binary.after {
                    element = element.child(option(AFTER_PATH, after));
                }
                if let Some(content) = &binary.content {
                    let bytes = fs
                        .load_bytes(content)
                        .await
                        .with_context(|| format!("{} is missing", content.display()))?;
                    let copy = free_file(fs, &folder, Path::new(file.path())).await;
                    fs.write(&copy, &bytes).await?;
                    element = element.child(option(SHELVED_PATH, &self.collapsed(&copy)));
                }
                root = root.child(element);
            }
            fs.write(&patch_file, patch_text.as_bytes()).await?;
            fs.write(
                &list_file,
                IdeaDocument::create(&root)?.into_text().as_bytes(),
            )
            .await?;
            let copy = self
                .load_list(fs, &list_file)
                .await?
                .context("the list of the unshelved files cannot be read")?;
            let texts = |files: &[ShelvedFile]| -> Vec<ShelvedFile> {
                files
                    .iter()
                    .filter(|file| matches!(file, ShelvedFile::Text(_)))
                    .cloned()
                    .collect()
            };
            ensure!(
                copy.problem.is_none()
                    && copy.files.len() == files.len()
                    && texts(&copy.files) == texts(files),
                "the list of the unshelved files is not complete"
            );
            Ok(())
        }
        .await;
        if result.is_err() {
            self.remove_files(fs, &list_file, &folder).await.log_err();
        }
        result
    }

    pub async fn delete_for_good(&self, fs: &dyn Fs, list: &ShelvedList) -> Result<()> {
        let folder = list
            .patch_file
            .parent()
            .context("the list has no folder in the shelf")?;
        self.remove_files(fs, &list.file, folder).await
    }

    async fn edit(
        &self,
        fs: &dyn Fs,
        list: &ShelvedList,
        change: impl Fn(&mut IdeaDocument) -> Result<()>,
    ) -> Result<()> {
        let mut document = IdeaDocument::parse(fs.load(&list.file).await?)?;
        change(&mut document)?;
        fs.atomic_write(list.file.clone(), document.into_text())
            .await
            .with_context(|| format!("{} cannot be written", list.file.display()))
    }

    /// Puts files of a list back into the working tree: all of them, or none when one has no place.
    /// `has_changes` says whether Git shows a change of a file. Gives the files that were written.
    pub async fn unshelve(
        &self,
        fs: &dyn Fs,
        files: &[ShelvedFile],
        has_changes: impl Fn(&Path) -> bool,
    ) -> Result<Vec<PathBuf>> {
        let mut originals: BTreeMap<PathBuf, Option<Vec<u8>>> = BTreeMap::new();
        let mut results: BTreeMap<PathBuf, Option<Vec<u8>>> = BTreeMap::new();
        let mut executables = Vec::new();
        let mut conflicts = Vec::new();
        for file in files {
            let (before, after) = match file {
                ShelvedFile::Text(patch) => (Some(&patch.before), Some(&patch.after)),
                ShelvedFile::Binary(binary) => (binary.before.as_ref(), binary.after.as_ref()),
            };
            let before = before.map(|path| self.path_in_project(path)).transpose()?;
            let after = after.map(|path| self.path_in_project(path)).transpose()?;
            for path in [&before, &after].into_iter().flatten() {
                if !results.contains_key(path) {
                    let content = read_if_exists(fs, path).await?;
                    originals.insert(path.clone(), content.clone());
                    results.insert(path.clone(), content);
                }
            }
            let result = match file {
                ShelvedFile::Text(patch) => apply_text(patch, &before, &after, &mut results),
                ShelvedFile::Binary(binary) => {
                    let content = match &binary.content {
                        Some(path) => Some(
                            fs.load_bytes(path)
                                .await
                                .with_context(|| format!("{} is missing", path.display()))?,
                        ),
                        None => None,
                    };
                    apply_binary(content, &before, &after, &mut results, &has_changes)
                }
            };
            match result {
                Ok(()) => {
                    if let (ShelvedFile::Text(patch), Some(after)) = (file, after)
                        && patch.kind == PatchKind::Added
                        && patch.is_executable
                    {
                        executables.push(after);
                    }
                }
                Err(hunks) => conflicts.push(Conflict {
                    path: file.path().to_string(),
                    hunks,
                }),
            }
        }
        if !conflicts.is_empty() {
            return Err(anyhow!(Conflicts(conflicts)));
        }

        let changed: Vec<(PathBuf, Option<Vec<u8>>)> = results
            .into_iter()
            .filter(|(path, content)| originals.get(path) != Some(content))
            .collect();
        write_all(fs, &changed, &originals).await?;
        for path in executables {
            make_executable(&path)?;
        }
        Ok(changed.into_iter().map(|(path, _)| path).collect())
    }

    fn path_in_project(&self, path: &str) -> Result<PathBuf> {
        ensure!(!path.is_empty(), "the shelved list names no file");
        let resolved = normalize_path(&self.project_root.join(path));
        ensure!(
            self.roots.iter().any(|root| resolved.starts_with(root)),
            "{path} is outside the project"
        );
        Ok(resolved)
    }
}

/// Writes all files, and puts back what was there when one of them cannot be written.
pub async fn write_all(
    fs: &dyn Fs,
    changes: &[(PathBuf, Option<Vec<u8>>)],
    originals: &BTreeMap<PathBuf, Option<Vec<u8>>>,
) -> Result<()> {
    for (path, _) in changes {
        let original = originals.get(path).cloned().flatten();
        ensure!(
            read_if_exists(fs, path).await? == original,
            "{} was changed at the same time. Try again.",
            path.display()
        );
    }
    for (index, (path, content)) in changes.iter().enumerate() {
        let Err(error) = write_or_remove(fs, path, content.as_deref()).await else {
            continue;
        };
        let mut problems = Vec::new();
        for (path, _) in changes.iter().take(index + 1) {
            let original = originals.get(path).cloned().flatten();
            if let Err(error) = write_or_remove(fs, path, original.as_deref()).await {
                problems.push(format!("{}: {error:#}", path.display()));
            }
        }
        let error = error.context(format!("{} cannot be written", path.display()));
        return Err(if problems.is_empty() {
            error.context("Nothing was changed")
        } else {
            error.context(format!(
                "These files could not be put back:\n{}",
                problems.join("\n")
            ))
        });
    }
    Ok(())
}

async fn write_or_remove(fs: &dyn Fs, path: &Path, content: Option<&[u8]>) -> Result<()> {
    match content {
        Some(content) => {
            if let Some(folder) = path.parent()
                && !fs.is_dir(folder).await
            {
                fs.create_dir(folder).await?;
            }
            fs.write(path, content).await
        }
        None => {
            fs.remove_file(
                path,
                RemoveOptions {
                    recursive: false,
                    ignore_if_not_exists: true,
                },
            )
            .await
        }
    }
}

pub async fn read_if_exists(fs: &dyn Fs, path: &Path) -> Result<Option<Vec<u8>>> {
    match fs.metadata(path).await? {
        Some(metadata) if metadata.is_dir => bail!("{} is a folder", path.display()),
        Some(_) => fs
            .load_bytes(path)
            .await
            .map(Some)
            .with_context(|| format!("{} cannot be read", path.display())),
        None => Ok(None),
    }
}

fn problem(text: &str) -> Vec<FailedHunk> {
    vec![FailedHunk {
        line: 0,
        text: text.to_string(),
    }]
}

fn apply_text(
    patch: &FilePatch,
    before: &Option<PathBuf>,
    after: &Option<PathBuf>,
    results: &mut BTreeMap<PathBuf, Option<Vec<u8>>>,
) -> Result<(), Vec<FailedHunk>> {
    let (Some(before), Some(after)) = (before, after) else {
        return Err(problem("The shelf names no file."));
    };
    let content = |path: &PathBuf| results.get(path).cloned().flatten();
    let is_renamed = before != after && patch.kind == PatchKind::Modified;
    let source = match patch.kind {
        PatchKind::Added => after,
        // The file can have its new name already.
        _ if is_renamed && content(before).is_none() && content(after).is_some() => after,
        _ => before,
    };
    if is_renamed && source == before && content(after).is_some() {
        return Err(problem("There is already a file with the new name."));
    }
    let result = patch.apply(content(source).as_deref())?;
    if is_renamed {
        results.insert(before.clone(), None);
    }
    let target = if patch.kind == PatchKind::Deleted {
        before
    } else {
        after
    };
    results.insert(target.clone(), result);
    Ok(())
}

fn apply_binary(
    content: Option<Vec<u8>>,
    before: &Option<PathBuf>,
    after: &Option<PathBuf>,
    results: &mut BTreeMap<PathBuf, Option<Vec<u8>>>,
    has_changes: &impl Fn(&Path) -> bool,
) -> Result<(), Vec<FailedHunk>> {
    let target = after.as_ref().or(before.as_ref());
    let Some(target) = target else {
        return Err(problem("The shelf names no file."));
    };
    let current = results.get(target).cloned().flatten();
    if current == content {
        return Ok(());
    }
    // A binary file replaces the whole file, so it must not take other work with it.
    if current.is_some() && (before.is_none() || has_changes(target)) {
        return Err(problem(
            "The file has other changes, which the shelved file would replace.",
        ));
    }
    if let (Some(before), Some(after)) = (before, after)
        && before != after
    {
        if current.is_some() || has_changes(before) {
            return Err(problem("The file cannot get its new name."));
        }
        results.insert(before.clone(), None);
    }
    results.insert(target.clone(), content);
    Ok(())
}

/// Whether the patch turns what stays in the working tree back into what was there.
fn restores(patch: &FilePatch, file: &FileToShelve, rest: Option<&[u8]>) -> bool {
    let expected = file.after.as_ref().map(|after| after.content.as_slice());
    let rest = if patch.kind == PatchKind::Added {
        None
    } else {
        rest
    };
    match (patch.apply(rest), expected) {
        (Ok(Some(content)), Some(expected)) => {
            content == expected
                || file.is_converted
                    && patch.kind == PatchKind::Modified
                    && unified(&content).is_some_and(|content| Some(content) == unified(expected))
        }
        (Ok(None), None) => true,
        _ => false,
    }
}

fn unified(content: &[u8]) -> Option<String> {
    FileText::decode(content, None).map(|file| with_unix_line_breaks(&file.text))
}

/// Joins a deleted and a new file of the same content, or nearly the same, to a renamed file.
pub fn join_renamed(files: Vec<FileToShelve>) -> Vec<FileToShelve> {
    const MAXIMUM_PAIRS: usize = 400;
    let (deleted, others): (Vec<_>, Vec<_>) = files
        .into_iter()
        .partition(|file| file.before.is_some() && file.after.is_none());
    let (added, mut joined): (Vec<_>, Vec<_>) =
        others.into_iter().partition(|file| file.before.is_none());
    if deleted.len() * added.len() > MAXIMUM_PAIRS {
        joined.extend(deleted);
        joined.extend(added);
        return joined;
    }
    let mut added: Vec<Option<FileToShelve>> = added.into_iter().map(Some).collect();
    for mut deleted in deleted {
        let best = added
            .iter()
            .enumerate()
            .filter_map(|(index, added)| {
                let old = deleted.before.as_ref()?;
                let new = added.as_ref()?.after.as_ref()?;
                (old.is_executable == new.is_executable)
                    .then(|| (similarity(&old.content, &new.content), index))
            })
            .filter(|(similarity, _)| *similarity >= 50)
            .max_by_key(|(similarity, index)| (*similarity, std::cmp::Reverse(*index)));
        if let Some((_, index)) = best
            && let Some(added) = added.get_mut(index).and_then(Option::take)
        {
            deleted.after = added.after;
            deleted.is_converted |= added.is_converted;
        }
        joined.push(deleted);
    }
    joined.extend(added.into_iter().flatten());
    joined
}

/// In percent, like Git's.
fn similarity(old: &[u8], new: &[u8]) -> usize {
    if old == new {
        return if old.is_empty() { 0 } else { 100 };
    }
    let (Some(old), Some(new)) = (unified(old), unified(new)) else {
        return 0;
    };
    let total = split_lines(&old).len().max(split_lines(&new).len());
    let changed: usize = changed_ranges(&old, &new)
        .into_iter()
        .map(|(old, new)| old.len().max(new.len()))
        .sum();
    (total.saturating_sub(changed) * 100)
        .checked_div(total)
        .unwrap_or(0)
}

fn without_folders(path: &str, count: usize) -> Option<&str> {
    (0..count).try_fold(path, |path, _| path.split_once('/').map(|(_, rest)| rest))
}

fn option(name: &str, value: &str) -> NewElement {
    NewElement::new("option")
        .attribute("name", name)
        .attribute("value", value)
}

fn option_element<'a, 'input>(parent: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    element_children(parent)
        .find(|child| child.has_tag_name("option") && child.attribute("name") == Some(name))
}

fn field(parent: Node, name: &str) -> Option<String> {
    option_element(parent, name)?
        .attribute("value")
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn custom_shelf_folder(workspace: &IdeaDocument) -> Option<String> {
    let tree = workspace.tree().ok()?;
    let component = find_component(tree.root_element(), "VcsManagerConfiguration")?;
    if field(component, "USE_CUSTOM_SHELF_PATH").as_deref() != Some("true") {
        return None;
    }
    field(component, "CUSTOM_SHELF_PATH")
}

/// The name of the folder and of the file, made from the description like a JetBrains IDE does.
fn file_name_for(description: &str) -> String {
    let name: String = description
        .trim()
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '-' | '_' | '(' | ')') {
                character
            } else {
                '_'
            }
        })
        .take(MAXIMUM_NAME_LENGTH)
        .collect();
    if name.trim_matches('_').is_empty() {
        "Changes".to_string()
    } else {
        // Windows refuses a name such as `nul`.
        let is_reserved = ["con", "prn", "aux", "nul"]
            .iter()
            .any(|reserved| name.eq_ignore_ascii_case(reserved))
            || (name.len() == 4
                && ["com", "lpt"].iter().any(|port| {
                    name.get(..3)
                        .is_some_and(|start| start.eq_ignore_ascii_case(port))
                }));
        if is_reserved {
            format!("{name}_")
        } else {
            name
        }
    }
}

async fn free_file(fs: &dyn Fs, folder: &Path, original: &Path) -> PathBuf {
    let stem = original
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = original
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    let mut number = 0;
    loop {
        let name = if number == 0 {
            format!("{stem}{extension}")
        } else {
            format!("{stem}{number}{extension}")
        };
        let path = folder.join(name);
        if !fs.path_exists(&path) {
            return path;
        }
        number += 1;
    }
}

fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    std::fs::set_permissions(path, permissions)?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
