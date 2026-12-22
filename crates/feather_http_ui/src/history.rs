//! The earlier responses of a request, from the log of the project.

use feather_http::{HttpRequest, LOG_FILE, history_folder, parse};
use std::path::{Path, PathBuf};

const MOST_SHOWN: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EarlierResponse {
    pub path: PathBuf,
    /// The time and the status, for a menu.
    pub label: String,
}

/// The responses that were kept for the same method and address, without `current` itself. It
/// reads a file.
pub fn earlier_responses(root: &Path, current: &Path) -> Vec<EarlierResponse> {
    let folder = history_folder(root);
    let Ok(log) = std::fs::read_to_string(folder.join(LOG_FILE)) else {
        return Vec::new();
    };
    find_earlier(&log, current)
        .into_iter()
        .map(|name| EarlierResponse {
            label: describe(&name),
            path: folder.join(name),
        })
        .filter(|response| response.path.is_file())
        .take(MOST_SHOWN)
        .collect()
}

fn find_earlier(log: &str, current: &Path) -> Vec<String> {
    let current = current.file_name().unwrap_or_default().to_string_lossy();
    let parsed = parse(log);
    let has_response = |request: &HttpRequest| {
        request
            .references
            .iter()
            .any(|reference| reference.as_str() == current)
    };
    let Some(position) = parsed.requests.iter().position(has_response) else {
        return Vec::new();
    };
    let own = &parsed.requests[position];
    // The newest is first in the log.
    parsed.requests[position + 1..]
        .iter()
        .filter(|request| {
            request.method_name() == own.method_name()
                && without_query(request.target.as_str()) == without_query(own.target.as_str())
        })
        .flat_map(|request| &request.references)
        .map(|reference| reference.as_str().to_string())
        // The log can be edited by hand. Only files of its folder count.
        .filter(|name| !name.contains(['/', '\\', ':']))
        .collect()
}

fn without_query(address: &str) -> &str {
    address.split(['?', '#']).next().unwrap_or(address)
}

/// `2021-03-21T151414.200.txt` as `2021-03-21 15:14:14, status 200`.
fn describe(name: &str) -> String {
    let described = || {
        let (date, rest) = name.split_once('T')?;
        let mut parts = rest.split('.');
        let time = parts.next()?;
        let status = parts.next()?.split('-').next()?;
        let (hours, minutes, seconds) = (time.get(..2)?, time.get(2..4)?, time.get(4..6)?);
        Some(format!(
            "{date} {hours}:{minutes}:{seconds}, status {status}"
        ))
    };
    described().unwrap_or_else(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_request_is_found_in_the_log() {
        let log = "GET http://localhost/a?x=2\nHost: localhost\n\n<> 2026-01-03T101112.200.json\n\n###\n\n\
                   POST http://localhost/a\n\n<> 2026-01-02T101112.201.json\n\n###\n\n\
                   GET http://localhost/a?x=1\n\n<> 2026-01-01T101112.404.txt\n\n###\n\n\
                   GET http://localhost/a\n\n<> ../../secret.txt\n\n###\n\n";
        assert_eq!(
            find_earlier(log, Path::new("/x/2026-01-03T101112.200.json")),
            ["2026-01-01T101112.404.txt"]
        );
        assert!(find_earlier(log, Path::new("/x/other.json")).is_empty());
        assert_eq!(
            describe("2026-01-01T101112.404.txt"),
            "2026-01-01 10:11:12, status 404"
        );
        assert_eq!(describe("mine"), "mine");
    }
}
