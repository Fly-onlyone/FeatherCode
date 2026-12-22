//! Scratch files: files in Feather's data folder that belong to no project.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use anyhow::{Context as _, Result, anyhow, bail};
use fs::{CreateOptions, Fs, RemoveOptions, RenameOptions};
use futures::StreamExt as _;
use language::{LanguageName, LanguageRegistry};
use util::ResultExt as _;

use crate::create::check_file_component;

const STEM: &str = "scratch";
const MAX_SCRATCHES_OF_A_LANGUAGE: u32 = 10_000;
/// A larger file is listed without its first line, so that listing stays quick.
const MAX_HINT_FILE_BYTES: u64 = 256 * 1024;
const MAX_HINT_CHARACTERS: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScratchLanguage {
    pub name: LanguageName,
    /// The extension that gives a file this language again when it is opened later.
    pub extension: String,
}

fn extension_of(registry: &Arc<LanguageRegistry>, name: &LanguageName) -> Option<String> {
    let language = registry.available_language_for_name(name.as_ref())?;
    if language.hidden() {
        return None;
    }
    language
        .matcher()
        .path_suffixes
        .iter()
        .map(|suffix| suffix.trim_start_matches('.'))
        .find(|suffix| {
            let file_name = format!("{STEM}.{suffix}");
            check_file_component(&file_name).is_ok()
                && registry.language_for_file_path(Path::new(&file_name)) == Some(language.id())
        })
        .map(str::to_string)
}

/// The languages a scratch file can have, the last used one first.
pub fn scratch_languages(
    registry: &Arc<LanguageRegistry>,
    last_used: Option<&str>,
) -> Vec<ScratchLanguage> {
    let mut languages: Vec<ScratchLanguage> = registry
        .language_names()
        .into_iter()
        .filter_map(|name| {
            let extension = extension_of(registry, &name)?;
            Some(ScratchLanguage { name, extension })
        })
        .collect();
    languages.dedup_by(|a, b| a.name == b.name);
    if let Some(last_used) = last_used
        && let Some(index) = languages
            .iter()
            .position(|language| language.name.as_ref() == last_used)
    {
        let language = languages.remove(index);
        languages.insert(0, language);
    }
    languages
}

/// Creates `scratch.<extension>`, or `scratch_1.<extension>` and so on when that is taken.
pub async fn create_scratch(
    fs: &Arc<dyn Fs>,
    directory: &Path,
    extension: &str,
    content: &str,
) -> Result<PathBuf> {
    fs.create_dir(directory)
        .await
        .context("Failed to create the folder of the scratch files")?;
    for number in 0..MAX_SCRATCHES_OF_A_LANGUAGE {
        let file_name = if number == 0 {
            format!("{STEM}.{extension}")
        } else {
            format!("{STEM}_{number}.{extension}")
        };
        let path = directory.join(file_name);
        if fs.metadata(&path).await?.is_some() {
            continue;
        }
        // Fails when the file appeared in the meantime, so that nothing is overwritten.
        if let Err(error) = fs.create_file(&path, CreateOptions::default()).await {
            if fs.metadata(&path).await?.is_some() {
                continue;
            }
            return Err(error);
        }
        fs.write(&path, content.as_bytes())
            .await
            .context("Failed to write the scratch file")?;
        return Ok(path);
    }
    Err(anyhow!("There are too many scratch files"))
}

#[derive(Clone, Debug)]
pub struct Scratch {
    pub path: PathBuf,
    pub file_name: String,
    pub modified: SystemTime,
    pub first_line: String,
}

/// The scratch files, the newest first.
pub async fn list_scratches(fs: &Arc<dyn Fs>, directory: &Path) -> Result<Vec<Scratch>> {
    let mut scratches = Vec::new();
    if !fs.is_dir(directory).await {
        return Ok(scratches);
    }
    let mut entries = fs
        .read_dir(directory)
        .await
        .context("Failed to read the folder of the scratch files")?;
    while let Some(entry) = entries.next().await {
        let path = entry?;
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }
        let Some(metadata) = fs.metadata(&path).await.log_err().flatten() else {
            continue;
        };
        if metadata.is_dir {
            continue;
        }
        let first_line = if metadata.len <= MAX_HINT_FILE_BYTES {
            fs.load(&path)
                .await
                .log_err()
                .and_then(|content| {
                    content
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .map(|line| line.chars().take(MAX_HINT_CHARACTERS).collect())
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        scratches.push(Scratch {
            file_name: file_name.to_string(),
            modified: metadata.mtime.timestamp_for_user(),
            first_line,
            path,
        });
    }
    scratches.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    Ok(scratches)
}

/// The path a scratch file gets under a new name. It keeps its extension, and with it its
/// language, unless the new name has one of its own.
pub fn renamed_scratch_path(path: &Path, new_name: &str) -> Result<PathBuf> {
    let new_name = new_name.trim();
    if new_name.is_empty() {
        bail!("Enter a name");
    }
    let mut file_name = new_name.to_string();
    if Path::new(new_name).extension().is_none()
        && let Some(extension) = path.extension().and_then(|extension| extension.to_str())
    {
        file_name = format!("{file_name}.{extension}");
    }
    check_file_component(&file_name).map_err(|error| anyhow!(error))?;
    Ok(path.with_file_name(file_name))
}

pub async fn rename_scratch(fs: &Arc<dyn Fs>, path: &Path, target: &Path) -> Result<()> {
    if path == target {
        return Ok(());
    }
    // Windows finds the file itself under a name that differs only in case.
    let only_case =
        path.to_string_lossy().to_lowercase() == target.to_string_lossy().to_lowercase();
    if !only_case && fs.metadata(target).await?.is_some() {
        bail!(
            "A scratch file named “{}” already exists",
            target.file_name().unwrap_or_default().to_string_lossy()
        );
    }
    let options = RenameOptions {
        overwrite: only_case,
        ..RenameOptions::default()
    };
    fs.rename(path, target, options)
        .await
        .context("Failed to rename the scratch file")
}

/// Moves a scratch file to the recycle bin.
pub async fn delete_scratch(fs: &Arc<dyn Fs>, path: &Path) -> Result<()> {
    fs.trash(path, RemoveOptions::default())
        .await
        .map(|_| ())
        .context("Failed to move the scratch file to the recycle bin")
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::TestAppContext;
    use language::{Language, LanguageConfig, LanguageMatcher};
    use serde_json::json;
    use util::path;

    use super::*;

    fn language(name: &str, suffixes: &[&str]) -> Arc<Language> {
        Arc::new(Language::new(
            LanguageConfig {
                name: LanguageName::new(name),
                matcher: LanguageMatcher {
                    path_suffixes: suffixes
                        .iter()
                        .map(|suffix| suffix.to_string().into())
                        .collect(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            },
            None,
        ))
    }

    #[gpui::test]
    async fn test_last_used_language_comes_first(cx: &mut TestAppContext) {
        let registry = Arc::new(LanguageRegistry::test(cx.executor()));
        registry.add(language("Rust", &["rs"]));
        registry.add(language("Python", &["py"]));
        registry.add(language("Nameless", &[]));

        let names = |last_used| {
            scratch_languages(&registry, last_used)
                .into_iter()
                .map(|language| (language.name.to_string(), language.extension))
                .collect::<Vec<_>>()
        };
        let plain = ("Plain Text".to_string(), "txt".to_string());
        let python = ("Python".to_string(), "py".to_string());
        let rust = ("Rust".to_string(), "rs".to_string());
        assert_eq!(names(None), [plain.clone(), python.clone(), rust.clone()]);
        assert_eq!(names(Some("Rust")), [rust, plain, python]);
    }

    #[gpui::test]
    async fn test_numbering_listing_renaming_and_deleting(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/data"), json!({})).await;
        let fs_handle = fs.clone();
        let fs: Arc<dyn Fs> = fs;
        let directory = Path::new(path!("/data/scratches"));

        assert!(
            list_scratches(&fs, directory)
                .await
                .expect("no folder yet")
                .is_empty()
        );
        let first = create_scratch(&fs, directory, "rs", "\n  fn one() {}\n")
            .await
            .expect("created");
        let second = create_scratch(&fs, directory, "rs", "two")
            .await
            .expect("created");
        let python = create_scratch(&fs, directory, "py", "")
            .await
            .expect("created");
        assert_eq!(first, directory.join("scratch.rs"));
        assert_eq!(second, directory.join("scratch_1.rs"));
        assert_eq!(python, directory.join("scratch.py"));
        assert_eq!(fs.load(&first).await.expect("read"), "\n  fn one() {}\n");

        fs_handle.touch_path(&first).await;
        let listed = list_scratches(&fs, directory).await.expect("listed");
        assert_eq!(
            listed
                .iter()
                .map(|scratch| (scratch.file_name.as_str(), scratch.first_line.as_str()))
                .collect::<Vec<_>>(),
            [
                ("scratch.rs", "fn one() {}"),
                ("scratch.py", ""),
                ("scratch_1.rs", "two"),
            ]
        );

        let target = renamed_scratch_path(&second, "notes").expect("usable");
        assert_eq!(target, directory.join("notes.rs"));
        rename_scratch(&fs, &second, &target)
            .await
            .expect("renamed");
        assert_eq!(fs.load(&target).await.expect("read"), "two");
        rename_scratch(&fs, &target, &first)
            .await
            .expect_err("the name is taken");
        assert!(renamed_scratch_path(&target, "a/b").is_err());
        assert!(renamed_scratch_path(&target, "NUL").is_err());
        assert!(renamed_scratch_path(&target, " ").is_err());
        assert_eq!(
            renamed_scratch_path(&target, "notes.md").expect("usable"),
            directory.join("notes.md")
        );

        delete_scratch(&fs, &first).await.expect("deleted");
        assert!(!fs.is_file(&first).await);
        assert_eq!(
            create_scratch(&fs, directory, "rs", "")
                .await
                .expect("created"),
            directory.join("scratch.rs"),
            "the freed name is used again"
        );
    }
}
