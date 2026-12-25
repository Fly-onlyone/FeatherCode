//! Installs and updates extensions by itself, from Feather's own static index.
//!
//! The index and the archives are assets of one fixed release. Nothing is asked: the first file
//! of a language brings its extension, confined to what the reviewed index entry lists.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail, ensure};
use collections::{BTreeMap, BTreeSet, btree_map};
use extension::ExtensionEvents;
use feather_extensions::{
    INDEX_FILE_NAME, LONGEST_PAUSE, MAXIMUM_INDEX_SIZE, RegistryEntry, RegistryIndex,
    SupportedVersions, Toolchain, index_url, pause_after_failures,
};
use futures::{FutureExt as _, future::Shared};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Task, TaskExt as _, WeakEntity};
use language::LanguageName;
use project::Project;
use release_channel::ReleaseChannel;
use semver::Version;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use settings::Settings as _;
use util::ResultExt as _;

use crate::feather_install::{
    InstallError, InstallOrigin, InstallRecord, StagedExtension, download, put_back_previous,
    read_record, staging_folder,
};
use crate::wasm_host::wit::wasm_api_version_range;
use crate::{
    Event, ExtensionOperation, ExtensionSettings, ExtensionStore, SUPPRESSED_EXTENSIONS,
    schema_version_range,
};

const STATE_FILE_NAME: &str = "registry-state.json";
const CACHE_FILE_NAME: &str = "registry-index.json";

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const INDEX_TIME_LIMIT: Duration = Duration::from_secs(30);
const ARCHIVE_TIME_LIMIT: Duration = Duration::from_secs(5 * 60);

const SERVER_START_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const SERVER_START_CHECKS: usize = 60;
/// An installed extension is there after the second one at the latest.
const MOST_RELOADS: usize = 3;

/// What the app has to remember about silent installs, beside the extensions themselves.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct RegistryState {
    /// Installed by the app. When one is gone from the disk, the user deleted it.
    installed: BTreeSet<Arc<str>>,
    /// Removed by the user, so never installed silently again.
    removed: BTreeSet<Arc<str>>,
    /// The version of each extension that already came out of the folder of the installer.
    bundled_versions: BTreeMap<Arc<str>, Version>,
    failures: BTreeMap<Arc<str>, Failure>,
    index_failure: Option<Failure>,
    last_update_check: Option<u64>,
}

/// Times are seconds since 1970, because a pause has to hold over a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Failure {
    count: u32,
    retry_at: u64,
}

impl Failure {
    fn next(previous: Option<Self>, now: u64) -> Self {
        let count = previous
            .map_or(0, |failure| failure.count)
            .saturating_add(1);
        Self {
            count,
            retry_at: now.saturating_add(pause_after_failures(count).as_secs()),
        }
    }

    /// A pause longer than the longest one means that the clock was set back since.
    fn is_pausing(&self, now: u64) -> bool {
        (1..=LONGEST_PAUSE.as_secs()).contains(&self.retry_at.saturating_sub(now))
    }
}

struct CachedIndex {
    fetched_at: u64,
    index: Arc<RegistryIndex>,
}

#[derive(Serialize, Deserialize)]
struct CachedIndexFile {
    fetched_at: u64,
    /// The text as it arrived, so that a newer app also finds the fields this one ignores.
    index: String,
}

pub(crate) struct FeatherRegistry {
    state: RegistryState,
    cached_index: Option<CachedIndex>,
    loading: Option<Shared<Task<()>>>,
    fetching: Option<Shared<Task<()>>>,
    saving: Task<()>,
    projects: Vec<WeakEntity<Project>>,
    pub(crate) clock: Box<dyn Fn() -> u64>,
}

impl FeatherRegistry {
    pub(crate) fn new() -> Self {
        Self {
            state: RegistryState::default(),
            cached_index: None,
            loading: None,
            fetching: None,
            saving: Task::ready(()),
            projects: Vec::new(),
            clock: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_secs())
            }),
        }
    }

    pub(crate) fn track_project(&mut self, project: WeakEntity<Project>) {
        self.projects.retain(|project| project.is_upgradable());
        self.projects.push(project);
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    /// A time in the future means that the clock was set back since, and counts as old.
    fn is_younger_than(&self, time: u64, maximum_age: Duration) -> bool {
        self.now()
            .checked_sub(time)
            .is_some_and(|age| age < maximum_age.as_secs())
    }

    fn is_pausing(&self, extension_id: &str) -> bool {
        self.state
            .failures
            .get(extension_id)
            .is_some_and(|failure| failure.is_pausing(self.now()))
    }
}

#[derive(Debug)]
enum InstallResult {
    Installed,
    /// Another install of the same extension runs already.
    Busy,
    /// A language server of the installed version starts right now.
    Postponed,
    Offline(anyhow::Error),
    Failed {
        error: anyhow::Error,
        is_first_in_a_row: bool,
    },
}

enum ArchiveSource {
    Release,
    Folder(PathBuf),
}

/// A file whose language no installed extension knows.
#[derive(Debug, Clone)]
pub struct UnknownFile {
    pub name: String,
    pub first_line: Option<String>,
    pub is_in_trusted_project: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanguageSupport {
    Installed,
    /// Nothing was installed, and there is nothing to tell the user: no extension fits, the user
    /// does not want it, an earlier failure still pauses it, or the computer is offline.
    Unavailable,
    Failed {
        name: String,
        is_first_in_a_row: bool,
    },
}

/// A program that the language server of an extension needs and the user has to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredToolchain {
    pub extension_id: Arc<str>,
    pub program: String,
    pub message: String,
}

/// The folder where the installer of the app puts the extensions it brings along.
pub(crate) fn bundled_extensions_dir() -> Option<PathBuf> {
    let program = std::env::current_exe().log_err()?;
    Some(program.parent()?.join("extensions"))
}

fn supported_versions(cx: &App) -> SupportedVersions {
    let schema = schema_version_range();
    SupportedVersions {
        schema: schema.start().0..=schema.end().0,
        wasm_api: wasm_api_version_range(ReleaseChannel::global(cx)),
    }
}

impl ExtensionStore {
    /// Installs what came with the app and what the settings ask for, then keeps the silently
    /// installed extensions up to date for as long as the app runs.
    pub(crate) fn start_registry(&mut self, bundled_dir: Option<PathBuf>, cx: &mut Context<Self>) {
        let initial_index_load = self.initial_index_load.clone();
        let loading = self.load_registry(cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            initial_index_load.await;
            loading.await;
            Self::notice_removed_extensions(&this, cx).await.log_err();
            if let Some(bundled_dir) = bundled_dir {
                Self::install_bundled_extensions(&this, &bundled_dir, cx)
                    .await
                    .log_err();
            }
            Self::install_extensions_from_settings(&this, cx)
                .await
                .log_err();
            loop {
                Self::update_silent_extensions(&this, cx).await.log_err();
                cx.background_executor().timer(HOUR).await;
            }
        }));
    }

    pub fn install_language_support(
        &mut self,
        file: UnknownFile,
        cx: &mut Context<Self>,
    ) -> Task<LanguageSupport> {
        if !file.is_in_trusted_project {
            return Task::ready(LanguageSupport::Unavailable);
        }
        let initial_index_load = self.initial_index_load.clone();
        cx.spawn(async move |this, cx| {
            initial_index_load.await;
            Self::find_and_install(&this, file, cx)
                .await
                .log_err()
                .unwrap_or(LanguageSupport::Unavailable)
        })
    }

    async fn find_and_install(
        this: &WeakEntity<Self>,
        file: UnknownFile,
        cx: &mut AsyncApp,
    ) -> Result<LanguageSupport> {
        let index = this
            .update(cx, |this, cx| this.registry_index(HOUR, cx))?
            .await;
        let Some(index) = index else {
            return Ok(LanguageSupport::Unavailable);
        };
        let supported = cx.update(|cx| supported_versions(cx));
        let Some(entry) = index
            .entry_for_file(&file.name, file.first_line.as_deref(), &supported)
            .cloned()
        else {
            return Ok(LanguageSupport::Unavailable);
        };

        Self::notice_removed_extensions(this, cx).await?;
        let install = this.update(cx, |this, cx| {
            this.may_install_silently(&entry.id, cx).then(|| {
                this.install_entry(
                    entry.clone(),
                    InstallOrigin::Automatic,
                    ArchiveSource::Release,
                    ExtensionOperation::Install,
                    cx,
                )
            })
        })?;
        let Some(install) = install else {
            return Ok(LanguageSupport::Unavailable);
        };
        Ok(match install.await {
            InstallResult::Installed => LanguageSupport::Installed,
            InstallResult::Failed {
                is_first_in_a_row, ..
            } => LanguageSupport::Failed {
                name: entry.name.clone(),
                is_first_in_a_row,
            },
            InstallResult::Busy | InstallResult::Postponed | InstallResult::Offline(_) => {
                LanguageSupport::Unavailable
            }
        })
    }

    /// The program that the silently installed extension of a language needs, if it names one.
    pub fn required_toolchain(
        &self,
        language: &LanguageName,
        cx: &mut Context<Self>,
    ) -> Task<Option<RequiredToolchain>> {
        let Some(language) = self.extension_index.languages.get(language) else {
            return Task::ready(None);
        };
        let extension_id = language.extension.clone();
        let extension_dir = self.installed_dir.join(extension_id.as_ref());
        let fs = self.fs.clone();
        cx.background_spawn(async move {
            let record = read_record(fs.as_ref(), &extension_dir).await.log_err()??;
            let Toolchain { program, message } = record.entry.toolchain?;
            Some(RequiredToolchain {
                extension_id,
                program,
                message,
            })
        })
    }

    /// Installs an extension from the index, confined to its entry.
    pub fn install_latest_extension(&mut self, extension_id: Arc<str>, cx: &mut Context<Self>) {
        self.install_from_index(
            extension_id,
            None,
            InstallOrigin::Automatic,
            ExtensionOperation::Install,
            cx,
        )
        .detach_and_log_err(cx);
    }

    /// Installs an extension that the user chose, which then follows the settings.
    pub fn install_latest_extension_by_hand(
        &mut self,
        extension_id: Arc<str>,
        cx: &mut Context<Self>,
    ) {
        self.install_from_index(
            extension_id,
            None,
            InstallOrigin::User,
            ExtensionOperation::Install,
            cx,
        )
        .detach_and_log_err(cx);
    }

    pub(crate) fn install_from_index(
        &mut self,
        extension_id: Arc<str>,
        version: Option<Arc<str>>,
        origin: InstallOrigin,
        operation: ExtensionOperation,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let index = self.registry_index(DAY, cx);
        cx.spawn(async move |this, cx| {
            let index = index
                .await
                .context("the list of extensions is not available")?;
            let supported = cx.update(|cx| supported_versions(cx));
            let entry = index
                .entry(&extension_id)
                .filter(|entry| entry.is_supported(&supported))
                .cloned()
                .with_context(|| format!("no extension {extension_id} for this app is listed"))?;
            if let Some(version) = version {
                ensure!(
                    entry.version.to_string() == version.as_ref(),
                    "version {version} of {extension_id} is not listed, only {}",
                    entry.version
                );
            }

            let origin = match operation {
                ExtensionOperation::Upgrade => {
                    let (fs, extension_dir) = this.read_with(cx, |this, _| {
                        (
                            this.fs.clone(),
                            this.installed_dir.join(extension_id.as_ref()),
                        )
                    })?;
                    read_record(fs.as_ref(), &extension_dir)
                        .await?
                        .map_or(origin, |record| record.origin)
                }
                ExtensionOperation::Install | ExtensionOperation::Remove => origin,
            };
            if origin == InstallOrigin::Automatic
                && matches!(operation, ExtensionOperation::Install)
            {
                Self::notice_removed_extensions(&this, cx).await?;
                if !this.read_with(cx, |this, cx| this.may_install_silently(&extension_id, cx))? {
                    log::info!("not installing extension {extension_id} silently");
                    return Ok(());
                }
            }

            let install = this.update(cx, |this, cx| {
                this.install_entry(entry, origin, ArchiveSource::Release, operation, cx)
            })?;
            match install.await {
                InstallResult::Installed | InstallResult::Busy => Ok(()),
                InstallResult::Postponed => {
                    bail!("a language server of extension {extension_id} is starting")
                }
                InstallResult::Offline(error) | InstallResult::Failed { error, .. } => Err(error),
            }
        })
    }

    fn may_install_silently(&self, extension_id: &str, cx: &App) -> bool {
        !self.extension_index.extensions.contains_key(extension_id)
            && !self.registry.state.removed.contains(extension_id)
            && !self.registry.is_pausing(extension_id)
            && !SUPPRESSED_EXTENSIONS.contains(extension_id)
            && ExtensionSettings::get_global(cx).should_auto_install(extension_id)
    }

    fn install_entry(
        &mut self,
        entry: Arc<RegistryEntry>,
        origin: InstallOrigin,
        source: ArchiveSource,
        operation: ExtensionOperation,
        cx: &mut Context<Self>,
    ) -> Task<InstallResult> {
        let extension_id = entry.id.clone();
        match self.outstanding_operations.entry(extension_id.clone()) {
            btree_map::Entry::Occupied(_) => return Task::ready(InstallResult::Busy),
            btree_map::Entry::Vacant(vacant) => vacant.insert(operation),
        };
        cx.notify();

        cx.spawn(async move |this, cx| {
            let _finish = cx.on_drop(&this, {
                let extension_id = extension_id.clone();
                move |this, cx| {
                    this.outstanding_operations.remove(extension_id.as_ref());
                    cx.notify();
                }
            });

            log::info!("installing extension {extension_id} {}", entry.version);
            let is_from_installer = matches!(source, ArchiveSource::Folder(_));
            let result = Self::stage_and_swap(&this, &entry, origin, source, operation, cx).await;
            match result {
                Ok(true) => InstallResult::Installed,
                Ok(false) => InstallResult::Postponed,
                Err(InstallError::Offline(error)) => {
                    log::info!("extension {extension_id} waits for the network: {error:#}");
                    InstallResult::Offline(error)
                }
                Err(InstallError::Failed(error)) => {
                    log::error!("failed to install extension {extension_id}: {error:#}");
                    if is_from_installer {
                        // A damaged file of the installer must not pause the download.
                        return InstallResult::Failed {
                            error,
                            is_first_in_a_row: false,
                        };
                    }
                    let failure = this
                        .update(cx, |this, cx| {
                            let previous = this.registry.state.failures.get(&extension_id).copied();
                            let failure = Failure::next(previous, this.registry.now());
                            this.registry.state.failures.insert(extension_id, failure);
                            this.save_registry_state(cx);
                            failure
                        })
                        .ok();
                    InstallResult::Failed {
                        error,
                        is_first_in_a_row: failure.is_some_and(|failure| failure.count == 1),
                    }
                }
            }
        })
    }

    /// Returns whether the extension was swapped in, or had to wait for a language server.
    async fn stage_and_swap(
        this: &WeakEntity<Self>,
        entry: &Arc<RegistryEntry>,
        origin: InstallOrigin,
        source: ArchiveSource,
        operation: ExtensionOperation,
        cx: &mut AsyncApp,
    ) -> Result<bool, InstallError> {
        let extension_id = entry.id.clone();
        let (fs, http_client, staging_dir, installed_dir) = this.read_with(cx, |this, _| {
            (
                this.fs.clone(),
                this.http_client.clone(),
                this.staging_dir.clone(),
                this.installed_dir.clone(),
            )
        })?;
        let executor = cx.background_executor().clone();
        let staged = cx
            .background_spawn({
                let fs = fs.clone();
                let entry = entry.clone();
                let installed_dir = installed_dir.clone();
                async move {
                    let archive = match source {
                        ArchiveSource::Release => {
                            download(
                                http_client,
                                entry.archive.url.clone(),
                                entry.archive.size,
                                ARCHIVE_TIME_LIMIT,
                                executor.clone(),
                            )
                            .await?
                        }
                        ArchiveSource::Folder(folder) => {
                            let path = folder.join(entry.archive_file_name()?);
                            let metadata = fs
                                .metadata(&path)
                                .await?
                                .with_context(|| format!("{path:?} is missing"))?;
                            if metadata.len > entry.archive.size {
                                return Err(anyhow::anyhow!(
                                    "{path:?} has {} bytes, but the index says {}",
                                    metadata.len,
                                    entry.archive.size
                                )
                                .into());
                            }
                            fs.load_bytes(&path).await?
                        }
                    };
                    let record = InstallRecord {
                        origin,
                        entry: RegistryEntry::clone(&entry),
                    };
                    let staged = StagedExtension::new(
                        &fs,
                        &archive,
                        record,
                        &staging_dir,
                        &installed_dir,
                        executor,
                    )
                    .await?;
                    Ok::<_, InstallError>(staged)
                }
            })
            .await?;

        if matches!(operation, ExtensionOperation::Upgrade)
            && !Self::wait_for_language_servers(this, &extension_id, cx).await?
        {
            staged.discard(&fs).await;
            return Ok(false);
        }

        cx.background_spawn(async move { staged.swap_in(&fs, &installed_dir).await })
            .await?;

        let mut reload = this.update(cx, |this, cx| {
            let state = &mut this.registry.state;
            state.failures.remove(&extension_id);
            state.removed.remove(&extension_id);
            if origin == InstallOrigin::User {
                state.installed.remove(&extension_id);
            } else {
                state.installed.insert(extension_id.clone());
            }
            this.save_registry_state(cx);
            this.reload(Some(extension_id.clone()), cx)
        })?;
        // A reload that ran already when the files came in ends every wait for a reload, and does not
        // know the extension yet.
        for _ in 0..MOST_RELOADS {
            reload.await;
            let is_loaded = this.read_with(cx, |this, _| {
                this.extension_manifest_for_id(&extension_id).is_some()
            })?;
            if is_loaded {
                break;
            }
            reload = this.update(cx, |this, cx| this.reload(Some(extension_id.clone()), cx))?;
        }

        this.update(cx, |this, cx| {
            let manifest = this
                .extension_manifest_for_id(&extension_id)
                .cloned()
                .with_context(|| format!("the installed extension {extension_id} did not load"))?;
            if let ExtensionOperation::Install = operation {
                cx.emit(Event::ExtensionInstalled(extension_id.clone()));
                if let Some(events) = ExtensionEvents::try_global(cx) {
                    events.update(cx, |events, cx| {
                        events.emit(extension::Event::ExtensionInstalled(manifest), cx)
                    });
                }
            }
            anyhow::Ok(())
        })??;
        Ok(true)
    }

    /// Waits until no language server of the extension starts any more. Returns `false` when one
    /// takes so long that the update should come another time.
    async fn wait_for_language_servers(
        this: &WeakEntity<Self>,
        extension_id: &str,
        cx: &mut AsyncApp,
    ) -> Result<bool> {
        for _ in 0..SERVER_START_CHECKS {
            if !this.read_with(cx, |this, cx| {
                this.is_language_server_starting(extension_id, cx)
            })? {
                return Ok(true);
            }
            cx.background_executor()
                .timer(SERVER_START_CHECK_INTERVAL)
                .await;
        }
        Ok(false)
    }

    fn is_language_server_starting(&self, extension_id: &str, cx: &App) -> bool {
        let Some(manifest) = self.extension_manifest_for_id(extension_id) else {
            return false;
        };
        self.registry
            .projects
            .iter()
            .filter_map(|project| project.upgrade())
            .any(|project| {
                let lsp_store = project.read(cx).lsp_store();
                let lsp_store = lsp_store.read(cx);
                manifest
                    .language_servers
                    .keys()
                    .any(|name| lsp_store.is_language_server_starting(name))
            })
    }

    async fn update_silent_extensions(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let candidates = this.read_with(cx, |this, cx| {
            let is_due = this
                .registry
                .state
                .last_update_check
                .is_none_or(|time| !this.registry.is_younger_than(time, DAY));
            let settings = ExtensionSettings::get_global(cx);
            is_due.then(|| {
                this.extension_index
                    .extensions
                    .iter()
                    .filter(|(id, extension)| !extension.dev && settings.should_auto_update(id))
                    .map(|(id, _)| (id.clone(), this.installed_dir.join(id.as_ref())))
                    .collect::<Vec<_>>()
            })
        })?;
        let Some(candidates) = candidates else {
            return Ok(());
        };

        let fs = this.read_with(cx, |this, _| this.fs.clone())?;
        let mut records = Vec::new();
        for (extension_id, extension_dir) in candidates {
            let record = read_record(fs.as_ref(), &extension_dir).await.log_err();
            if let Some(Some(record)) = record
                && record.origin != InstallOrigin::User
            {
                records.push((extension_id, record));
            }
        }
        if records.is_empty() {
            return Ok(());
        }

        let index = this
            .update(cx, |this, cx| this.registry_index(DAY, cx))?
            .await;
        let is_index_current = this.read_with(cx, |this, _| {
            this.registry
                .cached_index
                .as_ref()
                .is_some_and(|cached| this.registry.is_younger_than(cached.fetched_at, DAY))
        })?;
        let Some(index) = index.filter(|_| is_index_current) else {
            return Ok(());
        };

        let supported = cx.update(|cx| supported_versions(cx));
        let mut is_complete = true;
        for (extension_id, record) in records {
            // An extension that left the index stays as it is.
            let Some(entry) = index.entry(&extension_id).cloned() else {
                continue;
            };
            let is_pausing =
                this.read_with(cx, |this, _| this.registry.is_pausing(&extension_id))?;
            if is_pausing || !entry.is_supported(&supported) || !entry.replaces(&record.entry) {
                continue;
            }
            if !Self::wait_for_language_servers(this, &extension_id, cx).await? {
                is_complete = false;
                continue;
            }
            let install = this.update(cx, |this, cx| {
                this.install_entry(
                    entry,
                    record.origin,
                    ArchiveSource::Release,
                    ExtensionOperation::Upgrade,
                    cx,
                )
            })?;
            match install.await {
                InstallResult::Installed | InstallResult::Failed { .. } => {}
                InstallResult::Busy | InstallResult::Postponed | InstallResult::Offline(_) => {
                    is_complete = false
                }
            }
        }
        if is_complete {
            this.update(cx, |this, cx| {
                this.registry.state.last_update_check = Some(this.registry.now());
                this.save_registry_state(cx);
            })?;
        }
        Ok(())
    }

    async fn install_bundled_extensions(
        this: &WeakEntity<Self>,
        bundled_dir: &Path,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let (fs, installed_dir) =
            this.read_with(cx, |this, _| (this.fs.clone(), this.installed_dir.clone()))?;
        let index_path = bundled_dir.join(INDEX_FILE_NAME);
        if !fs.is_file(&index_path).await {
            return Ok(());
        }
        let index = RegistryIndex::parse(&fs.load_bytes(&index_path).await?)
            .with_context(|| format!("reading {index_path:?}"))?;
        let supported = cx.update(|cx| supported_versions(cx));

        for entry in index.entries {
            if !entry.preinstalled || !entry.is_supported(&supported) {
                continue;
            }
            let extension_id = entry.id.clone();
            let installed = this.read_with(cx, |this, _| {
                let state = &this.registry.state;
                let is_handled = state.bundled_versions.get(&extension_id) == Some(&entry.version);
                (!is_handled && !state.removed.contains(&extension_id))
                    .then(|| this.extension_index.extensions.contains_key(&extension_id))
            })?;
            let Some(is_installed) = installed else {
                continue;
            };

            let install = if is_installed {
                let record = read_record(fs.as_ref(), &installed_dir.join(extension_id.as_ref()))
                    .await
                    .log_err();
                let is_older = matches!(
                    &record,
                    Some(Some(record))
                        if record.origin != InstallOrigin::User
                            && record.entry.version < entry.version
                );
                let may_update = this.read_with(cx, |_, cx| {
                    ExtensionSettings::get_global(cx).should_auto_update(&extension_id)
                })?;
                if is_older && !may_update {
                    continue;
                }
                is_older.then_some(ExtensionOperation::Upgrade)
            } else {
                // Ignores a pause, because that was about a download.
                let may_install = this.read_with(cx, |_, cx| {
                    !SUPPRESSED_EXTENSIONS.contains(extension_id.as_ref())
                        && ExtensionSettings::get_global(cx).should_auto_install(&extension_id)
                })?;
                if !may_install {
                    continue;
                }
                Some(ExtensionOperation::Install)
            };

            let version = entry.version.clone();
            if let Some(operation) = install {
                let install = this.update(cx, |this, cx| {
                    this.install_entry(
                        entry,
                        InstallOrigin::Bundled,
                        ArchiveSource::Folder(bundled_dir.to_path_buf()),
                        operation,
                        cx,
                    )
                })?;
                if !matches!(install.await, InstallResult::Installed) {
                    continue;
                }
            }
            this.update(cx, |this, cx| {
                this.registry
                    .state
                    .bundled_versions
                    .insert(extension_id, version);
                this.save_registry_state(cx);
            })?;
        }
        Ok(())
    }

    async fn install_extensions_from_settings(
        this: &WeakEntity<Self>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let extension_ids = this.read_with(cx, |this, cx| {
            ExtensionSettings::get_global(cx)
                .auto_install_extensions
                .iter()
                .filter(|(id, is_wanted)| **is_wanted && this.may_install_silently(id, cx))
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>()
        })?;
        for extension_id in extension_ids {
            let install = this.update(cx, |this, cx| {
                this.install_from_index(
                    extension_id,
                    None,
                    InstallOrigin::Automatic,
                    ExtensionOperation::Install,
                    cx,
                )
            })?;
            install.await.log_err();
        }
        Ok(())
    }

    /// Remembers extensions whose folder the user deleted, which is the only way to remove one
    /// while the extension window is turned off.
    async fn notice_removed_extensions(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (fs, missing) = this.read_with(cx, |this, _| {
            let missing = this
                .registry
                .state
                .installed
                .iter()
                .filter(|id| {
                    !this.extension_index.extensions.contains_key(*id)
                        && !this.outstanding_operations.contains_key(*id)
                })
                .map(|id| {
                    (
                        id.clone(),
                        this.installed_dir.join(id.as_ref()),
                        staging_folder(&this.staging_dir, id),
                    )
                })
                .collect::<Vec<_>>();
            (this.fs.clone(), missing)
        })?;
        for (extension_id, extension_dir, staging_folder) in missing {
            if fs.metadata(&extension_dir).await?.is_some() {
                continue;
            }
            // A crash in the middle of an update leaves the folder missing as well, and so does an
            // update that could neither be finished nor undone.
            match put_back_previous(fs.as_ref(), &staging_folder, &extension_dir).await {
                Ok(true) => {
                    log::info!("extension {extension_id} is back from an unfinished update");
                    continue;
                }
                Ok(false) => {}
                Err(error) => log::error!("failed to bring {extension_id} back: {error:#}"),
            }
            let was_interrupted = fs.metadata(&staging_folder).await?.is_some();
            this.update(cx, |this, cx| {
                this.registry.state.installed.remove(&extension_id);
                if !was_interrupted {
                    log::info!("extension {extension_id} was removed by hand");
                    this.registry.state.removed.insert(extension_id);
                }
                this.save_registry_state(cx);
            })?;
        }
        Ok(())
    }

    pub(crate) async fn remember_removal(
        this: &WeakEntity<Self>,
        extension_id: &Arc<str>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        this.update(cx, |this, cx| this.load_registry(cx))?.await;
        this.update(cx, |this, cx| {
            this.registry.state.installed.remove(extension_id);
            this.registry.state.removed.insert(extension_id.clone());
            this.save_registry_state(cx);
        })
    }

    /// The index, loaded again when the cached one is older than `maximum_age`. Falls back to
    /// the cached one, whatever its age, when loading fails.
    fn registry_index(
        &mut self,
        maximum_age: Duration,
        cx: &mut Context<Self>,
    ) -> Task<Option<Arc<RegistryIndex>>> {
        let loading = self.load_registry(cx);
        cx.spawn(async move |this, cx| {
            loading.await;
            let fetching = this
                .update(cx, |this, cx| this.fetch_index_if_older(maximum_age, cx))
                .ok()?;
            if let Some(fetching) = fetching {
                fetching.await;
            }
            this.read_with(cx, |this, _| {
                this.registry
                    .cached_index
                    .as_ref()
                    .map(|cached| cached.index.clone())
            })
            .ok()?
        })
    }

    fn fetch_index_if_older(
        &mut self,
        maximum_age: Duration,
        cx: &mut Context<Self>,
    ) -> Option<Shared<Task<()>>> {
        if let Some(fetching) = &self.registry.fetching {
            return Some(fetching.clone());
        }
        let is_current = self.registry.cached_index.as_ref().is_some_and(|cached| {
            self.registry
                .is_younger_than(cached.fetched_at, maximum_age)
        });
        let is_pausing = self
            .registry
            .state
            .index_failure
            .is_some_and(|failure| failure.is_pausing(self.registry.now()));
        if is_current || is_pausing {
            return None;
        }

        let http_client = self.http_client.clone();
        let executor = cx.background_executor().clone();
        let fetch = cx.background_spawn(async move {
            let bytes = download(
                http_client,
                index_url(),
                MAXIMUM_INDEX_SIZE,
                INDEX_TIME_LIMIT,
                executor,
            )
            .await?;
            let text = String::from_utf8(bytes).context("the extension index is not text")?;
            let index = RegistryIndex::parse(text.as_bytes())?;
            Ok::<_, InstallError>((text, index))
        });
        let fetching = cx
            .spawn(async move |this, cx| {
                let result = fetch.await;
                this.update(cx, |this, cx| {
                    this.registry.fetching = None;
                    this.index_fetched(result, cx);
                })
                .ok();
            })
            .shared();
        self.registry.fetching = Some(fetching.clone());
        Some(fetching)
    }

    /// Without an index the app cannot know whether a file has an extension at all, so a failure
    /// here only goes to the log.
    fn index_fetched(
        &mut self,
        result: Result<(String, RegistryIndex), InstallError>,
        cx: &mut Context<Self>,
    ) {
        let now = self.registry.now();
        match result {
            Ok((text, index)) => {
                self.registry.cached_index = Some(CachedIndex {
                    fetched_at: now,
                    index: Arc::new(index),
                });
                let file = CachedIndexFile {
                    fetched_at: now,
                    index: text,
                };
                self.save_registry_file(CACHE_FILE_NAME, &file, cx);
                if self.registry.state.index_failure.take().is_some() {
                    self.save_registry_state(cx);
                }
            }
            Err(InstallError::Offline(error)) => {
                log::info!("the extension index is out of reach: {error:#}");
            }
            Err(InstallError::Failed(error)) => {
                log::error!("failed to load the extension index: {error:#}");
                let previous = self.registry.state.index_failure;
                self.registry.state.index_failure = Some(Failure::next(previous, now));
                self.save_registry_state(cx);
            }
        }
    }

    fn registry_file(&self, name: &str) -> PathBuf {
        self.index_path.with_file_name(name)
    }

    fn load_registry(&mut self, cx: &mut Context<Self>) -> Shared<Task<()>> {
        if let Some(loading) = &self.registry.loading {
            return loading.clone();
        }
        let fs = self.fs.clone();
        let state_path = self.registry_file(STATE_FILE_NAME);
        let cache_path = self.registry_file(CACHE_FILE_NAME);
        let files = cx.background_spawn(async move {
            let state = load_json::<RegistryState>(fs.as_ref(), &state_path).await;
            let cached_index = load_json::<CachedIndexFile>(fs.as_ref(), &cache_path)
                .await
                .and_then(|file| {
                    let index = RegistryIndex::parse(file.index.as_bytes()).log_err()?;
                    Some(CachedIndex {
                        fetched_at: file.fetched_at,
                        index: Arc::new(index),
                    })
                });
            (state.unwrap_or_default(), cached_index)
        });
        let loading = cx
            .spawn(async move |this, cx| {
                let (state, cached_index) = files.await;
                this.update(cx, |this, _| {
                    this.registry.state = state;
                    this.registry.cached_index = cached_index;
                })
                .ok();
            })
            .shared();
        self.registry.loading = Some(loading.clone());
        loading
    }

    fn save_registry_state(&mut self, cx: &mut Context<Self>) {
        let state = std::mem::take(&mut self.registry.state);
        self.save_registry_file(STATE_FILE_NAME, &state, cx);
        self.registry.state = state;
    }

    /// Writes one file after the other, so that an older state never replaces a newer one.
    fn save_registry_file(
        &mut self,
        name: &str,
        contents: &impl Serialize,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = serde_json::to_string_pretty(contents).log_err() else {
            return;
        };
        let fs = self.fs.clone();
        let path = self.registry_file(name);
        let previous = std::mem::replace(&mut self.registry.saving, Task::ready(()));
        self.registry.saving = cx.background_spawn(async move {
            previous.await;
            if let Some(folder) = path.parent() {
                fs.create_dir(folder).await.log_err();
            }
            fs.atomic_write(path.clone(), text)
                .await
                .with_context(|| format!("writing {path:?}"))
                .log_err();
        });
    }
}

async fn load_json<T: DeserializeOwned>(fs: &dyn fs::Fs, path: &Path) -> Option<T> {
    let contents = async {
        if fs.metadata(path).await?.is_none() {
            return Ok(None);
        }
        let text = fs.load(path).await?;
        let contents = serde_json::from_str(&text).with_context(|| format!("reading {path:?}"))?;
        anyhow::Ok(Some(contents))
    };
    contents.await.log_err().flatten()
}

/// Lets the store know the projects whose language servers an update must not disturb.
pub(crate) fn track_project(project: &Entity<Project>, cx: &mut App) {
    if let Some(store) = ExtensionStore::try_global(cx) {
        let project = project.downgrade();
        store.update(cx, |store, _| store.registry.track_project(project));
    }
}
