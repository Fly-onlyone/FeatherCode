//! The filters of the log window. Git applies them, so a filter never has to read the whole
//! history into Feather first.

use crate::repository::{
    GRAPH_CHUNK_SIZE, GitBinary, InitialGraphCommitData, LogOrder, commit_hash_search_query,
    parse_initial_graph_output,
};
use anyhow::{Context as _, Result, bail};
use async_channel::Sender;
use collections::HashSet;
use futures::{AsyncWriteExt as _, FutureExt as _, pin_mut, select_biased};
use gpui::BackgroundExecutor;
use serde::{Deserialize, Serialize};
use smol::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use std::{str::FromStr, sync::Arc, time::Duration};
use time::Date;
use util::{ResultExt as _, command::Stdio};

/// The parents are left out on purpose: the commits between two matches are missing, so a line
/// from a commit to its parent would point at nothing or at the wrong row.
const SIMPLIFIED_COMMIT_FORMAT: &str = "--format=%H%x00%x00%D%x00%ct";
const COMPLETE_COMMIT_FORMAT: &str = "--format=%H%x00%P%x00%D%x00%ct";

/// How long found commits wait for more of them. A rare match in a big repository is shown soon,
/// and a filter that matches much is still sent in big pages.
const PAGE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct LogFilter {
    /// Full names, such as `refs/heads/main`. Empty means all branches, tags and `HEAD`.
    pub references: Vec<String>,
    /// For a log of several repositories, of which not all have each branch. Otherwise a missing one is
    /// an error.
    pub references_may_be_missing: bool,
    /// Matched against the message, and against the hash when it looks like one.
    pub text: String,
    pub text_is_regex: bool,
    pub text_is_case_sensitive: bool,
    pub author: Option<LogAuthor>,
    pub dates: Option<LogDates>,
    pub path: Option<String>,
    /// Leaves out the commits that a merge brought in.
    pub first_parent: bool,
    pub no_merges: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LogAuthor {
    /// The identity in Git's configuration of the repository.
    Me,
    /// A part of the name or the email address, without regard to case.
    Matching(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LogDates {
    LastDays(u32),
    /// Both days belong to the range.
    Between {
        from: Option<LogDate>,
        to: Option<LogDate>,
    },
}

/// A calendar day, written `2026-01-31`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LogDate(Date);

impl FromStr for LogDate {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let mut parts = text.trim().split('-');
        let (Some(year), Some(month), Some(day), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            bail!("{text:?} is not a date like 2026-01-31");
        };
        parse_calendar_date(year, month, day)
            .map(Self)
            .with_context(|| format!("{text:?} is not a date like 2026-01-31"))
    }
}

fn parse_calendar_date(year: &str, month: &str, day: &str) -> Result<Date> {
    anyhow::ensure!(year.len() == 4, "the year needs four digits");
    let month = time::Month::try_from(month.parse::<u8>()?)?;
    Ok(Date::from_calendar_date(
        year.parse()?,
        month,
        day.parse()?,
    )?)
}

impl TryFrom<String> for LogDate {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<LogDate> for String {
    fn from(date: LogDate) -> Self {
        date.to_string()
    }
}

impl std::fmt::Display for LogDate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}",
            self.0.year(),
            u8::from(self.0.month()),
            self.0.day()
        )
    }
}

impl LogFilter {
    pub fn is_empty(&self) -> bool {
        self.references.is_empty() && !self.first_parent && !self.is_simplified()
    }

    /// Whether commits between the shown ones are missing, so that no lines can be drawn.
    pub fn is_simplified(&self) -> bool {
        self.selects_commits() || self.path.is_some()
    }

    fn selects_commits(&self) -> bool {
        !self.text.is_empty() || self.author.is_some() || self.dates.is_some() || self.no_merges
    }

    /// The branches and the path, the way `git log` takes them after its options.
    pub(crate) fn scope_arguments(&self) -> Vec<String> {
        let mut arguments = Vec::new();
        if self.first_parent {
            arguments.push("--first-parent".into());
        }
        if self.references.is_empty() {
            // `--ignore-missing` is for a repository without a commit, where HEAD leads nowhere.
            arguments.extend(
                [
                    "--ignore-missing",
                    "--branches",
                    "--remotes",
                    "--tags",
                    "HEAD",
                ]
                .map(String::from),
            );
        } else {
            if self.references_may_be_missing {
                arguments.push("--ignore-missing".into());
            }
            arguments.extend(self.references.iter().cloned());
        }
        if self.path.is_some() {
            arguments.push("--follow".into());
        }
        arguments.push("--".into());
        arguments.extend(self.path.as_deref().map(literal_path));
        arguments
    }

    /// The options that pick single commits. `with_text` is off when the hash is what matches.
    fn commit_arguments(&self, my_identity: Option<&str>, with_text: bool) -> Vec<String> {
        let mut arguments = vec!["--encoding=UTF-8".to_string(), "--extended-regexp".into()];
        let has_text = with_text && !self.text.is_empty();
        if self.no_merges {
            arguments.push("--no-merges".into());
        }
        let ignores_case = !(has_text && self.text_is_case_sensitive);
        if ignores_case {
            arguments.push("--regexp-ignore-case".into());
        }
        if has_text {
            let pattern = if self.text_is_regex {
                self.text.clone()
            } else {
                escape_pattern(&self.text)
            };
            arguments.push(format!("--grep={pattern}"));
        }
        let author = match &self.author {
            Some(LogAuthor::Me) => my_identity,
            Some(LogAuthor::Matching(author)) => Some(author.as_str()),
            None => None,
        };
        if let Some(author) = author {
            // Git has one switch for the case of all patterns. The one for the author is written
            // out when the text needs the other setting.
            let pattern = if ignores_case {
                escape_pattern(author)
            } else {
                case_insensitive_pattern(author)
            };
            arguments.push(format!("--author={pattern}"));
        }
        match self.dates {
            Some(LogDates::LastDays(days)) => arguments.push(format!("--since={days}.days.ago")),
            Some(LogDates::Between { from, to }) => {
                // Git fills in the current time of day when a date has none.
                arguments.extend(from.map(|date| format!("--since={date}T00:00:00")));
                arguments.extend(to.map(|date| format!("--until={date}T23:59:59")));
            }
            None => {}
        }
        arguments
    }
}

fn literal_path(path: &str) -> String {
    format!(":(top,literal){path}")
}

fn escape_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len());
    for character in text.chars() {
        push_escaped(character, &mut pattern);
    }
    pattern
}

fn push_escaped(character: char, pattern: &mut String) {
    if r"\.[]{}()*+?^$|".contains(character) {
        pattern.push('\\');
    }
    pattern.push(character);
}

fn case_insensitive_pattern(text: &str) -> String {
    let mut pattern = String::new();
    for character in text.chars() {
        let lower = character.to_lowercase().collect::<String>();
        let upper = character.to_uppercase().collect::<String>();
        if lower == upper {
            push_escaped(character, &mut pattern);
        } else {
            pattern.push_str(&format!("({lower}|{upper})"));
        }
    }
    pattern
}

/// Sends the commits that match `filter` in pages. The Git process ends with this future.
pub(crate) async fn load_filtered_log(
    git: GitBinary,
    filter: Arc<LogFilter>,
    log_order: LogOrder,
    pages: Sender<Vec<Arc<InitialGraphCommitData>>>,
    executor: BackgroundExecutor,
) -> Result<()> {
    let my_identity = match &filter.author {
        Some(LogAuthor::Me) => Some(my_identity(&git).await?),
        _ => None,
    };
    let my_identity = my_identity.as_deref();

    let mut already_sent = HashSet::default();
    if !filter.text.is_empty()
        && let Some(prefix) = commit_hash_search_query(&filter.text)
    {
        let commits = commits_with_hash(&git, &filter, my_identity, prefix).await?;
        if !commits.is_empty() {
            already_sent.extend(commits.iter().map(|commit| commit.sha));
            if pages.send(commits).await.is_err() {
                return Ok(());
            }
        }
    }

    let mut arguments = vec!["log".to_string()];
    let mut commits_to_check = None;
    if filter.is_simplified() {
        // Without an order Git prints a commit as soon as it finds it. An order can make it walk
        // the whole history before the first line.
        arguments.push(SIMPLIFIED_COMMIT_FORMAT.into());
        arguments.extend(filter.commit_arguments(my_identity, true));
        if filter.path.is_some() && filter.selects_commits() {
            // `--follow` learns the old name of a file from the commit that renamed it, and misses
            // it when another option leaves that commit out. So the history of the path is read
            // first, and its commits are filtered in a second step.
            let commits = commits_of_path(&git, &filter).await?;
            if commits.is_empty() {
                return Ok(());
            }
            commits_to_check = Some(commits);
            arguments.extend(["--no-walk=unsorted", "--stdin"].map(String::from));
        } else {
            arguments.extend(filter.scope_arguments());
        }
    } else {
        arguments.push(COMPLETE_COMMIT_FORMAT.into());
        arguments.push(log_order.as_arg().into());
        arguments.extend(filter.scope_arguments());
    }

    let mut command = git.build_command(&arguments);
    command
        .stdin(if commits_to_check.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut process = command.spawn().context("starting git log")?;
    if let Some(commits) = commits_to_check {
        let mut stdin = process.stdin.take().context("git log has no stdin")?;
        // When Git ends early, its own message below says more than the broken pipe.
        stdin.write_all(commits.as_bytes()).await.log_err();
        stdin.close().await.log_err();
    }
    let stdout = process.stdout.take().context("git log has no stdout")?;
    let mut stderr = process.stderr.take().context("git log has no stderr")?;

    let (line_sender, line_receiver) = async_channel::bounded::<String>(2 * GRAPH_CHUNK_SIZE);
    let read_lines = async move {
        let mut stdout = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            if stdout.read_line(&mut line).await? == 0 {
                break;
            }
            line.truncate(line.trim_end_matches('\n').len());
            if line_sender.send(line).await.is_err() {
                return anyhow::Ok(());
            }
        }
        drop(line_sender);

        let mut error = String::new();
        stderr.read_to_string(&mut error).await?;
        let status = process.status().await?;
        if !status.success() {
            bail!("{}", plain_log_error(&error));
        }
        anyhow::Ok(())
    };
    let send_pages = async move {
        while let Ok(line) = line_receiver.recv().await {
            let mut lines = vec![line];
            let page_ends = executor.timer(PAGE_INTERVAL).fuse();
            pin_mut!(page_ends);
            while lines.len() < GRAPH_CHUNK_SIZE {
                let next_line = line_receiver.recv().fuse();
                pin_mut!(next_line);
                select_biased! {
                    line = next_line => match line {
                        Ok(line) => lines.push(line),
                        Err(_) => break,
                    },
                    _ = page_ends => break,
                }
            }
            let mut commits = parse_initial_graph_output(lines.iter().map(String::as_str));
            if filter.first_parent {
                keep_first_parents(&mut commits);
            }
            commits.retain(|commit| !already_sent.contains(&commit.sha));
            if !commits.is_empty() && pages.send(commits).await.is_err() {
                break;
            }
        }
    };
    let (result, ()) = futures::join!(read_lines, send_pages);
    result
}

/// Git names all parents of a merge, but the log has only the first one, and a line to another
/// would lead nowhere.
fn keep_first_parents(commits: &mut [Arc<InitialGraphCommitData>]) {
    for commit in commits {
        if commit.parents.len() > 1 {
            *commit = Arc::new(InitialGraphCommitData {
                sha: commit.sha,
                parents: commit.parents.iter().take(1).copied().collect(),
                ref_names: commit.ref_names.clone(),
                commit_time: commit.commit_time,
            });
        }
    }
}

fn plain_log_error(error: &str) -> String {
    let error = error.trim();
    if let Some(pattern_error) = error.strip_prefix("fatal: command line, ") {
        return format!("The regular expression is not valid: {pattern_error}");
    }
    if let Some(reference) = error.strip_prefix("fatal: bad revision ") {
        return format!("{reference} does not exist any more");
    }
    if error.is_empty() {
        "Git could not read the log".into()
    } else {
        error.to_string()
    }
}

async fn my_identity(git: &GitBinary) -> Result<String> {
    if let Ok(email) = git.run(&["config", "user.email"]).await
        && !email.trim().is_empty()
    {
        return Ok(format!("<{}>", email.trim()));
    }
    let name = git.run(&["config", "user.name"]).await.unwrap_or_default();
    anyhow::ensure!(
        !name.trim().is_empty(),
        "Git does not know who you are: user.email and user.name are not configured"
    );
    Ok(name.trim().to_string())
}

async fn commits_of_path(git: &GitBinary, filter: &LogFilter) -> Result<String> {
    let mut arguments = vec!["log".to_string(), "--format=%H".into()];
    arguments.extend(filter.scope_arguments());
    let output = git
        .build_command(&arguments)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        plain_log_error(&String::from_utf8_lossy(&output.stderr))
    );
    Ok(String::from_utf8(output.stdout)?)
}

/// The commits whose hash starts with `prefix` and that the rest of the filter lets through.
async fn commits_with_hash(
    git: &GitBinary,
    filter: &LogFilter,
    my_identity: Option<&str>,
    prefix: &str,
) -> Result<Vec<Arc<InitialGraphCommitData>>> {
    const MOST_CANDIDATES: usize = 16;

    let candidates = git
        .run(&["rev-parse".to_string(), format!("--disambiguate={prefix}")])
        .await
        .unwrap_or_default();
    let mut commits = Vec::new();
    let mut path_history = None;
    for candidate in candidates.lines().take(MOST_CANDIDATES) {
        let kind = git.run(&["cat-file", "-t", candidate]).await;
        if !kind.is_ok_and(|kind| kind == "commit")
            || !is_in_scope(git, &filter.references, candidate).await?
        {
            continue;
        }

        if filter.path.is_some() {
            if path_history.is_none() {
                path_history = Some(commits_of_path(git, filter).await?);
            }
            if !path_history
                .iter()
                .any(|history| history.lines().any(|commit| commit == candidate))
            {
                continue;
            }
        }

        let mut arguments = vec![
            "log".to_string(),
            SIMPLIFIED_COMMIT_FORMAT.into(),
            "--no-walk".into(),
        ];
        arguments.extend(filter.commit_arguments(my_identity, false));
        arguments.extend([candidate.to_string(), "--".into()]);
        commits.extend(parse_initial_graph_output(
            git.run(&arguments).await?.lines(),
        ));
    }
    Ok(commits)
}

async fn is_in_scope(git: &GitBinary, references: &[String], commit: &str) -> Result<bool> {
    if references.is_empty() {
        let containing_reference = git
            .run(&[
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "--contains",
                commit,
            ])
            .await?;
        if !containing_reference.is_empty() {
            return Ok(true);
        }
        return Ok(is_ancestor(git, commit, "HEAD").await);
    }
    for reference in references {
        if is_ancestor(git, commit, reference).await {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) async fn is_ancestor(git: &GitBinary, ancestor: &str, descendant: &str) -> bool {
    git.run(&["merge-base", "--is-ancestor", ancestor, descendant])
        .await
        .is_ok()
}
