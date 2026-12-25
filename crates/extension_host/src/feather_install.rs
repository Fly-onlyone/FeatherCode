//! Brings one extension of Feather's index onto the disk: download, check, unpack, swap in.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, ensure};
use extension::ExtensionManifest;
use feather_extensions::{RegistryEntry, read_archive, verify_archive};
use fs::{Fs, RemoveOptions, RenameOptions};
use futures::{AsyncReadExt as _, FutureExt as _, select_biased};
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, Url, http::header};
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

use crate::wasm_host::feather_confinement::EntryGrant;

pub(crate) const RECORD_FILE_NAME: &str = "feather-install.json";

const MAXIMUM_REDIRECTS: usize = 5;
const RENAME_ATTEMPTS: u64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallOrigin {
    /// Installed because a file or a setting needed it.
    Automatic,
    /// Came with the installer of the app.
    Bundled,
    /// Chosen by the user. Only these follow the `granted_extension_capabilities` setting.
    User,
}

/// Lies in the folder of an installed extension, so that the two cannot be separated: whoever
/// loads the extension, here or on a remote machine, also finds what it may do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub origin: InstallOrigin,
    pub entry: RegistryEntry,
}

pub(crate) async fn read_record(
    fs: &dyn Fs,
    extension_dir: &Path,
) -> Result<Option<InstallRecord>> {
    let path = extension_dir.join(RECORD_FILE_NAME);
    if fs.metadata(&path).await?.is_none() {
        return Ok(None);
    }
    let text = fs.load(&path).await?;
    let record = serde_json::from_str(&text).with_context(|| format!("reading {path:?}"))?;
    Ok(Some(record))
}

/// What an installed extension is confined to, or `None` when it follows the settings. One
/// whose record cannot be read may do nothing.
pub(crate) async fn entry_grant(fs: &dyn Fs, extension_dir: &Path) -> Option<EntryGrant> {
    match read_record(fs, extension_dir).await {
        Ok(None) => None,
        Ok(Some(record)) => (record.origin != InstallOrigin::User).then(|| EntryGrant {
            capabilities: record.entry.capabilities,
            toolchain_program: record.entry.toolchain.map(|toolchain| toolchain.program),
        }),
        Err(error) => {
            log::error!("the extension in {extension_dir:?} gets no capabilities: {error:#}");
            Some(EntryGrant::default())
        }
    }
}

#[derive(Debug)]
pub(crate) enum InstallError {
    /// The network did not answer, which says nothing about the extension.
    Offline(anyhow::Error),
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for InstallError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

/// Reads a file over HTTPS. Follows redirects itself, because a release asset is one, and the
/// client would also follow one to an address without encryption.
pub(crate) async fn download(
    http_client: Arc<dyn HttpClient>,
    url: String,
    maximum_size: u64,
    time_limit: Duration,
    executor: BackgroundExecutor,
) -> Result<Vec<u8>, InstallError> {
    let mut timer = executor.timer(time_limit).fuse();
    let mut download = Box::pin(download_without_time_limit(
        http_client,
        url.clone(),
        maximum_size,
    ))
    .fuse();
    select_biased! {
        result = download => result,
        _ = timer => Err(InstallError::Offline(anyhow!(
            "{url} did not arrive within {time_limit:?}"
        ))),
    }
}

async fn download_without_time_limit(
    http_client: Arc<dyn HttpClient>,
    url: String,
    maximum_size: u64,
) -> Result<Vec<u8>, InstallError> {
    let mut url = Url::parse(&url).with_context(|| format!("{url:?} is not an address"))?;
    for _ in 0..=MAXIMUM_REDIRECTS {
        if url.scheme() != "https" {
            return Err(anyhow!("refusing to load {url} without encryption").into());
        }
        let mut response = http_client
            .get(url.as_str(), AsyncBody::empty(), false)
            .await
            .map_err(|error| InstallError::Offline(error.context(format!("loading {url}"))))?;

        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|location| location.to_str().ok())
                .with_context(|| format!("{url} redirects to an unknown place"))?;
            url = url
                .join(location)
                .with_context(|| format!("{url} redirects to {location:?}"))?;
            continue;
        }
        if !status.is_success() {
            return Err(anyhow!("{url} answered {status}").into());
        }

        let mut contents = Vec::new();
        response
            .body_mut()
            .take(maximum_size.saturating_add(1))
            .read_to_end(&mut contents)
            .await
            .map_err(|error| {
                InstallError::Offline(anyhow!(error).context(format!("loading {url}")))
            })?;
        if contents.len() as u64 > maximum_size {
            return Err(anyhow!("{url} is larger than {maximum_size} bytes").into());
        }
        return Ok(contents);
    }
    Err(anyhow!("{url} is redirected more than {MAXIMUM_REDIRECTS} times").into())
}

/// An extension that passed every check and waits next to the installed ones.
pub(crate) struct StagedExtension {
    record: InstallRecord,
    folder: PathBuf,
    executor: BackgroundExecutor,
}

/// The folder for one extension on its way in. While an update swaps, it holds the old version.
pub(crate) fn staging_folder(staging_dir: &Path, extension_id: &str) -> PathBuf {
    staging_dir.join(extension_id)
}

fn previous_version(staging_folder: &Path) -> PathBuf {
    staging_folder.join("previous")
}

async fn holds_only_copy(
    fs: &dyn Fs,
    staging_folder: &Path,
    installed_extension: &Path,
) -> Result<bool> {
    Ok(fs
        .metadata(&previous_version(staging_folder))
        .await?
        .is_some()
        && fs.metadata(installed_extension).await?.is_none())
}

/// Brings back the version that an update has moved away, when the update ended without
/// putting anything in its place. Returns whether there was one.
pub(crate) async fn put_back_previous(
    fs: &dyn Fs,
    staging_folder: &Path,
    installed_extension: &Path,
) -> Result<bool> {
    if !holds_only_copy(fs, staging_folder, installed_extension).await? {
        return Ok(false);
    }
    let options = RenameOptions {
        create_parents: true,
        ..RenameOptions::default()
    };
    fs.rename(
        &previous_version(staging_folder),
        installed_extension,
        options,
    )
    .await?;
    remove_staging_folder(fs, staging_folder).await.log_err();
    Ok(true)
}

async fn remove_staging_folder(fs: &dyn Fs, staging_folder: &Path) -> Result<()> {
    fs.remove_dir(
        staging_folder,
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: true,
        },
    )
    .await
}

impl StagedExtension {
    pub(crate) async fn new(
        fs: &Arc<dyn Fs>,
        archive: &[u8],
        record: InstallRecord,
        staging_dir: &Path,
        installed_dir: &Path,
        executor: BackgroundExecutor,
    ) -> Result<Self> {
        verify_archive(archive, &record.entry.archive)?;
        let files = read_archive(archive).await?;

        let staged = Self {
            folder: staging_folder(staging_dir, &record.entry.id),
            record,
            executor,
        };
        fs.create_dir(staging_dir).await?;
        put_back_previous(
            fs.as_ref(),
            &staged.folder,
            &staged.installed_extension(installed_dir),
        )
        .await?;
        remove_staging_folder(fs.as_ref(), &staged.folder).await?;
        let written = async {
            for file in files {
                fs.write(&staged.unpacked_dir().join(file.path), &file.contents)
                    .await?;
            }
            fs.write(
                &staged.unpacked_dir().join(RECORD_FILE_NAME),
                serde_json::to_string_pretty(&staged.record)?.as_bytes(),
            )
            .await?;
            staged.check_manifest(fs).await
        }
        .await;
        if let Err(error) = written {
            staged.discard(fs).await;
            return Err(error);
        }
        Ok(staged)
    }

    fn unpacked_dir(&self) -> PathBuf {
        self.folder.join("new").join(self.record.entry.id.as_ref())
    }

    fn installed_extension(&self, installed_dir: &Path) -> PathBuf {
        installed_dir.join(self.record.entry.id.as_ref())
    }

    /// The app files an extension under the id in its manifest, so another id than the one in
    /// the index would put it in the place, and under the capabilities, of another extension.
    async fn check_manifest(&self, fs: &Arc<dyn Fs>) -> Result<()> {
        let manifest = ExtensionManifest::load(fs.clone(), &self.unpacked_dir()).await?;
        let entry = &self.record.entry;
        ensure!(
            manifest.id == entry.id && manifest.version.as_ref() == entry.version.to_string(),
            "the archive contains {} {}, but the index says {} {}",
            manifest.id,
            manifest.version,
            entry.id,
            entry.version
        );
        Ok(())
    }

    /// Replaces what is installed, and puts it back when that fails half way. When that fails too,
    /// the old version stays in the staging folder for `put_back_previous`.
    pub(crate) async fn swap_in(self, fs: &Arc<dyn Fs>, installed_dir: &Path) -> Result<()> {
        let result = self.swap_in_without_cleanup(fs, installed_dir).await;
        let holds_only_copy = holds_only_copy(
            fs.as_ref(),
            &self.folder,
            &self.installed_extension(installed_dir),
        )
        .await;
        match holds_only_copy {
            Ok(false) => self.discard(fs).await,
            Ok(true) => log::error!("the only copy of an extension is in {:?}", self.folder),
            Err(error) => log::error!("{:?} is kept: {error:#}", self.folder),
        }
        result
    }

    async fn swap_in_without_cleanup(&self, fs: &Arc<dyn Fs>, installed_dir: &Path) -> Result<()> {
        let target = self.installed_extension(installed_dir);
        let previous = previous_version(&self.folder);
        let has_previous = match fs.metadata(&target).await? {
            Some(metadata) => {
                ensure!(
                    !metadata.is_symlink,
                    "{target:?} is an extension in development"
                );
                self.rename(fs, &target, &previous).await?;
                true
            }
            None => false,
        };
        if let Err(error) = self.rename(fs, &self.unpacked_dir(), &target).await {
            if has_previous {
                self.rename(fs, &previous, &target).await.log_err();
            }
            return Err(error);
        }
        Ok(())
    }

    /// Windows refuses to rename a folder while a virus scanner still reads a new file in it.
    async fn rename(&self, fs: &Arc<dyn Fs>, source: &Path, target: &Path) -> Result<()> {
        let options = RenameOptions {
            create_parents: true,
            ..RenameOptions::default()
        };
        let mut attempt = 1;
        loop {
            match fs.rename(source, target, options).await {
                Ok(()) => return Ok(()),
                Err(error) if attempt == RENAME_ATTEMPTS => {
                    return Err(error.context(format!("moving {source:?} to {target:?}")));
                }
                Err(_) => {
                    self.executor
                        .timer(Duration::from_millis(100 * attempt))
                        .await;
                    attempt += 1;
                }
            }
        }
    }

    pub(crate) async fn discard(&self, fs: &Arc<dyn Fs>) {
        remove_staging_folder(fs.as_ref(), &self.folder)
            .await
            .log_err();
    }
}
