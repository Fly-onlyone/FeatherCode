//! The one zip file that all computers share: `manifest.json`, and for each category its
//! `settings.json` and the files that are synced as a whole.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

use anyhow::{Context as _, Result, ensure};
use async_trait::async_trait;
use async_zip::{
    Compression, ZipEntryBuilder,
    base::{read::mem::ZipFileReader, write::ZipFileWriter},
};
use fs::{Fs, RemoveOptions, RenameOptions};
use futures::AsyncReadExt as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::setting_categories::{Category, classify};

/// Raised for every change that an older version would read wrongly or lose when it writes
/// the archive again, a new category or a new kind of file included.
pub(crate) const ARCHIVE_FORMAT: u64 = 1;

pub(crate) const MAX_ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;
/// The limit for one file, unpacked.
pub(crate) const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// The limit for all files together, unpacked.
pub(crate) const MAX_CONTENT_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_FILES: usize = 2000;

const MANIFEST_FILE: &str = "manifest.json";
const SETTINGS_FILE: &str = "settings.json";

/// A setting, or a file that is synced as a whole.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ItemValue {
    Setting(Value),
    File(String),
}

impl ItemValue {
    /// The order of keys carries no meaning, and it changes when a settings file is edited in
    /// place, so it must not make two equal settings differ.
    pub fn setting(mut value: Value) -> Self {
        value.sort_all_objects();
        Self::Setting(value)
    }

    pub fn hash(&self) -> String {
        match self {
            Self::Setting(value) => format!("{:x}", Sha256::digest(value.to_string())),
            Self::File(text) => format!("{:x}", Sha256::digest(text)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CategoryContent {
    /// By JSON pointer or file name, see `setting_categories::classify`.
    pub items: BTreeMap<String, ItemValue>,
    /// The patterns that the computer which wrote this knows. An item of another pattern that
    /// is not in `items` was not removed: the version that wrote this has no such setting.
    pub covers: BTreeSet<String>,
    /// Items that a computer has but did not store, because they can hold a secret. They
    /// were not removed either.
    pub kept_back: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ArchiveCategory {
    /// Milliseconds since 1970.
    pub changed_at: u64,
    pub device: String,
    pub sha256: String,
    pub content: CategoryContent,
}

impl ArchiveCategory {
    pub fn new(changed_at: u64, device: String, content: CategoryContent) -> Result<Self> {
        let sha256 = hash_files(&content_to_files(&content)?);
        Ok(Self {
            changed_at,
            device,
            sha256,
            content,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Archive {
    pub categories: BTreeMap<Category, ArchiveCategory>,
}

#[derive(Debug)]
pub(crate) enum ArchiveError {
    /// Half written, changed by something else, or not our archive at all.
    Damaged(anyhow::Error),
    NewerFormat,
}

impl From<anyhow::Error> for ArchiveError {
    fn from(error: anyhow::Error) -> Self {
        Self::Damaged(error)
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u64,
    categories: BTreeMap<String, ManifestCategory>,
}

#[derive(Serialize, Deserialize)]
struct ManifestCategory {
    changed_at: u64,
    device: String,
    sha256: String,
}

/// Read before everything else, because the rest can look different in a newer format.
#[derive(Deserialize)]
struct ManifestFormat {
    format: u64,
}

#[derive(Serialize, Deserialize)]
struct SettingsEntry {
    covers: BTreeSet<String>,
    kept_back: BTreeSet<String>,
    settings: BTreeMap<String, Value>,
}

impl Archive {
    pub async fn from_bytes(bytes: Vec<u8>) -> Result<Self, ArchiveError> {
        if bytes.len() as u64 > MAX_ARCHIVE_BYTES {
            return Err(anyhow::anyhow!("the archive is larger than any valid archive").into());
        }
        if declares_zip64(&bytes) {
            // The zip library allocates memory for the declared number of entries, which a
            // zip64 archive can set to any 64-bit number.
            return Err(anyhow::anyhow!("the archive uses zip64").into());
        }
        let reader = ZipFileReader::new(bytes)
            .await
            .context("the file is not a complete zip archive")?;

        let mut names = BTreeMap::new();
        for (index, entry) in reader.file().entries().iter().enumerate() {
            let name = entry
                .filename()
                .as_str()
                .context("the archive has a file name that is not valid text")?;
            if names.insert(name.to_string(), index).is_some() {
                return Err(anyhow::anyhow!("the archive has two files {name:?}").into());
            }
        }

        let manifest_index = names
            .remove(MANIFEST_FILE)
            .context("the archive has no manifest")?;
        let manifest_text = read_entry(&reader, manifest_index, MAX_FILE_BYTES).await?;
        let ManifestFormat { format } =
            serde_json::from_str(&manifest_text).context("the manifest cannot be read")?;
        if format > ARCHIVE_FORMAT {
            return Err(ArchiveError::NewerFormat);
        }
        let manifest: Manifest =
            serde_json::from_str(&manifest_text).context("the manifest cannot be read")?;

        if names.len() > MAX_FILES {
            return Err(anyhow::anyhow!("the archive has too many files").into());
        }
        let mut files = BTreeMap::<Category, BTreeMap<String, String>>::new();
        let mut remaining_bytes = MAX_CONTENT_BYTES;
        for (path, index) in names {
            let (category, name) = path
                .split_once('/')
                .and_then(|(category, name)| Some((Category::from_name(category)?, name)))
                .filter(|(category, _)| manifest.categories.contains_key(category.name()))
                .filter(|(category, name)| {
                    *name == SETTINGS_FILE
                        || (!name.starts_with('/')
                            && classify(name).is_some_and(|(_, expected)| expected == *category))
                })
                .with_context(|| format!("the archive has an unexpected file {path:?}"))?;
            let text = read_entry(&reader, index, MAX_FILE_BYTES.min(remaining_bytes)).await?;
            remaining_bytes = remaining_bytes.saturating_sub(text.len() as u64);
            files
                .entry(category)
                .or_default()
                .insert(name.to_string(), text);
        }

        let mut categories = BTreeMap::new();
        for (name, entry) in manifest.categories {
            let category = Category::from_name(&name)
                .with_context(|| format!("the archive has an unknown category {name:?}"))?;
            let mut files = files.remove(&category).unwrap_or_default();
            if hash_files(&files) != entry.sha256 {
                return Err(
                    anyhow::anyhow!("the files of {name:?} do not match the manifest").into(),
                );
            }
            let settings = files
                .remove(SETTINGS_FILE)
                .with_context(|| format!("the archive has no settings for {name:?}"))?;
            let settings: SettingsEntry = serde_json::from_str(&settings)
                .with_context(|| format!("the settings of {name:?} cannot be read"))?;
            let items = settings
                .settings
                .into_iter()
                .filter(|(pointer, _)| pointer.starts_with('/'))
                .map(|(pointer, value)| (pointer, ItemValue::setting(value)))
                .chain(
                    files
                        .into_iter()
                        .map(|(name, text)| (name, ItemValue::File(text))),
                )
                .collect();
            categories.insert(
                category,
                ArchiveCategory {
                    changed_at: entry.changed_at,
                    device: entry.device,
                    sha256: entry.sha256,
                    content: CategoryContent {
                        items,
                        covers: settings.covers,
                        kept_back: settings.kept_back,
                    },
                },
            );
        }
        Ok(Self { categories })
    }

    /// Fails rather than writing an archive that no computer would read again.
    pub async fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut entries = Vec::new();
        let mut manifest = Manifest {
            format: ARCHIVE_FORMAT,
            categories: BTreeMap::new(),
        };
        for (category, stored) in &self.categories {
            manifest.categories.insert(
                category.name().to_string(),
                ManifestCategory {
                    changed_at: stored.changed_at,
                    device: stored.device.clone(),
                    sha256: stored.sha256.clone(),
                },
            );
            for (name, text) in content_to_files(&stored.content)? {
                entries.push((format!("{}/{name}", category.name()), text));
            }
        }
        ensure!(entries.len() <= MAX_FILES, "there are too many files");
        let mut total_bytes = 0;
        for (name, text) in &entries {
            let length = text.len() as u64;
            ensure!(length <= MAX_FILE_BYTES, "{name} is too large");
            total_bytes += length;
        }
        ensure!(total_bytes <= MAX_CONTENT_BYTES, "the files are too large");

        let mut writer = ZipFileWriter::new(Vec::<u8>::new());
        let manifest = serde_json::to_string_pretty(&manifest)?;
        for (name, text) in std::iter::once((MANIFEST_FILE.to_string(), manifest)).chain(entries) {
            let entry = ZipEntryBuilder::new(name.into(), Compression::Deflate);
            writer.write_entry_whole(entry, text.as_bytes()).await?;
        }
        let bytes = writer.close().await?;
        ensure!(
            bytes.len() as u64 <= MAX_ARCHIVE_BYTES,
            "the archive is too large"
        );
        Ok(bytes)
    }
}

async fn read_entry(reader: &ZipFileReader, index: usize, limit: u64) -> Result<String> {
    let expected_checksum = reader
        .file()
        .entries()
        .get(index)
        .context("the archive entry is missing")?
        .crc32();
    // The size in the archive's directory can be wrong, so the bytes that come out are counted.
    let mut entry = reader.reader_without_entry(index).await?.take(limit + 1);
    let mut bytes = Vec::new();
    entry
        .read_to_end(&mut bytes)
        .await
        .context("a file in the archive cannot be unpacked")?;
    ensure!(
        bytes.len() as u64 <= limit,
        "a file in the archive is too large"
    );
    ensure!(
        entry.get_mut().compute_hash() == expected_checksum,
        "a file in the archive is damaged"
    );
    String::from_utf8(bytes).context("a file in the archive is not text")
}

fn declares_zip64(bytes: &[u8]) -> bool {
    const END_OF_DIRECTORY: &[u8] = b"PK\x05\x06";
    const ZIP64_LOCATOR: &[u8] = b"PK\x06\x07";
    const ZIP64_LOCATOR_LENGTH: usize = 20;
    bytes
        .windows(END_OF_DIRECTORY.len())
        .rposition(|window| window == END_OF_DIRECTORY)
        .and_then(|end| end.checked_sub(ZIP64_LOCATOR_LENGTH))
        .and_then(|start| bytes.get(start..))
        .is_some_and(|locator| locator.starts_with(ZIP64_LOCATOR))
}

fn content_to_files(content: &CategoryContent) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let mut settings = BTreeMap::new();
    for (key, value) in &content.items {
        match value {
            ItemValue::Setting(value) => {
                settings.insert(key.clone(), value.clone());
            }
            ItemValue::File(text) => {
                files.insert(key.clone(), text.clone());
            }
        }
    }
    let settings = SettingsEntry {
        covers: content.covers.clone(),
        kept_back: content.kept_back.clone(),
        settings,
    };
    files.insert(
        SETTINGS_FILE.to_string(),
        serde_json::to_string_pretty(&settings)?,
    );
    Ok(files)
}

fn hash_files(files: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    for (name, text) in files {
        for part in [name, text] {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
    }
    format!("{:x}", hasher.finalize())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArchiveLocation {
    FolderMissing,
    /// The folder is there, the archive is not.
    Missing,
    NotAFile,
    Present {
        length: u64,
    },
}

/// The few operations on the archive file. It lies in a folder that other programs work in,
/// so each of them can fail or never return.
#[async_trait]
pub(crate) trait ArchiveStorage: Send + Sync {
    async fn locate(&self, path: &Path) -> Result<ArchiveLocation>;
    async fn read(&self, path: &Path) -> Result<Vec<u8>>;
    async fn write_temporary(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    /// Puts the temporary file in the place of the archive in one step.
    async fn replace(&self, temporary: &Path, path: &Path) -> Result<()>;
    async fn remove_temporary(&self, path: &Path) -> Result<()>;
}

pub(crate) struct FileArchiveStorage(pub Arc<dyn Fs>);

#[async_trait]
impl ArchiveStorage for FileArchiveStorage {
    async fn locate(&self, path: &Path) -> Result<ArchiveLocation> {
        if let Some(metadata) = self.0.metadata(path).await? {
            return Ok(if metadata.is_dir {
                ArchiveLocation::NotAFile
            } else {
                ArchiveLocation::Present {
                    length: metadata.len,
                }
            });
        }
        let folder = path.parent().context("the archive has no folder")?;
        Ok(if self.0.is_dir(folder).await {
            ArchiveLocation::Missing
        } else {
            ArchiveLocation::FolderMissing
        })
    }

    async fn read(&self, path: &Path) -> Result<Vec<u8>> {
        self.0.load_bytes(path).await
    }

    async fn write_temporary(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        // `Fs::write` would create a folder that has just disappeared.
        let content = std::pin::pin!(bytes);
        self.0.create_file_with(path, content).await
    }

    async fn replace(&self, temporary: &Path, path: &Path) -> Result<()> {
        self.0
            .rename(
                temporary,
                path,
                RenameOptions {
                    overwrite: true,
                    ..Default::default()
                },
            )
            .await
    }

    async fn remove_temporary(&self, path: &Path) -> Result<()> {
        self.0
            .remove_file(
                path,
                RemoveOptions {
                    recursive: false,
                    ignore_if_not_exists: true,
                },
            )
            .await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) async fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = ZipFileWriter::new(Vec::<u8>::new());
        for (name, text) in files {
            let entry = ZipEntryBuilder::new((*name).into(), Compression::Deflate);
            writer
                .write_entry_whole(entry, text.as_bytes())
                .await
                .expect("zip entry");
        }
        writer.close().await.expect("zip file")
    }

    /// An archive that is right except for the given files.
    async fn archive_with(files: &[(&str, &str)]) -> Vec<u8> {
        let settings = json!({ "covers": [], "kept_back": [], "settings": {} }).to_string();
        let mut names = BTreeMap::from([(SETTINGS_FILE.to_string(), settings.clone())]);
        for (path, text) in files {
            if let Some(name) = path.strip_prefix("ui/") {
                names.insert(name.to_string(), text.to_string());
            }
        }
        let manifest = json!({
            "format": ARCHIVE_FORMAT,
            "categories": {
                "ui": { "changed_at": 1, "device": "Test", "sha256": hash_files(&names) },
            },
        })
        .to_string();
        let mut entries = vec![
            (MANIFEST_FILE, manifest.as_str()),
            ("ui/settings.json", settings.as_str()),
        ];
        entries.extend(files);
        zip_of(&entries).await
    }

    fn example() -> Archive {
        let content = CategoryContent {
            items: BTreeMap::from([
                (
                    "/languages/C~1C++/tab_size".to_string(),
                    ItemValue::setting(json!(4)),
                ),
                (
                    "snippets/rust.json".to_string(),
                    ItemValue::File("// comment\n{}".into()),
                ),
            ]),
            covers: BTreeSet::from(["/tab_size".to_string()]),
            kept_back: BTreeSet::from(["/formatter".to_string()]),
        };
        let category = ArchiveCategory::new(5, "Desk".into(), content).expect("category");
        Archive {
            categories: BTreeMap::from([(Category::CodeEditing, category)]),
        }
    }

    #[gpui::test]
    async fn test_archive_round_trip() {
        let archive = example();
        let bytes = archive.to_bytes().await.expect("bytes");
        assert_eq!(Archive::from_bytes(bytes).await.expect("archive"), archive);
    }

    #[gpui::test]
    async fn test_every_cut_and_every_changed_byte_is_noticed() {
        let archive = example();
        let bytes = archive.to_bytes().await.expect("bytes");
        for length in 0..bytes.len() {
            let result = Archive::from_bytes(bytes[..length].to_vec()).await;
            assert!(matches!(result, Err(ArchiveError::Damaged(_))), "{length}");
        }
        for index in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[index] ^= 0xff;
            // Some bytes, such as the dates, mean nothing here.
            if let Ok(read) = Archive::from_bytes(changed).await {
                assert_eq!(read, archive, "byte {index}");
            }
        }
    }

    #[gpui::test]
    async fn test_unexpected_files_are_refused() {
        assert!(Archive::from_bytes(archive_with(&[]).await).await.is_ok());
        let theme = archive_with(&[("ui/themes/mine.json", "{}")]).await;
        assert!(Archive::from_bytes(theme).await.is_ok());

        for path in [
            "../evil.json",
            "/evil.json",
            "C:/evil.json",
            r"C:\evil.json",
            "evil.json",
            "ui",
            "ui/",
            "ui/../evil.json",
            "ui/themes/../../evil.json",
            r"ui/themes/..\evil.json",
            "ui/themes/evil.exe",
            "ui/themes/folder/evil.json",
            "ui/themes/nul.json",
            "ui//ui_font_size",
            "ui/keymap.json",
            "keymap/keymap.json",
            "other/settings.json",
        ] {
            let result = Archive::from_bytes(archive_with(&[(path, "{}")]).await).await;
            assert!(
                matches!(result, Err(ArchiveError::Damaged(_))),
                "{path} was accepted"
            );
        }
    }

    #[gpui::test]
    async fn test_large_files_are_refused() {
        // A few kilobytes that unpack to more than the limit.
        let large = " ".repeat(MAX_FILE_BYTES as usize + 1);
        let bytes = archive_with(&[("ui/themes/large.json", &large)]).await;
        assert!(bytes.len() < 100_000);
        let result = Archive::from_bytes(bytes).await;
        assert!(matches!(result, Err(ArchiveError::Damaged(_))));

        let mut archive = example();
        for category in archive.categories.values_mut() {
            category
                .content
                .items
                .insert("snippets/large.json".into(), ItemValue::File(large.clone()));
        }
        assert!(archive.to_bytes().await.is_err());
    }

    #[gpui::test]
    async fn test_newer_format_is_recognized_whatever_else_is_inside() {
        let manifest = json!({ "format": ARCHIVE_FORMAT + 1, "categories": 3 }).to_string();
        let bytes = zip_of(&[(MANIFEST_FILE, &manifest), ("new/thing", "")]).await;
        let result = Archive::from_bytes(bytes).await;
        assert!(matches!(result, Err(ArchiveError::NewerFormat)));
    }

    #[test]
    fn test_order_of_keys_does_not_change_the_hash() {
        let left = ItemValue::setting(json!({ "a": { "x": 1, "y": 2 }, "b": 3 }));
        let right = ItemValue::setting(json!({ "b": 3, "a": { "y": 2, "x": 1 } }));
        assert_eq!(left.hash(), right.hash());
    }
}
