//! Lets Windows start the helper at the next sign-in, for an update that is ended, for example by
//! a shutdown, while the program of Feather is moved away. The user then has nothing to start.

use std::{ffi::OsString, path::Path};

use anyhow::{Context as _, Result, ensure};
use windows::Win32::{
    Foundation::ERROR_FILE_NOT_FOUND,
    System::Registry::{HKEY, RegFlushKey},
};
use windows_registry::CURRENT_USER;

/// The installer deletes the same value, see `crates/zed/resources/windows/zed.iss`.
const RUN_ONCE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
/// Because of the `!`, Windows deletes the value after the command has ended and not before it.
const RUN_ONCE_VALUE: &str = "!FeatherCodeUpdate";
/// Windows runs no longer command from this key.
const LONGEST_COMMAND: usize = 260;

/// Only finishes an update that left Feather without its program. It follows `--launch false`, so
/// that the helper of an older version, which does not know it, does not start Feather with it.
const FINISH_ARGUMENT: &str = "--finish-update";

pub(crate) fn is_start_at_sign_in(arguments: &[OsString]) -> bool {
    arguments.iter().any(|argument| argument == FINISH_ARGUMENT)
}

pub(crate) struct SignInRepair {
    key: String,
}

impl SignInRepair {
    pub(crate) fn new() -> Self {
        Self {
            key: RUN_ONCE_KEY.to_string(),
        }
    }

    /// Runs `update`. When this process is ended meanwhile, or the update leaves no `program`
    /// behind, Windows starts `helper` at the next sign-in.
    pub(crate) fn cover<T>(&self, helper: &Path, program: &Path, update: impl FnOnce() -> T) -> T {
        if let Err(error) = self.turn_on(helper) {
            log::warn!("Windows will not finish this update if it is ended: {error:#}");
        }
        let result = update();
        if program.is_file()
            && let Err(error) = self.turn_off()
        {
            log::warn!("{error:#}");
        }
        result
    }

    fn turn_on(&self, helper: &Path) -> Result<()> {
        let command = format!("\"{}\" --launch false {FINISH_ARGUMENT}", helper.display());
        ensure!(
            command.encode_utf16().count() <= LONGEST_COMMAND,
            "the path of the helper is too long: {command}"
        );
        let key = CURRENT_USER
            .create(&self.key)
            .and_then(|key| key.set_string(RUN_ONCE_VALUE, &command).map(|()| key))
            .context("failed to ask for a start at the next sign-in")?;
        // Windows writes the registry to the disk some seconds later, and the power can fail first.
        // SAFETY: `key` is open until the end of this function.
        unsafe { RegFlushKey(HKEY(key.as_raw())) }
            .ok()
            .context("failed to write the registry to the disk")
    }

    fn turn_off(&self) -> Result<()> {
        let removed = CURRENT_USER
            .create(&self.key)
            .and_then(|key| key.remove_value(RUN_ONCE_VALUE));
        match removed {
            Err(error) if error.code().0 == ERROR_FILE_NOT_FOUND.to_hresult().0 => Ok(()),
            removed => removed.context("failed to take back the start at the next sign-in"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;

    impl SignInRepair {
        fn is_on(&self) -> bool {
            CURRENT_USER
                .open(&self.key)
                .and_then(|key| key.get_string(RUN_ONCE_VALUE))
                .is_ok()
        }
    }

    #[test]
    fn windows_finishes_only_an_update_that_left_no_program() -> Result<()> {
        let test_key = format!(r"Software\FeatherCode-Update-Test-{}", std::process::id());
        let repair = SignInRepair {
            key: test_key.clone(),
        };
        let folder = tempfile::tempdir()?;
        let program = folder.path().join("feathercode.exe");
        let helper = Path::new(r"C:\Some Folder\tools\auto_update_helper.exe");

        fs::write(&program, "")?;
        let result = repair.cover(helper, &program, || {
            assert!(repair.is_on(), "the update can be ended here");
            "updated"
        });
        assert_eq!(result, "updated");
        assert!(!repair.is_on());
        repair.turn_off().context("it is off already")?;

        repair.cover(helper, &program, || fs::remove_file(&program))?;
        let command = CURRENT_USER.open(&test_key)?.get_string(RUN_ONCE_VALUE)?;
        assert_eq!(
            command,
            r#""C:\Some Folder\tools\auto_update_helper.exe" --launch false --finish-update"#
        );

        repair.cover(helper, &program, || fs::write(&program, ""))?;
        assert!(!repair.is_on());
        CURRENT_USER.remove_tree(&test_key)?;
        Ok(())
    }

    #[test]
    fn a_command_that_windows_would_not_run_is_refused() {
        let repair = SignInRepair {
            key: format!(r"Software\FeatherCode-Long-Test-{}", std::process::id()),
        };
        let helper = PathBuf::from(format!(r"C:\{}\helper.exe", "a".repeat(LONGEST_COMMAND)));
        assert!(repair.turn_on(&helper).is_err());
        assert!(!repair.is_on());
    }

    /// The installer names the same things in a language that cannot share a constant.
    #[test]
    fn the_installer_uses_the_same_names() -> Result<()> {
        let script = fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../zed/resources/windows/zed.iss"),
        )?;
        let entry = format!(
            "Root: HKCU; Subkey: \"{RUN_ONCE_KEY}\"; ValueType: none; ValueName: \"{RUN_ONCE_VALUE}\"; Flags: deletevalue"
        );
        assert!(script.contains(&entry), "{entry}");
        Ok(())
    }
}
