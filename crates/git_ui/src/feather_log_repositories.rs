//! The repositories of a project as the log window tells them apart: by a name, a color and a folder.

use anyhow::{Context as _, Result, ensure};
use gpui::{App, Entity, Hsla, SharedString};
use project::{
    Project,
    git_store::{Repository, RepositoryId},
};
use theme::ActiveTheme as _;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LogRepository {
    pub id: RepositoryId,
    pub entity: Entity<Repository>,
    pub name: SharedString,
    /// The place in the order of the folders, which chooses the color.
    pub number: usize,
    /// The folder, with `/` between its parts.
    pub folder: String,
}

/// All repositories of the project, in the order of their folders.
pub(crate) fn log_repositories(project: &Entity<Project>, cx: &App) -> Vec<LogRepository> {
    let project = project.read(cx);
    let names = project.git_store().read(cx).display_names(cx);
    let mut repositories = project
        .repositories(cx)
        .iter()
        .map(|(id, repository)| LogRepository {
            id: *id,
            entity: repository.clone(),
            name: names
                .get(id)
                .cloned()
                .unwrap_or_else(|| repository.read(cx).display_name()),
            number: 0,
            folder: with_slashes(
                &repository
                    .read(cx)
                    .work_directory_abs_path
                    .to_string_lossy(),
            ),
        })
        .collect::<Vec<_>>();
    repositories.sort_by(|left, right| left.folder.cmp(&right.folder));
    for (number, repository) in repositories.iter_mut().enumerate() {
        repository.number = number;
    }
    repositories
}

/// The color of the stripe beside the commits of a repository.
pub(crate) fn repository_color(number: usize, cx: &App) -> Hsla {
    cx.theme().accents().color_for_index(number as u32)
}

fn with_slashes(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_string()
}

/// The parts of a path the way they are compared, which is without case where the system does so.
fn comparable(path: &str) -> Vec<String> {
    path.split('/')
        .map(|part| {
            if cfg!(windows) {
                part.to_lowercase()
            } else {
                part.to_string()
            }
        })
        .collect()
}

/// The folder that all repositories are in. A path in the log starts there.
fn common_folder<'a>(folders: impl IntoIterator<Item = &'a str>) -> String {
    let mut folders = folders.into_iter().map(|folder| folder.split('/'));
    let Some(first) = folders.next() else {
        return String::new();
    };
    let mut common = first.collect::<Vec<_>>();
    for folder in folders {
        let same = common
            .iter()
            .zip(folder)
            .take_while(|(left, right)| comparable(left) == comparable(right))
            .count();
        common.truncate(same);
    }
    common.join("/")
}

/// The whole path of something in a repository, as far as the repositories differ.
pub(crate) fn path_in_project(
    repositories: &[LogRepository],
    repository: RepositoryId,
    path: &str,
) -> String {
    let common = common_folder(repositories.iter().map(|other| other.folder.as_str()));
    let folder = repositories
        .iter()
        .find(|other| other.id == repository)
        .and_then(|repository| repository.folder.get(common.len()..))
        .unwrap_or_default()
        .trim_start_matches('/');
    match (folder, path) {
        ("", path) => path.to_string(),
        (folder, "") => folder.to_string(),
        (folder, path) => format!("{folder}/{path}"),
    }
}

/// Finds the repository of a path that `path_in_project` has made or that the user has typed, and the
/// path inside it. That one is empty for the whole repository.
pub(crate) fn find_path(
    repositories: &[LogRepository],
    text: &str,
) -> Result<(RepositoryId, String)> {
    let folders = repositories
        .iter()
        .map(|repository| repository.folder.as_str())
        .collect::<Vec<_>>();
    let (index, path) = split_path(&folders, text)?;
    let repository = repositories.get(index).context("the repository is gone")?;
    Ok((repository.id, path))
}

fn split_path(folders: &[&str], text: &str) -> Result<(usize, String)> {
    let text = with_slashes(text.trim());
    let text = text.trim_start_matches("./");
    let is_absolute = text.starts_with('/') || text.get(1..2) == Some(":");
    let path = if is_absolute {
        text.to_string()
    } else {
        format!("{}/{text}", common_folder(folders.iter().copied()))
    };
    let path = with_slashes(&path);
    let parts = path.split('/').collect::<Vec<_>>();
    ensure!(
        !parts.contains(&".."),
        "Enter a path without \"..\", such as backend/src/main.rs"
    );
    let parts_to_compare = comparable(&path);
    let (index, depth) = folders
        .iter()
        .enumerate()
        .filter_map(|(index, folder)| {
            let folder = comparable(folder);
            parts_to_compare
                .starts_with(&folder)
                .then_some((index, folder.len()))
        })
        // A repository can be inside another one.
        .max_by_key(|(_, depth)| *depth)
        .context("This path is in no repository of the project")?;
    let inside = parts.get(depth..).unwrap_or_default().join("/");
    Ok((index, inside))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn test_a_path_belongs_to_the_innermost_repository() {
        let folders = [
            "C:/work/shop/backend",
            "C:/work/shop/backend/lib/core",
            "C:/work/shop/web",
        ];
        assert_eq!(common_folder(folders), "C:/work/shop");
        let split = |text: &str| split_path(&folders, text).ok();
        assert_eq!(
            split("backend/src/main.rs"),
            Some((0, "src/main.rs".into()))
        );
        assert_eq!(split(r"backend\lib\core\a.rs"), Some((1, "a.rs".into())));
        assert_eq!(split("C:/work/shop/web/"), Some((2, String::new())));
        // The name of one folder is the beginning of another one.
        assert_eq!(split("webshop/a.rs"), None);
        assert_eq!(split("backend/../web"), None);
        assert_eq!(split(""), None);
    }

    #[test]
    fn test_a_repository_can_be_the_folder_of_the_others() {
        let folders = ["/shop", "/shop/lib"];
        assert_eq!(common_folder(folders), "/shop");
        let split = |text: &str| split_path(&folders, text).ok();
        assert_eq!(split("src/a.rs"), Some((0, "src/a.rs".into())));
        assert_eq!(split("lib/a.rs"), Some((1, "a.rs".into())));
        assert_eq!(split("libs/a.rs"), Some((0, "libs/a.rs".into())));
    }
}
