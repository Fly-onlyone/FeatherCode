//! What an extension may do that came without the user asking for it.
//!
//! Such an extension is confined to the capabilities of its index entry. The upstream checks only
//! cover running a command, `download_file` and installing an npm package; the checks here add
//! what an extension can reach around them: HTTP requests, release and package lookups, and the
//! programs that the host starts on its behalf.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};
use collections::HashMap;
use extension::{ExtensionCapability, ExtensionManifest};
use http_client::http::header;
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, Inner, Method, RedirectPolicy, Request, Response,
    StatusCode,
};
use url::Url;
use util::paths::{SanitizedPath, normalize_path};

use super::WasmState;
use crate::capability_granter::CapabilityGranter;

const GITHUB_HOST: &str = "github.com";
const GITHUB_API_HOST: &str = "api.github.com";
const THIS_COMPUTER: &str = "localhost";
const MAXIMUM_REDIRECTS: u32 = 10;

/// The part of an index entry that says what the extension may do.
#[derive(Debug, Clone, Default)]
pub struct EntryGrant {
    pub capabilities: Vec<ExtensionCapability>,
    /// The program that the entry tells the user to install. The host may start it, but the
    /// extension may only run it with the arguments of a capability.
    pub toolchain_program: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Confinement {
    toolchain_program: Option<String>,
    /// Full paths that the host looked up for the extension, with the name it asked for.
    found_programs: HashMap<String, String>,
    node_path: Option<String>,
}

/// Where the host looks for a program that an extension names without a full path.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RelativeProgram {
    InOwnFolder,
    OnSearchPath,
}

impl CapabilityGranter {
    pub(crate) fn confined(grant: EntryGrant, manifest: Arc<ExtensionManifest>) -> Self {
        let mut granter = Self::new(grant.capabilities, manifest);
        granter.confinement = Some(Confinement {
            toolchain_program: grant.toolchain_program,
            ..Confinement::default()
        });
        granter
    }

    pub(crate) fn is_confined(&self) -> bool {
        self.confinement.is_some()
    }

    pub(crate) fn remember_program(&mut self, name: &str, path: &str) {
        if let Some(confinement) = &mut self.confinement {
            confinement
                .found_programs
                .insert(path.to_string(), name.to_string());
        }
    }

    pub(crate) fn remember_node(&mut self, path: &str) {
        if let Some(confinement) = &mut self.confinement {
            confinement.node_path = Some(path.to_string());
        }
    }

    /// The name an entry knows a command by, when the host itself gave out its full path.
    pub(crate) fn name_in_entry<'a>(&'a self, command: &'a str) -> &'a str {
        self.confinement
            .as_ref()
            .and_then(|confinement| confinement.found_programs.get(command))
            .map_or(command, String::as_str)
    }

    /// Makes a request of the extension, when it is allowed.
    pub(super) async fn send(
        &self,
        http_client: &Arc<dyn HttpClient>,
        request: Request<AsyncBody>,
    ) -> Result<Response<AsyncBody>> {
        self.grant_request(&request)?;
        self.send_granted(http_client, request).await
    }

    /// Asks for a file at an address that `grant_download_file` has allowed.
    pub(super) async fn download(
        &self,
        http_client: &Arc<dyn HttpClient>,
        url: &str,
    ) -> Result<Response<AsyncBody>> {
        let request = Request::builder()
            .uri(url)
            .follow_redirects(RedirectPolicy::FollowAll)
            .body(AsyncBody::empty())?;
        self.send_granted(http_client, request).await
    }

    /// Follows the redirects of a confined extension itself, because the client would also follow
    /// one to an address without encryption. Another host is fine: GitHub keeps the files of a
    /// release on one that no entry names.
    async fn send_granted(
        &self,
        http_client: &Arc<dyn HttpClient>,
        request: Request<AsyncBody>,
    ) -> Result<Response<AsyncBody>> {
        if !self.is_confined() {
            return http_client.send(request).await;
        }
        let (mut parts, mut body) = request.into_parts();
        let limit = match parts.extensions.insert(RedirectPolicy::NoFollow) {
            Some(RedirectPolicy::FollowAll) => MAXIMUM_REDIRECTS,
            Some(RedirectPolicy::FollowLimit(limit)) => limit.min(MAXIMUM_REDIRECTS),
            Some(RedirectPolicy::NoFollow) | None => {
                return http_client.send(Request::from_parts(parts, body)).await;
            }
        };

        let mut url = Url::parse(&parts.uri.to_string())?;
        for _ in 0..=limit {
            let request = Request::from_parts(parts.clone(), std::mem::take(&mut body));
            let response = http_client.send(request).await?;
            let is_redirect = matches!(
                response.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            );
            let Some(location) = response
                .headers()
                .get(header::LOCATION)
                .filter(|_| is_redirect)
            else {
                return Ok(response);
            };

            let target = location
                .to_str()
                .ok()
                .and_then(|location| url.join(location).ok())
                .with_context(|| format!("{url} redirects to an unknown place"))?;
            ensure!(
                target.scheme() == "https"
                    || self.may_talk_to_this_computer(&url)
                        && self.may_talk_to_this_computer(&target),
                "this extension may only download over https, but {url} redirects to {target}"
            );
            ensure!(
                matches!(parts.method, Method::GET | Method::HEAD),
                "what this extension sent to {url} is not sent on to {target}"
            );
            if target.origin() != url.origin() {
                for secret in [
                    header::AUTHORIZATION,
                    header::COOKIE,
                    header::PROXY_AUTHORIZATION,
                ] {
                    parts.headers.remove(secret);
                }
            }
            parts.uri = target.as_str().parse()?;
            url = target;
        }
        bail!("{url} is redirected more than {limit} times")
    }

    fn grant_request(&self, request: &Request<AsyncBody>) -> Result<()> {
        if !self.is_confined() {
            return Ok(());
        }
        let url = Url::parse(&request.uri().to_string())
            .context("the extension asked for an invalid address")?;
        if self.may_talk_to_this_computer(&url) {
            return Ok(());
        }
        ensure!(
            matches!(*request.method(), Method::GET | Method::HEAD)
                && matches!(request.body().0, Inner::Empty),
            "this extension may only read from {url}, not send to it"
        );
        self.grant_download_file(&url)
    }

    /// Some extensions talk to a server that they started themselves, which offers neither
    /// encryption nor a fixed port. A wildcard host does not cover that: the entry has to name it.
    fn may_talk_to_this_computer(&self, url: &Url) -> bool {
        url.scheme() == "http"
            && self
                .granted_capabilities
                .iter()
                .any(|capability| match capability {
                    ExtensionCapability::DownloadFile(capability) => {
                        capability.host == THIS_COMPUTER && capability.allows(url)
                    }
                    _ => false,
                })
    }

    pub(crate) fn grant_release_lookup(&self, repository: &str) -> Result<()> {
        if !self.is_confined() {
            return Ok(());
        }
        let is_plain_name = |name: &str| {
            !name.is_empty()
                && name.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
                })
                && name.chars().any(|character| character != '.')
        };
        let (owner, name) = repository
            .split_once('/')
            .filter(|(owner, name)| is_plain_name(owner) && is_plain_name(name))
            .with_context(|| format!("{repository:?} is not a GitHub repository"))?;

        let is_allowed = self
            .granted_capabilities
            .iter()
            .any(|capability| match capability {
                ExtensionCapability::DownloadFile(capability) => {
                    let covers_host =
                        |host: &str| capability.host == host || capability.host == "*";
                    covers_host(GITHUB_HOST) && covers_folder(&capability.path, &[owner, name])
                        || covers_host(GITHUB_API_HOST)
                            && covers_folder(&capability.path, &["repos", owner, name])
                }
                _ => false,
            });
        ensure!(
            is_allowed,
            "the index entry of this extension does not name the GitHub repository {repository}"
        );
        Ok(())
    }

    pub(crate) fn grant_package_lookup(&self, package_name: &str) -> Result<()> {
        if !self.is_confined() {
            return Ok(());
        }
        self.grant_npm_install_package(package_name)
    }

    /// A program in the folder of the extension can only come from a download or a package, so
    /// an entry that allows neither has no program there that it could start.
    fn grant_own_program(&self, command: &str, arguments: &[String]) -> Result<()> {
        ensure!(
            self.may_fetch_programs() || self.entry_lists_program(command, arguments),
            "the index entry of this extension does not allow it to start {command:?}"
        );
        Ok(())
    }

    fn grant_outside_program(
        &self,
        command: &str,
        arguments: &[String],
        project_root: Option<&str>,
    ) -> Result<()> {
        let Some(confinement) = &self.confinement else {
            return Ok(());
        };
        if confinement.node_path.as_deref() == Some(command) && self.may_fetch_programs() {
            return Ok(());
        }

        let is_known_place = confinement.found_programs.contains_key(command)
            || is_bare_name(command)
            || project_root.is_some_and(|root| {
                let path = Path::new(command);
                path.is_absolute() && !is_inside(path, Path::new(root))
            });
        ensure!(
            is_known_place,
            "this extension may not start {command:?}, because the program is in the project or \
             in an unknown place"
        );
        ensure!(
            self.entry_lists_program(self.name_in_entry(command), arguments),
            "the index entry of this extension does not allow it to start {command:?}"
        );
        Ok(())
    }

    fn may_fetch_programs(&self) -> bool {
        self.granted_capabilities
            .iter()
            .any(|capability| match capability {
                ExtensionCapability::DownloadFile(capability) => capability.host != THIS_COMPUTER,
                ExtensionCapability::NpmInstallPackage(_) => true,
                ExtensionCapability::ProcessExec(_) => false,
            })
    }

    fn entry_lists_program(&self, command: &str, arguments: &[String]) -> bool {
        let name = program_name(command);
        let toolchain_program = self
            .confinement
            .as_ref()
            .and_then(|confinement| confinement.toolchain_program.as_deref());
        if toolchain_program == Some(name) {
            return true;
        }
        self.granted_capabilities
            .iter()
            .any(|capability| match capability {
                ExtensionCapability::ProcessExec(capability) => {
                    capability.allows(command, arguments) || capability.allows(name, arguments)
                }
                _ => false,
            })
    }
}

impl WasmState {
    /// Checks a program that the host starts because the extension named it, which no upstream
    /// check covers.
    pub(super) async fn grant_started_program(
        &mut self,
        command: &str,
        arguments: &[String],
        relative_program: RelativeProgram,
        project_root: Option<&str>,
    ) -> Result<()> {
        if !self.capability_granter.is_confined() {
            return Ok(());
        }
        let command = without_slash_before_drive(command);
        let path = Path::new(command);
        if path.is_absolute() || relative_program == RelativeProgram::InOwnFolder {
            let is_in_own_folder = self
                .host
                .writeable_path_from_extension(&self.manifest.id, path)
                .await
                .is_ok();
            if is_in_own_folder {
                return self
                    .capability_granter
                    .grant_own_program(command, arguments);
            }
        }
        self.capability_granter
            .grant_outside_program(command, arguments, project_root)
    }
}

/// Whether a path pattern of a capability covers everything below a folder.
fn covers_folder(pattern: &[String], folder: &[&str]) -> bool {
    for (index, segment) in folder.iter().enumerate() {
        match pattern.get(index).map(String::as_str) {
            Some("**") => return true,
            Some(pattern) if pattern == "*" || pattern == *segment => {}
            _ => return false,
        }
    }
    true
}

/// WASI gives an extension Windows paths as `/C:/...`, and some hand them back like that.
fn without_slash_before_drive(command: &str) -> &str {
    if cfg!(windows)
        && let Some(path) = command.strip_prefix('/')
        && path.chars().nth(1) == Some(':')
    {
        path
    } else {
        command
    }
}

fn is_bare_name(command: &str) -> bool {
    !command.is_empty() && !command.contains(['/', '\\', ':'])
}

fn program_name(command: &str) -> &str {
    let file_name = Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command);
    match file_name.rsplit_once('.') {
        Some((name, extension))
            if !name.is_empty()
                && ["exe", "cmd", "bat", "com"]
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known)) =>
        {
            name
        }
        _ => file_name,
    }
}

fn is_inside(path: &Path, folder: &Path) -> bool {
    let comparable = |path: &Path| {
        let path = normalize_path(path);
        let path = SanitizedPath::new(&path).to_string();
        if cfg!(windows) {
            path.to_lowercase()
        } else {
            path
        }
    };
    Path::new(&comparable(path)).starts_with(comparable(folder))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use http_client::FakeHttpClient;
    use parking_lot::Mutex;
    use serde_json::json;
    use util::path;

    fn manifest() -> Arc<ExtensionManifest> {
        Arc::new(
            serde_json::from_value(json!({
                "id": "test-extension",
                "name": "Test",
                "version": "1.0.0",
                "schema_version": 1,
                "capabilities": [{ "kind": "process:exec", "command": "*", "args": ["**"] }],
            }))
            .unwrap(),
        )
    }

    fn confined(capabilities: serde_json::Value) -> CapabilityGranter {
        let grant = EntryGrant {
            capabilities: serde_json::from_value(capabilities).unwrap(),
            toolchain_program: None,
        };
        CapabilityGranter::confined(grant, manifest())
    }

    fn unconfined() -> CapabilityGranter {
        CapabilityGranter::new(Vec::new(), manifest())
    }

    fn request(method: Method, url: &str, body: AsyncBody) -> Request<AsyncBody> {
        Request::builder()
            .method(method)
            .uri(url)
            .body(body)
            .unwrap()
    }

    fn get(url: &str) -> Request<AsyncBody> {
        request(Method::GET, url, AsyncBody::empty())
    }

    #[test]
    fn requests_stay_with_the_hosts_of_the_entry() {
        let granter = confined(json!([
            { "kind": "download_file", "host": "github.com", "path": ["owner", "**"] },
        ]));

        assert!(
            granter
                .grant_request(&get("https://github.com/owner/file"))
                .is_ok()
        );
        assert!(
            granter
                .grant_request(&get("https://github.com/other/file"))
                .is_err()
        );
        assert!(
            granter
                .grant_request(&get("https://example.com/owner/file"))
                .is_err()
        );
        assert!(
            granter
                .grant_request(&get("http://github.com/owner/file"))
                .is_err(),
            "without encryption anybody on the way can replace the file"
        );
        assert!(
            granter
                .grant_request(&request(
                    Method::POST,
                    "https://github.com/owner/file",
                    AsyncBody::empty(),
                ))
                .is_err()
        );
        assert!(
            granter
                .grant_request(&request(
                    Method::GET,
                    "https://github.com/owner/file",
                    "secret".into(),
                ))
                .is_err()
        );
        assert!(
            confined(json!([]))
                .grant_request(&get("https://github.com/"))
                .is_err()
        );
        assert!(
            unconfined()
                .grant_request(&get("http://example.com/"))
                .is_ok()
        );
    }

    /// Answers with the redirects in `redirects`, and with the asked address for all others.
    /// Returns the client with the list of the requests: the address, and the secret if one came.
    fn server(
        redirects: &'static [(&'static str, &'static str)],
    ) -> (Arc<dyn HttpClient>, Arc<Mutex<Vec<(String, bool)>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let client = FakeHttpClient::create({
            let requests = requests.clone();
            move |request| {
                let url = request.uri().to_string();
                assert_eq!(
                    request.extensions().get::<RedirectPolicy>(),
                    Some(&RedirectPolicy::NoFollow),
                    "the client must not follow by itself"
                );
                let has_secret = request.headers().contains_key(header::AUTHORIZATION);
                requests.lock().push((url.clone(), has_secret));
                let target = redirects.iter().find(|(source, _)| *source == url);
                let response = match target {
                    Some((_, target)) => Response::builder()
                        .status(StatusCode::FOUND)
                        .header(header::LOCATION, *target)
                        .body(AsyncBody::empty()),
                    None => Ok(Response::new(url.into())),
                };
                async move { Ok(response?) }
            }
        });
        (client, requests)
    }

    #[gpui::test]
    async fn redirects_of_a_download_must_stay_encrypted(_cx: &mut TestAppContext) {
        const FILE: &str = "https://github.com/owner/file";
        let granter = confined(json!([
            { "kind": "download_file", "host": "github.com", "path": ["owner", "**"] },
        ]));

        let (client, requests) = server(&[(FILE, "http://files.example/file")]);
        assert!(granter.download(&client, FILE).await.is_err());
        assert_eq!(*requests.lock(), [(FILE.to_string(), false)]);

        let (client, requests) = server(&[
            (FILE, "/owner/moved"),
            (
                "https://github.com/owner/moved",
                "https://files.example/file?key=1",
            ),
        ]);
        let response = granter.download(&client, FILE).await.unwrap();
        assert!(response.status().is_success());
        assert_eq!(
            requests.lock().last(),
            Some(&("https://files.example/file?key=1".to_string(), false)),
            "a release of GitHub is on another host"
        );

        let (client, requests) = server(&[(FILE, FILE)]);
        assert!(granter.download(&client, FILE).await.is_err());
        assert_eq!(requests.lock().len(), MAXIMUM_REDIRECTS as usize + 1);
    }

    #[gpui::test]
    async fn redirects_of_a_request_must_stay_encrypted(_cx: &mut TestAppContext) {
        const FILE: &str = "https://github.com/owner/file";
        let granter = confined(json!([
            { "kind": "download_file", "host": "github.com", "path": ["owner", "**"] },
        ]));
        let request = |redirects: RedirectPolicy| {
            Request::builder()
                .uri(FILE)
                .header(header::AUTHORIZATION, "secret")
                .follow_redirects(redirects)
                .body(AsyncBody::empty())
                .unwrap()
        };

        let (client, requests) = server(&[(FILE, "http://files.example/file")]);
        let response = granter.send(&client, request(RedirectPolicy::FollowAll));
        assert!(response.await.is_err());
        let response = granter.send(&client, request(RedirectPolicy::NoFollow));
        assert_eq!(response.await.unwrap().status(), StatusCode::FOUND);
        assert_eq!(requests.lock().len(), 2);

        let (client, requests) = server(&[(FILE, "https://files.example/file")]);
        let response = granter.send(&client, request(RedirectPolicy::FollowLimit(0)));
        assert!(response.await.is_err());
        let response = granter.send(&client, request(RedirectPolicy::FollowLimit(1)));
        assert!(response.await.unwrap().status().is_success());
        assert_eq!(
            requests.lock().last(),
            Some(&("https://files.example/file".to_string(), false)),
            "a secret for one host is not for another"
        );
    }

    #[test]
    fn only_a_named_entry_may_talk_to_this_computer() {
        let send = |granter: &CapabilityGranter, url: &str| {
            granter
                .grant_request(&request(Method::POST, url, "{}".into()))
                .is_ok()
        };
        let named = confined(json!([
            { "kind": "download_file", "host": "localhost", "path": ["**"] },
        ]));
        assert!(send(&named, "http://localhost:4711"));
        assert!(send(&named, "http://localhost:4711/debug"));
        assert!(!send(&named, "http://localhost.example.com/"));
        assert!(!send(&named, "http://example.com/"));
        assert!(
            named.grant_own_program("server", &[]).is_err(),
            "talking to a server is no way to get a program"
        );

        let everywhere = confined(json!([
            { "kind": "download_file", "host": "*", "path": ["**"] },
        ]));
        assert!(!send(&everywhere, "http://localhost:4711"));
    }

    #[test]
    fn downloads_need_encryption() {
        let granter = confined(json!([
            { "kind": "download_file", "host": "*", "path": ["**"] },
        ]));
        let encrypted = Url::parse("https://example.com/file").unwrap();
        let plain = Url::parse("http://example.com/file").unwrap();
        assert!(granter.grant_download_file(&encrypted).is_ok());
        assert!(granter.grant_download_file(&plain).is_err());
    }

    #[test]
    fn release_lookups_stay_with_the_repositories_of_the_entry() {
        let granter = confined(json!([
            {
                "kind": "download_file",
                "host": "github.com",
                "path": ["owner", "name", "releases", "download", "**"]
            },
            { "kind": "download_file", "host": "example.com", "path": ["**"] },
        ]));
        assert!(granter.grant_release_lookup("owner/name").is_ok());
        for repository in [
            "owner/other",
            "other/name",
            "owner",
            "owner/name/../../other",
            "owner/name?x=1",
            "owner/..",
            "/",
        ] {
            assert!(
                granter.grant_release_lookup(repository).is_err(),
                "{repository} must be refused"
            );
        }
        assert!(unconfined().grant_release_lookup("any/thing").is_ok());
    }

    #[test]
    fn package_lookups_stay_with_the_packages_of_the_entry() {
        let granter = confined(json!([{ "kind": "npm:install", "package": "example" }]));
        assert!(granter.grant_package_lookup("example").is_ok());
        assert!(granter.grant_package_lookup("other").is_err());
        assert!(unconfined().grant_package_lookup("other").is_ok());
    }

    #[test]
    fn started_programs_must_be_in_the_entry() {
        let mut granter = confined(json!([
            { "kind": "process:exec", "command": "java", "args": ["**"] },
        ]));
        let root = Some(path!("/project"));
        let java = path!("/usr/lib/jvm/bin/java");
        let grant = |granter: &CapabilityGranter, command: &str| {
            granter.grant_outside_program(command, &[], root).is_ok()
        };

        assert!(grant(&granter, java));
        assert!(grant(&granter, &format!("{java}.exe")));
        assert!(grant(&granter, "java"));
        assert!(!grant(&granter, path!("/usr/bin/python")));
        assert!(!grant(&granter, "bin/java"));
        assert!(!grant(&granter, path!("/project/bin/java")));
        assert!(!grant(&granter, path!("/usr/../project/java")));
        assert!(
            granter.grant_outside_program(java, &[], None).is_err(),
            "without a project only what the host looked up is a known place"
        );

        granter.remember_program("java", path!("/project/bin/java"));
        granter.remember_program("python", path!("/usr/bin/python"));
        assert!(
            grant(&granter, path!("/project/bin/java")),
            "the search path of the user led there"
        );
        assert!(!grant(&granter, path!("/usr/bin/python")));
    }

    #[test]
    fn arguments_count() {
        let granter = confined(json!([
            { "kind": "process:exec", "command": "dotnet", "args": ["--version"] },
        ]));
        let grant = |argument: &str| {
            granter
                .grant_outside_program("dotnet", &[argument.to_string()], None)
                .is_ok()
        };
        assert!(grant("--version"));
        assert!(!grant("run"));
    }

    #[test]
    fn the_host_may_start_the_toolchain_that_the_entry_names() {
        let grant = EntryGrant {
            capabilities: Vec::new(),
            toolchain_program: Some("dart".to_string()),
        };
        let granter = CapabilityGranter::confined(grant, manifest());
        let start = |command: &str| {
            granter
                .grant_outside_program(command, &["any".to_string()], Some(path!("/project")))
                .is_ok()
        };
        assert!(start(path!("/sdk/bin/dart")));
        assert!(!start(path!("/sdk/bin/sh")));
        assert!(granter.grant_exec("dart", &["any"]).is_err());
    }

    #[test]
    fn node_and_own_programs_need_a_way_to_get_them() {
        let node = path!("/managed/node");
        let grant = |capabilities: serde_json::Value| {
            let mut granter = confined(capabilities);
            granter.remember_node(node);
            (
                granter
                    .grant_outside_program(node, &[], Some(path!("/project")))
                    .is_ok(),
                granter.grant_own_program("server/bin", &[]).is_ok(),
            )
        };
        assert_eq!(grant(json!([])), (false, false));
        assert_eq!(
            grant(json!([{ "kind": "npm:install", "package": "example" }])),
            (true, true)
        );
        assert_eq!(
            grant(json!([
                { "kind": "download_file", "host": "github.com", "path": ["**"] }
            ])),
            (true, true)
        );
    }

    #[test]
    fn commands_use_the_name_that_the_host_looked_up() {
        let mut granter = confined(json!([
            { "kind": "process:exec", "command": "java", "args": ["-version"] },
        ]));
        let java = path!("/usr/lib/jvm/bin/java");
        assert!(granter.grant_exec("java", &["-version"]).is_ok());
        assert!(granter.grant_exec(java, &["-version"]).is_err());
        granter.remember_program("java", java);
        assert!(granter.grant_exec(java, &["-version"]).is_ok());
        assert!(granter.grant_exec(java, &["-jar"]).is_err());
        assert!(granter.grant_exec("sh", &["-version"]).is_err());
    }
}
