//! Which branches are the work of the user, for "My Branches" in the log window.

use super::{FeatherGit, run};
use crate::Oid;
use anyhow::Result;
use collections::{HashMap, HashSet};

const FIELD_SEPARATOR: char = '\u{1f}';
/// Older commits do not count. A longer history takes too long to read.
const MOST_READ_COMMITS: &str = "--max-count=100000";

/// The branches that a commit belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// Only this one, or several branches at the same commit.
    One(usize),
    Several,
}

#[derive(Default)]
struct OwnCommits {
    count: usize,
    has_other_authors: bool,
}

impl FeatherGit {
    /// Every commit that the current branch has.
    pub async fn commits_of_head(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<HashSet<Oid>> {
        let output = run(
            &self.git(environment, None),
            &["rev-list", "HEAD", "--"],
            None,
        )
        .await?;
        self.executor
            .spawn(async move { parse_commits(&output) })
            .await
    }

    /// The full names of the local and remote branches that are "my" branches, like in JetBrains
    /// IDEs: the commits that no other branch has are all of the user, and there is at least one.
    pub async fn my_branches(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<HashSet<String>> {
        let Some(email) = self.own_email(environment).await? else {
            return Ok(HashSet::default());
        };
        let git = self.git(environment, None);
        let branches = run(
            &git,
            &[
                "for-each-ref",
                "--format=%(objectname)%1f%(refname)",
                "refs/heads",
                "refs/remotes",
            ],
            None,
        )
        .await?;
        let commits = run(
            &git,
            &[
                "log",
                "--topo-order",
                "--format=%H%x1f%P%x1f%ae",
                MOST_READ_COMMITS,
                "--branches",
                "--remotes",
                "--",
            ],
            None,
        )
        .await?;
        Ok(branches_of(
            &String::from_utf8_lossy(&branches),
            &String::from_utf8_lossy(&commits),
            &email,
        ))
    }
}

fn parse_commits(output: &[u8]) -> Result<HashSet<Oid>> {
    str::from_utf8(output)?.lines().map(str::parse).collect()
}

/// `commits` lists every commit before its parents.
fn branches_of(branches: &str, commits: &str, email: &str) -> HashSet<String> {
    let mut places: HashMap<&str, usize> = HashMap::default();
    let mut names: Vec<Vec<&str>> = Vec::new();
    for (sha, name) in branches
        .lines()
        .filter_map(|line| line.split_once(FIELD_SEPARATOR))
        // It only repeats another remote branch.
        .filter(|(_, name)| !(name.starts_with("refs/remotes/") && name.ends_with("/HEAD")))
    {
        let place = *places.entry(sha).or_insert_with(|| {
            names.push(Vec::new());
            names.len() - 1
        });
        if let Some(names) = names.get_mut(place) {
            names.push(name);
        }
    }

    let mut own: Vec<OwnCommits> = names.iter().map(|_| OwnCommits::default()).collect();
    let mut owners: HashMap<&str, Owner> = HashMap::default();
    for line in commits.lines() {
        let mut fields = line.split(FIELD_SEPARATOR);
        let (Some(sha), Some(parents), Some(author)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let inherited = owners.remove(sha);
        let owner = match (inherited, places.get(sha)) {
            (Some(_), Some(_)) => Owner::Several,
            (Some(owner), None) => owner,
            (None, Some(place)) => Owner::One(*place),
            (None, None) => continue,
        };
        if let Owner::One(place) = owner
            && let Some(own) = own.get_mut(place)
        {
            own.count += 1;
            own.has_other_authors |= !author.eq_ignore_ascii_case(email);
        }
        for parent in parents.split_whitespace() {
            owners
                .entry(parent)
                .and_modify(|known| {
                    if *known != owner {
                        *known = Owner::Several;
                    }
                })
                .or_insert(owner);
        }
    }
    own.iter()
        .zip(names)
        .filter(|(own, _)| own.count > 0 && !own.has_other_authors)
        .flat_map(|(_, names)| names)
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn a_branch_is_mine_when_all_its_own_commits_are() {
        let branches = [
            ("5", "refs/heads/main"),
            ("5", "refs/remotes/origin/main"),
            ("5", "refs/remotes/origin/HEAD"),
            ("8", "refs/heads/mine"),
            ("9", "refs/remotes/origin/shared"),
            ("4", "refs/heads/merged"),
        ]
        .map(|(sha, name)| format!("{sha}\u{1f}{name}"))
        .join("\n");
        let commits = [
            // The work of two people on one branch.
            ("9", "7", "me@example.com"),
            ("7", "4", "other@example.com"),
            // A merge of the main branch into the own one.
            ("8", "6 5", "Me@Example.com"),
            ("6", "4", "me@example.com"),
            ("5", "4", "other@example.com"),
            ("4", "3", "me@example.com"),
            ("3", "", "other@example.com"),
        ]
        .map(|(sha, parents, author)| format!("{sha}\u{1f}{parents}\u{1f}{author}"))
        .join("\n");
        let mut mine: Vec<String> = branches_of(&branches, &commits, "me@example.com")
            .into_iter()
            .collect();
        mine.sort();
        assert_eq!(mine, ["refs/heads/mine"]);

        let mut theirs: Vec<String> = branches_of(&branches, &commits, "other@example.com")
            .into_iter()
            .collect();
        theirs.sort();
        assert_eq!(theirs, Vec::<String>::new());
    }
}
