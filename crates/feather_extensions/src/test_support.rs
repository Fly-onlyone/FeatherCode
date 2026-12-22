//! Builds archives and index entries for the tests of every crate that installs extensions.

use async_compression::futures::bufread::GzipEncoder;
use async_tar::{Builder, EntryType, Header};
use futures::AsyncReadExt as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::RELEASE_ASSETS_URL;

/// An entry with the fields every test needs: files that end in `.<id>`, and no capabilities.
pub fn entry_json(id: &str, version: &str, archive: &[u8]) -> Value {
    json!({
        "id": id,
        "name": id,
        "version": version,
        "schema_version": 1,
        "wasm_api_version": "0.7.0",
        "archive": {
            "url": archive_url(id, version),
            "sha256": format!("{:x}", Sha256::digest(archive)),
            "size": archive.len().max(1),
        },
        "languages": [{ "name": id, "path_suffixes": [id], "first_line_pattern": null }],
        "capabilities": [],
        "preinstalled": false,
        "toolchain": null,
    })
}

pub fn archive_url(id: &str, version: &str) -> String {
    format!("{RELEASE_ASSETS_URL}{id}-{version}.tar.gz")
}

pub fn index_json(entries: impl IntoIterator<Item = Value>) -> String {
    json!({
        "format": 1,
        "source_commit": "0000000000000000000000000000000000000000",
        "extensions": entries.into_iter().collect::<Vec<_>>(),
    })
    .to_string()
}

/// An archive with a manifest and one language whose files end in `.<id>`.
pub async fn extension_archive(id: &str, version: &str) -> Vec<u8> {
    let manifest = format!(
        "id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nschema_version = 1\n\n\
         [language_servers.{id}-server]\nlanguages = [\"{id}\"]\n"
    );
    let language = format!("name = \"{id}\"\npath_suffixes = [\"{id}\"]\n");
    archive_with_files(&[
        ("extension.toml", manifest.as_bytes()),
        (&format!("languages/{id}/config.toml"), language.as_bytes()),
    ])
    .await
}

pub async fn archive_with_files(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = Builder::new(Vec::new());
    for (path, contents) in files {
        let mut header = Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(contents.len() as u64);
        builder
            .append_data(&mut header, path, *contents)
            .await
            .expect("append a file");
    }
    finish(builder).await
}

/// Writes the path into the header as it is, because the builder refuses the paths that the
/// reader has to refuse as well.
pub async fn archive_with_raw_path(path: &str, contents: &[u8]) -> Vec<u8> {
    let mut header = Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(contents.len() as u64);
    header
        .as_mut_bytes()
        .get_mut(..path.len())
        .expect("a short path")
        .copy_from_slice(path.as_bytes());
    header.set_cksum();
    let mut builder = Builder::new(Vec::new());
    builder
        .append(&header, contents)
        .await
        .expect("append a file");
    finish(builder).await
}

pub async fn archive_with_link(path: &str, target: &str, entry_type: EntryType) -> Vec<u8> {
    let mut header = Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_mode(0o644);
    header.set_size(0);
    header.set_path(path).expect("a valid path");
    header.set_link_name(target).expect("a valid target");
    header.set_cksum();
    let mut builder = Builder::new(Vec::new());
    builder
        .append(&header, [].as_slice())
        .await
        .expect("append a link");
    finish(builder).await
}

async fn finish(builder: Builder<Vec<u8>>) -> Vec<u8> {
    let bytes = builder.into_inner().await.expect("finish the archive");
    let mut compressed = Vec::new();
    GzipEncoder::new(bytes.as_slice())
        .read_to_end(&mut compressed)
        .await
        .expect("compress the archive");
    compressed
}
