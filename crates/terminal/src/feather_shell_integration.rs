//! Feather: starts PowerShell and Git Bash with a small script that marks where the prompt ends and
//! what ran. The completion of commands needs to know both. Nothing is written into a file of the
//! user, and their profile runs as it does without the script.

use anyhow::{Context as _, Result};
use std::{
    hash::{BuildHasher as _, Hasher as _, RandomState},
    path::{Path, PathBuf},
};

const POWER_SHELL_SCRIPT: &str = include_str!("feather_shell_integration/powershell.ps1");
const BASH_SCRIPT: &str = include_str!("feather_shell_integration/bash.sh");
const BASH_SCRIPT_NAME: &str = "feather-shell-integration.sh";
const IDENTIFIER: &str = "FEATHER_ID";
/// What the script for PowerShell holds and no other argument does.
const POWER_SHELL_SIGN: &str = "$Global:__Feather = @{";

/// The shells that the script knows, with the rules for their command lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandShell {
    PowerShell,
    Bash,
}

/// How a shell is started so that it gives marks.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ShellIntegration {
    pub(crate) shell: CommandShell,
    pub(crate) arguments: Vec<String>,
    pub(crate) variables: Vec<(&'static str, String)>,
    /// The marks of this shell carry it. Other output, such as that of a file, can't know it.
    pub(crate) identifier: String,
    /// Where the `/` of Git Bash is.
    pub(crate) root: Option<PathBuf>,
}

impl ShellIntegration {
    /// `None` for a shell without a script, and for one with arguments whose meaning together with
    /// the script is not known.
    pub(crate) fn new(
        program: &Path,
        arguments: &[String],
        data_folder: &Path,
    ) -> Result<Option<Self>> {
        let name = program
            .file_stem()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let identifier = format!(
            "feather-{:016x}",
            RandomState::new().build_hasher().finish()
        );
        match name.as_str() {
            "powershell" | "pwsh" => {
                let is_known = |argument: &String| {
                    ["-nologo", "-nol", "-noprofile", "-nop", "-noexit", "-noe"]
                        .contains(&argument.to_ascii_lowercase().as_str())
                };
                if !arguments.iter().all(is_known) {
                    return Ok(None);
                }
                let mut arguments = arguments.to_vec();
                arguments.push("-NoExit".to_string());
                arguments.push("-Command".to_string());
                arguments.push(power_shell_script(&identifier));
                Ok(Some(Self {
                    shell: CommandShell::PowerShell,
                    arguments,
                    variables: Vec::new(),
                    identifier,
                    root: None,
                }))
            }
            "bash" => {
                // The `bash.exe` of Windows itself starts WSL and has no such folder.
                let Some(root) = root_of_git_bash(program) else {
                    return Ok(None);
                };
                let mut is_login = false;
                for argument in arguments {
                    match argument.as_str() {
                        "--login" | "-l" | "-li" | "-il" => is_login = true,
                        "-i" => {}
                        _ => return Ok(None),
                    }
                }
                let script = write_bash_script(data_folder)?;
                let mut variables = vec![("FEATHER_SHELL_ID", identifier.clone())];
                if is_login {
                    variables.push(("FEATHER_LOGIN_SHELL", "1".to_string()));
                }
                Ok(Some(Self {
                    shell: CommandShell::Bash,
                    arguments: vec!["--init-file".to_string(), script, "-i".to_string()],
                    variables,
                    identifier,
                    root: Some(root),
                }))
            }
            _ => Ok(None),
        }
    }
}

fn power_shell_script(identifier: &str) -> String {
    POWER_SHELL_SCRIPT
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
        .replace(IDENTIFIER, identifier)
}

fn root_of_git_bash(program: &Path) -> Option<PathBuf> {
    let folder = program.parent()?;
    [folder.parent(), folder.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
        .find(|root| root.join("usr").join("bin").join("bash.exe").is_file())
        .map(|root| {
            // Long paths of Windows start with this, and Git Bash does not know them.
            let root = root.to_string_lossy();
            PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root))
        })
}

/// Bash can't take the script as an argument, so it is a file of Feather's own.
fn write_bash_script(data_folder: &Path) -> Result<String> {
    let script = BASH_SCRIPT.replace("\r\n", "\n");
    let path = data_folder.join(BASH_SCRIPT_NAME);
    if !std::fs::read_to_string(&path).is_ok_and(|written| written == script) {
        std::fs::create_dir_all(data_folder)
            .with_context(|| format!("can't make the folder {}", data_folder.display()))?;
        // Another shell may be reading the file at this moment.
        let temporary = data_folder.join(format!("{BASH_SCRIPT_NAME}.{}", std::process::id()));
        std::fs::write(&temporary, script)
            .and_then(|()| std::fs::rename(&temporary, &path))
            .with_context(|| format!("can't write {}", path.display()))?;
    }
    Ok(path.to_string_lossy().replace('\\', "/"))
}

/// The arguments of a process without those that Feather added, for titles.
pub(crate) fn without_integration(mut arguments: Vec<String>) -> Vec<String> {
    let added = arguments
        .iter()
        .position(|argument| argument.contains(POWER_SHELL_SIGN))
        .and_then(|script| Some(script.checked_sub(2)?..script + 1))
        .or_else(|| {
            let script = arguments
                .iter()
                .position(|argument| argument.ends_with(BASH_SCRIPT_NAME))?;
            Some(script.checked_sub(1)?..(script + 2).min(arguments.len()))
        });
    if let Some(added) = added {
        arguments.drain(added);
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(program: &Path, arguments: &[&str], folder: &Path) -> Option<ShellIntegration> {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        ShellIntegration::new(program, &arguments, folder).unwrap()
    }

    #[test]
    fn power_shell_gets_the_script_as_one_argument() {
        let folder = tempfile::tempdir().unwrap();
        let program = Path::new("PowerShell.exe");
        let integration = started(program, &["-NoLogo"], folder.path()).unwrap();
        assert_eq!(integration.shell, CommandShell::PowerShell);
        assert_eq!(
            integration.arguments[..3],
            ["-NoLogo", "-NoExit", "-Command"]
        );
        let script = &integration.arguments[3];
        assert!(script.contains(&format!("aid={}'", integration.identifier)));
        // A quote would end the argument, and a comment would hide what follows it.
        assert!(!script.contains('"') && !script.contains(IDENTIFIER));
        assert!(script.lines().all(|line| !line.contains('#')), "{script}");
        assert_eq!(
            without_integration(
                std::iter::once("powershell.exe".to_string())
                    .chain(integration.arguments)
                    .collect()
            ),
            ["powershell.exe", "-NoLogo"]
        );
        let other = started(program, &[], folder.path()).unwrap();
        assert_ne!(other.identifier, integration.identifier);
    }

    #[test]
    fn git_bash_reads_a_file_of_feather() {
        let folder = tempfile::tempdir().unwrap();
        let git = folder.path().join("Git");
        for part in ["bin", "usr/bin"] {
            std::fs::create_dir_all(git.join(part)).unwrap();
            std::fs::write(git.join(part).join("bash.exe"), "").unwrap();
        }
        let data = folder.path().join("data");
        for program in ["bin", "usr/bin"] {
            let program = git.join(program).join("bash.exe");
            let integration = started(&program, &["--login", "-i"], &data).unwrap();
            assert_eq!(integration.root.as_deref(), Some(git.as_path()));
            assert_eq!(integration.arguments.len(), 3);
            assert!(integration.arguments[1].ends_with(BASH_SCRIPT_NAME));
            assert!(
                integration
                    .variables
                    .contains(&("FEATHER_LOGIN_SHELL", "1".to_string()))
            );
            assert_eq!(
                without_integration(
                    std::iter::once("bash".to_string())
                        .chain(integration.arguments)
                        .collect()
                ),
                ["bash"]
            );
        }
        let files: Vec<_> = std::fs::read_dir(&data).unwrap().collect();
        assert_eq!(files.len(), 1, "no temporary file is left");
        let script = std::fs::read(data.join(BASH_SCRIPT_NAME)).unwrap();
        assert!(!script.contains(&b'\r'));
        let integration = started(&git.join("bin").join("bash.exe"), &[], &data).unwrap();
        assert_eq!(integration.variables.len(), 1);
    }

    #[test]
    fn other_shells_start_as_before() {
        let folder = tempfile::tempdir().unwrap();
        for (program, arguments) in [
            ("cmd.exe", vec![]),
            ("wsl.exe", vec!["--distribution", "Debian"]),
            ("ssh.exe", vec!["host"]),
            ("System32/bash.exe", vec![]),
            ("pwsh.exe", vec!["-Command", "Get-Date"]),
            ("powershell.exe", vec!["-File", "start.ps1"]),
        ] {
            let program = folder.path().join(program);
            assert_eq!(started(&program, &arguments, folder.path()), None);
        }
        let arguments = ["git", "log"].map(str::to_string).to_vec();
        assert_eq!(without_integration(arguments.clone()), arguments);
    }
}
