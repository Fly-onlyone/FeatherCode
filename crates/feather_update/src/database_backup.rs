use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use semver::Version;
use sqlez::connection::Connection;

const BACKUP_FOLDER_NAME: &str = "backups";
const BACKUP_EXTENSION: &str = "sqlite";
const KEPT_BACKUPS: usize = 3;

/// Copies of the IDE's database, one for each version of the IDE.
///
/// A newer version changes the tables when it first opens the database, and an older version
/// does not open a database with tables it does not know. So a copy is made before each change of
/// the version, and going back to a version puts its copy in place.
pub struct DatabaseBackups {
    database_path: PathBuf,
    folder: PathBuf,
}

impl DatabaseBackups {
    /// `database_path` is a file below `database_folder`, where the folder of the copies goes.
    pub fn new(database_folder: &Path, database_path: PathBuf) -> Self {
        Self {
            database_path,
            folder: database_folder.join(BACKUP_FOLDER_NAME),
        }
    }

    pub fn exists(&self, version: &Version) -> bool {
        self.backup_path(version).is_file()
    }

    /// Copies the database as `version` left it. The IDE may be running. Returns `false` when
    /// there is no database yet.
    pub fn create(&self, version: &Version) -> Result<bool> {
        if !self.database_path.try_exists()? {
            return Ok(false);
        }
        fs::create_dir_all(&self.folder)
            .with_context(|| format!("failed to create {}", self.folder.display()))?;

        let backup_path = self.backup_path(version);
        let partial_path = with_suffix(&backup_path, ".partial");
        remove_file_if_exists(&partial_path)?;
        let result = copy_database(&self.database_path, &partial_path).and_then(|()| {
            fs::rename(&partial_path, &backup_path)
                .with_context(|| format!("failed to write {}", backup_path.display()))
        });
        if result.is_err()
            && let Err(error) = remove_file_if_exists(&partial_path)
        {
            log::error!("failed to delete an unfinished database copy: {error:#}");
        }
        result.context("failed to copy the database")?;
        Ok(true)
    }

    /// Puts the copy of `version` in place of the database. The IDE must not be running, and the
    /// current database is lost unless [`Self::create`] ran before. Returns `false` when there is
    /// no copy of that version.
    pub fn restore(&self, version: &Version) -> Result<bool> {
        let backup_path = self.backup_path(version);
        if !backup_path.try_exists()? {
            return Ok(false);
        }
        if let Some(folder) = self.database_path.parent() {
            fs::create_dir_all(folder)
                .with_context(|| format!("failed to create {}", folder.display()))?;
        }

        let partial_path = with_suffix(&self.database_path, ".restoring");
        fs::copy(&backup_path, &partial_path)
            .with_context(|| format!("failed to read {}", backup_path.display()))?;
        // SQLite would apply the log of the current database to the copy.
        for suffix in ["-wal", "-shm", "-journal"] {
            remove_file_if_exists(&with_suffix(&self.database_path, suffix))?;
        }
        fs::rename(&partial_path, &self.database_path)
            .with_context(|| format!("failed to write {}", self.database_path.display()))?;
        Ok(true)
    }

    /// Deletes all but the newest copies. Call it after [`Self::restore`], which may need the
    /// oldest one.
    pub fn delete_old(&self) -> Result<()> {
        let entries = match fs::read_dir(&self.folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to read {}", self.folder.display()));
            }
        };
        let mut backups = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|extension| extension == BACKUP_EXTENSION)
            {
                backups.push((entry.metadata()?.modified()?, path));
            }
        }
        backups.sort_by(|left, right| right.cmp(left));
        for (_, path) in backups.into_iter().skip(KEPT_BACKUPS) {
            remove_file_if_exists(&path)?;
        }
        Ok(())
    }

    fn backup_path(&self, version: &Version) -> PathBuf {
        let version = crate::without_build_metadata(version.clone());
        self.folder.join(format!("{version}.{BACKUP_EXTENSION}"))
    }
}

/// Copies through SQLite, because the newest changes of an open database are in its log.
fn copy_database(source: &Path, target: &Path) -> Result<()> {
    let target_text = target
        .to_str()
        .with_context(|| format!("{} is not valid Unicode", target.display()))?;
    let connection = Connection::open_file_read_only(source)?;
    connection.exec_bound::<&str>("VACUUM INTO ?")?(target_text)?;
    drop(connection);

    // SQLite does not flush the file that it writes here. Windows needs write access to do it.
    fs::OpenOptions::new()
        .write(true)
        .open(target)?
        .sync_all()?;
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut path = OsString::from(path);
    path.push(suffix);
    PathBuf::from(path)
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("failed to delete {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    struct TestDatabase {
        _folder: tempfile::TempDir,
        path: PathBuf,
        backups: DatabaseBackups,
    }

    impl TestDatabase {
        fn new() -> Result<Self> {
            let folder = tempfile::tempdir()?;
            let path = folder.path().join("0-stable").join("db.sqlite");
            fs::create_dir_all(path.parent().context("no parent")?)?;
            Ok(Self {
                backups: DatabaseBackups::new(folder.path(), path.clone()),
                path,
                _folder: folder,
            })
        }

        /// Opens the database as the IDE does.
        fn open(&self) -> Result<Connection> {
            let path = self.path.to_str().context("not Unicode")?;
            let connection = Connection::open_file(path);
            anyhow::ensure!(connection.persistent(), "a database in memory was opened");
            connection.exec("PRAGMA journal_mode=WAL")?()?;
            connection.exec("CREATE TABLE IF NOT EXISTS notes(text TEXT)")?()?;
            Ok(connection)
        }

        fn write(&self, text: &str) -> Result<()> {
            let connection = self.open()?;
            connection.exec("DELETE FROM notes")?()?;
            connection.exec_bound::<&str>("INSERT INTO notes(text) VALUES (?)")?(text)?;
            Ok(())
        }

        fn read(&self) -> Result<Vec<String>> {
            let connection = Connection::open_file_read_only(&self.path)?;
            connection.select::<String>("SELECT text FROM notes")?()
        }
    }

    #[test]
    fn a_version_gets_its_own_database_back() -> Result<()> {
        let old_version = Version::parse("0.1.0-pre.2+stable.abc")?;
        let new_version = Version::parse("0.1.0-pre.3")?;
        let database = TestDatabase::new()?;

        database.write("old")?;
        assert!(database.backups.create(&old_version)?);
        database.write("new")?;
        assert!(database.backups.create(&new_version)?);

        assert!(database.backups.exists(&Version::parse("0.1.0-pre.2")?));
        assert!(database.backups.restore(&old_version)?);
        assert_eq!(database.read()?, ["old"]);

        assert!(database.backups.restore(&new_version)?);
        assert_eq!(database.read()?, ["new"]);
        Ok(())
    }

    #[test]
    fn a_copy_holds_what_is_only_in_the_log_of_an_open_database() -> Result<()> {
        let version = Version::new(1, 0, 0);
        let database = TestDatabase::new()?;
        let open_connection = database.open()?;
        open_connection.exec("PRAGMA wal_autocheckpoint=0")?()?;
        open_connection.exec("INSERT INTO notes(text) VALUES ('unsaved')")?()?;
        let log_path = with_suffix(&database.path, "-wal");
        assert!(fs::metadata(&log_path)?.len() > 0);

        assert!(database.backups.create(&version)?);

        drop(open_connection);
        database.write("later")?;
        assert!(database.backups.restore(&version)?);
        assert!(!log_path.exists());
        assert_eq!(database.read()?, ["unsaved"]);
        Ok(())
    }

    #[test]
    fn without_a_database_or_a_copy_nothing_happens() -> Result<()> {
        let version = Version::new(1, 0, 0);
        let database = TestDatabase::new()?;

        assert!(!database.backups.create(&version)?);
        assert!(!database.backups.exists(&version));
        database.backups.delete_old()?;

        database.write("current")?;
        assert!(!database.backups.restore(&version)?);
        assert_eq!(database.read()?, ["current"]);
        Ok(())
    }

    #[test]
    fn a_failed_copy_keeps_the_earlier_one() -> Result<()> {
        let version = Version::new(1, 0, 0);
        let database = TestDatabase::new()?;
        database.write("good")?;
        assert!(database.backups.create(&version)?);

        for suffix in ["-wal", "-shm"] {
            remove_file_if_exists(&with_suffix(&database.path, suffix))?;
        }
        fs::write(
            &database.path,
            "this is not a database, and it is long enough to be read",
        )?;
        assert!(database.backups.create(&version).is_err());

        assert!(database.backups.restore(&version)?);
        assert_eq!(database.read()?, ["good"]);
        Ok(())
    }

    #[test]
    fn the_three_newest_copies_are_kept() -> Result<()> {
        let database = TestDatabase::new()?;
        database.write("text")?;
        // The newest version is not the newest copy after a roll back.
        let versions = ["0.4.0", "0.1.0", "0.3.0", "0.2.0", "0.1.5"];
        let start = SystemTime::now() - Duration::from_secs(3600);
        for (index, version) in versions.iter().enumerate() {
            let version = Version::parse(version)?;
            assert!(database.backups.create(&version)?);
            fs::OpenOptions::new()
                .write(true)
                .open(database.backups.backup_path(&version))?
                .set_modified(start + Duration::from_secs(60 * index as u64))?;
        }

        database.backups.delete_old()?;

        for (index, version) in versions.iter().enumerate() {
            assert_eq!(
                database.backups.exists(&Version::parse(version)?),
                index >= 2,
                "{version}"
            );
        }
        Ok(())
    }
}
