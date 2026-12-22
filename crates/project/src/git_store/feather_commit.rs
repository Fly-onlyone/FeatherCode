//! Feather: what the commit window and the shelf need from a repository on this computer.

use super::{LocalRepositoryState, Repository, RepositoryState};
use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use futures::{channel::oneshot, future::try_join_all};
use git::repository::{FeatherGit, RepoPath};
use gpui::{Context, SharedString, Task};
use std::{future::Future, sync::Arc};

impl Repository {
    /// Runs in turn with every other Git command of this repository.
    pub fn feather_job<F, Fut, R>(
        &mut self,
        description: &'static str,
        status: Option<SharedString>,
        job: F,
    ) -> oneshot::Receiver<Result<R>>
    where
        F: FnOnce(FeatherGit, Arc<HashMap<String, String>>) -> Fut + 'static,
        Fut: Future<Output = Result<R>> + 'static,
        R: Send + 'static,
    {
        self.send_job(description, status, move |state, _| async move {
            let RepositoryState::Local(LocalRepositoryState {
                backend,
                environment,
                ..
            }) = state
            else {
                bail!("This works only in a repository on this computer.");
            };
            let git = backend
                .feather_git()
                .context("This works only in a repository with a working tree.")?;
            job(git, environment).await
        })
    }

    /// Reads the state again without waiting for the file watcher.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        self.schedule_scan(None, cx);
    }

    /// Writes the edits that are not saved yet, so that Git sees what the editor shows.
    pub fn save_open_files(&self, paths: &[RepoPath], cx: &mut Context<Self>) -> Task<Result<()>> {
        let saves = self.save_buffers(paths, cx);
        cx.spawn(async move |_, _| {
            try_join_all(saves).await?;
            Ok(())
        })
    }
}
