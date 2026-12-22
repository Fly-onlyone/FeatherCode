//! What the tray application remembers by itself, and whether it starts with Windows.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use semver::Version;
use serde::{Deserialize, Serialize};
use util::path_list::PathList;
use windows_registry::CURRENT_USER;

/// The installer writes and deletes the same value, see `crates/zed/resources/windows/zed.iss`.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "FeatherCodeTray";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraySettings {
    /// The folders of each pinned project, in the order in which they were opened.
    pub pinned_projects: Vec<Vec<PathBuf>>,
    /// The newest version that a notification has announced.
    pub announced_version: Option<Version>,
}

impl TraySettings {
    pub fn default_path() -> PathBuf {
        paths::data_dir().join("tray.json")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        serde_json::from_slice(&contents)
            .with_context(|| format!("{} is not valid", path.display()))
    }

    /// Reads the file again before the change, because the icon and the popup both write to it.
    pub fn update(path: &Path, change: impl FnOnce(&mut Self)) -> Result<()> {
        let mut settings = Self::load(path)?;
        change(&mut settings);

        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)
                .with_context(|| format!("failed to create {}", folder.display()))?;
        }
        let mut partial_path = OsString::from(path);
        partial_path.push(".partial");
        let partial_path = PathBuf::from(partial_path);
        fs::write(&partial_path, serde_json::to_vec_pretty(&settings)?)
            .and_then(|()| fs::rename(&partial_path, path))
            .with_context(|| format!("failed to write {}", path.display()))
    }

    pub fn set_pinned(&mut self, folders: &[PathBuf], pinned: bool) {
        let project = PathList::new(folders);
        self.pinned_projects
            .retain(|other| PathList::new(other) != project);
        if pinned {
            self.pinned_projects.push(folders.to_vec());
        }
    }
}

/// The value that makes Windows start a program when the user signs in.
pub struct LoginStart {
    key: String,
}

impl LoginStart {
    pub fn new() -> Self {
        Self {
            key: RUN_KEY.to_string(),
        }
    }

    pub fn is_on(&self) -> bool {
        CURRENT_USER
            .open(&self.key)
            .and_then(|key| key.get_string(RUN_VALUE))
            .is_ok()
    }

    pub fn turn_on(&self, program: &Path) -> Result<()> {
        CURRENT_USER
            .create(&self.key)
            .and_then(|key| key.set_string(RUN_VALUE, login_command(program)))
            .context("failed to turn on the start with Windows")
    }

    pub fn turn_off(&self) -> Result<()> {
        if !self.is_on() {
            return Ok(());
        }
        CURRENT_USER
            .create(&self.key)
            .and_then(|key| key.remove_value(RUN_VALUE))
            .context("failed to turn off the start with Windows")
    }
}

fn login_command(program: &Path) -> String {
    format!("\"{}\"", program.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_restart() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("data").join("tray.json");
        assert_eq!(TraySettings::load(&path)?, TraySettings::default());

        let project = [PathBuf::from(r"D:\b"), PathBuf::from(r"D:\a")];
        TraySettings::update(&path, |settings| settings.set_pinned(&project, true))?;
        TraySettings::update(&path, |settings| {
            settings.announced_version = Some(Version::new(1, 2, 3));
        })?;

        assert_eq!(
            TraySettings::load(&path)?,
            TraySettings {
                pinned_projects: vec![project.to_vec()],
                announced_version: Some(Version::new(1, 2, 3)),
            }
        );
        Ok(())
    }

    #[test]
    fn a_damaged_file_is_not_overwritten() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("tray.json");
        fs::write(&path, "{ \"pinned_projects\": [")?;

        assert!(TraySettings::update(&path, |settings| settings.set_pinned(&[], true)).is_err());
        assert_eq!(fs::read_to_string(&path)?, "{ \"pinned_projects\": [");
        Ok(())
    }

    #[test]
    fn a_project_is_pinned_once_in_any_order_of_its_folders() {
        let first = PathBuf::from(r"D:\a");
        let second = PathBuf::from(r"D:\b");
        let mut settings = TraySettings::default();

        settings.set_pinned(&[first.clone(), second.clone()], true);
        settings.set_pinned(&[second.clone(), first.clone()], true);
        settings.set_pinned(std::slice::from_ref(&first), true);
        assert_eq!(
            settings.pinned_projects,
            [vec![second.clone(), first.clone()], vec![first.clone()]]
        );

        settings.set_pinned(&[first, second], false);
        assert_eq!(settings.pinned_projects.len(), 1);
    }

    #[test]
    fn the_start_with_windows_can_be_switched() -> Result<()> {
        let test_key = format!(r"Software\FeatherCode-Tray-Test-{}", std::process::id());
        let login_start = LoginStart {
            key: test_key.clone(),
        };
        assert!(!login_start.is_on());
        login_start.turn_off()?;

        login_start.turn_on(Path::new(r"C:\Program Files\Feather\tools\tray.exe"))?;
        assert!(login_start.is_on());
        let command = CURRENT_USER.open(&test_key)?.get_string(RUN_VALUE)?;
        assert_eq!(command, r#""C:\Program Files\Feather\tools\tray.exe""#);

        login_start.turn_off()?;
        assert!(!login_start.is_on());
        CURRENT_USER.remove_tree(&test_key)?;
        Ok(())
    }
}
