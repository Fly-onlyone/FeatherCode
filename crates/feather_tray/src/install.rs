//! Runs the installer of another version.
//!
//! The installer replaces the tray application and ends it first. So the popup copies the
//! program to another folder, starts the copy, and ends itself. The copy waits for the
//! installer, which it can only do because the installer does not touch it.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use feather_update::{DatabaseBackups, Sha256Digest, UPDATE_HOLD_FILE, UpdateHold};
use semver::Version;
use serde::{Deserialize, Serialize};
use util::ResultExt as _;
use windows::{
    Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_SETFOREGROUND, MessageBoxW},
    core::{HSTRING, w},
};

use crate::{
    INSTALL_MUTEX, POPUP_MUTEX,
    installation::{self, Installation},
    processes::SingleInstance,
    work_folder,
};

const COPIED_PROGRAM: &str = "feathercode-tray-install.exe";
const REQUEST_FILE: &str = "install.json";
const CLOSE_LIMIT: Duration = Duration::from_secs(30);
/// Longer than `APPLY_LIMIT` and `UNDO_LIMIT` in `crates/auto_update_helper/src/updater.rs`
/// together, for the update that the IDE starts when it ends.
const UPDATE_LIMIT: Duration = Duration::from_secs(120);
const CLOSE_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRequest {
    pub version: Version,
    pub installer: PathBuf,
    pub digest: Sha256Digest,
    pub install_folder: PathBuf,
    /// Puts the database copy of `version` in place, because an older version cannot open the
    /// database of a newer one.
    pub restores_database: bool,
    pub opens_ide: bool,
    /// Set when going back: automatic updates then install nothing up to this version.
    pub held_through: Option<Version>,
}

pub fn update_hold_path() -> PathBuf {
    paths::data_dir().join(UPDATE_HOLD_FILE)
}

pub fn installer_path(version: &Version) -> PathBuf {
    work_folder().join(format!("FeatherCode-{version}.exe"))
}

/// Starts the copy of this program that carries out `request`.
pub fn start(request: &InstallRequest) -> Result<()> {
    ensure!(
        !SingleInstance::is_held(INSTALL_MUTEX),
        "another installation is still running"
    );
    let folder = work_folder();
    fs::create_dir_all(&folder)
        .with_context(|| format!("failed to create {}", folder.display()))?;
    let program = folder.join(COPIED_PROGRAM);
    fs::copy(std::env::current_exe()?, &program)
        .with_context(|| format!("failed to write {}", program.display()))?;
    let request_file = folder.join(REQUEST_FILE);
    fs::write(&request_file, serde_json::to_vec_pretty(request)?)
        .with_context(|| format!("failed to write {}", request_file.display()))?;

    let mut command = Command::new(program);
    command
        .arg("--install")
        .arg(request_file)
        .current_dir(folder);
    installation::start(&mut command)?;
    Ok(())
}

/// Carries out the request in `request_file`, and tells the user when that fails: no window of
/// this program is open at this time.
pub fn run(request_file: &Path) -> Result<()> {
    let result = carry_out(request_file);
    if let Err(error) = &result {
        let text = HSTRING::from(format!(
            "Feather could not be changed to another version.\n\n{error:#}"
        ));
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe { MessageBoxW(None, &text, w!("Feather"), MB_ICONERROR | MB_SETFOREGROUND) };
    }
    result
}

fn carry_out(request_file: &Path) -> Result<()> {
    let _instance =
        SingleInstance::acquire(INSTALL_MUTEX)?.context("another installation is still running")?;
    let request: InstallRequest = serde_json::from_slice(
        &fs::read(request_file)
            .with_context(|| format!("failed to read {}", request_file.display()))?,
    )?;
    let installation = Installation::at(&request.install_folder);

    // The file has been in a folder that other programs can write to since it was checked.
    feather_update::verify_file(&request.installer, &request.digest)?;
    wait_until_closed(&installation)?;

    change_version(
        &request,
        &installation.installed_version()?,
        &installation::database_backups(),
        &update_hold_path(),
        || {
            installation.remove_pending_update()?;
            run_installer(&installation, &request)
        },
    )?;

    fs::remove_file(&request.installer).log_err();
    if request.opens_ide {
        installation::start(&mut installation.open_command())?;
    }
    Ok(())
}

/// Keeps the database of the version that is replaced, and brings back the one of the version
/// that is installed when the request asks for it.
fn change_version(
    request: &InstallRequest,
    installed_version: &Version,
    backups: &DatabaseBackups,
    hold_path: &Path,
    install: impl FnOnce() -> Result<()>,
) -> Result<()> {
    backups.create(installed_version)?;
    let previous_hold = UpdateHold::load(hold_path).log_err().flatten();
    let hold = request
        .held_through
        .clone()
        .map(|through| UpdateHold { through });
    // Noted before the installer runs: when it cannot be noted, nothing is changed.
    UpdateHold::store(hold_path, hold.as_ref())?;
    if let Err(error) = install() {
        UpdateHold::store(hold_path, previous_hold.as_ref()).log_err();
        return Err(error);
    }
    if request.restores_database && !backups.restore(&request.version)? {
        log::info!("there is no database copy of version {}", request.version);
    }
    backups.delete_old().log_err();
    Ok(())
}

fn wait_until_closed(installation: &Installation) -> Result<()> {
    let started = Instant::now();
    loop {
        if !installation.ide_process_ids()?.is_empty() {
            ensure!(
                started.elapsed() < CLOSE_LIMIT,
                "Feather is open. Close it and try again. Nothing was changed."
            );
        } else if installation.is_being_updated()? {
            ensure!(
                started.elapsed() < UPDATE_LIMIT,
                "Feather is still being updated. Try again later. Nothing was changed."
            );
        } else {
            return Ok(());
        }
        thread::sleep(CLOSE_INTERVAL);
    }
}

fn run_installer(installation: &Installation, request: &InstallRequest) -> Result<()> {
    let log_path = paths::logs_dir().join("installer.log");
    let mut command = installation.installer_command(&request.installer, &log_path);
    #[allow(
        clippy::disallowed_methods,
        reason = "this process does nothing but wait for the installer"
    )]
    let status = command.status();
    let status = status.context("failed to start the installer")?;
    ensure!(
        status.success(),
        "the installer reported a failure ({status}). Its log is {}",
        log_path.display()
    );

    let installed_version = installation.installed_version()?;
    ensure!(
        feather_update::is_same_version(&installed_version, &request.version),
        "the installer left version {installed_version} in place instead of {}. Its log is {}",
        request.version,
        log_path.display()
    );
    Ok(())
}

/// Deletes the files of earlier installations: the copied program cannot delete itself, and a
/// download stays when the user turned back.
pub fn remove_leftovers() -> Result<()> {
    if SingleInstance::is_held(INSTALL_MUTEX) || SingleInstance::is_held(POPUP_MUTEX) {
        return Ok(());
    }
    match fs::remove_dir_all(work_folder()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).context("failed to delete the files of an earlier update")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use anyhow::bail;
    use sqlez::connection::Connection;

    use super::*;

    struct TestInstallation {
        _folder: tempfile::TempDir,
        database_path: PathBuf,
        backups: DatabaseBackups,
        hold_path: PathBuf,
    }

    impl TestInstallation {
        fn new() -> Result<Self> {
            let folder = tempfile::tempdir()?;
            let database_path = folder.path().join("0-stable").join("db.sqlite");
            fs::create_dir_all(database_path.parent().context("no parent")?)?;
            Ok(Self {
                backups: DatabaseBackups::new(folder.path(), database_path.clone()),
                database_path,
                hold_path: folder.path().join(UPDATE_HOLD_FILE),
                _folder: folder,
            })
        }

        fn write(&self, text: &str) -> Result<()> {
            let connection =
                Connection::open_file(self.database_path.to_str().context("not Unicode")?);
            connection.exec("CREATE TABLE IF NOT EXISTS notes(text TEXT)")?()?;
            connection.exec("DELETE FROM notes")?()?;
            connection.exec_bound::<&str>("INSERT INTO notes(text) VALUES (?)")?(text)
        }

        fn read(&self) -> Result<Option<String>> {
            let connection = Connection::open_file_read_only(&self.database_path)?;
            connection.select_row::<String>("SELECT text FROM notes")?()
        }
    }

    fn request(version: &str, restores_database: bool) -> Result<InstallRequest> {
        Ok(InstallRequest {
            version: version.parse()?,
            installer: PathBuf::from(r"C:\Some Folder\installer.exe"),
            digest: Sha256Digest::of(b"installer"),
            install_folder: PathBuf::from(r"C:\Program Files\Feather"),
            restores_database,
            opens_ide: true,
            held_through: None,
        })
    }

    #[test]
    fn a_roll_back_restores_the_database_of_the_older_version() -> Result<()> {
        let test = TestInstallation::new()?;
        let old = Version::parse("0.1.0-pre.3")?;
        let new = Version::parse("0.1.0-pre.4")?;

        test.write("old")?;
        change_version(
            &request("0.1.0-pre.4", false)?,
            &old,
            &test.backups,
            &test.hold_path,
            || Ok(()),
        )?;
        assert_eq!(test.read()?.as_deref(), Some("old"));

        test.write("new")?;
        change_version(
            &request("0.1.0-pre.3", true)?,
            &new,
            &test.backups,
            &test.hold_path,
            || Ok(()),
        )?;
        assert_eq!(test.read()?.as_deref(), Some("old"));
        assert!(test.backups.exists(&new));
        Ok(())
    }

    #[test]
    fn a_failed_installation_leaves_the_database_as_it_is() -> Result<()> {
        let test = TestInstallation::new()?;
        let old = Version::parse("0.1.0-pre.3")?;
        test.write("old")?;
        test.backups.create(&old)?;
        test.write("new")?;

        let result = change_version(
            &request("0.1.0-pre.3", true)?,
            &Version::parse("0.1.0-pre.4")?,
            &test.backups,
            &test.hold_path,
            || bail!("the installer failed"),
        );

        assert!(result.is_err());
        assert_eq!(test.read()?.as_deref(), Some("new"));
        Ok(())
    }

    #[test]
    fn a_roll_back_without_a_copy_keeps_the_database() -> Result<()> {
        let test = TestInstallation::new()?;
        test.write("new")?;
        change_version(
            &request("0.1.0-pre.2", true)?,
            &Version::parse("0.1.0-pre.4")?,
            &test.backups,
            &test.hold_path,
            || Ok(()),
        )?;
        assert_eq!(test.read()?.as_deref(), Some("new"));
        Ok(())
    }

    #[test]
    fn the_oldest_copy_can_still_be_restored() -> Result<()> {
        let test = TestInstallation::new()?;
        for version in ["0.1.0", "0.2.0", "0.3.0"] {
            test.write(version)?;
            test.backups.create(&Version::parse(version)?)?;
        }
        test.write("0.4.0")?;

        change_version(
            &request("0.1.0", true)?,
            &Version::parse("0.4.0")?,
            &test.backups,
            &test.hold_path,
            || Ok(()),
        )?;

        assert_eq!(test.read()?.as_deref(), Some("0.1.0"));
        Ok(())
    }

    #[test]
    fn going_back_holds_updates_until_the_next_change_by_hand() -> Result<()> {
        let test = TestInstallation::new()?;
        test.write("new")?;
        let held = Some(UpdateHold {
            through: Version::parse("0.1.0-pre.4")?,
        });
        let going_back = InstallRequest {
            held_through: Some(Version::parse("0.1.0-pre.4")?),
            ..request("0.1.0-pre.3", true)?
        };
        let installed = Version::parse("0.1.0-pre.4")?;

        let failed = change_version(
            &going_back,
            &installed,
            &test.backups,
            &test.hold_path,
            || bail!("the installer failed"),
        );
        assert!(failed.is_err());
        assert_eq!(UpdateHold::load(&test.hold_path)?, None);

        change_version(
            &going_back,
            &installed,
            &test.backups,
            &test.hold_path,
            || Ok(()),
        )?;
        assert_eq!(UpdateHold::load(&test.hold_path)?, held);

        change_version(
            &request("0.1.0-pre.4", false)?,
            &Version::parse("0.1.0-pre.3")?,
            &test.backups,
            &test.hold_path,
            || Ok(()),
        )?;
        assert_eq!(UpdateHold::load(&test.hold_path)?, None);
        Ok(())
    }

    #[test]
    fn a_request_is_read_as_it_was_written() -> Result<()> {
        let request = request("0.1.0-pre.3", true)?;
        let text = serde_json::to_vec_pretty(&request)?;
        assert_eq!(serde_json::from_slice::<InstallRequest>(&text)?, request);
        Ok(())
    }
}
