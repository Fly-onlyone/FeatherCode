//! A tunnel through the `ssh` program of the system, which already knows the keys, the agent and
//! the `~/.ssh/config` of the user.

use crate::{DatabaseError, ErrorKind, HostAddress, SshSettings, error::Result};
use std::{ffi::OsString, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::AsyncReadExt as _,
    net::{TcpListener, TcpStream},
    process::{Child, Command},
};

const LOCAL_ADDRESS: &str = "127.0.0.1";
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_MESSAGE_LENGTH: usize = 8 * 1024;

pub(crate) struct SshTunnel {
    /// Ends with the tunnel, because of `kill_on_drop`.
    process: Child,
    pub local_port: u16,
}

impl SshTunnel {
    /// The caller sets the time limit.
    pub async fn open(settings: &SshSettings, target: &HostAddress, port: u16) -> Result<Self> {
        if settings.host.is_empty() {
            return Err(DatabaseError::new(
                ErrorKind::Settings,
                "The SSH configuration of this data source is stored outside the project. Enter its host in the data source.",
            ));
        }
        let local_port = free_port().await?;
        let arguments = arguments(settings, target, port, local_port)?;
        let mut process = Command::from(util::command::new_std_command("ssh"))
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                DatabaseError::new(
                    ErrorKind::Ssh,
                    "The ssh program cannot be started. On Windows, install the optional feature \"OpenSSH Client\".",
                )
                .with_detail(error)
            })?;
        if let Some(process_id) = process.id() {
            util::process::end_with_this_process(process_id);
        }
        let messages = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let reader = process.stderr.take().map(|mut stderr| {
            let messages = messages.clone();
            tokio::spawn(async move {
                let mut chunk = [0; 1024];
                // ssh stops when nobody reads its messages, so read on after the limit.
                while let Ok(length @ 1..) = stderr.read(&mut chunk).await {
                    let mut messages = messages.lock().await;
                    if messages.len() < MAX_MESSAGE_LENGTH {
                        messages.extend_from_slice(chunk.get(..length).unwrap_or_default());
                    }
                }
            })
        });

        loop {
            if let Some(status) = process
                .try_wait()
                .map_err(|error| DatabaseError::local("Waiting for ssh", error))?
            {
                if let Some(reader) = reader {
                    // Its result says nothing: the messages are what matters.
                    reader.await.ok();
                }
                let messages = messages.lock().await;
                return Err(failure(
                    &String::from_utf8_lossy(&messages),
                    &settings.host,
                    status.code(),
                ));
            }
            if TcpStream::connect((LOCAL_ADDRESS, local_port))
                .await
                .is_ok()
            {
                return Ok(Self {
                    process,
                    local_port,
                });
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    pub fn is_open(&mut self) -> bool {
        matches!(self.process.try_wait(), Ok(None))
    }
}

async fn free_port() -> Result<u16> {
    let port = async {
        TcpListener::bind((LOCAL_ADDRESS, 0))
            .await?
            .local_addr()
            .map(|address| address.port())
    };
    port.await
        .map_err(|error| DatabaseError::local("Finding a free port for the SSH tunnel", error))
}

/// The host and the user come from a file of the project, so nothing in them may turn into an
/// option of ssh or into a command.
fn arguments(
    settings: &SshSettings,
    target: &HostAddress,
    port: u16,
    local_port: u16,
) -> Result<Vec<OsString>> {
    let is_safe = |text: &str| {
        !text.is_empty()
            && !text.starts_with('-')
            && text.chars().all(|character| {
                character.is_alphanumeric()
                    || matches!(character, '.' | '-' | '_' | ':' | '@' | '\\' | '+')
            })
    };
    for (text, what) in [
        (Some(settings.host.as_str()), "The SSH host"),
        (settings.user.as_deref(), "The SSH user"),
        (Some(target.host.as_str()), "The database host"),
    ] {
        if text.is_some_and(|text| !is_safe(text)) {
            return Err(DatabaseError::new(
                ErrorKind::Settings,
                format!("{what} has characters that an SSH tunnel cannot use."),
            ));
        }
    }
    let target_host = if target.host.contains(':') {
        format!("[{}]", target.host)
    } else {
        target.host.clone()
    };
    let mut arguments: Vec<OsString> = vec![
        "-N".into(),
        "-T".into(),
        "-L".into(),
        format!("{LOCAL_ADDRESS}:{local_port}:{target_host}:{port}").into(),
    ];
    for option in [
        "ExitOnForwardFailure=yes",
        // Nobody could answer a question, so ssh must fail instead of asking.
        "BatchMode=yes",
        "ServerAliveInterval=30",
        "ServerAliveCountMax=3",
        // A shared connection would outlive this process, and the tunnel with it.
        "ControlMaster=no",
        "ControlPath=none",
    ] {
        arguments.push("-o".into());
        arguments.push(option.into());
    }
    if let Some(port) = settings.port {
        arguments.push("-p".into());
        arguments.push(port.to_string().into());
    }
    if let Some(user) = &settings.user {
        arguments.push("-l".into());
        arguments.push(user.into());
    }
    if let Some(key_file) = &settings.key_file {
        arguments.push("-i".into());
        arguments.push(key_file.into());
    }
    arguments.push(settings.host.clone().into());
    Ok(arguments)
}

fn failure(messages: &str, host: &str, code: Option<i32>) -> DatabaseError {
    let contains = |text: &str| messages.contains(text);
    let message = if contains("Host key verification failed") {
        format!(
            "This computer does not know the key of the SSH host {host}, or the key has changed. Connect once with ssh in a terminal and check the key."
        )
    } else if contains("Permission denied") {
        format!(
            "The SSH host {host} refused the login. Feather uses the keys of the ssh program and its agent, and cannot enter a password or the passphrase of a key."
        )
    } else if contains("Could not resolve hostname") {
        format!("The SSH host {host} was not found.")
    } else if contains("Connection refused") {
        format!("Nothing listens at the SSH port of {host}.")
    } else if contains("timed out") {
        format!("The SSH host {host} did not answer in time.")
    } else {
        match code {
            Some(code) => format!("The SSH tunnel to {host} ended with code {code}."),
            None => format!("The SSH tunnel to {host} ended."),
        }
    };
    DatabaseError::new(ErrorKind::Ssh, message).with_detail(messages.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> SshSettings {
        SshSettings {
            config_id: None,
            host: "jump.example.com".into(),
            port: Some(2222),
            user: Some("anna".into()),
            key_file: Some("key file".into()),
        }
    }

    #[test]
    fn the_arguments_of_a_tunnel() {
        let arguments =
            arguments(&settings(), &HostAddress::new("::1", None), 5432, 40000).unwrap();
        let has = |pair: [&str; 2]| {
            arguments
                .windows(2)
                .any(|window| window.iter().zip(pair).all(|(left, right)| left == right))
        };
        assert!(has(["-L", "127.0.0.1:40000:[::1]:5432"]));
        assert!(has(["-p", "2222"]));
        assert!(has(["-l", "anna"]));
        assert!(has(["-i", "key file"]));
        assert_eq!(arguments.last().unwrap(), "jump.example.com");
    }

    #[test]
    fn a_project_cannot_smuggle_in_an_option() {
        let target = HostAddress::new("db", None);
        for host in ["-oProxyCommand=calc", "", "a b", "a;b", "$(x)", "a\nb"] {
            let mut settings = settings();
            settings.host = host.into();
            assert!(arguments(&settings, &target, 1, 2).is_err(), "{host}");
        }
        let mut with_user = settings();
        with_user.user = Some("-oX".into());
        assert!(arguments(&with_user, &target, 1, 2).is_err());
        assert!(arguments(&settings(), &HostAddress::new("/tmp/socket", None), 1, 2).is_err());
    }

    #[test]
    fn failures_are_sentences() {
        let error = failure("anna@h: Permission denied (publickey).", "h", Some(255));
        assert_eq!(error.kind, ErrorKind::Ssh);
        assert!(error.message.contains("refused the login"));
        assert!(
            failure("Host key verification failed.", "h", Some(255))
                .message
                .contains("does not know the key")
        );
    }
}
