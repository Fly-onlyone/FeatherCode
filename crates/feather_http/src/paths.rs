use std::io;
use std::path::{Component, Path, PathBuf};

/// Joins a path of a request file to the directory of that file and removes `.` and `..`.
pub(crate) fn resolve(directory: &Path, path: &str) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in directory.join(path.trim()).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            _ => resolved.push(component),
        }
    }
    resolved
}

/// Whether a file at `path` lies in the folder, with links on the way taken into account. The
/// file does not have to exist.
pub(crate) fn is_inside(path: &Path, folder: &Path) -> bool {
    match (real_path(path), real_path(folder)) {
        (Some(path), Some(folder)) => path.starts_with(folder),
        _ => false,
    }
}

/// Whether the file would lie in a `.git` folder, where Git runs hooks and reads settings that
/// start programs.
pub(crate) fn is_in_git_folder(path: &Path) -> bool {
    real_path(path).is_none_or(|path| {
        path.components().any(|component| {
            component
                .as_os_str()
                .to_string_lossy()
                // Windows drops these at the end of a name.
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case(".git")
        })
    })
}

fn real_path(path: &Path) -> Option<PathBuf> {
    let mut existing = path;
    let mut missing = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            return Some(
                missing
                    .iter()
                    .rev()
                    .fold(real, |path, name| path.join(name)),
            );
        }
        // A link whose target is missing would be followed when the file is written.
        if std::fs::symlink_metadata(existing).is_ok() {
            return None;
        }
        missing.push(existing.file_name()?);
        existing = existing.parent()?;
    }
}

/// Opens a file for writing. Without `overwrite` an existing file stays, and the new one is
/// called `name-1.txt`, `name-2.txt` and so on.
pub(crate) async fn create_file(
    path: &Path,
    overwrite: bool,
) -> io::Result<(PathBuf, tokio::fs::File)> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if overwrite {
        return Ok((path.to_path_buf(), tokio::fs::File::create(path).await?));
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    let mut candidate = path.to_path_buf();
    let mut number = 0;
    loop {
        let created = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
            .await;
        match created {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                number += 1;
                candidate = path.with_file_name(format!("{stem}-{number}{extension}"));
            }
            Err(error) => return Err(error),
        }
    }
}
