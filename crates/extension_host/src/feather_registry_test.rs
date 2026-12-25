use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::anyhow;
use collections::{BTreeMap, HashMap};
use extension::{ExtensionCapability, ExtensionHostProxy};
use feather_extensions::test_support::{
    archive_url, archive_with_files, archive_with_link, archive_with_raw_path, entry_json,
    extension_archive, index_json,
};
use feather_extensions::{RELEASE_ASSETS_URL, index_url};
use fs::{FakeFs, Fs, RemoveOptions, RenameOptions};
use futures::{FutureExt as _, channel::oneshot};
use gpui::{AppContext as _, Entity, Task, TestAppContext, UpdateGlobal as _};
use http_client::{AsyncBody, FakeHttpClient, HttpClientWithUrl, Response};
use language::{FakeLspAdapter, Language, LanguageConfig, LanguageMatcher, LanguageName};
use parking_lot::Mutex;
use project::Project;
use serde_json::{Value, json};
use settings::SettingsStore;
use util::path;

use crate::feather_install::{
    InstallOrigin, InstallRecord, RECORD_FILE_NAME, StagedExtension, entry_grant, read_record,
};
use crate::{
    ExtensionOperation, ExtensionStore, LanguageSupport, RELOAD_DEBOUNCE_DURATION,
    RequiredToolchain, UnknownFile,
};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

#[derive(Clone)]
enum Reply {
    File(Vec<u8>),
    Status(u16),
    Redirect(String),
    Offline,
    Silence,
}

/// Plays the release on GitHub. Everything that is not set up is not found.
#[derive(Default)]
struct Server {
    replies: Mutex<HashMap<String, Reply>>,
    requests: Mutex<Vec<String>>,
}

impl Server {
    fn set(&self, url: impl Into<String>, reply: Reply) {
        self.replies.lock().insert(url.into(), reply);
    }

    fn publish(&self, entries: impl IntoIterator<Item = Value>) {
        self.set(index_url(), Reply::File(index_json(entries).into_bytes()));
    }

    /// Publishes an extension whose files end in `.<id>`, and returns its entry.
    async fn publish_archive(&self, id: &str, version: &str) -> Value {
        let archive = extension_archive(id, version).await;
        let entry = entry_json(id, version, &archive);
        self.set(archive_url(id, version), Reply::File(archive));
        entry
    }

    fn go_offline(&self) {
        for reply in self.replies.lock().values_mut() {
            *reply = Reply::Offline;
        }
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.requests.lock())
    }

    fn client(self: &Arc<Self>) -> Arc<HttpClientWithUrl> {
        let server = self.clone();
        FakeHttpClient::create(move |request| {
            let url = request.uri().to_string();
            server.requests.lock().push(url.clone());
            let reply = server.replies.lock().get(&url).cloned();
            async move {
                Ok(match reply.unwrap_or(Reply::Status(404)) {
                    Reply::File(contents) => Response::new(contents.into()),
                    Reply::Status(status) => Response::builder()
                        .status(status)
                        .body(AsyncBody::empty())?,
                    Reply::Redirect(location) => Response::builder()
                        .status(302)
                        .header("Location", location)
                        .body(AsyncBody::empty())?,
                    Reply::Offline => return Err(anyhow!("no network")),
                    Reply::Silence => std::future::pending().await,
                })
            }
        })
    }
}

struct Harness {
    fs: Arc<FakeFs>,
    server: Arc<Server>,
    now: Rc<Cell<u64>>,
    store: Entity<ExtensionStore>,
}

impl Harness {
    async fn new(cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            extension::init(cx);
            gpui_tokio::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        // Watching a missing folder falls back to polling.
        fs.create_dir(Path::new("/extensions/installed"))
            .await
            .unwrap();
        let server = Arc::new(Server::default());
        let now = Rc::new(Cell::new(1_000_000_000));
        let store = new_store(&fs, &server, &now, cx);
        Self {
            fs,
            server,
            now,
            store,
        }
    }

    fn restart(&mut self, cx: &mut TestAppContext) {
        self.store = new_store(&self.fs, &self.server, &self.now, cx);
    }

    /// Also moves the clock of the wall, which the store asks for the age of things.
    fn pass_time(&self, seconds: u64) {
        self.now.set(self.now.get() + seconds);
    }

    fn begin(&self, file: UnknownFile, cx: &mut TestAppContext) -> Task<LanguageSupport> {
        self.store
            .update(cx, |store, cx| store.install_language_support(file, cx))
    }

    fn open(&self, file_name: &str, cx: &mut TestAppContext) -> LanguageSupport {
        let support = self.begin(file(file_name), cx);
        settle(cx);
        support.now_or_never().expect("the install is over")
    }

    /// Runs what the app runs at its start, up to the first pause of an hour.
    fn start_registry(&self, bundled_dir: Option<&str>, cx: &mut TestAppContext) {
        self.store.update(cx, |store, cx| {
            store.start_registry(bundled_dir.map(PathBuf::from), cx)
        });
        settle(cx);
    }

    fn installed_version(&self, id: &str, cx: &mut TestAppContext) -> Option<String> {
        self.store.read_with(cx, |store, _| {
            store
                .installed_extensions()
                .get(id)
                .map(|extension| extension.manifest.version.to_string())
        })
    }

    async fn record(&self, id: &str) -> Option<InstallRecord> {
        read_record(&*self.fs, &Path::new("/extensions/installed").join(id))
            .await
            .unwrap()
    }

    /// Everything below the folder of the extensions that belongs to one of them.
    fn extension_files(&self) -> Vec<PathBuf> {
        self.fs
            .files()
            .into_iter()
            .filter(|path| {
                ["installed", "staging"]
                    .iter()
                    .any(|folder| path.starts_with(Path::new("/extensions").join(folder)))
                    || path.to_string_lossy().contains("evil")
            })
            .collect()
    }

    fn uninstall(&self, id: &str, cx: &mut TestAppContext) {
        let uninstall = self
            .store
            .update(cx, |store, cx| store.uninstall_extension(Arc::from(id), cx));
        settle(cx);
        uninstall
            .now_or_never()
            .expect("the removal is over")
            .unwrap();
    }
}

fn new_store(
    fs: &Arc<FakeFs>,
    server: &Arc<Server>,
    now: &Rc<Cell<u64>>,
    cx: &mut TestAppContext,
) -> Entity<ExtensionStore> {
    let http_client = server.client();
    let store = cx.new(|cx| {
        let managed_resources = cx.new(|_| {
            managed_resources::ManagedResourceStore::new(Default::default(), |_, _| {
                Task::ready(managed_resources::ResourcePermission::Allowed)
            })
        });
        let mut store = ExtensionStore::new(
            PathBuf::from("/extensions"),
            None,
            Arc::new(ExtensionHostProxy::new()),
            fs.clone(),
            http_client.clone(),
            http_client,
            None,
            managed_resources,
            cx,
        );
        store.registry.clock = Box::new({
            let now = now.clone();
            move || now.get()
        });
        store
    });
    settle(cx);
    store
}

/// Every reload of the store waits a moment for more changes.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..6 {
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
        cx.run_until_parked();
    }
}

fn file(name: &str) -> UnknownFile {
    UnknownFile {
        name: name.to_string(),
        first_line: None,
        is_in_trusted_project: true,
    }
}

fn failed(name: &str, is_first_in_a_row: bool) -> LanguageSupport {
    LanguageSupport::Failed {
        name: name.to_string(),
        is_first_in_a_row,
    }
}

fn set_auto_install(id: &str, is_wanted: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .extension
                    .auto_install_extensions
                    .insert(Arc::from(id), is_wanted);
            });
        });
    });
}

#[gpui::test]
async fn a_file_brings_its_extension(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let mut entry = harness.server.publish_archive("gleam", "1.0.0").await;
    entry["capabilities"] = json!([{ "kind": "npm:install", "package": "example" }]);
    entry["toolchain"] = json!({ "program": "erl", "message": "Gleam needs Erlang." });
    harness.server.publish([entry]);

    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);

    assert_eq!(
        harness.installed_version("gleam", cx).as_deref(),
        Some("1.0.0")
    );
    assert_eq!(
        harness.server.take_requests(),
        [index_url(), archive_url("gleam", "1.0.0")],
        "only the release of the app is asked"
    );
    let record = harness.record("gleam").await.unwrap();
    assert_eq!(record.origin, InstallOrigin::Automatic);
    assert_eq!(record.entry.capabilities.len(), 1);
    assert!(
        !harness
            .extension_files()
            .iter()
            .any(|path| path.starts_with("/extensions/staging"))
    );

    let toolchain = harness.store.update(cx, |store, cx| {
        store.required_toolchain(&LanguageName::new("gleam"), cx)
    });
    assert_eq!(
        toolchain.await,
        Some(RequiredToolchain {
            extension_id: "gleam".into(),
            program: "erl".to_string(),
            message: "Gleam needs Erlang.".to_string(),
        })
    );

    assert_eq!(
        harness.open("other.unknown", cx),
        LanguageSupport::Unavailable
    );
    assert_eq!(harness.server.take_requests(), Vec::<String>::new());
}

#[gpui::test]
async fn a_first_line_brings_an_extension(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let mut entry = harness.server.publish_archive("gleam", "1.0.0").await;
    entry["languages"] =
        json!([{ "name": "gleam", "path_suffixes": [], "first_line_pattern": "^#!.*gleam" }]);
    harness.server.publish([entry]);

    let support = harness.begin(
        UnknownFile {
            first_line: Some("#!/usr/bin/gleam".to_string()),
            ..file("script")
        },
        cx,
    );
    settle(cx);
    assert_eq!(support.await, LanguageSupport::Installed);
}

#[gpui::test]
async fn an_untrusted_project_asks_for_nothing(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);

    let support = harness.begin(
        UnknownFile {
            is_in_trusted_project: false,
            ..file("main.gleam")
        },
        cx,
    );
    settle(cx);
    assert_eq!(support.await, LanguageSupport::Unavailable);
    assert_eq!(harness.server.take_requests(), Vec::<String>::new());
    assert_eq!(harness.installed_version("gleam", cx), None);
}

#[gpui::test]
async fn a_changed_archive_is_refused_before_it_is_unpacked(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let archive = extension_archive("gleam", "1.0.0").await;
    let mut same_size = archive.clone();
    *same_size.last_mut().unwrap() ^= 1;
    let mut longer = archive.clone();
    longer.push(0);
    let shorter = archive.get(1..).unwrap().to_vec();

    let entry = entry_json("gleam", "1.0.0", &archive);
    harness.server.publish([entry]);
    for (contents, is_first) in [(same_size, true), (longer, false), (shorter, false)] {
        harness
            .server
            .set(archive_url("gleam", "1.0.0"), Reply::File(contents));
        assert_eq!(harness.open("main.gleam", cx), failed("gleam", is_first));
        assert_eq!(harness.extension_files(), Vec::<PathBuf>::new());
        assert_eq!(harness.installed_version("gleam", cx), None);
        harness.pass_time(DAY);
    }
}

#[gpui::test]
async fn an_archive_that_reaches_outside_is_refused(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let archives = [
        archive_with_raw_path("../../../evil.toml", b"evil").await,
        archive_with_link("languages", "/evil", async_tar::EntryType::Symlink).await,
        archive_with_link("languages", "/evil", async_tar::EntryType::Link).await,
    ];
    for (index, archive) in archives.into_iter().enumerate() {
        let id = format!("evil{index}");
        harness.server.publish([entry_json(&id, "1.0.0", &archive)]);
        harness
            .server
            .set(archive_url(&id, "1.0.0"), Reply::File(archive));

        assert_eq!(harness.open(&format!("main.{id}"), cx), failed(&id, true));
        assert_eq!(harness.extension_files(), Vec::<PathBuf>::new());
        harness.pass_time(DAY);
    }
}

#[gpui::test]
async fn an_archive_with_another_extension_is_refused(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    for (index, archive) in [
        extension_archive("other", "1.0.0").await,
        extension_archive("gleam", "2.0.0").await,
        archive_with_files(&[("README.md", b"no manifest".as_slice())]).await,
    ]
    .into_iter()
    .enumerate()
    {
        harness
            .server
            .publish([entry_json("gleam", "1.0.0", &archive)]);
        harness
            .server
            .set(archive_url("gleam", "1.0.0"), Reply::File(archive));

        assert_eq!(harness.open("main.gleam", cx), failed("gleam", index == 0));
        assert_eq!(harness.extension_files(), Vec::<PathBuf>::new());
        harness.pass_time(DAY);
    }
}

#[gpui::test]
async fn pauses_grow_and_hold_over_a_restart(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);
    harness
        .server
        .set(archive_url("gleam", "1.0.0"), Reply::Status(500));

    assert_eq!(harness.open("main.gleam", cx), failed("gleam", true));
    for pause in [5 * MINUTE, HOUR, DAY, DAY] {
        harness.pass_time(pause - 1);
        harness.restart(cx);
        assert_eq!(
            harness.open("main.gleam", cx),
            LanguageSupport::Unavailable,
            "still in the pause of {pause} seconds"
        );
        harness.pass_time(1);
        assert_eq!(harness.open("main.gleam", cx), failed("gleam", false));
    }

    let archive = extension_archive("gleam", "1.0.0").await;
    harness
        .server
        .set(archive_url("gleam", "1.0.0"), Reply::File(archive));
    harness.pass_time(DAY);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);
}

#[gpui::test]
async fn a_removed_extension_never_comes_back_by_itself(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    let gleam = harness.server.publish_archive("gleam", "1.0.0").await;
    let elm = harness.server.publish_archive("elm", "1.0.0").await;
    harness.server.publish([gleam, elm]);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);
    assert_eq!(harness.open("main.elm", cx), LanguageSupport::Installed);

    harness.uninstall("gleam", cx);
    harness
        .fs
        .remove_dir(
            Path::new("/extensions/installed/elm"),
            RemoveOptions {
                recursive: true,
                ignore_if_not_exists: false,
            },
        )
        .await
        .unwrap();
    settle(cx);

    for _ in 0..2 {
        assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Unavailable);
        assert_eq!(harness.open("main.elm", cx), LanguageSupport::Unavailable);
        harness.restart(cx);
        harness.start_registry(None, cx);
    }

    harness.store.update(cx, |store, cx| {
        store.install_latest_extension(Arc::from("gleam"), cx)
    });
    settle(cx);
    assert_eq!(harness.installed_version("gleam", cx), None);

    harness.store.update(cx, |store, cx| {
        store.install_latest_extension_by_hand(Arc::from("gleam"), cx)
    });
    settle(cx);
    assert!(harness.installed_version("gleam", cx).is_some());
}

#[gpui::test]
async fn the_setting_decides(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let gleam = harness.server.publish_archive("gleam", "1.0.0").await;
    let elm = harness.server.publish_archive("elm", "1.0.0").await;
    harness.server.publish([gleam, elm]);
    set_auto_install("gleam", false, cx);
    set_auto_install("elm", true, cx);

    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Unavailable);
    harness.start_registry(None, cx);
    assert_eq!(harness.installed_version("gleam", cx), None);
    assert!(harness.installed_version("elm", cx).is_some());
    assert_eq!(
        harness.record("elm").await.unwrap().origin,
        InstallOrigin::Automatic
    );
}

#[gpui::test]
async fn two_files_at_once_install_once(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);

    let first = harness.begin(file("one.gleam"), cx);
    let second = harness.begin(file("two.gleam"), cx);
    settle(cx);

    let mut supports = [first.await, second.await];
    supports.sort_by_key(|support| *support != LanguageSupport::Installed);
    assert_eq!(
        supports,
        [LanguageSupport::Installed, LanguageSupport::Unavailable]
    );
    assert_eq!(
        harness.server.take_requests(),
        [index_url(), archive_url("gleam", "1.0.0")]
    );
}

#[gpui::test]
async fn an_install_shows_while_it_runs(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);
    harness
        .server
        .set(archive_url("gleam", "1.0.0"), Reply::Silence);

    let support = harness.begin(file("main.gleam"), cx);
    settle(cx);
    harness.store.read_with(cx, |store, _| {
        assert!(matches!(
            store.outstanding_operations().get("gleam"),
            Some(ExtensionOperation::Install)
        ));
    });

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5 * MINUTE));
    settle(cx);
    assert_eq!(
        support.await,
        LanguageSupport::Unavailable,
        "a server that never answers is like no network"
    );
    harness.store.read_with(cx, |store, _| {
        assert!(store.outstanding_operations().is_empty())
    });
}

#[gpui::test]
async fn being_offline_is_no_failure(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry.clone()]);
    harness.server.go_offline();
    assert_eq!(
        harness.open("main.gleam", cx),
        LanguageSupport::Unavailable,
        "without a cached index"
    );

    harness.server.publish([entry]);
    assert_eq!(
        harness.open("main.unknown", cx),
        LanguageSupport::Unavailable
    );
    harness.server.take_requests();
    harness.server.go_offline();
    harness.pass_time(3 * DAY);
    harness.restart(cx);
    assert_eq!(
        harness.open("main.gleam", cx),
        LanguageSupport::Unavailable,
        "with a cached index, but without the archive"
    );
    assert_eq!(
        harness.server.take_requests(),
        [index_url(), archive_url("gleam", "1.0.0")],
        "the old index still says where the archive is"
    );

    harness.server.publish_archive("gleam", "1.0.0").await;
    assert_eq!(
        harness.open("main.gleam", cx),
        LanguageSupport::Installed,
        "no pause, although the index is still out of reach"
    );
}

#[gpui::test]
async fn a_broken_index_does_not_replace_a_good_one(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);
    assert_eq!(
        harness.open("main.unknown", cx),
        LanguageSupport::Unavailable
    );

    harness.pass_time(2 * HOUR);
    harness.server.set(
        index_url(),
        Reply::File(br#"{"format": 2, "extensions": []}"#.to_vec()),
    );
    harness.server.take_requests();
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);
    assert_eq!(
        harness.open("main.unknown", cx),
        LanguageSupport::Unavailable
    );
    assert_eq!(
        harness.server.take_requests(),
        [index_url(), archive_url("gleam", "1.0.0")],
        "a broken index is not asked for again at once"
    );
    harness.pass_time(5 * MINUTE);
    assert_eq!(
        harness.open("main.unknown", cx),
        LanguageSupport::Unavailable
    );
    assert_eq!(harness.server.take_requests(), [index_url()]);
}

#[gpui::test]
async fn the_index_is_loaded_again_after_an_hour(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.server.publish([]);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Unavailable);
    assert_eq!(harness.server.take_requests(), [index_url()]);

    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);
    harness.pass_time(HOUR - 1);
    harness.restart(cx);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Unavailable);
    assert_eq!(harness.server.take_requests(), Vec::<String>::new());

    harness.pass_time(1);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);
}

#[gpui::test]
async fn redirects_must_stay_encrypted(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let archive = extension_archive("gleam", "1.0.0").await;
    harness
        .server
        .publish([entry_json("gleam", "1.0.0", &archive)]);
    for url in ["http://files.example/gleam", "https://files.example/gleam"] {
        harness.server.set(url, Reply::File(archive.clone()));
    }

    let redirect = |location: &str| {
        harness.server.set(
            archive_url("gleam", "1.0.0"),
            Reply::Redirect(location.to_string()),
        );
    };
    redirect("http://files.example/gleam");
    assert_eq!(harness.open("main.gleam", cx), failed("gleam", true));
    assert!(
        !harness
            .server
            .take_requests()
            .iter()
            .any(|url| url.starts_with("http:"))
    );

    harness.pass_time(DAY);
    redirect(&archive_url("gleam", "1.0.0"));
    assert_eq!(
        harness.open("main.gleam", cx),
        failed("gleam", false),
        "a redirect to itself ends"
    );

    harness.pass_time(DAY);
    redirect("https://files.example/gleam");
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);
}

#[gpui::test]
async fn a_silent_install_is_confined_to_its_entry(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let mut entry = harness.server.publish_archive("gleam", "1.0.0").await;
    entry["capabilities"] = json!([{ "kind": "npm:install", "package": "example" }]);
    harness.server.publish([entry]);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);

    let extension_dir = Path::new("/extensions/installed/gleam");
    let grant = entry_grant(&*harness.fs, extension_dir).await;
    assert_eq!(
        grant.unwrap().capabilities,
        [serde_json::from_value::<ExtensionCapability>(
            json!({ "kind": "npm:install", "package": "example" })
        )
        .unwrap()]
    );

    let record_path = extension_dir.join(RECORD_FILE_NAME);
    harness
        .fs
        .insert_file(&record_path, b"damaged".to_vec())
        .await;
    let grant = entry_grant(&*harness.fs, extension_dir).await;
    assert_eq!(grant.unwrap().capabilities, []);

    harness.uninstall("gleam", cx);
    harness.store.update(cx, |store, cx| {
        store.install_latest_extension_by_hand(Arc::from("gleam"), cx)
    });
    settle(cx);
    assert!(harness.installed_version("gleam", cx).is_some());
    assert!(
        entry_grant(&*harness.fs, extension_dir).await.is_none(),
        "an extension that the user chose follows the settings"
    );
}

#[gpui::test]
async fn a_remote_machine_gets_the_record_too(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);

    harness.fs.create_dir(Path::new("/upload")).await.unwrap();
    let prepare = harness.store.update(cx, |store, cx| {
        store.prepare_remote_extension(Arc::from("gleam"), false, PathBuf::from("/upload"), cx)
    });
    prepare.await.unwrap();
    assert!(
        entry_grant(&*harness.fs, Path::new("/upload"))
            .await
            .is_some()
    );
}

#[gpui::test]
async fn updates_follow_the_index_once_a_day(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let gleam = harness.server.publish_archive("gleam", "1.0.0").await;
    let elm = harness.server.publish_archive("elm", "1.0.0").await;
    let nix = harness.server.publish_archive("nix", "1.0.0").await;
    harness.server.publish([gleam, elm, nix]);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);
    assert_eq!(harness.open("main.elm", cx), LanguageSupport::Installed);
    harness.store.update(cx, |store, cx| {
        store.install_latest_extension_by_hand(Arc::from("nix"), cx)
    });
    settle(cx);

    harness.start_registry(None, cx);
    let gleam = harness.server.publish_archive("gleam", "1.1.0").await;
    let nix = harness.server.publish_archive("nix", "1.1.0").await;
    harness.server.publish([gleam, nix]);
    harness.server.take_requests();

    let pass_hours = |hours: u64, cx: &mut TestAppContext| {
        for _ in 0..hours {
            harness.pass_time(HOUR);
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(HOUR));
            settle(cx);
        }
    };
    pass_hours(23, cx);
    assert_eq!(harness.server.take_requests(), Vec::<String>::new());
    assert_eq!(
        harness.installed_version("gleam", cx).as_deref(),
        Some("1.0.0")
    );

    pass_hours(2, cx);
    assert_eq!(
        harness.installed_version("gleam", cx).as_deref(),
        Some("1.1.0")
    );
    assert_eq!(
        harness.record("gleam").await.unwrap().origin,
        InstallOrigin::Automatic
    );
    assert_eq!(
        harness.installed_version("elm", cx).as_deref(),
        Some("1.0.0"),
        "an extension that left the index stays"
    );
    assert_eq!(
        harness.installed_version("nix", cx).as_deref(),
        Some("1.0.0"),
        "an extension that the user chose is not updated silently"
    );
}

#[gpui::test]
async fn an_update_that_fails_twice_keeps_the_old_version(cx: &mut TestAppContext) {
    let installed_dir = Path::new("/app/installed");
    let staging_dir = Path::new("/app/staging");
    let fake_fs = FakeFs::new(cx.executor());
    fake_fs
        .insert_tree("/app", json!({ "installed": { "gleam": { "old": "" } } }))
        .await;
    let fs: Arc<dyn Fs> = fake_fs.clone();
    let archive = extension_archive("gleam", "1.1.0").await;
    let record: InstallRecord = serde_json::from_value(json!({
        "origin": "automatic",
        "entry": entry_json("gleam", "1.1.0", &archive),
    }))
    .unwrap();
    let executor = cx.executor();
    let stage = || {
        StagedExtension::new(
            &fs,
            &archive,
            record.clone(),
            staging_dir,
            installed_dir,
            executor.clone(),
        )
    };
    let remove_all = RemoveOptions {
        recursive: true,
        ignore_if_not_exists: false,
    };

    let staged = stage().await.unwrap();
    fs.remove_dir(Path::new("/app/staging/gleam/new"), remove_all)
        .await
        .unwrap();
    let swap = cx.background_spawn({
        let fs = fs.clone();
        async move { staged.swap_in(&fs, installed_dir).await }
    });
    // The old version has made room, and the new one is tried again in a moment.
    cx.run_until_parked();
    let old_file = Path::new("/app/staging/gleam/previous/old");
    assert!(fs.is_file(old_file).await);
    fs.remove_dir(installed_dir, remove_all).await.unwrap();
    fake_fs.insert_file(installed_dir, Vec::new()).await;
    for _ in 0..10 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
    }
    assert!(swap.now_or_never().expect("the update is over").is_err());
    assert!(
        fs.is_file(old_file).await,
        "the only copy of the old version"
    );

    assert!(stage().await.is_err(), "still in the way");
    assert!(fs.is_file(old_file).await);

    fs.remove_file(installed_dir, RemoveOptions::default())
        .await
        .unwrap();
    let staged = stage().await.unwrap();
    assert!(fs.is_file(Path::new("/app/installed/gleam/old")).await);

    staged.swap_in(&fs, installed_dir).await.unwrap();
    assert!(!fs.is_file(Path::new("/app/installed/gleam/old")).await);
    assert!(
        fs.is_file(Path::new("/app/installed/gleam/extension.toml"))
            .await
    );
    assert!(!fs.is_dir(Path::new("/app/staging/gleam")).await);
}

#[gpui::test]
async fn an_unfinished_update_is_not_a_removal(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let gleam = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([gleam]);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);

    harness
        .fs
        .rename(
            Path::new("/extensions/installed/gleam"),
            Path::new("/extensions/staging/gleam/previous"),
            RenameOptions {
                create_parents: true,
                ..RenameOptions::default()
            },
        )
        .await
        .unwrap();
    settle(cx);
    assert_eq!(harness.installed_version("gleam", cx), None);

    harness.server.go_offline();
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Unavailable);
    settle(cx);
    assert_eq!(
        harness.installed_version("gleam", cx).as_deref(),
        Some("1.0.0"),
        "the old version is back without a network"
    );
}

#[gpui::test]
async fn an_update_waits_for_a_starting_language_server(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let gleam = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([gleam]);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);

    let gleam = harness.server.publish_archive("gleam", "1.1.0").await;
    harness.server.publish([gleam]);
    harness.pass_time(2 * DAY);

    harness
        .fs
        .insert_tree(path!("/project"), json!({ "main.gleam": "" }))
        .await;
    let project = Project::test(harness.fs.clone(), [path!("/project").as_ref()], cx).await;
    harness.store.update(cx, |store, _| {
        store.registry.track_project(project.downgrade())
    });
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(Arc::new(Language::new(
        LanguageConfig {
            name: "gleam".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["gleam".into()],
                ..LanguageMatcher::default()
            }
            .into(),
            ..LanguageConfig::default()
        },
        None,
    )));
    let (let_it_start, may_start) = oneshot::channel::<()>();
    let may_start = may_start.shared();
    let _servers = languages.register_fake_lsp(
        "gleam",
        FakeLspAdapter {
            name: "gleam-server",
            initializer: Some(Box::new(move |server| {
                let may_start = may_start.clone();
                server.set_request_handler::<lsp::request::Initialize, _, _>(move |_, _| {
                    let may_start = may_start.clone();
                    async move {
                        may_start.await.ok();
                        Ok(lsp::InitializeResult::default())
                    }
                });
            })),
            ..FakeLspAdapter::default()
        },
    );
    let _buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/project/main.gleam"), cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    harness.start_registry(None, cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(30));
    settle(cx);
    assert_eq!(
        harness.installed_version("gleam", cx).as_deref(),
        Some("1.0.0")
    );

    let_it_start.send(()).unwrap();
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    settle(cx);
    assert_eq!(
        harness.installed_version("gleam", cx).as_deref(),
        Some("1.1.0")
    );
}

const BUNDLED_DIR: &str = "/app/extensions";

/// Fills the folder of the installer. The server does not know these extensions.
async fn bundle(harness: &Harness, extensions: &[(&str, &str)]) {
    let mut entries = Vec::new();
    for (id, version) in extensions {
        let archive = extension_archive(id, version).await;
        let mut entry = entry_json(id, version, &archive);
        entry["preinstalled"] = json!(true);
        entries.push(entry);
        harness
            .fs
            .insert_file(format!("{BUNDLED_DIR}/{id}-{version}.tar.gz"), archive)
            .await;
    }
    harness
        .fs
        .insert_file(
            format!("{BUNDLED_DIR}/index.json"),
            index_json(entries).into_bytes(),
        )
        .await;
}

#[gpui::test]
async fn the_installer_brings_extensions_without_network(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.fs.create_dir(Path::new(BUNDLED_DIR)).await.unwrap();
    set_auto_install("nix", false, cx);
    bundle(
        &harness,
        &[("gleam", "1.0.0"), ("elm", "1.0.0"), ("nix", "1.0.0")],
    )
    .await;

    harness.start_registry(Some(BUNDLED_DIR), cx);
    assert_eq!(
        harness.record("gleam").await.unwrap().origin,
        InstallOrigin::Bundled
    );
    assert!(harness.installed_version("elm", cx).is_some());
    assert_eq!(harness.installed_version("nix", cx), None);
    let requests = harness.server.take_requests();
    assert!(
        requests.iter().all(|url| *url == index_url()),
        "nothing but the search for updates: {requests:?}"
    );

    harness.uninstall("gleam", cx);
    bundle(&harness, &[("gleam", "1.1.0"), ("elm", "1.1.0")]).await;
    harness.restart(cx);
    harness.start_registry(Some(BUNDLED_DIR), cx);
    assert_eq!(harness.installed_version("gleam", cx), None);
    assert_eq!(
        harness.installed_version("elm", cx).as_deref(),
        Some("1.1.0"),
        "a newer version of the app brings a newer extension"
    );

    bundle(&harness, &[("elm", "1.0.0")]).await;
    harness.restart(cx);
    harness.start_registry(Some(BUNDLED_DIR), cx);
    assert_eq!(
        harness.installed_version("elm", cx).as_deref(),
        Some("1.1.0")
    );
}

#[gpui::test]
async fn a_damaged_file_of_the_installer_is_refused(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.fs.create_dir(Path::new(BUNDLED_DIR)).await.unwrap();
    bundle(&harness, &[("gleam", "1.0.0"), ("elm", "1.0.0")]).await;
    harness
        .fs
        .insert_file(
            format!("{BUNDLED_DIR}/gleam-1.0.0.tar.gz"),
            extension_archive("gleam", "6.6.6").await,
        )
        .await;

    harness.start_registry(Some(BUNDLED_DIR), cx);
    assert_eq!(harness.installed_version("gleam", cx), None);
    assert!(harness.installed_version("elm", cx).is_some());

    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);
    harness.pass_time(HOUR);
    assert_eq!(
        harness.open("main.gleam", cx),
        LanguageSupport::Installed,
        "the release still has a good one"
    );
}

#[gpui::test]
async fn the_state_on_disk_is_readable_text(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let entry = harness.server.publish_archive("gleam", "1.0.0").await;
    harness.server.publish([entry]);
    assert_eq!(harness.open("main.gleam", cx), LanguageSupport::Installed);

    let state = harness
        .fs
        .load(Path::new("/extensions/registry-state.json"))
        .await
        .unwrap();
    let state: BTreeMap<String, Value> = serde_json::from_str(&state).unwrap();
    assert_eq!(state.get("installed"), Some(&json!(["gleam"])));
    assert!(archive_url("gleam", "1.0.0").starts_with(RELEASE_ASSETS_URL));
}
