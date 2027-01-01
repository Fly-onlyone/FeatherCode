//! The projects that were opened in the IDE.
//!
//! The IDE's own way to its database creates and changes tables, so the file is only read here.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use db::feather_project_origins::{ProjectOrigin, is_place_of_agent_worktrees, project_origin};
use sqlez::connection::Connection;
use util::{
    path_list::{PathList, SerializedPathList},
    paths::WslPath,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// In the order in which the user added them.
    pub folders: Vec<PathBuf>,
    pub pinned: bool,
}

impl Project {
    pub fn name(&self) -> String {
        self.folders
            .iter()
            .map(|folder| match folder.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                // The root of a drive has no name.
                None => folder.display().to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn location(&self) -> String {
        self.folders
            .iter()
            .map(|folder| folder.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Returns the pinned projects, then the others with the last opened one first. Projects whose
/// folders are gone, and those that only agent sessions opened, are left out.
pub fn load(database_path: &Path, pinned_projects: &[Vec<PathBuf>]) -> Result<Vec<Project>> {
    let recent = if database_path.try_exists()? {
        recent_projects(database_path).context("failed to read the recent projects")?
    } else {
        Vec::new()
    };
    Ok(merge(pinned_projects, recent, is_available))
}

fn recent_projects(database_path: &Path) -> Result<Vec<PathList>> {
    let connection = Connection::open_file_read_only(database_path)?;
    let mut select_projects = connection.select::<(i64, String, Option<String>)>(
        "SELECT workspace_id, paths, paths_order
         FROM workspaces
         WHERE paths IS NOT NULL AND paths != '' AND remote_connection_id IS NULL
         ORDER BY timestamp DESC",
    )?;
    let mut projects = Vec::new();
    for (workspace_id, paths, order) in select_projects()? {
        let paths = PathList::deserialize(&SerializedPathList {
            paths,
            order: order.unwrap_or_default(),
        });
        let is_only_for_sessions = match project_origin(&connection, workspace_id)? {
            ProjectOrigin::User => false,
            ProjectOrigin::AgentSession => true,
            ProjectOrigin::Unknown => paths.paths().iter().any(|folder| is_agent_worktree(folder)),
        };
        if !is_only_for_sessions {
            projects.push(paths);
        }
    }
    Ok(projects)
}

fn is_agent_worktree(folder: &Path) -> bool {
    // Asking for a file in WSL would start WSL. The `.git` of a worktree is a file.
    is_place_of_agent_worktrees(folder)
        && WslPath::from_path(folder).is_none()
        && folder.join(".git").is_file()
}

fn merge(
    pinned_projects: &[Vec<PathBuf>],
    recent: Vec<PathList>,
    is_available: impl Fn(&PathList) -> bool,
) -> Vec<Project> {
    let pinned = pinned_projects
        .iter()
        .map(|folders| (PathList::new(folders), true));
    let recent = recent.into_iter().map(|paths| (paths, false));

    let mut seen = Vec::new();
    let mut projects = Vec::new();
    for (paths, pinned) in pinned.chain(recent) {
        if seen.contains(&paths) {
            continue;
        }
        if is_available(&paths) {
            projects.push(Project {
                folders: paths.ordered_paths().cloned().collect(),
                pinned,
            });
        }
        seen.push(paths);
    }
    projects
}

/// The rule of the IDE's own list of recent projects.
fn is_available(paths: &PathList) -> bool {
    let mut has_folder = false;
    for path in paths.paths() {
        // Asking for a file in WSL would start WSL.
        if WslPath::from_path(path).is_some() {
            return false;
        }
        match path.metadata() {
            Ok(metadata) => has_folder |= metadata.is_dir(),
            Err(_) => return false,
        }
    }
    has_folder
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs};

    use super::*;

    /// The columns that the migrations in `crates/workspace/src/persistence.rs` lead to, as far
    /// as this module reads them or they restrict a row.
    const SCHEMA: &str = "
        CREATE TABLE remote_connections(
            id INTEGER PRIMARY KEY,
            kind TEXT NOT NULL,
            host TEXT
        ) STRICT;
        CREATE TABLE workspaces(
            workspace_id INTEGER PRIMARY KEY,
            paths TEXT,
            paths_order TEXT,
            remote_connection_id INTEGER REFERENCES remote_connections(id),
            timestamp TEXT DEFAULT CURRENT_TIMESTAMP NOT NULL,
            session_id TEXT,
            window_id INTEGER,
            identity_paths TEXT,
            identity_paths_order TEXT
        ) STRICT;
        CREATE UNIQUE INDEX ix_workspaces_location ON workspaces(remote_connection_id, paths);
        CREATE TABLE items(
            item_id INTEGER NOT NULL,
            workspace_id INTEGER NOT NULL,
            PRIMARY KEY(item_id, workspace_id)
        ) STRICT;
        CREATE TABLE recent_navigation_history(
            workspace_id INTEGER NOT NULL,
            path BLOB NOT NULL,
            position INTEGER NOT NULL,
            PRIMARY KEY(workspace_id, path)
        ) STRICT;
    ";
    /// Databases of version 1.0.1 and before do not have it.
    const ORIGINS: &str = "CREATE TABLE feather_project_origins(
        workspace_id INTEGER PRIMARY KEY,
        opened_by_user INTEGER NOT NULL
    ) STRICT";

    struct TestDatabase {
        folder: tempfile::TempDir,
        connection: Connection,
    }

    impl TestDatabase {
        fn new() -> Result<Self> {
            let folder = tempfile::tempdir()?;
            let path = Self::path_in(&folder);
            fs::create_dir_all(path.parent().context("no parent")?)?;
            let connection = Connection::open_file(path.to_str().context("not Unicode")?);
            anyhow::ensure!(connection.persistent(), "a database in memory was opened");
            connection.exec("PRAGMA journal_mode=WAL")?()?;
            // One statement at a time, because each needs the tables of the one before.
            for statement in SCHEMA.split(';').filter(|text| !text.trim().is_empty()) {
                connection.exec(statement)?()?;
            }
            Ok(Self { folder, connection })
        }

        fn path_in(folder: &tempfile::TempDir) -> PathBuf {
            folder.path().join("db").join("0-stable").join("db.sqlite")
        }

        fn path(&self) -> PathBuf {
            Self::path_in(&self.folder)
        }

        fn create_folder(&self, name: &str) -> Result<PathBuf> {
            let folder = self.folder.path().join("projects").join(name);
            fs::create_dir_all(&folder)?;
            Ok(folder)
        }

        fn create_worktree(&self, name: &str) -> Result<PathBuf> {
            let folder = self.create_folder(name)?;
            fs::write(folder.join(".git"), "gitdir: /app/.git/worktrees/fix")?;
            Ok(folder)
        }

        /// Runs a statement for the row of a project.
        fn mark(&self, folder: &PathBuf, statement: &str) -> Result<()> {
            let paths = PathList::new(&[folder]).serialize().paths;
            let id = self.connection.select_row_bound::<String, i64>(
                "SELECT workspace_id FROM workspaces WHERE paths = ?",
            )?(paths)?
            .context("no row")?;
            self.connection.exec_bound::<i64>(statement)?(id)
        }

        /// `minute` stands for the time at which the project was last opened.
        fn insert(&self, folders: &[&PathBuf], minute: u32) -> Result<()> {
            let serialized = PathList::new(folders).serialize();
            self.connection.exec_bound::<(String, String, String)>(
                "INSERT INTO workspaces(paths, paths_order, timestamp) VALUES (?, ?, ?)",
            )?((
                serialized.paths,
                serialized.order,
                format!("2026-12-22 10:{minute:02}:00"),
            ))
        }

        fn files(&self) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
            let mut files = BTreeMap::new();
            for entry in fs::read_dir(self.path().parent().context("no parent")?)? {
                let path = entry?.path();
                // The shared memory file holds the locks of the readers.
                let is_shared_memory = path.to_string_lossy().ends_with("-shm");
                let contents = if is_shared_memory {
                    Vec::new()
                } else {
                    fs::read(&path)?
                };
                files.insert(path, contents);
            }
            Ok(files)
        }
    }

    fn folders(projects: &[Project]) -> Vec<Vec<PathBuf>> {
        projects
            .iter()
            .map(|project| project.folders.clone())
            .collect()
    }

    #[test]
    fn the_last_opened_project_comes_first() -> Result<()> {
        let database = TestDatabase::new()?;
        let odd = database.create_folder("Größe, 100% & 'quoted' #1")?;
        let first = database.create_folder("z first")?;
        let second = database.create_folder("a second")?;
        let deleted = database.create_folder("deleted")?;
        database.insert(&[&odd], 1)?;
        database.insert(&[&deleted], 2)?;
        database.insert(&[&first, &second], 3)?;
        fs::remove_dir(&deleted)?;

        let projects = load(&database.path(), &[])?;

        assert_eq!(folders(&projects), [vec![first, second], vec![odd]]);
        let names = projects.iter().map(Project::name).collect::<Vec<_>>();
        assert_eq!(names, ["z first, a second", "Größe, 100% & 'quoted' #1"]);
        Ok(())
    }

    #[test]
    fn worktrees_that_only_a_session_opened_are_left_out() -> Result<()> {
        let database = TestDatabase::new()?;
        database.connection.exec(ORIGINS)?()?;
        let by_user = database.create_worktree(".claude/worktrees/by user")?;
        let by_session = database.create_worktree(".claude/worktrees/by session")?;
        let elsewhere = database.create_folder("by session elsewhere")?;
        let pinned = database.create_worktree("worktrees/app/pinned")?;
        for (minute, folder) in [&by_user, &by_session, &elsewhere, &pinned]
            .into_iter()
            .enumerate()
        {
            database.insert(&[folder], minute as u32)?;
            let opened_by_user = u8::from(folder == &by_user);
            database.mark(
                folder,
                &format!("INSERT INTO feather_project_origins VALUES (?, {opened_by_user})"),
            )?;
        }

        let projects = load(&database.path(), &[vec![pinned.clone()]])?;

        assert_eq!(folders(&projects), [vec![pinned], vec![by_user]]);
        Ok(())
    }

    #[test]
    fn a_project_that_the_user_opened_in_an_older_version_is_listed() -> Result<()> {
        let database = TestDatabase::new()?;
        database.connection.exec(ORIGINS)?()?;
        let project = database.create_worktree(".claude/worktrees/first by session")?;
        database.insert(&[&project], 1)?;
        database.mark(
            &project,
            "INSERT INTO feather_project_origins VALUES (?, 0)",
        )?;
        assert!(load(&database.path(), &[])?.is_empty());

        // Version 1.0.1 knows nothing of the table.
        database.mark(
            &project,
            "UPDATE workspaces SET session_id = 'older' WHERE workspace_id = ?",
        )?;

        assert_eq!(folders(&load(&database.path(), &[])?), [vec![project]]);
        Ok(())
    }

    #[test]
    fn worktrees_of_sessions_from_before_the_origins_are_left_out() -> Result<()> {
        let database = TestDatabase::new()?;
        let of_claude = database.create_worktree(".claude/worktrees/of claude")?;
        let of_feather = database.create_worktree("worktrees/app/of feather")?;
        let with_editors = database.create_worktree(".claude/worktrees/with editors")?;
        let with_history = database.create_worktree(".claude/worktrees/with history")?;
        let without_a_file = database.create_worktree(".claude/worktrees/without a file")?;
        let no_worktree = database.create_folder("worktrees/no worktree")?;
        let of_user = database.create_worktree("gpui-mui-feather")?;
        for (minute, folder) in [
            &of_claude,
            &of_feather,
            &with_editors,
            &with_history,
            &without_a_file,
            &no_worktree,
            &of_user,
        ]
        .into_iter()
        .enumerate()
        {
            database.insert(&[folder], minute as u32)?;
        }
        database.mark(&with_editors, "INSERT INTO items VALUES (1, ?)")?;
        database.mark(
            &with_history,
            "INSERT INTO recent_navigation_history VALUES (?, x'61', 0)",
        )?;
        database.mark(
            &without_a_file,
            "UPDATE workspaces SET session_id = 'of the app' WHERE workspace_id = ?",
        )?;
        let expected = [
            of_user,
            no_worktree,
            without_a_file,
            with_history,
            with_editors,
        ]
        .map(|folder| vec![folder]);

        assert_eq!(folders(&load(&database.path(), &[])?), expected);
        // The first start of a newer IDE adds the table and knows nothing about these rows.
        database.connection.exec(ORIGINS)?()?;
        assert_eq!(folders(&load(&database.path(), &[])?), expected);
        Ok(())
    }

    #[test]
    fn remote_and_empty_workspaces_are_left_out() -> Result<()> {
        let database = TestDatabase::new()?;
        let folder = database.create_folder("remote")?;
        database
            .connection
            .exec("INSERT INTO remote_connections(id, kind, host) VALUES (7, 'ssh', 'example')")?(
        )?;
        database.connection.exec_bound::<String>(
            "INSERT INTO workspaces(paths, paths_order, remote_connection_id) VALUES (?, '0', 7)",
        )?(folder.to_string_lossy().into_owned())?;
        database
            .connection
            .exec("INSERT INTO workspaces(paths, paths_order) VALUES (NULL, NULL)")?()?;
        database
            .connection
            .exec("INSERT INTO workspaces(paths, paths_order) VALUES ('', '')")?()?;
        let file = folder.join("only a file.txt");
        fs::write(&file, "")?;
        database.insert(&[&file], 1)?;

        assert!(load(&database.path(), &[])?.is_empty());
        Ok(())
    }

    #[test]
    fn reading_changes_no_file_while_the_ide_is_open() -> Result<()> {
        let database = TestDatabase::new()?;
        let folder = database.create_folder("project")?;
        database.insert(&[&folder], 1)?;
        let before = database.files()?;
        assert!(before.len() > 1, "the database should have a log");

        assert_eq!(folders(&load(&database.path(), &[])?), [vec![folder]]);

        assert_eq!(database.files()?, before);
        Ok(())
    }

    #[test]
    fn reading_leaves_no_file_behind_when_the_ide_is_closed() -> Result<()> {
        let database = TestDatabase::new()?;
        let project = database.create_folder("project")?;
        database.insert(&[&project], 1)?;
        let TestDatabase { folder, connection } = database;
        drop(connection);
        let path = TestDatabase::path_in(&folder);
        let database_folder = path.parent().context("no parent")?;
        assert_eq!(fs::read_dir(database_folder)?.count(), 1);
        let before = fs::read(&path)?;

        assert_eq!(folders(&load(&path, &[])?), [vec![project]]);

        assert_eq!(fs::read_dir(database_folder)?.count(), 1);
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn a_missing_database_is_not_created() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("db.sqlite");
        assert!(load(&path, &[])?.is_empty());
        assert_eq!(fs::read_dir(folder.path())?.count(), 0);
        assert!(recent_projects(&path).is_err());
        assert_eq!(fs::read_dir(folder.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn a_reader_cannot_write() -> Result<()> {
        let database = TestDatabase::new()?;
        let reader = Connection::open_file_read_only(&database.path())?;
        let result = reader
            .exec("DELETE FROM workspaces")
            .and_then(|mut delete| delete());
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn pinned_projects_come_first_and_only_once() {
        let path = |name: &str| PathBuf::from(format!(r"D:\{name}"));
        let recent = ["a", "b", "c"]
            .map(|name| PathList::new(&[path(name)]))
            .to_vec();
        let pinned = [
            vec![path("b")],
            vec![path("not recent")],
            vec![path("deleted")],
        ];

        let projects = merge(&pinned, recent, |paths| paths.paths() != [path("deleted")]);

        let expected = [
            ("b", true),
            ("not recent", true),
            ("a", false),
            ("c", false),
        ]
        .map(|(name, pinned)| Project {
            folders: vec![path(name)],
            pinned,
        });
        assert_eq!(projects, expected);
    }

    #[test]
    fn a_drive_is_named_by_its_letter() {
        let project = Project {
            folders: vec![PathBuf::from(r"D:\")],
            pinned: false,
        };
        assert_eq!(project.name(), r"D:\");
    }
}
