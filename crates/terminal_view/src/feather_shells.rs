//! The shells on this computer, for "New Predefined Session". They are looked for in the places
//! their installers use; no program is started to find one.

use collections::HashMap;
use std::path::{Path, PathBuf};
use task::Shell;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PredefinedShell {
    /// The name in the list and on the tab.
    pub name: String,
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub variables: Vec<(&'static str, &'static str)>,
}

impl PredefinedShell {
    pub fn environment(&self) -> HashMap<String, String> {
        self.variables
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    pub fn shell(&self) -> Shell {
        Shell::WithArguments {
            program: self.program.to_string_lossy().into_owned(),
            args: self.arguments.clone(),
            title_override: Some(self.name.clone()),
        }
    }
}

/// Where this computer keeps programs.
#[derive(Default)]
pub struct Places {
    pub program_files: Vec<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub system_root: Option<PathBuf>,
    /// The bash of the Git that is in use.
    pub git_bash: Option<PathBuf>,
    pub wsl_distributions: Vec<String>,
}

/// In the order of JetBrains IDEs.
pub fn found(places: &Places, exists: impl Fn(&Path) -> bool) -> Vec<PredefinedShell> {
    let first = |candidates: Vec<Option<PathBuf>>| {
        candidates.into_iter().flatten().find(|path| exists(path))
    };
    let system = |parts: &[&str]| places.system_root.as_ref().map(|root| joined(root, parts));
    let in_program_files = |parts: &[&str]| {
        places
            .program_files
            .iter()
            .map(|folder| Some(joined(folder, parts)))
            .collect::<Vec<_>>()
    };
    let in_local_app_data = |parts: &[&str]| {
        places
            .local_app_data
            .as_ref()
            .map(|folder| joined(folder, parts))
    };
    let mut shells = Vec::new();
    let mut add = |name: &str,
                   program: Option<PathBuf>,
                   arguments: &[&str],
                   variables: &[(&'static str, &'static str)]| {
        if let Some(program) = program {
            shells.push(PredefinedShell {
                name: name.to_string(),
                program,
                arguments: arguments.iter().map(ToString::to_string).collect(),
                variables: variables.to_vec(),
            });
        }
    };

    add(
        "Windows PowerShell",
        first(vec![system(&[
            "System32",
            "WindowsPowerShell",
            "v1.0",
            "powershell.exe",
        ])]),
        &[],
        &[],
    );
    add(
        "Command Prompt",
        first(vec![system(&["System32", "cmd.exe"])]),
        &[],
        &[],
    );
    let mut power_shell = in_program_files(&["PowerShell", "7", "pwsh.exe"]);
    // The package of the Store has an alias here.
    power_shell.push(in_local_app_data(&["Microsoft", "WindowsApps", "pwsh.exe"]));
    add("PowerShell", first(power_shell), &[], &[]);

    let mut bash = vec![places.git_bash.clone()];
    bash.extend(in_program_files(&["Git", "bin", "bash.exe"]));
    bash.push(in_local_app_data(&["Programs", "Git", "bin", "bash.exe"]));
    // A login shell goes to the home folder unless it is told to stay.
    add(
        "Git Bash",
        first(bash),
        &["--login", "-i"],
        &[("CHERE_INVOKING", "1")],
    );

    if let Some(wsl) = first(vec![system(&["System32", "wsl.exe"])]) {
        let mut distributions: Vec<&String> = places
            .wsl_distributions
            .iter()
            // These run Docker and are not for a person.
            .filter(|name| !name.starts_with("docker-desktop"))
            .collect();
        distributions.sort_by_key(|name| name.to_lowercase());
        for distribution in distributions {
            add(
                distribution,
                Some(wsl.clone()),
                &["--distribution", distribution],
                &[],
            );
        }
    }
    shells
}

fn joined(folder: &Path, parts: &[&str]) -> PathBuf {
    parts
        .iter()
        .fold(folder.to_path_buf(), |path, part| path.join(part))
}

#[cfg(windows)]
fn places_of_this_computer() -> Places {
    let folder = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut program_files: Vec<PathBuf> = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(folder)
        .collect();
    program_files.dedup();
    Places {
        program_files,
        local_app_data: folder("LOCALAPPDATA"),
        system_root: folder("SystemRoot"),
        git_bash: util::shell::get_windows_bash().map(|(bash, _)| PathBuf::from(bash)),
        wsl_distributions: wsl_distributions(),
    }
}

#[cfg(windows)]
fn wsl_distributions() -> Vec<String> {
    // The key is missing where WSL has no distribution.
    let Ok(distributions) =
        windows_registry::CURRENT_USER.open("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss")
    else {
        return Vec::new();
    };
    let Ok(keys) = distributions.keys() else {
        return Vec::new();
    };
    keys.filter_map(|key| {
        distributions
            .open(&key)
            .ok()?
            .get_string("DistributionName")
            .ok()
    })
    .collect()
}

/// The shells that are installed. Feather looks for them on Windows only.
pub fn installed() -> Vec<PredefinedShell> {
    #[cfg(windows)]
    {
        // The alias of a Store package can't be opened like a file, so its own entry is asked for.
        found(&places_of_this_computer(), |path| {
            std::fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.is_dir())
        })
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places() -> Places {
        Places {
            program_files: vec![PathBuf::from("programs")],
            local_app_data: Some(PathBuf::from("local")),
            system_root: Some(PathBuf::from("windows")),
            git_bash: None,
            wsl_distributions: vec![
                "docker-desktop".to_string(),
                "Ubuntu".to_string(),
                "Debian".to_string(),
            ],
        }
    }

    #[test]
    fn the_shells_come_in_the_order_of_jetbrains() {
        let shells = found(&places(), |_| true);
        let names: Vec<_> = shells.iter().map(|shell| shell.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Windows PowerShell",
                "Command Prompt",
                "PowerShell",
                "Git Bash",
                "Debian",
                "Ubuntu",
            ]
        );
        assert_eq!(shells[4].arguments, ["--distribution", "Debian"]);
    }

    #[test]
    fn what_is_not_there_is_not_offered() {
        let store_alias = joined(
            Path::new("local"),
            &["Microsoft", "WindowsApps", "pwsh.exe"],
        );
        let shells = found(&places(), |path| path == store_alias);
        assert_eq!(shells.len(), 1);
        assert_eq!(shells[0].program, store_alias);
        assert!(found(&Places::default(), |_| true).is_empty());
    }
}
