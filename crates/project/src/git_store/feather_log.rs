//! The actions of the log window and its filtered logs, for local and for remote projects.

use super::{
    CommitDataState, GitStore, GitStoreState, LocalRepositoryState, RemoteRepositoryState,
    Repository, RepositoryId, RepositoryState, initial_graph_commit_to_proto,
};
use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use futures::{SinkExt as _, channel::mpsc};
use git::{
    feather_operations::{GitOperation, GitRequest, GitResponse, OperationOutcome},
    repository::{LogOrder, LogSource},
};
use gpui::{AppContext as _, AsyncApp, Context, Entity, SharedString, Task};
use rpc::TypedEnvelope;
use rpc::proto;

impl Repository {
    /// Runs `operation` after the jobs that wait already.
    pub fn run_git_operation(
        &mut self,
        operation: GitOperation,
        cx: &mut Context<Self>,
    ) -> Task<Result<OperationOutcome>> {
        let id = self.id;
        let status = SharedString::from(describe(&operation));
        let receiver = self.send_job(job_name(&operation), Some(status), move |state, _| {
            answer(state, id, GitRequest::Run(operation))
        });

        let updates = self
            .git_store()
            .and_then(|git_store| match &git_store.read(cx).state {
                GitStoreState::Local { downstream, .. } => Some(
                    downstream
                        .as_ref()
                        .map(|downstream| downstream.updates_tx.clone()),
                ),
                _ => None,
            });
        if let Some(updates) = updates {
            self.schedule_scan(updates, cx);
        }

        cx.background_spawn(async move {
            match receiver.await.context("the Git job was dropped")?? {
                GitResponse::Finished(outcome) => Ok(outcome),
                _ => bail!("Git answered another question"),
            }
        })
    }

    /// Asks a question that changes nothing. It does not wait for the jobs.
    pub fn ask_git(&self, request: GitRequest, cx: &Context<Self>) -> Task<Result<GitResponse>> {
        let id = self.id;
        let state = self.repository_state.clone();
        cx.background_spawn(async move {
            anyhow::ensure!(
                !matches!(request, GitRequest::Run(_)),
                "an operation has to go through the job queue"
            );
            let state = state.await.map_err(|error| anyhow::anyhow!(error))?;
            answer(state, id, request).await
        })
    }

    /// The authors of the commits that were read so far, the most frequent first.
    pub fn known_authors(&self) -> Vec<SharedString> {
        let mut counts = HashMap::<SharedString, usize>::default();
        for data in self.commit_data.values() {
            if let CommitDataState::Loaded(data) = data
                && !data.author_name.is_empty()
            {
                *counts.entry(data.author_name.clone()).or_default() += 1;
            }
        }
        let mut authors = counts.into_iter().collect::<Vec<_>>();
        authors.sort_by(|(left_name, left), (right_name, right)| {
            right.cmp(left).then_with(|| left_name.cmp(right_name))
        });
        authors.into_iter().map(|(author, _)| author).collect()
    }

    /// Forgets a filtered log that no view shows any more, and stops loading it.
    pub fn release_filtered_log(&mut self, log_source: &LogSource, log_order: LogOrder) {
        if matches!(log_source, LogSource::Filtered(_)) {
            self.initial_graph_data
                .remove(&(log_source.clone(), log_order));
        }
    }
}

async fn answer(
    state: RepositoryState,
    id: RepositoryId,
    request: GitRequest,
) -> Result<GitResponse> {
    match state {
        RepositoryState::Local(LocalRepositoryState {
            backend,
            environment,
            ..
        }) => backend.answer_feather_request(request, environment).await,
        RepositoryState::Remote(RemoteRepositoryState { project_id, client }) => {
            let response = client
                .request(proto::FeatherGitRequest {
                    project_id: project_id.to_proto(),
                    repository_id: id.to_proto(),
                    request: serde_json::to_string(&request)?,
                })
                .await?;
            serde_json::from_str(&response.response).context("reading the answer of the server")
        }
    }
}

/// Local History reads from this name whether the operation changes files.
fn job_name(operation: &GitOperation) -> &'static str {
    match operation {
        GitOperation::CheckOutBranch { .. }
        | GitOperation::CheckOutCommit { .. }
        | GitOperation::CreateBranch {
            check_out: true, ..
        } => "feather_checkout",
        GitOperation::CherryPick { .. } => "feather_cherry_pick",
        GitOperation::Revert { .. } => "feather_revert",
        GitOperation::Reset { .. } => "feather_reset",
        GitOperation::Merge { .. } | GitOperation::MergeWith { .. } => "feather_merge",
        GitOperation::Rebase { .. } | GitOperation::RebaseWith { .. } => "feather_rebase",
        GitOperation::Continue => "feather_continue",
        GitOperation::Skip => "feather_skip",
        GitOperation::Abort => "feather_abort",
        GitOperation::CreateBranch { .. }
        | GitOperation::RenameBranch { .. }
        | GitOperation::DeleteBranch { .. }
        | GitOperation::FastForwardBranch { .. }
        | GitOperation::MarkResolved { .. }
        | GitOperation::DeleteTag { .. } => "feather_operation",
    }
}

fn describe(operation: &GitOperation) -> String {
    match operation {
        GitOperation::CheckOutBranch { reference } => format!("git checkout {reference}"),
        GitOperation::CheckOutCommit { commit } => format!("git checkout {commit}"),
        GitOperation::CreateBranch { name, .. } => format!("git branch {name}"),
        GitOperation::RenameBranch { name, new_name } => format!("git branch -m {name} {new_name}"),
        GitOperation::DeleteBranch { name, .. } => format!("git branch -d {name}"),
        GitOperation::FastForwardBranch { name, .. } => format!("updating {name}"),
        GitOperation::CherryPick { .. } => "git cherry-pick".into(),
        GitOperation::Revert { .. } => "git revert".into(),
        GitOperation::Reset { .. } => "git reset".into(),
        GitOperation::Merge { reference } => format!("git merge {reference}"),
        GitOperation::Rebase { onto } => format!("git rebase {onto}"),
        GitOperation::MarkResolved { path } => format!("git add {path}"),
        GitOperation::Continue => "continuing".into(),
        GitOperation::Skip => "skipping a commit".into(),
        GitOperation::Abort => "aborting".into(),
        GitOperation::MergeWith { reference, .. } => format!("git merge {reference}"),
        GitOperation::RebaseWith { upstream, .. } => format!("git rebase {upstream}"),
        GitOperation::DeleteTag { name } => format!("git tag -d {name}"),
    }
}

impl GitStore {
    pub(super) async fn handle_feather_git_request(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::FeatherGitRequest>,
        mut cx: AsyncApp,
    ) -> Result<proto::FeatherGitResponse> {
        let repository_id = RepositoryId::from_proto(envelope.payload.repository_id);
        let repository = Self::repository_for_request(&this, repository_id, &mut cx)?;
        let request = serde_json::from_str::<GitRequest>(&envelope.payload.request)
            .context("reading the request of the client")?;
        let response = match request {
            GitRequest::Run(operation) => GitResponse::Finished(
                repository
                    .update(&mut cx, |repository, cx| {
                        repository.run_git_operation(operation, cx)
                    })
                    .await?,
            ),
            request => {
                repository
                    .update(&mut cx, |repository, cx| repository.ask_git(request, cx))
                    .await?
            }
        };
        Ok(proto::FeatherGitResponse {
            response: serde_json::to_string(&response)?,
        })
    }

    /// Sends a filtered log to the client without keeping it here. The client keeps it as long as
    /// it shows it, and nothing would tell this side when to forget it.
    pub(super) async fn stream_filtered_log(
        repository: Entity<Repository>,
        log_source: LogSource,
        log_order: LogOrder,
        cx: &mut AsyncApp,
    ) -> Result<mpsc::UnboundedReceiver<Result<proto::GetInitialGraphDataResponse>>> {
        let state = repository
            .read_with(cx, |repository, _| repository.repository_state.clone())
            .await
            .map_err(|error| anyhow::anyhow!(error))?;
        let RepositoryState::Local(LocalRepositoryState { backend, .. }) = state else {
            bail!("the log can only be read where the repository is");
        };

        let (mut response_sender, response_receiver) = mpsc::unbounded();
        cx.background_spawn(async move {
            let (page_sender, page_receiver) = async_channel::bounded(1);
            let load = backend.initial_graph_data(log_source, log_order, page_sender);
            let send = async {
                while let Ok(commits) = page_receiver.recv().await {
                    let response = proto::GetInitialGraphDataResponse {
                        commits: commits
                            .iter()
                            .map(|commit| initial_graph_commit_to_proto(commit))
                            .collect(),
                    };
                    if response_sender.send(Ok(response)).await.is_err() {
                        // Without a receiver the load ends too.
                        page_receiver.close();
                        break;
                    }
                }
            };
            let (result, ()) = futures::join!(load, send);
            if let Err(error) = result {
                response_sender.send(Err(error)).await.ok();
            }
        })
        .detach();
        Ok(response_receiver)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{log_source_from_proto, log_source_to_proto};
    use git::{
        feather_log::{LogAuthor, LogDates, LogFilter},
        repository::LogSource,
    };
    use std::sync::Arc;

    #[test]
    fn test_a_filter_reaches_the_remote_side_unchanged() {
        let log_source = LogSource::Filtered(Arc::new(LogFilter {
            references: vec!["refs/heads/topic/ünï".into()],
            references_may_be_missing: true,
            text: "\"quoted\" \\ text".into(),
            text_is_regex: true,
            text_is_case_sensitive: true,
            author: Some(LogAuthor::Matching("José".into())),
            dates: Some(LogDates::Between {
                from: Some("2026-01-31".parse().unwrap()),
                to: None,
            }),
            path: Some("src/ä b.rs".into()),
            first_parent: true,
            no_merges: true,
        }));
        let received = log_source_from_proto(log_source_to_proto(&log_source)).unwrap();
        assert_eq!(received, log_source);
    }
}
