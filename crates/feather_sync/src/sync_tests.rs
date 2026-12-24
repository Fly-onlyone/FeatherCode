use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, bail};
use async_trait::async_trait;
use fs::{FakeFs, Fs, RemoveOptions};
use futures::{FutureExt as _, future::BoxFuture, lock::Mutex};
use gpui::{Entity, TestAppContext};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use util::path;

use super::*;
use crate::{
    archive::{ARCHIVE_FORMAT, Archive, ArchiveLocation, ArchiveStorage, FileArchiveStorage},
    sync_engine::MISSING_ARCHIVE_GRACE,
};

const HOUR: u64 = 60 * 60 * 1000;
const START: u64 = 1_000 * HOUR;

fn archive_path() -> PathBuf {
    PathBuf::from(path!("/cloud/feather-settings.zip"))
}

#[derive(Default)]
struct Faults {
    is_locked: bool,
    never_responds: bool,
    loses_power_before_replace: bool,
    /// What another computer does after the archive was read and before it is written.
    during_write: Option<BoxFuture<'static, ()>>,
}

struct TestStorage {
    files: FileArchiveStorage,
    faults: Mutex<Faults>,
}

impl TestStorage {
    fn new(fs: &Arc<FakeFs>) -> Arc<Self> {
        Arc::new(Self {
            files: FileArchiveStorage(fs.clone()),
            faults: Mutex::default(),
        })
    }
}

#[async_trait]
impl ArchiveStorage for TestStorage {
    async fn locate(&self, path: &std::path::Path) -> Result<ArchiveLocation> {
        self.files.locate(path).await
    }

    async fn read(&self, path: &std::path::Path) -> Result<Vec<u8>> {
        let never_responds = {
            let faults = self.faults.lock().await;
            if faults.is_locked {
                bail!("the file is used by another process");
            }
            faults.never_responds
        };
        if never_responds {
            futures::future::pending::<()>().await;
        }
        self.files.read(path).await
    }

    async fn write_temporary(&self, path: &std::path::Path, bytes: &[u8]) -> Result<()> {
        self.files.write_temporary(path, bytes).await?;
        let during_write = self.faults.lock().await.during_write.take();
        if let Some(during_write) = during_write {
            during_write.await;
        }
        Ok(())
    }

    async fn replace(&self, temporary: &std::path::Path, path: &std::path::Path) -> Result<()> {
        if self.faults.lock().await.loses_power_before_replace {
            futures::future::pending::<()>().await;
        }
        self.files.replace(temporary, path).await
    }

    async fn remove_temporary(&self, path: &std::path::Path) -> Result<()> {
        self.files.remove_temporary(path).await
    }
}

struct Computer {
    fs: Arc<FakeFs>,
    engine: SyncEngine,
    storage: Arc<TestStorage>,
    clock: Arc<AtomicU64>,
}

fn test_paths(name: &str) -> LocalPaths {
    let folder = PathBuf::from(path!("/computers")).join(name);
    let config = folder.join("config");
    LocalPaths {
        settings: config.join("settings.json"),
        keymap: config.join("keymap.json"),
        tasks: config.join("tasks.json"),
        debug_scenarios: config.join("debug.json"),
        snippets: config.join("snippets"),
        themes: config.join("themes"),
        keymaps: config.join("keymaps"),
        state: folder.join("data").join("backup_and_sync.json"),
    }
}

async fn test_fs(cx: &mut TestAppContext) -> Arc<FakeFs> {
    let fs = FakeFs::new(cx.executor());
    fs.create_dir(path!("/cloud").as_ref())
        .await
        .expect("cloud folder");
    fs
}

impl Computer {
    async fn new(name: &str, fs: &Arc<FakeFs>, cx: &mut TestAppContext) -> Self {
        let paths = test_paths(name);
        for file in [&paths.settings, &paths.state] {
            let folder = file.parent().expect("a folder");
            fs.create_dir(folder).await.expect("folder");
        }
        let storage = TestStorage::new(fs);
        let clock = Arc::new(AtomicU64::new(START));
        let write_settings: SettingsWriter = Arc::new({
            let fs = fs.clone();
            let path = paths.settings.clone();
            move |write| {
                let fs = fs.clone();
                let path = path.clone();
                async move { local_files::write_settings(&*fs, &path, &write).await }.boxed()
            }
        });
        let engine = SyncEngine {
            fs: fs.clone(),
            storage: storage.clone(),
            paths,
            executor: cx.executor(),
            device_name: name.to_string(),
            now: Arc::new({
                let clock = clock.clone();
                move || clock.load(Ordering::SeqCst)
            }),
            write_settings,
        };
        Self {
            fs: fs.clone(),
            engine,
            storage,
            clock,
        }
    }

    fn request(&self) -> SyncRequest {
        SyncRequest {
            archive_path: archive_path(),
            categories: Category::ALL.into_iter().collect(),
            winner: None,
            is_manual: false,
        }
    }

    async fn sync(&self) -> Result<SyncReport, SyncProblem> {
        self.engine.sync(&self.request()).await
    }

    async fn sync_ok(&self) -> SyncReport {
        self.sync().await.expect("a finished sync")
    }

    async fn join(&self, winner: Winner) -> SyncReport {
        self.engine
            .sync(&SyncRequest {
                winner: Some(winner),
                ..self.request()
            })
            .await
            .expect("a finished sync")
    }

    async fn sync_without(&self, category: Category) -> SyncReport {
        let mut request = self.request();
        request.categories.remove(&category);
        self.engine.sync(&request).await.expect("a finished sync")
    }

    fn advance(&self, milliseconds: u64) {
        self.clock.fetch_add(milliseconds, Ordering::SeqCst);
    }

    async fn write(&self, path: &std::path::Path, text: &str) {
        self.fs
            .atomic_write(path.to_path_buf(), text.to_string())
            .await
            .expect("written file");
    }

    async fn write_settings(&self, text: &str) {
        self.write(&self.engine.paths.settings, text).await;
    }

    async fn settings_text(&self) -> String {
        self.fs
            .load(&self.engine.paths.settings)
            .await
            .expect("settings file")
    }

    async fn settings(&self) -> Value {
        settings::parse_json_with_comments(&self.settings_text().await).expect("valid settings")
    }

    async fn load(&self, path: &std::path::Path) -> Option<String> {
        self.fs.load(path).await.ok()
    }
}

async fn archive_bytes(fs: &Arc<FakeFs>) -> Vec<u8> {
    fs.load_bytes(&archive_path()).await.expect("archive")
}

async fn read_archive(fs: &Arc<FakeFs>) -> Archive {
    Archive::from_bytes(archive_bytes(fs).await)
        .await
        .expect("a valid archive")
}

async fn remove(fs: &Arc<FakeFs>, path: PathBuf) {
    fs.remove_file(&path, RemoveOptions::default())
        .await
        .expect("removed file");
}

/// The first computer has written the archive, and the second has taken it over.
async fn two_computers(settings: &str, cx: &mut TestAppContext) -> (Computer, Computer) {
    let fs = test_fs(cx).await;
    let first = Computer::new("first", &fs, cx).await;
    let second = Computer::new("second", &fs, cx).await;
    first.write_settings(settings).await;
    first.sync_ok().await;
    second.join(Winner::Archive).await;
    (first, second)
}

#[gpui::test]
async fn test_two_computers_converge(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2, "vim_mode": true }"#, cx).await;
    assert_eq!(
        second.settings().await,
        json!({ "tab_size": 2, "vim_mode": true })
    );

    // A change of one setting, a new file and a removed setting on the second computer.
    second.advance(1000);
    first.advance(1000);
    let theme = second.engine.paths.themes.join("mine.json");
    second.write_settings(r#"{ "tab_size": 8 }"#).await;
    second.write(&theme, "{}").await;
    let report = second.sync_ok().await;
    assert_eq!(
        report.uploaded,
        BTreeSet::from([Category::Ui, Category::Keymap, Category::CodeEditing])
    );
    first.sync_ok().await;
    assert_eq!(first.settings().await, json!({ "tab_size": 8 }));
    let theme = first.engine.paths.themes.join("mine.json");
    assert_eq!(first.load(&theme).await.as_deref(), Some("{}"));

    // Then the other way round.
    first.advance(1000);
    remove(&first.fs, theme).await;
    first.write(&first.engine.paths.keymap, "// mine\n[]").await;
    first
        .write_settings(r#"{ "tab_size": 8, "terminal": { "font_size": 11 } }"#)
        .await;
    first.sync_ok().await;
    second.sync_ok().await;
    assert_eq!(second.settings().await, first.settings().await);
    assert_eq!(
        second.load(&second.engine.paths.keymap).await.as_deref(),
        Some("// mine\n[]")
    );
    let theme = second.engine.paths.themes.join("mine.json");
    assert_eq!(second.load(&theme).await, None);

    // Nothing is left to do on either side.
    let archive = archive_bytes(&first.fs).await;
    for computer in [&first, &second, &first] {
        let report = computer.sync_ok().await;
        assert!(report.applied.is_empty() && report.uploaded.is_empty());
    }
    assert_eq!(archive_bytes(&first.fs).await, archive);
}

#[gpui::test]
async fn test_copied_keymaps_are_synced(cx: &mut TestAppContext) {
    let (first, second) = two_computers("{}", cx).await;
    let copy = first.engine.paths.keymaps.join("mine.json");
    first.advance(1000);
    first.write(&copy, "// mine\n[]").await;
    let report = first.sync_ok().await;
    assert_eq!(report.uploaded, BTreeSet::from([Category::Keymap]));
    second.sync_ok().await;

    let copy = second.engine.paths.keymaps.join("mine.json");
    assert_eq!(second.load(&copy).await.as_deref(), Some("// mine\n[]"));
}

#[gpui::test]
async fn test_existing_archive_asks_who_wins(cx: &mut TestAppContext) {
    let fs = test_fs(cx).await;
    let first = Computer::new("first", &fs, cx).await;
    let second = Computer::new("second", &fs, cx).await;
    first.write_settings(r#"{ "tab_size": 2 }"#).await;
    second
        .write_settings(r#"{ "tab_size": 3, "vim_mode": true }"#)
        .await;
    first.sync_ok().await;
    let archive = archive_bytes(&fs).await;

    let problem = second.sync().await.expect_err("a question");
    assert_eq!(
        problem,
        SyncProblem::NeedsChoice {
            devices: ["first".to_string()].into(),
            changed_at: START
        }
    );
    assert_eq!(archive_bytes(&fs).await, archive);
    assert_eq!(second.settings().await["tab_size"], json!(3));

    // This computer wins even though its clock is far behind.
    second.clock.store(START - 5 * HOUR, Ordering::SeqCst);
    second.join(Winner::ThisComputer).await;
    first.sync_ok().await;
    assert_eq!(
        first.settings().await,
        json!({ "tab_size": 3, "vim_mode": true })
    );

    // After it was switched off and on, the question is asked again.
    second.engine.leave().await.expect("left");
    assert!(matches!(
        second.sync().await,
        Err(SyncProblem::NeedsChoice { .. })
    ));
}

#[gpui::test]
async fn test_newer_archive_format_is_left_alone(cx: &mut TestAppContext) {
    let (first, _) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    let newer = archive::tests::zip_of(&[
        (
            "manifest.json",
            &json!({ "format": ARCHIVE_FORMAT + 1, "something": [] }).to_string(),
        ),
        ("another/kind/of.file", "content"),
    ])
    .await;
    first.fs.insert_file(archive_path(), newer.clone()).await;
    first.write_settings(r#"{ "tab_size": 5 }"#).await;

    assert_eq!(
        first.sync().await,
        Err(SyncProblem::ArchiveNewer(archive_path()))
    );
    assert_eq!(archive_bytes(&first.fs).await, newer);
    assert_eq!(first.settings().await, json!({ "tab_size": 5 }));
}

#[gpui::test]
async fn test_unreadable_archive_is_left_alone_and_tried_again(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    first.advance(1000);
    first.write_settings(r#"{ "tab_size": 4 }"#).await;
    first.sync_ok().await;
    let complete = archive_bytes(&first.fs).await;

    // Half written by the cloud service.
    let half = complete[..complete.len() / 2].to_vec();
    second.fs.insert_file(archive_path(), half.clone()).await;
    assert!(matches!(
        second.sync().await,
        Err(SyncProblem::ArchiveDamaged { .. })
    ));
    assert_eq!(archive_bytes(&second.fs).await, half);

    // Empty.
    second.fs.insert_file(archive_path(), Vec::new()).await;
    assert!(matches!(
        second.sync().await,
        Err(SyncProblem::ArchiveDamaged { .. })
    ));

    // Complete, but locked by another program.
    second
        .fs
        .insert_file(archive_path(), complete.clone())
        .await;
    second.storage.faults.lock().await.is_locked = true;
    assert!(matches!(
        second.sync().await,
        Err(SyncProblem::ArchiveUnreadable { .. })
    ));
    assert_eq!(archive_bytes(&second.fs).await, complete);
    assert_eq!(second.settings().await, json!({ "tab_size": 2 }));

    second.storage.faults.lock().await.is_locked = false;
    second.sync_ok().await;
    assert_eq!(second.settings().await, json!({ "tab_size": 4 }));
}

#[gpui::test]
async fn test_offline_archive_does_not_block_forever(cx: &mut TestAppContext) {
    let (first, _) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    first.storage.faults.lock().await.never_responds = true;
    let task = cx
        .executor()
        .spawn(async move { (first.sync().await, first) });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(61));
    cx.run_until_parked();
    let (result, first) = task.await;
    assert_eq!(
        result,
        Err(SyncProblem::ArchiveNotResponding(archive_path()))
    );
    first.storage.faults.lock().await.never_responds = false;
    first.sync_ok().await;
}

#[gpui::test]
async fn test_missing_folder_is_not_created(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    let archive = archive_bytes(&first.fs).await;
    let folder = PathBuf::from(path!("/cloud"));
    first
        .fs
        .remove_dir(
            &folder,
            RemoveOptions {
                recursive: true,
                ignore_if_not_exists: false,
            },
        )
        .await
        .expect("removed folder");

    first.advance(1000);
    first.write_settings(r#"{ "tab_size": 6 }"#).await;
    assert_eq!(
        first.sync().await,
        Err(SyncProblem::FolderMissing(folder.clone()))
    );
    assert!(!first.fs.is_dir(&folder).await);

    // The change that was made in the meantime is not lost.
    first.fs.create_dir(&folder).await.expect("folder");
    first.fs.insert_file(archive_path(), archive).await;
    first.sync_ok().await;
    second.sync_ok().await;
    assert_eq!(second.settings().await, json!({ "tab_size": 6 }));
}

#[gpui::test]
async fn test_missing_archive_is_written_again_after_a_while(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2, "vim_mode": true }"#, cx).await;
    remove(&first.fs, archive_path()).await;

    assert_eq!(
        first.sync().await,
        Err(SyncProblem::ArchiveMissing(archive_path()))
    );
    assert!(!first.fs.is_file(&archive_path()).await);

    first.advance(MISSING_ARCHIVE_GRACE.as_millis() as u64);
    first.sync_without(Category::Keymap).await;
    let archive = read_archive(&first.fs).await;
    assert!(!archive.categories.contains_key(&Category::Keymap));

    // The category that the first computer does not sync comes from the second one.
    let report = second.sync_ok().await;
    assert_eq!(report.uploaded, BTreeSet::from([Category::Keymap]));
    assert_eq!(
        read_archive(&first.fs).await.categories.len(),
        Category::ALL.len()
    );
}

#[gpui::test]
async fn test_writes_at_the_same_time_lose_no_category(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    first.advance(1000);
    second.advance(1000);
    first.write_settings(r#"{ "tab_size": 4 }"#).await;
    second
        .write_settings(r#"{ "tab_size": 2, "vim_mode": true }"#)
        .await;

    let first_storage = first.storage.clone();
    first_storage.faults.lock().await.during_write = Some(
        async move {
            second.sync_ok().await;
        }
        .boxed(),
    );
    first.sync_ok().await;

    let expected = json!({ "tab_size": 4, "vim_mode": true });
    assert_eq!(first.settings().await, expected);
    let third = Computer::new("third", &first.fs, cx).await;
    third.join(Winner::Archive).await;
    assert_eq!(third.settings().await, expected);
}

#[gpui::test]
async fn test_overwritten_change_is_written_again(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    let before = archive_bytes(&first.fs).await;
    first.advance(1000);
    first.write_settings(r#"{ "tab_size": 4 }"#).await;
    first.sync_ok().await;

    // The cloud service decides for the older version of another computer.
    first.fs.insert_file(archive_path(), before).await;
    let report = first.sync_ok().await;
    assert_eq!(report.uploaded, BTreeSet::from([Category::CodeEditing]));
    second.sync_ok().await;
    assert_eq!(second.settings().await, json!({ "tab_size": 4 }));
}

#[gpui::test]
async fn test_clocks_that_differ_by_hours(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 1 }"#, cx).await;
    first.clock.store(START + 7 * HOUR, Ordering::SeqCst);
    second.clock.store(START - 7 * HOUR, Ordering::SeqCst);

    for tab_size in 2..6 {
        let (changed, other) = if tab_size % 2 == 0 {
            (&first, &second)
        } else {
            (&second, &first)
        };
        let settings = json!({ "tab_size": tab_size });
        changed.advance(1000);
        changed.write_settings(&settings.to_string()).await;
        changed.sync_ok().await;
        other.sync_ok().await;
        assert_eq!(changed.settings().await, settings);
        assert_eq!(other.settings().await, settings);
    }
}

#[gpui::test]
async fn test_category_switched_off_and_on(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "vim_mode": false, "tab_size": 1 }"#, cx).await;

    // Switched off, the category goes neither way.
    first.advance(1000);
    first
        .write_settings(r#"{ "vim_mode": true, "tab_size": 2 }"#)
        .await;
    first.sync_ok().await;
    second.sync_without(Category::Keymap).await;
    assert_eq!(
        second.settings().await,
        json!({ "vim_mode": false, "tab_size": 2 })
    );

    // Switched on again without a change here, the archive's version is newer.
    second.sync_ok().await;
    assert_eq!(second.settings().await["vim_mode"], json!(true));

    // A change that is made here while it is off is newer than the archive's version.
    second.sync_without(Category::Keymap).await;
    second.advance(5000);
    second
        .write_settings(r#"{ "vim_mode": false, "tab_size": 2 }"#)
        .await;
    second.sync_without(Category::Keymap).await;
    first.sync_ok().await;
    assert_eq!(first.settings().await["vim_mode"], json!(true));
    second.sync_ok().await;
    first.sync_ok().await;
    assert_eq!(first.settings().await["vim_mode"], json!(false));

    // And it is older than a later change on the other computer.
    second
        .write_settings(r#"{ "vim_mode": true, "tab_size": 2 }"#)
        .await;
    second.sync_without(Category::Keymap).await;
    first.advance(HOUR);
    first
        .write_settings(r#"{ "helix_mode": true, "tab_size": 2 }"#)
        .await;
    first.sync_ok().await;
    second.sync_ok().await;
    assert_eq!(
        second.settings().await,
        json!({ "helix_mode": true, "tab_size": 2 })
    );
}

#[gpui::test]
async fn test_excluded_values_comments_and_unknown_settings_survive(cx: &mut TestAppContext) {
    let fs = test_fs(cx).await;
    let first = Computer::new("first", &fs, cx).await;
    let second = Computer::new("second", &fs, cx).await;
    first
        .write_settings(
            r#"{
                "tab_size": 2,
                "proxy": "http://first-secret@localhost",
                "agent": { "default_profile": "ask" },
                "language_models": { "lmstudio": { "api_key": "first-secret", "available_models": [] } },
                "terminal": { "env": { "TOKEN": "first-secret" }, "font_size": 9 },
                "windows": { "terminal": { "env": { "TOKEN": "first-secret" } } },
                "profiles": { "Work": { "settings": { "proxy": "first-secret", "tab_size": 7 } } },
            }"#,
        )
        .await;
    let settings = r#"// My settings
{
  // The indentation
  "tab_size": 8,
  /* only here */
  "proxy": "http://second-secret@localhost", // keep
  "from_a_newer_version": { "a": [1, 2] },
  "terminal": {
    // my token
    "env": { "TOKEN": "second-secret" },
    "font_size": 12,
  },
  "language_models": {
    "lmstudio": { "api_key": "second-secret", "api_url": "http://localhost:1" },
  },
}
"#;
    second.write_settings(settings).await;
    first.sync_ok().await;
    second.join(Winner::Archive).await;

    assert_eq!(
        second.settings().await,
        json!({
            "tab_size": 2,
            "proxy": "http://second-secret@localhost",
            "from_a_newer_version": { "a": [1, 2] },
            "agent": { "default_profile": "ask" },
            "terminal": { "env": { "TOKEN": "second-secret" }, "font_size": 9 },
            "language_models": { "lmstudio": {
                "api_key": "second-secret",
                "api_url": "http://localhost:1",
                "available_models": [],
            } },
            "profiles": { "Work": { "settings": { "tab_size": 7 } } },
        })
    );
    let text = second.settings_text().await;
    for comment in [
        "// My settings",
        "// The indentation",
        "/* only here */",
        "// keep",
        "// my token",
    ] {
        assert!(text.contains(comment), "{comment} is lost in\n{text}");
    }

    let archive = read_archive(&fs).await;
    let stored = format!("{archive:?}");
    assert!(!stored.contains("secret"), "{stored}");

    // The first computer keeps its own values too.
    second.advance(1000);
    let text = text.replace("\"font_size\": 9", "\"font_size\": 10");
    second.write_settings(&text).await;
    second.sync_ok().await;
    first.sync_ok().await;
    let settings = first.settings().await;
    assert_eq!(settings["terminal"]["font_size"], json!(10));
    assert_eq!(settings["terminal"]["env"]["TOKEN"], json!("first-secret"));
    assert_eq!(
        settings["profiles"]["Work"]["settings"]["proxy"],
        json!("first-secret")
    );
    assert_eq!(settings.get("from_a_newer_version"), None);
}

#[gpui::test]
async fn test_settings_with_a_syntax_error_are_left_alone(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    first.advance(1000);
    first.write_settings(r#"{ "tab_size": 4 }"#).await;
    first.sync_ok().await;
    let archive = archive_bytes(&first.fs).await;

    let broken = r#"{ "tab_size": 2, "vim_mode": }"#;
    second.write_settings(broken).await;
    assert_eq!(second.sync().await, Err(SyncProblem::SettingsSyntax));
    assert_eq!(second.settings_text().await, broken);
    assert_eq!(archive_bytes(&first.fs).await, archive);

    // All settings look switched off then, which is no reason to forget the archive.
    second.engine.leave().await.expect("nothing to do");
    second.write_settings(r#"{ "tab_size": 2 }"#).await;
    second.sync_ok().await;
    assert_eq!(second.settings().await, json!({ "tab_size": 4 }));
}

#[gpui::test]
async fn test_shutdown_while_the_archive_is_written(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    let archive = archive_bytes(&first.fs).await;
    first.advance(1000);
    first.write_settings(r#"{ "tab_size": 4 }"#).await;
    first.storage.faults.lock().await.loses_power_before_replace = true;
    let (fs, storage, clock) = (
        first.fs.clone(),
        first.storage.clone(),
        first.clock.load(Ordering::SeqCst),
    );
    let task = cx.executor().spawn(async move { first.sync().await });
    cx.run_until_parked();
    drop(task);
    cx.run_until_parked();

    assert_eq!(archive_bytes(&fs).await, archive);
    second.sync_ok().await;
    assert_eq!(second.settings().await, json!({ "tab_size": 2 }));

    storage.faults.lock().await.loses_power_before_replace = false;
    let restarted = Computer::new("first", &fs, cx).await;
    restarted.clock.store(clock, Ordering::SeqCst);
    restarted.sync_ok().await;
    second.sync_ok().await;
    assert_eq!(second.settings().await, json!({ "tab_size": 4 }));
    let left_over = fs
        .files()
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "tmp"))
        .collect::<Vec<_>>();
    assert_eq!(left_over, Vec::<PathBuf>::new());
}

#[gpui::test]
async fn test_shutdown_while_the_archive_is_taken_over(cx: &mut TestAppContext) {
    let (first, mut second) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    first.advance(1000);
    first.write_settings(r#"{ "tab_size": 4 }"#).await;
    first
        .write(&first.engine.paths.snippets.join("rust.json"), "{}")
        .await;
    first.sync_ok().await;

    // The power goes after the settings were written and before the snippets are.
    second.advance(2000);
    let write_settings = second.engine.write_settings.clone();
    second.engine.write_settings = Arc::new(move |write| {
        let result = write_settings(write);
        async move {
            result.await?;
            futures::future::pending::<Result<WriteOutcome>>().await
        }
        .boxed()
    });
    let fs = second.fs.clone();
    let task = cx.executor().spawn(async move { second.sync().await });
    cx.run_until_parked();
    drop(task);
    cx.run_until_parked();

    let restarted = Computer::new("second", &fs, cx).await;
    assert_eq!(restarted.settings().await, json!({ "tab_size": 4 }));
    restarted.advance(HOUR);
    let report = restarted.sync_ok().await;
    assert_eq!(report.uploaded, BTreeSet::new());
    let snippet = restarted.engine.paths.snippets.join("rust.json");
    assert_eq!(restarted.load(&snippet).await.as_deref(), Some("{}"));
}

#[gpui::test]
async fn test_settings_changed_during_the_sync_are_not_overwritten(cx: &mut TestAppContext) {
    let (first, mut second) = two_computers(r#"{ "tab_size": 2 }"#, cx).await;
    first.advance(1000);
    first.write_settings(r#"{ "tab_size": 4 }"#).await;
    first.sync_ok().await;

    let write_settings = second.engine.write_settings.clone();
    let user_edit = Arc::new(Mutex::new(Some(r#"{ "tab_size": 2, "vim_mode": true }"#)));
    second.engine.write_settings = Arc::new({
        let fs = second.fs.clone();
        let path = second.engine.paths.settings.clone();
        move |write| {
            let result = write_settings(write);
            let (fs, path, user_edit) = (fs.clone(), path.clone(), user_edit.clone());
            async move {
                if let Some(text) = user_edit.lock().await.take() {
                    fs.atomic_write(path, text.to_string()).await?;
                }
                result.await
            }
            .boxed()
        }
    });
    second.sync_ok().await;
    let expected = json!({ "tab_size": 4, "vim_mode": true });
    assert_eq!(second.settings().await, expected);
    first.sync_ok().await;
    assert_eq!(first.settings().await, expected);
}

#[gpui::test]
async fn test_files_that_can_hold_secrets_stay(cx: &mut TestAppContext) {
    let (first, second) = two_computers("{}", cx).await;
    let shared = r#"[{ "label": "Build", "command": "make", "env": {} }]"#;
    let secret = r#"[{ "label": "Run", "command": "make", "env": { "TOKEN": "secret" } }]"#;
    first.write(&first.engine.paths.tasks, shared).await;
    second.write(&second.engine.paths.tasks, secret).await;
    first.advance(1000);
    first.sync_ok().await;

    let report = second.sync_ok().await;
    assert_eq!(
        report.kept_back,
        vec![KeptBackItem {
            name: "tasks.json".into(),
            reason: KeptBackReason::SetsEnvironment
        }]
    );
    assert_eq!(
        second.load(&second.engine.paths.tasks).await.as_deref(),
        Some(secret)
    );

    // Another change of the category does not remove the file from the archive.
    second.advance(2000);
    second
        .write_settings(r#"{ "terminal": { "font_size": 11 } }"#)
        .await;
    second.sync_ok().await;
    first.sync_ok().await;
    assert_eq!(
        first.load(&first.engine.paths.tasks).await.as_deref(),
        Some(shared)
    );
    assert_eq!(first.settings().await["terminal"]["font_size"], json!(11));

    // Neither does the removal of a file that was never in the archive.
    remove(&second.fs, second.engine.paths.tasks.clone()).await;
    second.advance(1000);
    second
        .write_settings(r#"{ "terminal": { "font_size": 12 } }"#)
        .await;
    second.sync_ok().await;
    first.sync_ok().await;
    assert_eq!(
        first.load(&first.engine.paths.tasks).await.as_deref(),
        Some(shared)
    );
    let stored = format!("{:?}", read_archive(&first.fs).await);
    assert!(!stored.contains("secret"), "{stored}");
}

#[gpui::test]
async fn test_versions_that_know_different_settings(cx: &mut TestAppContext) {
    let (first, second) = two_computers(r#"{ "tab_size": 2, "vim_mode": true }"#, cx).await;

    // An older version, which does not know `tab_size`, writes the category.
    let mut archive = read_archive(&first.fs).await;
    let stored = archive
        .categories
        .get(&Category::CodeEditing)
        .expect("category")
        .clone();
    let mut content = stored.content;
    content.items.remove("/tab_size");
    content.covers.remove("/tab_size");
    content.items.insert(
        "/setting_of_a_newer_version".into(),
        archive::ItemValue::Setting(json!(1)),
    );
    content.covers.insert("/setting_of_a_newer_version".into());
    // Synced before it was known that it can hold a secret.
    content
        .items
        .insert("/proxy".into(), archive::ItemValue::Setting(json!("old")));
    content.covers.insert("/proxy".into());
    archive.categories.insert(
        Category::CodeEditing,
        archive::ArchiveCategory::new(stored.changed_at + 1000, "old".into(), content)
            .expect("category"),
    );
    let bytes = archive.to_bytes().await.expect("archive");
    first.fs.insert_file(archive_path(), bytes).await;

    // The setting stays and is added, and what is unknown here is kept in the archive.
    let expected = json!({ "tab_size": 2, "vim_mode": true });
    let report = first.sync_ok().await;
    assert_eq!(report.uploaded, BTreeSet::from([Category::CodeEditing]));
    assert_eq!(first.settings().await, expected);
    second.sync_ok().await;
    assert_eq!(second.settings().await, expected);
    let archive = read_archive(&first.fs).await;
    let content = &archive.categories[&Category::CodeEditing].content;
    assert_eq!(
        content.items.get("/setting_of_a_newer_version"),
        Some(&archive::ItemValue::Setting(json!(1)))
    );
    assert_eq!(content.items.get("/proxy"), None);
    assert!(!content.covers.contains("/proxy"));
}

#[gpui::test]
async fn test_unusable_path(cx: &mut TestAppContext) {
    let fs = test_fs(cx).await;
    let first = Computer::new("first", &fs, cx).await;
    for path in ["feather-settings.zip", path!("/cloud")] {
        let request = SyncRequest {
            archive_path: path.into(),
            ..first.request()
        };
        assert_eq!(
            first.engine.sync(&request).await,
            Err(SyncProblem::PathNotUsable)
        );
    }
}

struct RunningSync {
    fs: Arc<FakeFs>,
    paths: LocalPaths,
    sync: Entity<BackupAndSync>,
}

impl RunningSync {
    fn new(name: &str, fs: &Arc<FakeFs>, cx: &mut TestAppContext) -> Self {
        let paths = test_paths(name);
        let sync = cx.new(|cx| {
            BackupAndSync::new(
                fs.clone(),
                paths.clone(),
                Arc::new(FileArchiveStorage(fs.clone())),
                name.to_string(),
                Arc::new(|| START),
                cx,
            )
        });
        Self {
            fs: fs.clone(),
            paths,
            sync,
        }
    }

    fn apply(&self, enabled: bool, cx: &mut TestAppContext) {
        let settings = BackupAndSyncSettings {
            enabled,
            path: Some(archive_path()),
            categories: Category::ALL.into_iter().collect(),
        };
        self.sync
            .update(cx, |sync, cx| sync.apply_settings(settings, cx));
        cx.run_until_parked();
    }

    fn status(&self, cx: &TestAppContext) -> SyncStatus {
        self.sync.read_with(cx, |sync, _| sync.status().clone())
    }

    async fn write_settings(&self, text: &str) {
        self.fs
            .atomic_write(self.paths.settings.clone(), text.to_string())
            .await
            .expect("written settings");
    }

    async fn settings(&self) -> Value {
        let text = self.fs.load(&self.paths.settings).await.expect("settings");
        settings::parse_json_with_comments(&text).expect("valid settings")
    }
}

async fn init_running_sync(cx: &mut TestAppContext) -> Arc<FakeFs> {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
    let fs = test_fs(cx).await;
    for name in ["first", "second"] {
        let paths = test_paths(name);
        for file in [&paths.settings, &paths.state] {
            let folder = file.parent().expect("a folder");
            fs.create_dir(folder).await.expect("folder");
        }
    }
    fs
}

fn advance(duration: Duration, cx: &mut TestAppContext) {
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
}

#[gpui::test]
async fn test_a_change_is_written_after_a_few_seconds_and_only_once(cx: &mut TestAppContext) {
    let fs = init_running_sync(cx).await;
    let first = RunningSync::new("first", &fs, cx);
    let second = RunningSync::new("second", &fs, cx);
    first.write_settings(r#"{ "tab_size": 2 }"#).await;
    cx.run_until_parked();
    assert!(!fs.is_file(&archive_path()).await);

    first.apply(true, cx);
    assert!(first.status(cx).last_synced_at.is_some());
    assert_eq!(first.status(cx).problem, None);
    second.apply(true, cx);
    assert!(second.status(cx).question.is_some());
    second
        .sync
        .update(cx, |sync, cx| sync.choose(Winner::Archive, cx));
    cx.run_until_parked();
    assert_eq!(second.status(cx).question, None);
    assert_eq!(second.settings().await, json!({ "tab_size": 2 }));

    // Changes in quick succession become one write.
    let before = archive_bytes(&fs).await;
    first.write_settings(r#"{ "tab_size": 3 }"#).await;
    cx.run_until_parked();
    advance(CHANGE_DELAY / 2, cx);
    first.write_settings(r#"{ "tab_size": 4 }"#).await;
    cx.run_until_parked();
    advance(CHANGE_DELAY / 2, cx);
    assert_eq!(archive_bytes(&fs).await, before);
    advance(CHANGE_DELAY, cx);
    let written = archive_bytes(&fs).await;
    assert_ne!(written, before);

    // The second computer reads it at its next interval, and what it writes into its own
    // files does not start another upload.
    assert_eq!(second.settings().await, json!({ "tab_size": 2 }));
    advance(SYNC_INTERVAL, cx);
    assert_eq!(second.settings().await, json!({ "tab_size": 4 }));
    for _ in 0..3 {
        advance(CHANGE_DELAY, cx);
        advance(SYNC_INTERVAL, cx);
    }
    assert_eq!(archive_bytes(&fs).await, written);
}

#[gpui::test]
async fn test_switching_off_stops_and_forgets(cx: &mut TestAppContext) {
    let fs = init_running_sync(cx).await;
    let first = RunningSync::new("first", &fs, cx);
    first.write_settings(r#"{ "tab_size": 2 }"#).await;
    first.apply(true, cx);
    let written = archive_bytes(&fs).await;

    first.apply(false, cx);
    first.write_settings(r#"{ "tab_size": 3 }"#).await;
    cx.run_until_parked();
    advance(CHANGE_DELAY, cx);
    advance(SYNC_INTERVAL, cx);
    assert_eq!(archive_bytes(&fs).await, written);
    assert!(!first.sync.update(cx, |sync, cx| sync.sync_now(cx)));

    first.apply(true, cx);
    assert!(first.status(cx).question.is_some());
    assert_eq!(archive_bytes(&fs).await, written);
}

#[gpui::test]
async fn test_problems_are_tried_again(cx: &mut TestAppContext) {
    let fs = init_running_sync(cx).await;
    let first = RunningSync::new("first", &fs, cx);
    first.write_settings(r#"{ "tab_size": 2 }"#).await;
    first.apply(true, cx);
    let complete = archive_bytes(&fs).await;

    fs.insert_file(archive_path(), b"PK".to_vec()).await;
    first.sync.update(cx, |sync, cx| {
        sync.sync_now(cx);
    });
    cx.run_until_parked();
    let status = first.status(cx);
    assert!(status.problem.is_some());
    assert!(status.last_synced_at.is_some());
    assert_eq!(archive_bytes(&fs).await, b"PK".to_vec());

    fs.insert_file(archive_path(), complete).await;
    advance(FIRST_RETRY_DELAY, cx);
    assert_eq!(first.status(cx).problem, None);
}
