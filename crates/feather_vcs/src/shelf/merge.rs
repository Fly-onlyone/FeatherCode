//! Shelved changes that have no place any more. When the version they were made on is still in the
//! history, the three versions go into Git's index like those of a stash, and are merged there.

use super::{Conflicts, Shelf, ShelvedFile, read_if_exists};
use crate::{
    file_text::{FileText, split_lines},
    patch::{FilePatch, PatchKind, PatchLineKind},
};
use anyhow::{Context as _, Error, Result};
use fs::Fs;
use git::repository::{RepoPath, UnshelvedConflict};
use gpui::{AsyncApp, Entity};
use project::git_store::Repository;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

struct ConflictingPatch {
    path: PathBuf,
    current: Vec<u8>,
    patch: FilePatch,
}

impl Shelf {
    /// Goes on after `unshelve` failed with `error`, or gives it back when nothing can be merged.
    pub async fn unshelve_with_conflicts(
        &self,
        fs: &dyn Fs,
        files: &[ShelvedFile],
        error: Error,
        repositories: &[Entity<Repository>],
        has_changes: impl Fn(&Path) -> bool,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let Some(conflicts) = error.downcast_ref::<Conflicts>() else {
            return Err(error);
        };
        let Some((fitting, conflicting)) = self.split_conflicts(fs, files, conflicts).await? else {
            return Err(error);
        };
        let mut waiting: Vec<(Entity<Repository>, Vec<(RepoPath, ConflictingPatch)>)> = Vec::new();
        for conflict in conflicting {
            let Some((repository, path)) = repository_of(&conflict.path, repositories, cx) else {
                return Err(error);
            };
            match waiting.iter_mut().find(|(other, _)| *other == repository) {
                Some((_, patches)) => patches.push((path, conflict)),
                None => waiting.push((repository, vec![(path, conflict)])),
            }
        }

        let mut recorded = Vec::new();
        for (repository, patches) in waiting {
            let versions = repository.update(cx, |repository, _| {
                repository.feather_job(
                    "find shelved versions",
                    None,
                    move |git, environment| async move {
                        let mut conflicts = Vec::new();
                        for (path, conflict) in patches {
                            let base = git
                                .find_version(
                                    &path,
                                    |content| was_made_on(&conflict.patch, content),
                                    &environment,
                                )
                                .await?;
                            let Some(base) = base else {
                                return Ok(None);
                            };
                            let Ok(Some(theirs)) = conflict.patch.apply(Some(&base)) else {
                                return Ok(None);
                            };
                            conflicts.push(UnshelvedConflict {
                                path,
                                base,
                                yours: conflict.current,
                                theirs,
                            });
                        }
                        Ok(Some(conflicts))
                    },
                )
            });
            let Some(conflicts) = versions.await?? else {
                return Err(error);
            };
            recorded.push((repository, conflicts));
        }

        // This refuses while a merge waits, so it comes before anything else is written.
        for (repository, conflicts) in recorded {
            repository
                .update(cx, |repository, _| {
                    repository.feather_job(
                        "unshelve with conflicts",
                        Some("Unshelving".into()),
                        move |git, environment| async move {
                            git.record_unshelved_conflicts(&conflicts, &environment)
                                .await
                        },
                    )
                })
                .await??;
        }
        self.unshelve(fs, &fitting, has_changes)
            .await
            .context("The files with conflicts can be merged, but the others were not unshelved")?;
        Ok(())
    }

    /// `None` when one of the conflicts is not about changed lines of a file that is still there.
    async fn split_conflicts(
        &self,
        fs: &dyn Fs,
        files: &[ShelvedFile],
        conflicts: &Conflicts,
    ) -> Result<Option<(Vec<ShelvedFile>, Vec<ConflictingPatch>)>> {
        let names: BTreeSet<&str> = conflicts
            .0
            .iter()
            .map(|conflict| conflict.path.as_str())
            .collect();
        let mut fitting = Vec::new();
        let mut conflicting = Vec::new();
        for file in files {
            if !names.contains(file.path()) {
                fitting.push(file.clone());
                continue;
            }
            let ShelvedFile::Text(patch) = file else {
                return Ok(None);
            };
            if patch.kind != PatchKind::Modified || patch.before != patch.after {
                return Ok(None);
            }
            let path = self.path_in_project(&patch.after)?;
            let Some(current) = read_if_exists(fs, &path).await? else {
                return Ok(None);
            };
            conflicting.push(ConflictingPatch {
                path,
                current,
                patch: patch.clone(),
            });
        }
        Ok((!conflicting.is_empty()).then_some((fitting, conflicting)))
    }
}

fn repository_of(
    path: &Path,
    repositories: &[Entity<Repository>],
    cx: &AsyncApp,
) -> Option<(Entity<Repository>, RepoPath)> {
    repositories
        .iter()
        .filter_map(|repository| {
            let path =
                repository.read_with(cx, |repository, _| repository.abs_path_to_repo_path(path))?;
            Some((repository.clone(), path))
        })
        // A repository inside another one has the shorter path to the file.
        .min_by_key(|(_, path)| path.as_unix_str().len())
}

/// Whether every hunk is exactly where the patch says, with all its lines.
fn was_made_on(patch: &FilePatch, content: &[u8]) -> bool {
    let Some(file) = FileText::decode(content, patch.charset.as_deref()) else {
        return false;
    };
    let lines = split_lines(&file.text);
    patch.hunks.iter().all(|hunk| {
        let old_lines = hunk
            .lines
            .iter()
            .filter(|line| line.kind != PatchLineKind::Added);
        let mut position = hunk.old_start;
        for old in old_lines {
            let is_same = lines.get(position).is_some_and(|line| {
                line.text == old.text && line.ending.is_empty() != old.has_break
            });
            if !is_same {
                return false;
            }
            position += 1;
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_of_a_patch_is_recognised() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let new = old.replace("5\n", "five\n");
        let patch = FilePatch::between("a.txt", "a.txt", Some(old), Some(&new));
        assert!(was_made_on(&patch, old.as_bytes()));
        assert!(was_made_on(&patch, old.replace('\n', "\r\n").as_bytes()));
        assert!(was_made_on(&patch, format!("{old}10\n").as_bytes()));
        assert!(!was_made_on(&patch, new.as_bytes()));
        assert!(!was_made_on(&patch, format!("0\n{old}").as_bytes()));
        assert!(!was_made_on(&patch, b"1\n2\n3\n4\n5\n"));
    }
}
