use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use async_compression::futures::bufread::GzipDecoder;
use futures::{AsyncReadExt as _, StreamExt as _};
use sha2::{Digest as _, Sha256};

use crate::ArchiveReference;

const MAXIMUM_UNPACKED_SIZE: u64 = 256 * 1024 * 1024;
const MAXIMUM_FILE_COUNT: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveFile {
    /// Relative, and made of plain names only.
    pub path: PathBuf,
    pub contents: Vec<u8>,
}

pub fn verify_archive(bytes: &[u8], expected: &ArchiveReference) -> Result<()> {
    ensure!(
        bytes.len() as u64 == expected.size,
        "the archive has {} bytes, but the index says {}",
        bytes.len(),
        expected.size
    );
    let sha256 = format!("{:x}", Sha256::digest(bytes));
    ensure!(
        sha256.eq_ignore_ascii_case(&expected.sha256),
        "the archive has the SHA-256 {sha256}, but the index says {}",
        expected.sha256
    );
    Ok(())
}

/// Reads a `.tar.gz` into memory. Nothing reaches the disk before the whole archive passed, so
/// one entry that points outside, or that is a link, refuses all of it.
pub async fn read_archive(bytes: &[u8]) -> Result<Vec<ArchiveFile>> {
    let unpacked = GzipDecoder::new(bytes).take(MAXIMUM_UNPACKED_SIZE + 1);
    let mut entries = async_tar::Archive::new(unpacked)
        .entries()
        .context("the archive is not readable")?;

    let mut files = Vec::new();
    let mut unpacked_size = 0;
    while let Some(entry) = entries.next().await {
        let mut entry = entry.context("the archive is not readable")?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_global_extensions() {
            continue;
        }
        let path = plain_relative_path(
            &entry
                .path()
                .context("the archive has an unreadable file name")?,
        )?;
        if entry_type.is_dir() {
            continue;
        }
        ensure!(
            entry_type.is_file(),
            "the archive contains {path:?}, which is a link or a special file"
        );
        ensure!(
            !path.as_os_str().is_empty(),
            "the archive contains a file without a name"
        );
        ensure!(
            files.len() < MAXIMUM_FILE_COUNT,
            "the archive contains more than {MAXIMUM_FILE_COUNT} files"
        );

        let mut contents = Vec::new();
        entry
            .read_to_end(&mut contents)
            .await
            .with_context(|| format!("the archive is damaged at {path:?}"))?;
        unpacked_size += contents.len() as u64;
        ensure!(
            unpacked_size <= MAXIMUM_UNPACKED_SIZE,
            "the archive unpacks to more than {MAXIMUM_UNPACKED_SIZE} bytes"
        );
        files.push(ArchiveFile { path, contents });
    }
    ensure!(!files.is_empty(), "the archive is empty");
    Ok(files)
}

fn plain_relative_path(path: &Path) -> Result<PathBuf> {
    let text = path
        .to_str()
        .with_context(|| format!("the archive contains the unreadable name {path:?}"))?;
    // On Windows a colon names a drive or a hidden stream of another file.
    ensure!(
        !text.contains([':', '\0']),
        "the archive contains the name {path:?}, which is not allowed"
    );
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => plain.push(name),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("the archive contains {path:?}, which leaves the target folder")
            }
        }
    }
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{archive_with_files, archive_with_link, archive_with_raw_path};
    use futures::executor::block_on;

    fn reference(bytes: &[u8]) -> ArchiveReference {
        ArchiveReference {
            url: String::new(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
            size: bytes.len() as u64,
        }
    }

    #[test]
    fn verifies_size_and_hash() {
        let expected = reference(b"archive");
        assert!(verify_archive(b"archive", &expected).is_ok());

        let uppercase = ArchiveReference {
            sha256: expected.sha256.to_uppercase(),
            ..expected.clone()
        };
        assert!(verify_archive(b"archive", &uppercase).is_ok());

        let wrong_hash = verify_archive(b"arch1ve", &expected).unwrap_err();
        assert!(wrong_hash.to_string().contains("SHA-256"), "{wrong_hash}");
        let wrong_size = verify_archive(b"archive and more", &expected).unwrap_err();
        assert!(wrong_size.to_string().contains("bytes"), "{wrong_size}");
    }

    #[test]
    fn reads_files_in_folders() {
        let bytes = block_on(archive_with_files(&[
            ("./extension.toml", b"id".as_slice()),
            ("languages/java/config.toml", b"name".as_slice()),
        ]));
        let files = block_on(read_archive(&bytes)).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|file| (file.path.as_path(), file.contents.as_slice()))
                .collect::<Vec<_>>(),
            [
                (Path::new("extension.toml"), b"id".as_slice()),
                (Path::new("languages/java/config.toml"), b"name".as_slice()),
            ]
        );
    }

    #[test]
    fn refuses_paths_that_leave_the_folder() {
        for path in [
            "../evil.toml",
            "languages/../../evil.toml",
            "/evil.toml",
            "C:/evil.toml",
            "extension.toml:stream",
        ] {
            let bytes = block_on(archive_with_raw_path(path, b"evil"));
            assert!(
                block_on(read_archive(&bytes)).is_err(),
                "{path} must be refused"
            );
        }
    }

    #[test]
    fn refuses_links() {
        for entry_type in [async_tar::EntryType::Symlink, async_tar::EntryType::Link] {
            let bytes = block_on(archive_with_link("grammars", "/outside", entry_type));
            let error = block_on(read_archive(&bytes)).unwrap_err();
            assert!(error.to_string().contains("link"), "{error}");
        }
    }

    #[test]
    fn refuses_damaged_and_empty_archives() {
        assert!(block_on(read_archive(b"not an archive")).is_err());
        assert!(block_on(read_archive(&block_on(archive_with_files(&[])))).is_err());

        let bytes = block_on(archive_with_files(&[(
            "extension.toml",
            [7; 4096].as_slice(),
        )]));
        let half = bytes.get(..bytes.len() / 2).unwrap();
        assert!(block_on(read_archive(half)).is_err());
    }
}
