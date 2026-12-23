//! Keeps the machine code that an extension was compiled to. Without it, every start compiles all
//! installed extensions again, which takes most of the memory and the time of a start.

use anyhow::{Context as _, Result};
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    io::{self, Write as _},
    path::{Path, PathBuf},
};
use util::ResultExt as _;
use wasmtime::{Engine, component::Component};

const FILE_ENDING: &str = ".compiled";

/// Takes the machine code from `folder`, or compiles the extension and leaves the code there. The
/// folder belongs to this extension alone, and no extension can write to it.
pub(crate) fn load_component(
    engine: &Engine,
    wasm_bytes: &[u8],
    folder: Option<&Path>,
) -> Result<Component> {
    let Some(folder) = folder else {
        return compile(engine, wasm_bytes);
    };
    let key = key(engine, wasm_bytes);
    if let Some(component) = read(engine, folder, &key).log_err().flatten() {
        return Ok(component);
    }
    let component = compile(engine, wasm_bytes)?;
    keep(&component, folder, &key).log_err();
    Ok(component)
}

fn compile(engine: &Engine, wasm_bytes: &[u8]) -> Result<Component> {
    Component::from_binary(engine, wasm_bytes).map_err(anyhow::Error::from)
}

fn digest(bytes: &[u8]) -> String {
    let mut digest = format!("{:x}", Sha256::digest(bytes));
    // The path has to stay short enough for Windows.
    digest.truncate(32);
    digest
}

/// Changes with the extension, and with everything that the engine says its machine code depends on:
/// its version, its settings and the processor.
fn key(engine: &Engine, wasm_bytes: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    engine.precompile_compatibility_hash().hash(&mut hasher);
    format!("{:016x}-{}", hasher.finish(), digest(wasm_bytes))
}

fn read(engine: &Engine, folder: &Path, key: &str) -> Result<Option<Component>> {
    let Some((path, expected_digest)) = files(folder)?.into_iter().find_map(|path| {
        let name = path.file_name()?.to_str()?;
        let digest = name
            .strip_suffix(FILE_ENDING)?
            .strip_prefix(key)?
            .strip_prefix('-')?
            .to_string();
        Some((path, digest))
    }) else {
        return Ok(None);
    };
    let content = fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    if digest(&content) != expected_digest {
        log::warn!(
            "{} is damaged, the extension is compiled again",
            path.display()
        );
        remove(&path)?;
        return Ok(None);
    }
    // SAFETY: the file must be what this engine wrote and must not change while it is mapped. The
    // name holds the key of the engine and the digest of the content, which was just compared, and
    // `keep` never writes to an existing file.
    let component = unsafe { Component::deserialize_file(engine, &path) }
        .map_err(anyhow::Error::from)
        .with_context(|| format!("failed to load {}", path.display()))?;
    remove_others(folder, &path);
    Ok(Some(component))
}

fn keep(component: &Component, folder: &Path, key: &str) -> Result<()> {
    let content = component.serialize().map_err(anyhow::Error::from)?;
    fs::create_dir_all(folder).with_context(|| format!("failed to create {}", folder.display()))?;
    let path = folder.join(format!("{key}-{}{FILE_ENDING}", digest(&content)));
    let mut file = tempfile::NamedTempFile::new_in(folder)
        .with_context(|| format!("failed to write to {}", folder.display()))?;
    file.write_all(&content)
        .with_context(|| format!("failed to write to {}", folder.display()))?;
    file.persist(&path)
        .with_context(|| format!("failed to write {}", path.display()))?;
    remove_others(folder, &path);
    Ok(())
}

fn files(folder: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to list {}", folder.display()));
        }
    };
    entries
        .map(|entry| Ok(entry?.path()))
        .collect::<io::Result<Vec<_>>>()
        .with_context(|| format!("failed to list {}", folder.display()))
}

fn remove(path: &Path) -> Result<()> {
    fs::remove_file(path).with_context(|| format!("failed to delete {}", path.display()))
}

/// The code of an earlier version. It cannot be deleted while another Feather still runs it; the
/// next start tries again.
fn remove_others(folder: &Path, current: &Path) {
    for path in files(folder).log_err().unwrap_or_default() {
        if path != current
            && let Err(error) = remove(&path)
        {
            log::debug!("{error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A component with nothing in it: the magic number and the version of the format.
    const EMPTY: &[u8] = b"\0asm\x0d\x00\x01\x00";
    /// The same with a section that has only a name.
    const NAMED: &[u8] = b"\0asm\x0d\x00\x01\x00\x00\x02\x01n";

    fn engine() -> Engine {
        let mut config = wasmtime::Config::new();
        config.wasm_component_model(true);
        Engine::new(&config).unwrap()
    }

    #[test]
    fn test_the_code_is_kept_and_read_again() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().join("html");
        let engine = engine();
        let key = key(&engine, EMPTY);
        assert!(read(&engine, &folder, &key).unwrap().is_none());

        load_component(&engine, EMPTY, Some(&folder)).unwrap();
        assert_eq!(files(&folder).unwrap().len(), 1);
        assert!(read(&engine, &folder, &key).unwrap().is_some());
        // Another process with the same engine finds it as well.
        assert!(read(&self::engine(), &folder, &key).unwrap().is_some());
    }

    #[test]
    fn test_a_new_version_replaces_the_code() {
        let folder = tempfile::tempdir().unwrap();
        let engine = engine();
        load_component(&engine, EMPTY, Some(folder.path())).unwrap();
        let old_files = files(folder.path()).unwrap();

        load_component(&engine, NAMED, Some(folder.path())).unwrap();
        let new_files = files(folder.path()).unwrap();
        assert_eq!(new_files.len(), 1);
        assert_ne!(new_files, old_files);
    }

    #[test]
    fn test_damaged_code_is_not_run() {
        let folder = tempfile::tempdir().unwrap();
        let engine = engine();
        let component = compile(&engine, EMPTY).unwrap();
        let key = key(&engine, EMPTY);
        keep(&component, folder.path(), &key).unwrap();
        let path = files(folder.path()).unwrap().remove(0);
        let mut content = fs::read(&path).unwrap();
        *content.last_mut().unwrap() ^= 1;
        fs::write(&path, content).unwrap();

        assert!(read(&engine, folder.path(), &key).unwrap().is_none());
        assert!(files(folder.path()).unwrap().is_empty());
        load_component(&engine, EMPTY, Some(folder.path())).unwrap();
        assert!(read(&engine, folder.path(), &key).unwrap().is_some());
    }

    #[test]
    fn test_without_a_folder_nothing_is_written() {
        load_component(&engine(), EMPTY, None).unwrap();
    }
}
