use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    str::FromStr,
};

use anyhow::{Context as _, Result, bail, ensure};
use futures::{AsyncReadExt as _, AsyncWriteExt as _};
use http_client::{AsyncBody, HttpClient, Response, Url, http::header};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{AvailableRelease, InstallerChecksum};

/// No installer comes near this size. The limit keeps a wrong answer from filling the disk.
pub const MAX_INSTALLER_BYTES: u64 = 1024 * 1024 * 1024;

const MAX_CHECKSUM_FILE_BYTES: u64 = 64 * 1024;
const MAX_REDIRECTS: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

impl FromStr for Sha256Digest {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        ensure!(
            text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{text:?} is not a SHA-256 digest"
        );
        let mut digest = [0; 32];
        for (index, byte) in digest.iter_mut().enumerate() {
            let digits = text
                .get(index * 2..index * 2 + 2)
                .context("the digest is too short")?;
            *byte = u8::from_str_radix(digits, 16)?;
        }
        Ok(Self(digest))
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

/// Downloads the installer of `release` to `target_path` and checks it against the SHA-256
/// digest that the release names. Returns that digest.
///
/// `on_progress` gets the downloaded part of the whole, when the server tells the size.
pub async fn download_installer(
    client: &dyn HttpClient,
    release: &AvailableRelease,
    target_path: &Path,
    on_progress: impl FnMut(Option<f32>),
) -> Result<Sha256Digest> {
    let digest = match &release.checksum {
        InstallerChecksum::Digest(digest) => *digest,
        InstallerChecksum::File(url) => {
            fetch_checksum_file(client, url, &release.installer_name).await?
        }
    };
    download_verified(
        client,
        &release.installer_url,
        &digest,
        target_path,
        MAX_INSTALLER_BYTES,
        on_progress,
    )
    .await?;
    Ok(digest)
}

/// Downloads `url` to `target_path`, which only exists afterwards when the content has the
/// SHA-256 digest `expected`. Fails for an address that is not `https`, also after a redirect,
/// and for a download of more than `max_bytes`.
pub async fn download_verified(
    client: &dyn HttpClient,
    url: &str,
    expected: &Sha256Digest,
    target_path: &Path,
    max_bytes: u64,
    on_progress: impl FnMut(Option<f32>),
) -> Result<()> {
    let partial_path = partial_path(target_path);
    remove_file_if_exists(target_path).await?;

    let result = download_and_hash(client, url, &partial_path, max_bytes, on_progress)
        .await
        .and_then(|actual| {
            ensure!(
                actual == *expected,
                "the download does not match its checksum: expected {expected}, got {actual}"
            );
            Ok(())
        });
    let result = match result {
        Ok(()) => smol::fs::rename(&partial_path, target_path)
            .await
            .with_context(|| format!("failed to move the download to {}", target_path.display())),
        Err(error) => Err(error),
    };

    if result.is_err()
        && let Err(error) = remove_file_if_exists(&partial_path).await
    {
        log::error!("failed to delete a rejected download: {error:#}");
    }
    result
}

/// Checks a file that was downloaded earlier.
pub fn verify_file(path: &Path, expected: &Sha256Digest) -> Result<()> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let actual = Sha256Digest(hasher.finalize().into());
    ensure!(
        actual == *expected,
        "{} does not match its checksum: expected {expected}, got {actual}",
        path.display()
    );
    Ok(())
}

async fn download_and_hash(
    client: &dyn HttpClient,
    url: &str,
    partial_path: &Path,
    max_bytes: u64,
    mut on_progress: impl FnMut(Option<f32>),
) -> Result<Sha256Digest> {
    let mut response = get_over_https(client, url).await?;
    let total_bytes = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|total_bytes| *total_bytes > 0);
    ensure!(
        total_bytes.is_none_or(|total_bytes| total_bytes <= max_bytes),
        "the download is larger than the limit of {max_bytes} bytes"
    );

    let mut file = smol::fs::File::create(partial_path)
        .await
        .with_context(|| format!("failed to create {}", partial_path.display()))?;
    let mut hasher = Sha256::new();
    let mut downloaded_bytes: u64 = 0;
    let mut last_reported_percent: Option<u8> = None;
    let mut buffer = [0u8; 8192];
    let body = response.body_mut();
    loop {
        let bytes_read = body.read(&mut buffer).await?;
        let chunk = buffer
            .get(..bytes_read)
            .context("the reader returned more bytes than it was given room for")?;
        if chunk.is_empty() {
            break;
        }
        downloaded_bytes += chunk.len() as u64;
        ensure!(
            downloaded_bytes <= max_bytes,
            "the download is larger than the limit of {max_bytes} bytes"
        );
        hasher.update(chunk);
        file.write_all(chunk).await?;

        if let Some(total_bytes) = total_bytes {
            let fraction = (downloaded_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0);
            // Each report redraws the caller's window, so only whole percents are reported.
            let percent = (fraction * 100.0) as u8;
            if last_reported_percent != Some(percent) {
                last_reported_percent = Some(percent);
                on_progress(Some(fraction));
            }
        }
    }
    file.flush().await?;
    file.sync_all().await?;
    if total_bytes.is_some() && last_reported_percent != Some(100) {
        on_progress(Some(1.0));
    }
    Ok(Sha256Digest(hasher.finalize().into()))
}

async fn fetch_checksum_file(
    client: &dyn HttpClient,
    url: &str,
    installer_name: &str,
) -> Result<Sha256Digest> {
    let response = get_over_https(client, url)
        .await
        .context("failed to download the checksum of the installer")?;
    let mut contents = Vec::new();
    response
        .into_body()
        .take(MAX_CHECKSUM_FILE_BYTES)
        .read_to_end(&mut contents)
        .await?;
    digest_from_checksum_file(&String::from_utf8_lossy(&contents), installer_name)
}

/// Reads the output of `sha256sum`: a digest, then the name of the file it belongs to, which may
/// follow a `*`.
fn digest_from_checksum_file(contents: &str, installer_name: &str) -> Result<Sha256Digest> {
    for line in contents.lines() {
        let mut words = line.split_whitespace();
        let Some(digest) = words.next() else {
            continue;
        };
        let names_installer = words.next().is_none_or(|name| {
            name.trim_start_matches('*')
                .eq_ignore_ascii_case(installer_name)
        });
        if names_installer && let Ok(digest) = digest.parse() {
            return Ok(digest);
        }
    }
    bail!("the checksum file has no SHA-256 digest for {installer_name}")
}

async fn get_over_https(client: &dyn HttpClient, url: &str) -> Result<Response<AsyncBody>> {
    let mut url = Url::parse(url).context("the download address is not valid")?;
    // The client would also follow a redirect to an address without encryption, so each step is
    // checked here.
    for _ in 0..=MAX_REDIRECTS {
        ensure!(
            url.scheme() == "https",
            "refusing to download from {} without https",
            url.host_str().unwrap_or("an address")
        );
        let response = client.get(url.as_str(), AsyncBody::empty(), false).await?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|location| location.to_str().ok())
                .context("the server redirected the download without an address")?;
            url = url
                .join(location)
                .context("the server redirected the download to an address that is not valid")?;
            continue;
        }
        ensure!(status.is_success(), "the download failed: {status}");
        return Ok(response);
    }
    bail!("the server redirected the download too often")
}

fn partial_path(target_path: &Path) -> PathBuf {
    let mut path = OsString::from(target_path);
    path.push(".partial");
    PathBuf::from(path)
}

async fn remove_file_if_exists(path: &Path) -> Result<()> {
    match smol::fs::remove_file(path).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("failed to delete {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use futures::executor::block_on;
    use http_client::{FakeHttpClient, HttpClientWithUrl, StatusCode};
    use semver::Version;

    use super::*;

    const CONTENT: &[u8] = b"an installer";
    const URL: &str = "https://test.example/installer.exe";

    fn client_with(
        responses: &'static [(&'static str, u16, &'static str, &'static [u8])],
    ) -> Arc<HttpClientWithUrl> {
        FakeHttpClient::create(move |request| async move {
            let url = request.uri().to_string();
            let Some((_, status, location, body)) =
                responses.iter().find(|(address, ..)| *address == url)
            else {
                return anyhow::Ok(
                    Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(AsyncBody::empty())?,
                );
            };
            let mut response = Response::builder().status(*status);
            if !location.is_empty() {
                response = response.header(header::LOCATION, *location);
            }
            anyhow::Ok(response.body(AsyncBody::from(*body))?)
        })
    }

    struct Download {
        _folder: tempfile::TempDir,
        target_path: PathBuf,
        result: Result<()>,
    }

    impl Download {
        fn run(
            client: &dyn HttpClient,
            url: &str,
            expected: Sha256Digest,
            max_bytes: u64,
        ) -> Result<Self> {
            let folder = tempfile::tempdir()?;
            let target_path = folder.path().join("installer.exe");
            let result = block_on(download_verified(
                client,
                url,
                &expected,
                &target_path,
                max_bytes,
                |_| {},
            ));
            Ok(Self {
                _folder: folder,
                target_path,
                result,
            })
        }

        #[track_caller]
        fn assert_rejected(&self, reason: &str) {
            let error = match &self.result {
                Ok(()) => panic!("the download should be rejected"),
                Err(error) => format!("{error:#}"),
            };
            assert!(error.contains(reason), "{error}");
            assert!(!self.target_path.exists());
            assert!(!partial_path(&self.target_path).exists());
        }
    }

    #[test]
    fn a_download_with_the_right_digest_is_kept() -> Result<()> {
        let client = client_with(&[(URL, 200, "", CONTENT)]);
        let download = Download::run(&*client, URL, Sha256Digest::of(CONTENT), 1000)?;

        download.result?;
        assert_eq!(std::fs::read(&download.target_path)?, CONTENT);
        assert!(!partial_path(&download.target_path).exists());
        Ok(())
    }

    #[test]
    fn a_download_with_a_wrong_digest_is_deleted() -> Result<()> {
        let client = client_with(&[(URL, 200, "", CONTENT)]);
        Download::run(&*client, URL, Sha256Digest::of(b"another file"), 1000)?
            .assert_rejected("does not match its checksum");
        Ok(())
    }

    #[test]
    fn an_older_file_does_not_survive_a_failed_download() -> Result<()> {
        let client = client_with(&[(URL, 200, "", CONTENT)]);
        let folder = tempfile::tempdir()?;
        let target_path = folder.path().join("installer.exe");
        std::fs::write(&target_path, "left from before")?;

        let result = block_on(download_verified(
            &*client,
            URL,
            &Sha256Digest::of(b"another file"),
            &target_path,
            1000,
            |_| {},
        ));

        assert!(result.is_err());
        assert!(!target_path.exists());
        Ok(())
    }

    #[test]
    fn a_download_over_the_size_limit_is_deleted() -> Result<()> {
        let client = client_with(&[(URL, 200, "", CONTENT)]);
        let limit = CONTENT.len() as u64;

        let at_the_limit = Download::run(&*client, URL, Sha256Digest::of(CONTENT), limit)?;
        assert!(at_the_limit.result.is_ok());
        Download::run(&*client, URL, Sha256Digest::of(CONTENT), limit - 1)?
            .assert_rejected("larger than the limit");
        Ok(())
    }

    #[test]
    fn an_address_without_https_is_refused() -> Result<()> {
        let insecure_url = "http://test.example/installer.exe";
        let client = client_with(&[
            ("http://test.example/installer.exe", 200, "", CONTENT),
            (URL, 302, "http://test.example/installer.exe", b""),
        ]);

        for url in [insecure_url, URL] {
            Download::run(&*client, url, Sha256Digest::of(CONTENT), 1000)?
                .assert_rejected("without https");
        }
        Ok(())
    }

    #[test]
    fn redirects_over_https_are_followed() -> Result<()> {
        let client = client_with(&[
            (URL, 302, "/mirror/installer.exe", b""),
            (
                "https://test.example/mirror/installer.exe",
                200,
                "",
                CONTENT,
            ),
        ]);
        let download = Download::run(&*client, URL, Sha256Digest::of(CONTENT), 1000)?;
        assert!(download.result.is_ok());

        let endless = client_with(&[(URL, 302, URL, b"")]);
        Download::run(&*endless, URL, Sha256Digest::of(CONTENT), 1000)?
            .assert_rejected("too often");
        Ok(())
    }

    #[test]
    fn a_failed_request_leaves_no_file() -> Result<()> {
        let client = client_with(&[]);
        Download::run(&*client, URL, Sha256Digest::of(CONTENT), 1000)?.assert_rejected("404");
        Ok(())
    }

    fn release_with_checksum_file() -> AvailableRelease {
        AvailableRelease {
            version: Version::new(1, 0, 0),
            installer_name: "installer.exe".to_string(),
            installer_url: URL.to_string(),
            checksum: InstallerChecksum::File(format!("{URL}.sha256")),
        }
    }

    #[test]
    fn the_digest_can_come_from_the_checksum_file() -> Result<()> {
        // The digest of `CONTENT`, as `sha256sum` writes it.
        let client = FakeHttpClient::create(|request| async move {
            let body = if request.uri().path().ends_with(".sha256") {
                format!("{}  installer.exe\n", Sha256Digest::of(CONTENT)).into_bytes()
            } else {
                CONTENT.to_vec()
            };
            anyhow::Ok(
                Response::builder()
                    .status(200)
                    .body(AsyncBody::from(body))?,
            )
        });
        let folder = tempfile::tempdir()?;
        let target_path = folder.path().join("installer.exe");

        let digest = block_on(download_installer(
            &*client,
            &release_with_checksum_file(),
            &target_path,
            |_| {},
        ))?;

        assert_eq!(digest, Sha256Digest::of(CONTENT));
        verify_file(&target_path, &digest)?;
        assert!(verify_file(&target_path, &Sha256Digest::of(b"another file")).is_err());
        Ok(())
    }

    #[test]
    fn nothing_is_downloaded_when_the_digest_is_missing() -> Result<()> {
        let without_digest = client_with(&[
            (URL, 200, "", CONTENT),
            (
                "https://test.example/installer.exe.sha256",
                200,
                "",
                b"not a digest  installer.exe\n",
            ),
        ]);
        let without_file = client_with(&[(URL, 200, "", CONTENT)]);
        let folder = tempfile::tempdir()?;
        let target_path = folder.path().join("installer.exe");

        for client in [without_digest, without_file] {
            let result = block_on(download_installer(
                &*client,
                &release_with_checksum_file(),
                &target_path,
                |_| {},
            ));
            assert!(result.is_err());
            assert!(!target_path.exists());
        }
        Ok(())
    }

    #[test]
    fn checksum_files_name_the_file_of_each_digest() -> Result<()> {
        let digest = Sha256Digest::of(CONTENT);
        let other = Sha256Digest::of(b"another file");
        for contents in [
            format!("{digest}  installer.exe\n"),
            format!("{digest} *installer.exe\r\n"),
            format!("{digest}\n"),
            format!("{other}  other.exe\n{digest}  installer.exe\n"),
        ] {
            assert_eq!(
                digest_from_checksum_file(&contents, "installer.exe")?,
                digest
            );
        }
        for contents in ["", "\n", "abc  installer.exe"] {
            assert!(digest_from_checksum_file(contents, "installer.exe").is_err());
        }
        assert!(
            digest_from_checksum_file(&format!("{other}  other.exe"), "installer.exe").is_err()
        );
        Ok(())
    }

    #[test]
    fn digests_are_read_as_they_are_written() -> Result<()> {
        // The well-known digest of the empty input.
        let text = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(Sha256Digest::of(b"").to_string(), text);
        assert_eq!(
            text.to_uppercase().parse::<Sha256Digest>()?.to_string(),
            text
        );
        let not_hexadecimal = text.replace('e', "g");
        let too_long = format!("{text}00");
        for wrong in ["", "e3b0", not_hexadecimal.as_str(), too_long.as_str()] {
            assert!(wrong.parse::<Sha256Digest>().is_err());
        }
        Ok(())
    }
}
