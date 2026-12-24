//! The remotes of a repository, for the dialog "Git Remotes". Nothing here contacts one of them.

use super::{FeatherGit, records, run};
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashMap;

const NOT_TRUSTED: &str =
    "This project is not trusted, so Feather does not change its remotes. Trust it first.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfiguredRemote {
    pub name: String,
    /// As it is written in the settings of the repository.
    pub url: String,
    /// The branches of the remote that are known here.
    pub branch_count: usize,
    /// The local branches that follow one of them.
    pub followers: Vec<String>,
}

impl FeatherGit {
    pub async fn configured_remotes(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<ConfiguredRemote>> {
        let git = self.git(environment, None);
        let mut remotes = Vec::new();
        let names = run(&git, &["remote"], None).await?;
        for name in String::from_utf8(names)?.lines() {
            let url = git
                .build_command(&["config", "--get", &format!("remote.{name}.url")])
                .output()
                .await?;
            let branches = run(
                &git,
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    &format!("refs/remotes/{name}/"),
                ],
                None,
            )
            .await?;
            let branches = String::from_utf8_lossy(&branches);
            remotes.push(ConfiguredRemote {
                name: name.to_string(),
                url: String::from_utf8_lossy(&url.stdout).trim().to_string(),
                branch_count: branches
                    .lines()
                    .filter(|reference| !reference.ends_with("/HEAD"))
                    .count(),
                followers: Vec::new(),
            });
        }

        // The command fails when there is no such setting at all.
        let followed = git
            .build_command(&["config", "-z", "--get-regexp", r"^branch\..*\.remote$"])
            .output()
            .await?;
        for record in records(&followed.stdout) {
            let record = String::from_utf8_lossy(record);
            let Some((key, remote)) = record.split_once('\n') else {
                continue;
            };
            let branch = key
                .strip_prefix("branch.")
                .and_then(|key| key.strip_suffix(".remote"));
            if let Some(branch) = branch
                && let Some(remote) = remotes.iter_mut().find(|known| known.name == remote)
            {
                remote.followers.push(branch.to_string());
            }
        }
        Ok(remotes)
    }

    pub async fn add_remote(
        &self,
        name: &str,
        url: &str,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        ensure!(self.is_trusted, NOT_TRUSTED);
        self.check_new_name(name, environment).await?;
        check_url(url)?;
        run(
            &self.git(environment, None),
            &["remote", "add", "--", name, url],
            None,
        )
        .await?;
        Ok(())
    }

    /// `remote` is what the user saw. Nothing happens when it is another one by now.
    pub async fn change_remote(
        &self,
        remote: &ConfiguredRemote,
        name: &str,
        url: &str,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        ensure!(self.is_trusted, NOT_TRUSTED);
        self.check_is_unchanged(remote, environment).await?;
        if name != remote.name {
            self.check_new_name(name, environment).await?;
        }
        check_url(url)?;
        let git = self.git(environment, None);
        let set_url = async |url: &str| {
            run(&git, &["remote", "set-url", "--", &remote.name, url], None).await
        };
        if url != remote.url {
            set_url(url).await?;
        }
        if name != remote.name
            && let Err(error) =
                run(&git, &["remote", "rename", "--", &remote.name, name], None).await
        {
            if url != remote.url {
                set_url(&remote.url)
                    .await
                    .context("The old address could not be put back")?;
            }
            return Err(error);
        }
        Ok(())
    }

    pub async fn remove_remote_settings(
        &self,
        remote: &ConfiguredRemote,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        ensure!(self.is_trusted, NOT_TRUSTED);
        self.check_is_unchanged(remote, environment).await?;
        run(
            &self.git(environment, None),
            &["remote", "remove", "--", &remote.name],
            None,
        )
        .await?;
        Ok(())
    }

    async fn check_is_unchanged(
        &self,
        remote: &ConfiguredRemote,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        let remotes = self.configured_remotes(environment).await?;
        ensure!(
            remotes
                .iter()
                .any(|known| known.name == remote.name && known.url == remote.url),
            "The remote {} was changed in the meantime. Look at the list again.",
            remote.name
        );
        Ok(())
    }

    async fn check_new_name(
        &self,
        name: &str,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        ensure!(!name.is_empty(), "Remote name cannot be empty");
        let git = self.git(environment, None);
        let is_valid = !name.starts_with('-')
            && git
                .build_command(&["check-ref-format", &format!("refs/remotes/{name}/branch")])
                .output()
                .await?
                .status
                .success();
        ensure!(is_valid, "Remote name contains illegal characters");
        let names = String::from_utf8(run(&git, &["remote"], None).await?)?;
        if names.lines().any(|known| known == name) {
            bail!("Remote name '{name}' is already used");
        }
        Ok(())
    }
}

fn check_url(url: &str) -> Result<()> {
    ensure!(!url.is_empty(), "Remote URL cannot be empty");
    ensure!(
        !url.starts_with('-') && !url.contains(['\n', '\r']),
        "Remote URL contains illegal characters"
    );
    Ok(())
}
