use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};
use util::shell::ShellKind;

/// The endings a program can have, in the order in which they are tried.
pub fn program_extensions(is_windows: bool, shell: ShellKind) -> &'static [&'static str] {
    if !is_windows {
        return &[""];
    }
    match shell {
        ShellKind::PowerShell | ShellKind::Pwsh => &[".exe", ".cmd", ".bat", ".ps1"],
        _ => &[".exe", ".cmd", ".bat"],
    }
}

/// Where a command can be, in the order of the search path. A relative entry of the search path
/// would mean the project, so it does not count.
pub fn candidates(command: &str, search_path: &OsStr, extensions: &[&str]) -> Vec<PathBuf> {
    std::env::split_paths(search_path)
        .filter(|folder| folder.is_absolute())
        .flat_map(|folder| {
            extensions
                .iter()
                .map(move |extension| folder.join(format!("{command}{extension}")))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Compares paths that were resolved, so that a link cannot hide where a program is.
pub fn is_below(path: &Path, folders: &[PathBuf]) -> bool {
    folders.iter().any(|folder| path.starts_with(folder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_only_absolute_folders_are_searched() {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let folders = ["first", "second"].map(|folder| Path::new(root).join(folder));
        let search_path = std::env::join_paths([
            Path::new("."),
            &folders[0],
            Path::new("node_modules/.bin"),
            Path::new(""),
            &folders[1],
        ])
        .unwrap();
        assert_eq!(
            candidates("claude", &search_path, &[".exe", ".cmd"]),
            [
                folders[0].join("claude.exe"),
                folders[0].join("claude.cmd"),
                folders[1].join("claude.exe"),
                folders[1].join("claude.cmd"),
            ]
        );
    }

    #[test]
    fn test_a_neighbor_with_a_similar_name_is_not_below() {
        let project = [PathBuf::from("/code/shop")];
        assert!(is_below(Path::new("/code/shop/bin/claude"), &project));
        assert!(!is_below(Path::new("/code/shop-tools/claude"), &project));
    }

    #[test]
    fn test_scripts_of_powershell_are_only_for_powershell() {
        assert!(program_extensions(true, ShellKind::Pwsh).contains(&".ps1"));
        assert!(!program_extensions(true, ShellKind::Cmd).contains(&".ps1"));
        assert_eq!(program_extensions(false, ShellKind::Posix), [""]);
    }
}
