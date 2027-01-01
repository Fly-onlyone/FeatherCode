use std::ffi::OsStr;
#[cfg(not(target_os = "macos"))]
use std::path::Path;

#[cfg(target_os = "macos")]
mod darwin;

#[cfg(target_os = "macos")]
pub use darwin::{Child, Command, Stdio};

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000_u32;

// Feather: a child inherits an idle priority class. Feather does not give itself one, but Task
// Manager or the program that started Feather can.
#[cfg(target_os = "windows")]
const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020_u32;

// Feather: replaces the re-export of gpui_util::new_std_command, which cannot set NORMAL_PRIORITY_CLASS.
#[cfg(target_os = "windows")]
pub fn new_std_command(program: impl AsRef<OsStr>) -> std::process::Command {
    use std::os::windows::process::CommandExt;

    let mut command = std::process::Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS);
    command
}

#[cfg(not(target_os = "windows"))]
pub fn new_std_command(program: impl AsRef<OsStr>) -> std::process::Command {
    std::process::Command::new(program)
}

pub fn new_command(program: impl AsRef<OsStr>) -> Command {
    Command::new(program)
}

#[cfg(not(target_os = "macos"))]
pub type Child = smol::process::Child;

#[cfg(not(target_os = "macos"))]
pub use std::process::Stdio;

#[cfg(not(target_os = "macos"))]
pub struct Command(smol::process::Command, ConfiguredStdio);

// Feather: `output` starts the process through `spawn`, so it has to know which streams still need
// the default that `smol::process::Command::output` would give them.
#[cfg(not(target_os = "macos"))]
#[derive(Default)]
struct ConfiguredStdio {
    stdin: bool,
    stdout: bool,
    stderr: bool,
}

#[cfg(not(target_os = "macos"))]
impl std::fmt::Debug for Command {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("Command").field(&self.0).finish()
    }
}

#[cfg(not(target_os = "macos"))]
impl Command {
    #[inline]
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        #[cfg(target_os = "windows")]
        {
            use smol::process::windows::CommandExt;
            let mut cmd = smol::process::Command::new(program);
            cmd.creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS);
            Self(cmd, ConfiguredStdio::default())
        }
        #[cfg(not(target_os = "windows"))]
        Self(
            smol::process::Command::new(program),
            ConfiguredStdio::default(),
        )
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.0.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.0.args(args);
        self
    }

    pub fn get_args(&self) -> impl Iterator<Item = &OsStr> {
        self.0.get_args()
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, val: impl AsRef<OsStr>) -> &mut Self {
        self.0.env(key, val);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.0.envs(vars);
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        self.0.env_remove(key);
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.0.env_clear();
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.0.current_dir(dir);
        self
    }

    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.0.stdin(cfg.into());
        self.1.stdin = true;
        self
    }

    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.0.stdout(cfg.into());
        self.1.stdout = true;
        self
    }

    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.0.stderr(cfg.into());
        self.1.stderr = true;
        self
    }

    pub fn kill_on_drop(&mut self, kill_on_drop: bool) -> &mut Self {
        self.0.kill_on_drop(kill_on_drop);
        self
    }

    pub fn spawn(&mut self) -> std::io::Result<Child> {
        let child = self.0.spawn()?;
        crate::process::end_with_this_process(child.id());
        Ok(child)
    }

    /// Feather: gives the program the variables that it would have when the user started it from the
    /// Start menu, instead of those of Feather. Call it before [`Command::env`].
    #[cfg(target_os = "windows")]
    pub fn use_environment_of_user(&mut self) -> std::io::Result<&mut Self> {
        self.env_clear();
        self.envs(environment_of_user()?);
        Ok(self)
    }

    /// Feather: like [`Command::spawn`], for a program that has to go on when Feather ends, such as
    /// the installer of an update.
    pub fn spawn_independent(&mut self) -> std::io::Result<Child> {
        #[cfg(target_os = "windows")]
        stop_inheriting_standard_handles();
        self.0.spawn()
    }

    pub async fn output(&mut self) -> std::io::Result<std::process::Output> {
        if !self.1.stdin {
            self.0.stdin(Stdio::null());
        }
        if !self.1.stdout {
            self.0.stdout(Stdio::piped());
        }
        if !self.1.stderr {
            self.0.stderr(Stdio::piped());
        }
        self.spawn()?.output().await
    }

    pub async fn status(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let mut child = self.spawn()?;
        child.status().await
    }

    pub fn get_program(&self) -> &OsStr {
        self.0.get_program()
    }
}

/// Feather: a child gets every handle that can be inherited, also when its own streams are others.
/// Who reads the output of Feather through a pipe would then wait until a program ends that goes on
/// without Feather. A child that shall have the streams of Feather still gets copies of them.
#[cfg(target_os = "windows")]
fn stop_inheriting_standard_handles() {
    use std::os::windows::io::AsRawHandle as _;
    use windows::Win32::Foundation::{
        HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation,
    };

    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // A program with a window mostly has none.
        if handle.is_null() {
            continue;
        }
        // SAFETY: only changes a flag, and fails for a handle that is not valid.
        let result = unsafe {
            SetHandleInformation(
                HANDLE(handle),
                HANDLE_FLAG_INHERIT.0,
                HANDLE_FLAGS::default(),
            )
        };
        if let Err(error) = result {
            log::debug!("a standard handle stays inheritable: {error}");
        }
    }
}

/// The variables that Windows gives to what the user starts from the Start menu.
#[cfg(target_os = "windows")]
fn environment_of_user() -> std::io::Result<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt as _};
    use windows::{
        Win32::{
            Foundation::HANDLE,
            Security::{TOKEN_DUPLICATE, TOKEN_QUERY},
            System::{
                Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
                Threading::{GetCurrentProcess, OpenProcessToken},
            },
        },
        core::Owned,
    };

    let mut token = HANDLE::default();
    // SAFETY: the pointer is valid for writes.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut token,
        )
    }?;
    // SAFETY: the handle was just opened, and nothing else closes it.
    let token = unsafe { Owned::new(token) };
    let mut block = std::ptr::null_mut();
    // SAFETY: the token is open, and the pointer is valid for writes.
    unsafe { CreateEnvironmentBlock(&mut block, Some(*token), false) }?;

    let mut variables = Vec::new();
    let mut text = block.cast::<u16>().cast_const();
    loop {
        let mut length = 0;
        // SAFETY: the block is a row of texts that each end with a zero, with an empty one at its
        // end, and `text` is the start of one of them.
        let variable = unsafe {
            while *text.add(length) != 0 {
                length += 1;
            }
            std::slice::from_raw_parts(text, length)
        };
        if variable.is_empty() {
            break;
        }
        // The name of a hidden variable begins with the sign itself.
        let sign = variable
            .iter()
            .skip(1)
            .position(|unit| *unit == u16::from(b'='));
        if let Some(before_sign) = sign {
            let (name, value) = variable.split_at(before_sign + 1);
            variables.push((
                OsString::from_wide(name),
                OsString::from_wide(value.get(1..).unwrap_or_default()),
            ));
        }
        // SAFETY: the next text begins behind the zero of this one.
        text = unsafe { text.add(length + 1) };
    }
    // SAFETY: the block came from `CreateEnvironmentBlock`, and nothing points into it any more.
    unsafe { DestroyEnvironmentBlock(block) }?;
    Ok(variables)
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn test_a_program_with_the_environment_of_the_user_gets_none_of_ours() {
        // Cargo gives it to every test.
        const OURS: &str = "CARGO_MANIFEST_DIR";
        assert!(std::env::var_os(OURS).is_some());

        let mut command = new_command("cmd.exe");
        command.args(["/C", "set"]);
        command
            .use_environment_of_user()
            .expect("failed to read the environment of the user");
        let output = smol::block_on(command.output()).expect("failed to start a program");

        let variables = String::from_utf8_lossy(&output.stdout).to_uppercase();
        for name in ["SYSTEMROOT=", "USERPROFILE=", "PATH="] {
            assert!(variables.contains(name), "no {name} in {variables}");
        }
        assert!(!variables.contains(OURS), "{variables}");
    }

    #[test]
    fn test_output_captures_only_streams_the_caller_left_open() {
        let mut command = new_command("cmd.exe");
        command.args(["/C", "echo printed& echo failed>&2"]);
        let output = smol::block_on(command.output()).expect("failed to run cmd");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "printed");
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "failed");

        let mut command = new_command("cmd.exe");
        command
            .args(["/C", "echo printed& echo failed>&2"])
            .stdout(Stdio::null());
        let output = smol::block_on(command.output()).expect("failed to run cmd");
        assert!(output.stdout.is_empty());
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "failed");
    }

    #[test]
    fn test_an_independent_program_does_not_get_the_standard_output() {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};

        let mut child = new_command("cmd.exe")
            .args(["/C", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn_independent()
            .expect("failed to start a program");
        smol::block_on(child.status()).expect("failed to wait for the program");

        let mut flags = 0;
        // SAFETY: the pointer is valid for writes.
        let result =
            unsafe { GetHandleInformation(HANDLE(std::io::stdout().as_raw_handle()), &mut flags) };
        if result.is_ok() {
            assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0);
        }
    }
}
