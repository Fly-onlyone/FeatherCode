//! Feather: `.idea/workspace.xml`, the file in which JetBrains IDEs keep what belongs to one user.
//! They rewrite it all the time, so nothing here is remembered: each change starts from the file as
//! it is on disk. The files with run configurations are changed in the same way.

use crate::idea::IDEA_FOLDER;
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashMap;
use feather_idea::{IdeaDocument, NEW_FOLDER_GITIGNORE};
use fs::Fs;
use parking_lot::Mutex;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

const WORKSPACE_FILE: &str = ".idea/workspace.xml";
const MAX_ATTEMPTS: usize = 5;

/// `None` when the project has no such file.
pub async fn read(fs: &dyn Fs, project_root: &Path) -> Result<Option<IdeaDocument>> {
    read_file(fs, project_root, WORKSPACE_FILE).await
}

/// Changes the newest content of the file. `change` runs again when another program writes the file
/// in the meantime. Nothing is written when it fails, when it changes nothing, and for a file that
/// cannot be parsed.
pub async fn edit(
    fs: &dyn Fs,
    project_root: &Path,
    change: impl Fn(&mut IdeaDocument) -> Result<()>,
) -> Result<()> {
    edit_file(
        fs,
        project_root,
        WORKSPACE_FILE,
        IdeaDocument::new_project,
        change,
    )
    .await
}

/// [`read`] for any file, which is named by its path below the project with `/`.
pub async fn read_file(
    fs: &dyn Fs,
    project_root: &Path,
    file: &str,
) -> Result<Option<IdeaDocument>> {
    match load(fs, &project_root.join(file), file).await? {
        Some(text) if !text.trim().is_empty() => Ok(Some(parse(text, file)?)),
        _ => Ok(None),
    }
}

/// [`edit`] for any file. `new_document` gives the content of a file that is missing or empty.
pub async fn edit_file(
    fs: &dyn Fs,
    project_root: &Path,
    file: &str,
    new_document: impl Fn() -> Result<IdeaDocument>,
    change: impl Fn(&mut IdeaDocument) -> Result<()>,
) -> Result<()> {
    let path = project_root.join(file);
    let lock = lock_of(fs, &path);
    let _guard = lock.lock().await;
    for _ in 0..MAX_ATTEMPTS {
        let text = load(fs, &path, file).await?;
        let mut document = match &text {
            Some(text) if !text.trim().is_empty() => parse(text.clone(), file)?,
            _ => new_document()?,
        };
        let previous = document.clone();
        change(&mut document)?;
        if document == previous {
            return Ok(());
        }
        ensure_encoding(document.text(), file)?;
        if text.is_none() {
            create_folder(fs, project_root, file).await?;
        }
        if load(fs, &path, file).await? != text {
            continue;
        }
        return fs
            .atomic_write(path, document.into_text())
            .await
            .with_context(|| format!("Failed to write {file}"));
    }
    bail!("{file} is written by another program all the time, try again later")
}

fn parse(text: String, file: &str) -> Result<IdeaDocument> {
    IdeaDocument::parse(text).with_context(|| format!("Failed to read {file}"))
}

async fn load(fs: &dyn Fs, path: &Path, file: &str) -> Result<Option<String>> {
    match fs.metadata(path).await? {
        None => Ok(None),
        Some(metadata) => {
            ensure!(!metadata.is_dir, "{file} is a folder");
            fs.load(path)
                .await
                .map(Some)
                .with_context(|| format!("Failed to read {file}"))
        }
    }
}

/// The text is written as UTF-8, which is what JetBrains IDEs write too.
fn ensure_encoding(text: &str, file: &str) -> Result<()> {
    let declaration = text
        .trim_start_matches('\u{feff}')
        .strip_prefix("<?xml")
        .and_then(|rest| rest.split_once("?>"))
        .map_or("", |(declaration, _)| declaration)
        .to_ascii_lowercase();
    ensure!(
        text.is_ascii() || !declaration.contains("encoding") || declaration.contains("utf-8"),
        "{file} declares another encoding than UTF-8"
    );
    Ok(())
}

async fn create_folder(fs: &dyn Fs, project_root: &Path, file: &str) -> Result<()> {
    let idea_folder = project_root.join(IDEA_FOLDER);
    let Some((folder, _)) = file.rsplit_once('/') else {
        return Ok(());
    };
    let is_new = folder.starts_with(IDEA_FOLDER) && !fs.is_dir(&idea_folder).await;
    fs.create_dir(&project_root.join(folder))
        .await
        .with_context(|| format!("Failed to create the folder {folder}"))?;
    if is_new {
        fs.atomic_write(
            idea_folder.join(".gitignore"),
            NEW_FOLDER_GITIGNORE.to_string(),
        )
        .await
        .context("Failed to create .idea/.gitignore")?;
    }
    Ok(())
}

/// The parts of Feather that share the file take turns, because one could otherwise write between
/// the last look at the file and the write of the other. Tests have one file system each.
fn lock_of(fs: &dyn Fs, path: &Path) -> Arc<futures::lock::Mutex<()>> {
    type Locks = HashMap<(usize, PathBuf), Arc<futures::lock::Mutex<()>>>;
    static LOCKS: LazyLock<Mutex<Locks>> = LazyLock::new(Mutex::default);
    let file_system = std::ptr::from_ref(fs).cast::<()>().addr();
    LOCKS
        .lock()
        .entry((file_system, path.to_path_buf()))
        .or_default()
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use feather_idea::NewElement;
    use fs::FakeFs;
    use futures::FutureExt as _;
    use gpui::TestAppContext;
    use serde_json::json;
    use std::cell::Cell;
    use util::path;

    const FILE: &str = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<project version=\"4\">\r\n  <component name=\"A\"><x  y = '1'/></component>\r\n</project>\r\n";

    async fn project(content: Option<&str>, cx: &mut TestAppContext) -> Arc<FakeFs> {
        let fs = FakeFs::new(cx.executor());
        let tree = match content {
            Some(content) => json!({ ".idea": { "workspace.xml": content } }),
            None => json!({}),
        };
        fs.insert_tree(path!("/project"), tree).await;
        fs
    }

    async fn text(fs: &FakeFs) -> Option<String> {
        fs.load(path!("/project/.idea/workspace.xml").as_ref())
            .await
            .ok()
    }

    fn add_component(document: &mut IdeaDocument, name: &str) -> Result<()> {
        document.find_or_create_component(name).map(|_| ())
    }

    #[gpui::test]
    async fn an_edit_keeps_all_other_bytes(cx: &mut TestAppContext) {
        let fs = project(Some(FILE), cx).await;
        edit(&*fs, path!("/project").as_ref(), |document| {
            add_component(document, "B")
        })
        .await
        .unwrap();
        assert_eq!(
            text(&fs).await.unwrap(),
            FILE.replace(
                "</component>\r\n",
                "</component>\r\n  <component name=\"B\" />\r\n"
            )
        );
    }

    #[gpui::test]
    async fn nothing_is_written_without_a_change(cx: &mut TestAppContext) {
        let fs = project(None, cx).await;
        let root = Path::new(path!("/project"));
        assert!(read(&*fs, root).await.unwrap().is_none());
        edit(&*fs, root, |_| Ok(())).await.unwrap();
        assert_eq!(text(&fs).await, None);
        assert!(!fs.is_dir(path!("/project/.idea").as_ref()).await);

        let fs = project(Some(FILE), cx).await;
        let error = edit(&*fs, root, |document| {
            add_component(document, "B")?;
            bail!("no")
        })
        .await;
        assert!(error.is_err());
        assert_eq!(text(&fs).await.as_deref(), Some(FILE));
    }

    #[gpui::test]
    async fn a_missing_file_is_created_with_its_folder(cx: &mut TestAppContext) {
        let fs = project(None, cx).await;
        let root = Path::new(path!("/project"));
        edit(&*fs, root, |document| add_component(document, "B"))
            .await
            .unwrap();
        assert_eq!(
            text(&fs).await.unwrap(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project version=\"4\">\n  <component name=\"B\" />\n</project>"
        );
        let gitignore = fs
            .load(path!("/project/.idea/.gitignore").as_ref())
            .await
            .unwrap();
        assert!(gitignore.contains("/workspace.xml"));
        assert!(read(&*fs, root).await.unwrap().is_some());
    }

    #[gpui::test]
    async fn a_file_that_does_not_parse_is_never_written(cx: &mut TestAppContext) {
        let root = Path::new(path!("/project"));
        for content in ["<project>", "<<<<<<< a\n<project/>\n>>>>>>> b\n"] {
            let fs = project(Some(content), cx).await;
            let result = edit(&*fs, root, |document| add_component(document, "B")).await;
            assert!(result.is_err());
            assert!(read(&*fs, root).await.is_err());
            assert_eq!(text(&fs).await.as_deref(), Some(content));
        }
    }

    #[gpui::test]
    async fn an_edit_starts_over_when_the_file_changes_in_between(cx: &mut TestAppContext) {
        let fs = project(Some(FILE), cx).await;
        let root = Path::new(path!("/project"));
        let runs = Cell::new(0);
        edit(&*fs, root, |document| {
            runs.set(runs.get() + 1);
            if runs.get() == 1 {
                let other = FILE.replace("name=\"A\"", "name=\"Other\"");
                fs.insert_file(path!("/project/.idea/workspace.xml"), other.into_bytes())
                    .now_or_never();
            }
            let root = feather_idea::ElementPath::root();
            document.add_element(&root, &NewElement::new("mine"))?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(runs.get(), 2);
        let text = text(&fs).await.unwrap();
        assert!(text.contains("name=\"Other\""));
        assert_eq!(text.matches("<mine />").count(), 1);
    }

    #[gpui::test]
    async fn edits_at_the_same_time_both_arrive(cx: &mut TestAppContext) {
        let fs = project(Some(FILE), cx).await;
        let root = Path::new(path!("/project"));
        let (first, second) = futures::join!(
            edit(&*fs, root, |document| add_component(document, "B")),
            edit(&*fs, root, |document| add_component(document, "C")),
        );
        first.unwrap();
        second.unwrap();
        let text = text(&fs).await.unwrap();
        assert!(text.contains("name=\"B\"") && text.contains("name=\"C\""));
    }
}
