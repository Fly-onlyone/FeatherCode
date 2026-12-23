use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use chrono::Local;
use http::header::{AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION, SET_COOKIE};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::client::Response;
use crate::encoding::encode_data;
use crate::paths::create_file;

pub const LOG_FILE: &str = "http-requests-log.http";
pub const COOKIES_FILE: &str = "http-client.cookies";

const MAXIMUM_ENTRIES: usize = 50;
const MASK: &str = "***";
const MINIMUM_SECRET: usize = 4;
/// Shorter cookie values are settings more often than sessions, and masking them would blank the
/// same word everywhere in a stored response.
const MINIMUM_COOKIE_SECRET: usize = 8;
const CHUNK_LENGTH: usize = 64 * 1024;

/// Where the requests, the responses and the cookies of a project are kept, as in JetBrains IDEs.
pub fn history_folder(project_root: &Path) -> PathBuf {
    project_root.join(".idea").join("httpRequests")
}

/// Finds secrets in text, also in the forms they take in a URL, a form, JSON and a header.
#[derive(Clone, Debug, Default)]
pub(crate) struct Mask {
    needles: Vec<Vec<u8>>,
}

impl Mask {
    pub fn new<'a>(secrets: impl IntoIterator<Item = &'a str>) -> Self {
        let mut needles: Vec<Vec<u8>> = Vec::new();
        for secret in secrets {
            if secret.chars().count() < MINIMUM_SECRET {
                continue;
            }
            let encoded = encode_data(secret);
            let json = serde_json::Value::from(secret).to_string();
            let json = json
                .strip_prefix('"')
                .and_then(|json| json.strip_suffix('"'))
                .unwrap_or_default();
            for form in [
                secret,
                &encoded,
                &encoded.replace("%20", "+"),
                json,
                &BASE64_STANDARD.encode(secret),
            ] {
                if form.len() >= MINIMUM_SECRET {
                    needles.push(form.as_bytes().to_vec());
                }
            }
        }
        // The longest first, so that no part of a secret is left behind a shorter one.
        needles.sort_by(|left, right| right.len().cmp(&left.len()).then(left.cmp(right)));
        needles.dedup();
        Self { needles }
    }

    pub fn contains(&self, text: &str) -> bool {
        self.needles
            .iter()
            .any(|needle| find(text.as_bytes(), needle))
    }

    pub fn text(&self, text: &str) -> String {
        let mut masked = Vec::with_capacity(text.len());
        self.apply(text.as_bytes(), true, &mut masked);
        String::from_utf8_lossy(&masked).into_owned()
    }

    /// Copies the input without the secrets, and returns how much of it is done. The end of an
    /// input that goes on is left, because a secret may start there.
    fn apply(&self, input: &[u8], is_end: bool, output: &mut Vec<u8>) -> usize {
        let mut can_start = [false; 256];
        for first in self.needles.iter().filter_map(|needle| needle.first()) {
            can_start[usize::from(*first)] = true;
        }
        let longest = self.needles.first().map_or(0, Vec::len);
        let limit = if is_end {
            input.len()
        } else {
            input.len().saturating_sub(longest)
        };
        let mut index = 0;
        while index < limit {
            let byte = input[index];
            let found = if can_start[usize::from(byte)] {
                self.needles
                    .iter()
                    .find(|needle| input[index..].starts_with(needle))
            } else {
                None
            };
            match found {
                Some(needle) => {
                    output.extend_from_slice(MASK.as_bytes());
                    index += needle.len();
                }
                None => {
                    output.push(byte);
                    index += 1;
                }
            }
        }
        index.min(input.len())
    }
}

fn find(text: &[u8], needle: &[u8]) -> bool {
    text.windows(needle.len()).any(|window| window == needle)
}

/// Writes a request and its response to the history. Returns the file of the response.
pub(crate) async fn record(
    folder: &Path,
    request: &str,
    response: Option<&Response>,
    secrets: Vec<String>,
) -> io::Result<Option<PathBuf>> {
    let sent_credentials = response
        .iter()
        .flat_map(|response| &response.exchanges)
        .flat_map(|exchange| &exchange.request_headers)
        .filter(|(name, _)| *name == AUTHORIZATION || *name == PROXY_AUTHORIZATION)
        .filter_map(|(_, value)| value.to_str().ok())
        .map(|value| value.split_once(' ').map_or(value, |(_, value)| value));
    let cookies = response
        .iter()
        .flat_map(|response| &response.exchanges)
        .flat_map(|exchange| {
            let sent = exchange
                .request_headers
                .iter()
                .filter(|(name, _)| *name == COOKIE)
                .filter_map(|(_, value)| value.to_str().ok())
                .flat_map(|value| value.split(';'));
            let received = exchange
                .headers
                .get_all(SET_COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .filter_map(|value| value.split(';').next());
            sent.chain(received)
        })
        .filter_map(|pair| pair.split_once('='))
        .map(|(_, value)| value.trim().trim_matches('"'))
        .filter(|value| value.len() >= MINIMUM_COOKIE_SECRET);
    let mask = Mask::new(
        secrets
            .iter()
            .map(String::as_str)
            .chain(sent_credentials)
            .chain(cookies),
    );

    create_folder(folder).await?;
    let mut saved = None;
    let mut entry = mask.text(request.trim_end());
    entry.push('\n');
    if let Some(response) = response
        && !response.body.is_empty()
    {
        let path = save_response(folder, response, &mask).await?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        entry.push_str(&format!("\n<> {name}\n"));
        saved = Some(path);
    }
    add_entry(folder, &entry).await?;
    Ok(saved)
}

/// Makes the folder of the history. A new `.idea` folder gets the `.gitignore` that a JetBrains
/// IDE writes, which keeps the history and the cookies out of the repository. A file that is there
/// stays as it is.
pub(crate) async fn create_folder(folder: &Path) -> io::Result<()> {
    tokio::fs::create_dir_all(folder).await?;
    let Some(idea_folder) = folder.parent().filter(|parent| parent.ends_with(".idea")) else {
        return Ok(());
    };
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(idea_folder.join(".gitignore"))
        .await;
    match file {
        Ok(mut file) => {
            file.write_all(feather_idea::NEW_FOLDER_GITIGNORE.as_bytes())
                .await?;
            file.flush().await
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

async fn save_response(folder: &Path, response: &Response, mask: &Mask) -> io::Result<PathBuf> {
    let mime_type = response.mime_type().unwrap_or_default();
    let name = format!(
        "{}.{}.{}",
        Local::now().format("%Y-%m-%dT%H%M%S"),
        response.status.as_u16(),
        file_extension(&mime_type)
    );
    let (path, mut file) = create_file(&folder.join(name), false).await?;
    if is_binary(&mime_type) {
        response.body.write_to(&mut file).await?;
        return Ok(path);
    }
    match (response.body.in_memory(), response.body.file()) {
        (Some(bytes), _) => {
            let mut masked = Vec::with_capacity(bytes.len());
            mask.apply(bytes, true, &mut masked);
            file.write_all(&masked).await?;
        }
        (None, Some(source)) => {
            let mut source = tokio::fs::File::open(source).await?;
            let mut pending = Vec::new();
            let mut chunk = vec![0; CHUNK_LENGTH];
            loop {
                let count = source.read(&mut chunk).await?;
                pending.extend_from_slice(&chunk[..count]);
                let mut masked = Vec::with_capacity(pending.len());
                let done = mask.apply(&pending, count == 0, &mut masked);
                pending.drain(..done);
                file.write_all(&masked).await?;
                if count == 0 {
                    break;
                }
            }
        }
        (None, None) => {}
    }
    file.flush().await?;
    Ok(path)
}

fn is_binary(mime_type: &str) -> bool {
    if mime_type.ends_with("+xml") || mime_type.ends_with("+json") {
        return false;
    }
    matches!(
        mime_type.split('/').next(),
        Some("image" | "audio" | "video" | "font")
    ) || matches!(
        mime_type,
        "application/octet-stream"
            | "application/pdf"
            | "application/zip"
            | "application/gzip"
            | "application/wasm"
    )
}

pub(crate) fn file_extension(mime_type: &str) -> &'static str {
    match mime_type {
        "application/json" => "json",
        "application/xml" | "text/xml" => "xml",
        "text/html" | "application/xhtml+xml" => "html",
        "text/css" => "css",
        "text/csv" => "csv",
        "text/javascript" | "application/javascript" => "js",
        "text/markdown" => "md",
        "application/yaml" | "text/yaml" | "application/x-yaml" => "yaml",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/gzip" => "gz",
        "application/octet-stream" => "bin",
        "image/png" => "png",
        "image/jpeg" => "jpeg",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        "image/webp" => "webp",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        _ if mime_type.ends_with("+json") => "json",
        _ if mime_type.ends_with("+xml") => "xml",
        _ => "txt",
    }
}

/// Puts an entry at the top of the log and removes what is too old, with its response files.
async fn add_entry(folder: &Path, entry: &str) -> io::Result<()> {
    let path = folder.join(LOG_FILE);
    let old = match tokio::fs::read(&path).await {
        Ok(content) => String::from_utf8_lossy(&content).into_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut entries = vec![entry.trim_end().to_string()];
    entries.extend(split_entries(&old));
    let dropped = entries.split_off(entries.len().min(MAXIMUM_ENTRIES));

    let mut text = String::new();
    for entry in &entries {
        text.push_str(entry);
        text.push_str("\n\n###\n\n");
    }
    tokio::fs::write(&path, text).await?;

    let kept: HashSet<&str> = entries
        .iter()
        .flat_map(|entry| response_files(entry))
        .collect();
    for name in dropped.iter().flat_map(|entry| response_files(entry)) {
        if kept.contains(name) || !is_response_file(name) {
            continue;
        }
        match tokio::fs::remove_file(folder.join(name)).await {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => log::warn!("can't remove the old response {name}: {error}"),
        }
    }
    Ok(())
}

fn split_entries(text: &str) -> Vec<String> {
    let mut entries = vec![String::new()];
    for line in text.lines() {
        if line.starts_with("###") {
            entries.push(String::new());
        } else if let Some(entry) = entries.last_mut() {
            entry.push_str(line);
            entry.push('\n');
        }
    }
    entries
        .into_iter()
        .map(|entry| entry.trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect()
}

fn response_files(entry: &str) -> impl Iterator<Item = &str> {
    entry
        .lines()
        .filter_map(|line| line.strip_prefix("<> "))
        .map(str::trim)
}

/// Whether the name has the form this module gives, `2021-03-21T151414.200.txt`. Nothing else in
/// the folder is ever removed.
fn is_response_file(name: &str) -> bool {
    let pattern = "0000-00-00T000000.000";
    name.len() > pattern.len()
        && !name.contains(['/', '\\'])
        // A second response in the same second has a number behind the status.
        && name.get(pattern.len()..).is_some_and(|rest| rest.starts_with(['.', '-']))
        && pattern
            .chars()
            .zip(name.chars())
            .all(|(expected, found)| match expected {
                '0' => found.is_ascii_digit(),
                _ => found == expected,
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_every_form_of_a_secret() {
        let mask = Mask::new(["p&ss \"word\"", "abc"]);
        let text = "a=p&ss \"word\" b=p%26ss+%22word%22 c=p%26ss%20%22word%22 \
                    d=p&ss \\\"word\\\" e=cCZzcyAid29yZCI= f=abc";
        assert_eq!(mask.text(text), "a=*** b=*** c=*** d=*** e=*** f=abc");
        assert!(mask.contains("xx p%26ss+%22word%22"));
        assert_eq!(Mask::default().text("näher"), "näher");
    }

    #[test]
    fn a_secret_between_two_chunks_is_found() {
        let mask = Mask::new(["secret"]);
        let mut output = Vec::new();
        let done = mask.apply(b"1234 sec", false, &mut output);
        let mut rest = b"1234 sec"[done..].to_vec();
        rest.extend_from_slice(b"ret 5");
        mask.apply(&rest, true, &mut output);
        assert_eq!(output, b"1234 *** 5");
    }

    #[tokio::test]
    async fn a_new_idea_folder_keeps_the_history_out_of_git() {
        let project = tempfile::tempdir().unwrap();
        let folder = history_folder(project.path());
        create_folder(&folder).await.unwrap();
        let ignore = project.path().join(".idea").join(".gitignore");
        assert!(
            std::fs::read_to_string(&ignore)
                .unwrap()
                .contains("/httpRequests/")
        );

        std::fs::write(&ignore, "mine\n").unwrap();
        create_folder(&folder).await.unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "mine\n");
    }

    #[tokio::test]
    async fn keeps_fifty_entries_and_removes_the_files_of_the_others() {
        let folder = tempfile::tempdir().unwrap();
        for index in 0..52 {
            let name = format!("2026-01-01T0000{index:02}.200.txt");
            std::fs::write(folder.path().join(&name), "x").unwrap();
            add_entry(
                folder.path(),
                &format!("GET http://localhost/{index}\n\n<> {name}\n"),
            )
            .await
            .unwrap();
        }
        std::fs::write(folder.path().join("mine.txt"), "x").unwrap();
        let log = std::fs::read_to_string(folder.path().join(LOG_FILE)).unwrap();
        assert!(
            log.starts_with("GET http://localhost/51\n\n<> 2026-01-01T000051.200.txt\n\n###\n\n")
        );
        assert_eq!(split_entries(&log).len(), 50);
        for (name, exists) in [
            ("2026-01-01T000001.200.txt", false),
            ("2026-01-01T000002.200.txt", true),
            ("mine.txt", true),
        ] {
            assert_eq!(folder.path().join(name).exists(), exists, "{name}");
        }
    }
}
