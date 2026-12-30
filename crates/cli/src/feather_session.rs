//! Feather: starts an agent session in the running app, for scripts.

use std::{
    fmt::Write as _,
    io::Read as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use cli::{CliRequest, CliResponse, IpcHandshake, SessionRequest, ipc::IpcOneShotServer};
use util::paths::SanitizedPath;

use crate::InstalledApp;

const FROM_INPUT: &str = "-";

#[derive(clap::Args, Debug)]
#[command(next_help_heading = "Agent sessions")]
pub struct SessionArgs {
    /// Start an agent session for this project folder in the running Feather.
    ///
    /// The session opens as a tab behind the current one. Prints one line of JSON once the agent
    /// works. The exit code is 1 when nothing was started, and 3 when the agent is not ready yet.
    // No `conflicts_with` for the paths to open: with them, clap would then accept the options below
    // without this one.
    #[arg(long, value_name = "FOLDER", value_hint = clap::ValueHint::DirPath)]
    new_session: Option<PathBuf>,
    /// The agent of the session, which runs in a terminal: claude, codex, gemini, copilot or
    /// opencode.
    #[arg(long, default_value = "claude", requires = "new_session")]
    agent: String,
    /// The name of the session, in Feather and in Claude Code
    #[arg(long, requires = "new_session")]
    name: Option<String>,
    /// The model, as the agent calls it
    #[arg(long, requires = "new_session")]
    model: Option<String>,
    /// The permission mode, as the agent calls it
    #[arg(long, value_name = "MODE", requires = "new_session")]
    permission_mode: Option<String>,
    /// Work in a new Git worktree, on a new branch with this name or one that Feather chooses
    #[arg(
        long,
        value_name = "BRANCH",
        num_args = 0..=1,
        require_equals = true,
        requires = "new_session"
    )]
    worktree: Option<Option<String>>,
    /// One more folder that Claude Code may use. Can be given several times.
    #[arg(
        long,
        value_name = "FOLDER",
        value_hint = clap::ValueHint::DirPath,
        requires = "new_session"
    )]
    add_dir: Vec<PathBuf>,
    /// The first prompt for Claude Code, which is sent at once. `-` reads it from the input.
    #[arg(
        long,
        value_name = "TEXT",
        allow_hyphen_values = true,
        requires = "new_session"
    )]
    prompt: Option<String>,
}

impl SessionArgs {
    /// `None` when no session is asked for. The paths are those that the app shall open.
    pub fn request(&self, paths: &[String]) -> Result<Option<SessionRequest>> {
        let Some(folder) = &self.new_session else {
            return Ok(None);
        };
        ensure!(
            paths.is_empty(),
            "--new-session takes one folder and opens no other path."
        );
        let folder = existing_folder(folder)?;
        let more_folders = self
            .add_dir
            .iter()
            .map(|folder| existing_folder(folder))
            .collect::<Result<_>>()?;
        let prompt = match self.prompt.as_deref() {
            Some(FROM_INPUT) => {
                let mut input = Vec::new();
                std::io::stdin()
                    .read_to_end(&mut input)
                    .context("The prompt cannot be read from the input")?;
                Some(prompt_from(input)?)
            }
            Some(prompt) => Some(prompt.to_string()),
            None => None,
        };
        ensure!(
            prompt
                .as_ref()
                .is_none_or(|prompt| !prompt.trim().is_empty()),
            "The prompt is empty."
        );
        Ok(Some(SessionRequest {
            folder,
            agent: self.agent.clone(),
            name: self.name.clone(),
            model: self.model.clone(),
            permission_mode: self.permission_mode.clone(),
            in_new_worktree: self.worktree.is_some(),
            branch: self.worktree.clone().flatten(),
            more_folders,
            prompt,
        }))
    }
}

/// The app has a working directory of its own, so it gets the full path.
fn existing_folder(folder: &Path) -> Result<PathBuf> {
    ensure!(folder.is_dir(), "{} is not a folder.", folder.display());
    let folder = folder
        .canonicalize()
        .with_context(|| format!("{} cannot be opened", folder.display()))?;
    Ok(SanitizedPath::new(&folder).as_path().to_path_buf())
}

fn prompt_from(input: Vec<u8>) -> Result<String> {
    let text = String::from_utf8(input).context("The prompt from the input is not UTF-8")?;
    Ok(text.trim_start_matches('\u{feff}').trim_end().to_string())
}

/// Returns the exit status.
pub fn start(
    request: SessionRequest,
    app: &impl InstalledApp,
    user_data_dir: Option<&str>,
) -> Result<i32> {
    let (server, server_name) =
        IpcOneShotServer::<IpcHandshake>::new().context("Handshake with Feather")?;
    ensure!(
        app.send_to_running(&format!("feathercode-cli://{server_name}"), user_data_dir)?,
        "Feather is not running. Start it and try again."
    );
    let (_, handshake) = server.accept().context("Handshake with Feather")?;
    handshake
        .requests
        .send(CliRequest::StartSession(request))
        .context("Asking Feather for the session")?;
    while let Ok(response) = handshake.responses.recv() {
        match response {
            CliResponse::Stdout { message } => println!("{}", only_ascii(&message)),
            CliResponse::Stderr { message } => eprintln!("{message}"),
            CliResponse::Exit { status } => return Ok(status),
            CliResponse::Ping | CliResponse::PromptOpenBehavior => {}
        }
    }
    // An app that cannot read the request closes the connection.
    anyhow::bail!("The running Feather does not know this command. Restart it.")
}

/// PowerShell reads the output of a program in the code page of the console. JSON can do without
/// other characters.
fn only_ascii(json: &str) -> String {
    let mut ascii = String::with_capacity(json.len());
    for character in json.chars() {
        if character.is_ascii() {
            ascii.push(character);
            continue;
        }
        for unit in character.encode_utf16(&mut [0; 2]) {
            // Writing to a string cannot fail.
            write!(ascii, "\\u{unit:04x}").ok();
        }
    }
    ascii
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;
    use crate::Args;

    fn request(arguments: &[&str]) -> Result<Option<SessionRequest>> {
        let arguments = std::iter::once("feathercode").chain(arguments.iter().copied());
        let args = Args::try_parse_from(arguments)?;
        args.session.request(&args.paths_with_position)
    }

    #[test]
    fn test_all_options_reach_the_request() {
        let project = tempfile::tempdir().unwrap();
        let tasks = tempfile::tempdir().unwrap();
        let path = |folder: &tempfile::TempDir| existing_folder(folder.path()).unwrap();
        let text = |folder: &tempfile::TempDir| folder.path().to_str().unwrap().to_string();
        let expected = SessionRequest {
            folder: path(&project),
            agent: "claude".into(),
            name: Some("Fix the login".into()),
            model: Some("opus".into()),
            permission_mode: Some("plan".into()),
            in_new_worktree: true,
            branch: Some("fix/login".into()),
            more_folders: vec![path(&tasks), path(&project)],
            prompt: Some("--read \"it\"\nand go".into()),
        };
        let all = [
            "--new-session",
            &text(&project),
            "--name",
            "Fix the login",
            "--model",
            "opus",
            "--permission-mode",
            "plan",
            "--worktree=fix/login",
            "--add-dir",
            &text(&tasks),
            "--add-dir",
            &text(&project),
            "--prompt",
            "--read \"it\"\nand go",
        ];
        assert_eq!(request(&all).unwrap(), Some(expected));

        let short = request(&["--new-session", &text(&project), "--worktree"]).unwrap();
        assert_eq!(
            short,
            Some(SessionRequest {
                folder: path(&project),
                agent: "claude".into(),
                name: None,
                model: None,
                permission_mode: None,
                in_new_worktree: true,
                branch: None,
                more_folders: Vec::new(),
                prompt: None,
            })
        );
        assert!(!path(&project).to_string_lossy().starts_with(r"\\?\"));
    }

    #[test]
    fn test_wrong_options_are_refused() {
        let project = tempfile::tempdir().unwrap();
        let folder = project.path().to_str().unwrap();
        assert_eq!(request(&[folder]).unwrap(), None);
        for arguments in [
            &["--name", "x"][..],
            &["--prompt", "x", folder],
            &["--new-session", folder, folder],
            &["--new-session", folder, "--prompt", " \n"],
            &["--new-session", folder, "--effort", "high"],
        ] {
            assert!(request(arguments).is_err(), "{arguments:?}");
        }
        let missing = project.path().join("nope");
        for arguments in [
            [
                "--new-session",
                missing.to_str().unwrap(),
                "--add-dir",
                folder,
            ],
            [
                "--new-session",
                folder,
                "--add-dir",
                missing.to_str().unwrap(),
            ],
        ] {
            let error = request(&arguments).unwrap_err().to_string();
            assert_eq!(error, format!("{} is not a folder.", missing.display()));
        }
    }

    #[test]
    fn test_the_prompt_from_the_input_is_kept() {
        let input = "\u{feff}  First\r\nsecond ü\r\n\r\n".as_bytes().to_vec();
        assert_eq!(prompt_from(input).unwrap(), "  First\r\nsecond ü");
        assert!(prompt_from(vec![0xff, 0xfe]).is_err());
    }

    #[test]
    fn test_the_output_is_ascii_and_the_same_json() {
        let json = r#"{"name":"Sửa lỗi 🪶","folder":"D:\\app"}"#;
        let ascii = only_ascii(json);
        assert!(ascii.is_ascii());
        assert_eq!(
            ascii,
            r#"{"name":"S\u1eeda l\u1ed7i \ud83e\udeb6","folder":"D:\\app"}"#
        );
    }
}
