use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use sha2::Digest as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use url::Url;

use super::server::{Received, Server, ok, reply};
use super::{Answers, Project};
use crate::{HttpError, NoInteraction, TokenKind};

fn parameters(text: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(text.as_bytes())
        .into_owned()
        .collect()
}

fn parameter(text: &str, name: &str) -> Option<String> {
    parameters(text)
        .into_iter()
        .find(|(known, _)| known == name)
        .map(|(_, value)| value)
}

/// What a browser does after the user agreed: it opens the redirect URL with a code.
pub(crate) async fn agree(url: &str) {
    let url = Url::parse(url).unwrap();
    let query = url.query().unwrap();
    let redirect = Url::parse(&parameter(query, "redirect_uri").unwrap()).unwrap();
    let challenge = parameter(query, "code_challenge").unwrap_or_default();
    let mut target = redirect.clone();
    target
        .query_pairs_mut()
        .append_pair("code", &format!("code-{challenge}"))
        .append_pair("state", &parameter(query, "state").unwrap());
    let address = (
        redirect.host_str().unwrap().to_string(),
        redirect.port().unwrap(),
    );
    tokio::spawn(async move {
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!(
            "GET {}?{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            target.path(),
            target.query().unwrap()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.ok();
    });
}

/// One server for the tokens and the protected resource.
async fn start_server() -> (Server, Arc<AtomicUsize>) {
    let issued: Arc<AtomicUsize> = Arc::default();
    let server = Server::start({
        let issued = issued.clone();
        move |received: &Received| match received.path() {
            "/token" => answer_token(received, &issued),
            "/device" => ok(
                r#"{"device_code": "device-1", "user_code": "ABCD", "verification_uri": "http://x.test/enter", "verification_uri_complete": "http://x.test/enter?code=ABCD", "expires_in": 60, "interval": 1}"#,
            ),
            _ => ok(received.header("authorization").unwrap_or("nobody")),
        }
    })
    .await;
    (server, issued)
}

fn answer_token(received: &Received, issued: &AtomicUsize) -> String {
    let form = received.text();
    let refuse = |error: &str| {
        reply(
            "400 Bad Request",
            "",
            &format!(r#"{{"error": "{error}", "error_description": "It is not right"}}"#),
        )
    };
    let get = |name: &str| parameter(&form, name).unwrap_or_default();
    match get("grant_type").as_str() {
        "client_credentials" if get("scope") == "read" => {}
        "password" if get("username") == "ada" && get("password") == "p+w &%41" => {}
        "refresh_token" if get("refresh_token").starts_with("refresh-token-") => {}
        "authorization_code" => {
            let expected = sha2::Sha256::digest(get("code_verifier").as_bytes());
            let expected =
                base64::Engine::encode(&base64::prelude::BASE64_URL_SAFE_NO_PAD, expected);
            if get("code") != format!("code-{expected}") {
                return refuse("invalid_grant");
            }
        }
        "urn:ietf:params:oauth:grant-type:device_code" => {
            if issued.fetch_add(1, Ordering::SeqCst) == 0 {
                return refuse("authorization_pending");
            }
        }
        _ => return refuse("invalid_grant"),
    }
    let number = issued.fetch_add(1, Ordering::SeqCst) + 1;
    let lifetime = get("lifetime").parse::<u32>().unwrap_or(3600);
    ok(&format!(
        r#"{{"access_token": "access-token-{number}", "id_token": "id-token-{number}", "refresh_token": "refresh-token-{number}", "expires_in": {lifetime}}}"#
    ))
}

fn environment(server: &Server, configuration: &str) -> String {
    format!(
        r#"{{"dev": {{"pass": "p+w &%41", "Security": {{"Auth": {{"my id": {{"Type": "OAuth2", "Token URL": "{}", "Client ID": "client", {configuration}}}}}}}}}}}"#,
        server.url("/token")
    )
}

fn request(server: &Server) -> String {
    format!(
        "GET {}\nAuthorization: Bearer {{{{$auth.token(\"my id\")}}}}\n",
        server.url("/resource")
    )
}

#[tokio::test]
async fn gets_one_token_with_the_credentials_of_the_client() {
    let (server, _) = start_server().await;
    let mut project = Project::new();
    project.private_environment(&environment(
        &server,
        r#""Grant Type": "Client Credentials", "Client Secret": "very secret", "Scope": "read",
           "Custom Request Parameters": {"audience": {"Value": "x", "Use": "In Token Request"}, "other": {"Value": "y", "Use": "In Auth Request"}, "resource": ["a", "b"]},
           "Custom Request Headers": {"X-Tenant": "t"}"#,
    ));
    for _ in 0..2 {
        let response = project.send(&request(&server)).await;
        assert_eq!(super::body_text(&response).await, "Bearer access-token-1");
    }
    assert_eq!(server.paths(), ["/token", "/resource", "/resource"]);
    let received = &server.received()[0];
    assert_eq!(received.method(), "POST");
    // The parts are encoded before they are joined, as RFC 6749 says.
    assert_eq!(
        received.header("authorization"),
        Some("Basic Y2xpZW50OnZlcnklMjBzZWNyZXQ=")
    );
    assert_eq!(received.header("x-tenant"), Some("t"));
    assert_eq!(
        received.text(),
        "grant_type=client_credentials&scope=read&audience=x&resource=a&resource=b"
    );

    let token = project
        .session
        .acquire_token(
            project.request("test.http"),
            "my id",
            TokenKind::Id,
            &NoInteraction,
        )
        .await
        .unwrap();
    assert_eq!(token, "id-token-2");

    for (name, content) in project.history() {
        let content = String::from_utf8_lossy(&content);
        for secret in ["access-token", "refresh-token", "very secret"] {
            assert!(!content.contains(secret), "{name} has {secret}: {content}");
        }
    }
    assert!(
        project
            .log()
            .contains("Authorization: Bearer {{$auth.token(\"my id\")}}")
    );
}

#[tokio::test]
async fn an_old_token_is_refreshed() {
    let (server, _) = start_server().await;
    let mut project = Project::new();
    project.private_environment(&environment(
        &server,
        r#""Grant Type": "Password", "Username": "ada", "Password": "{{pass}}", "Client Credentials": "in body", "Client Secret": "sec",
           "Custom Request Parameters": {"lifetime": "1"}"#,
    ));
    project.send(&request(&server)).await;
    let response = project.send(&request(&server)).await;
    assert_eq!(super::body_text(&response).await, "Bearer access-token-2");
    let received = server.received();
    assert_eq!(
        received[0].text(),
        "grant_type=password&username=ada&password=p%2Bw%20%26%2541&client_id=client&client_secret=sec&lifetime=1"
    );
    assert_eq!(
        parameter(&received[2].text(), "refresh_token").as_deref(),
        Some("refresh-token-1")
    );
}

#[tokio::test]
async fn signs_in_with_the_browser() {
    let (server, _) = start_server().await;
    let mut project = Project::new();
    project.private_environment(&environment(
        &server,
        r#""Grant Type": "Authorization Code", "Auth URL": "http://x.test/authorize?a=1", "PKCE": true, "Scope": "one two", "Use ID Token": true"#,
    ));
    let answers = Answers {
        signs_in: true,
        ..Answers::default()
    };
    let report = project.run_with(&request(&server), &answers).await.unwrap();
    let response = report.results[0].response.as_ref().unwrap();
    assert_eq!(super::body_text(response).await, "Bearer id-token-1");
    let opened = answers.opened.lock().clone();
    assert_eq!(opened.len(), 1);
    let url = Url::parse(&opened[0]).unwrap();
    let query = url.query().unwrap();
    for (name, value) in [
        ("a", "1"),
        ("response_type", "code"),
        ("client_id", "client"),
        ("scope", "one two"),
        ("code_challenge_method", "S256"),
    ] {
        assert_eq!(parameter(query, name).as_deref(), Some(value), "{name}");
    }
    let form = server.received()[0].text();
    assert_eq!(parameter(&form, "client_id").as_deref(), Some("client"));
    assert_eq!(
        parameter(&form, "redirect_uri"),
        parameter(query, "redirect_uri")
    );
}

#[tokio::test]
async fn signs_in_on_another_device() {
    let (server, _) = start_server().await;
    let mut project = Project::new();
    project.private_environment(&environment(
        &server,
        &format!(
            r#""Grant Type": "Device Authorization", "Device Auth URL": "{}", "Open Complete URI": true"#,
            server.url("/device")
        ),
    ));
    let answers = Answers::default();
    let report = project.run_with(&request(&server), &answers).await.unwrap();
    assert!(report.results[0].response.is_ok(), "{report:?}");
    assert_eq!(
        answers.opened.lock().as_slice(),
        ["http://x.test/enter?code=ABCD"]
    );
    assert_eq!(answers.codes.lock()[0].user_code, "ABCD");
    assert_eq!(server.paths(), ["/device", "/token", "/token", "/resource"]);
}

#[tokio::test]
async fn says_why_there_is_no_token() {
    let (server, _) = start_server().await;
    let mut project = Project::new();
    for (configuration, part) in [
        (
            r#""Grant Type": "Client Credentials""#,
            "It is not right (invalid_grant)",
        ),
        (r#""Grant Type": "Implicit""#, "Implicit"),
        (r#""Grant Type": "Password""#, "\"Username\" is missing"),
        (
            r#""Grant Type": "Client Credentials", "Acquire Automatically": false"#,
            "Acquire Automatically",
        ),
        (
            r#""Grant Type": "Password", "Username": "ada", "Password": "{{nothing}}""#,
            "{{nothing}} has no value",
        ),
    ] {
        project.private_environment(&environment(&server, configuration));
        let error = project.send_error(&request(&server)).await.to_string();
        assert!(error.contains(part), "{error}");
    }
    project.private_environment(r#"{"dev": {}}"#);
    let error = project.send_error(&request(&server)).await;
    assert!(matches!(error, HttpError::SignIn { .. }), "{error}");
    assert_eq!(server.paths(), ["/token"]);
}

#[tokio::test]
async fn nothing_is_signed_in_while_a_variable_is_missing() {
    let (server, _) = start_server().await;
    let mut project = Project::new();
    project.private_environment(&environment(
        &server,
        r#""Grant Type": "Client Credentials", "Scope": "read""#,
    ));
    let error = project
        .send_error(&format!("{}X-Other: {{{{missing}}}}\n", request(&server)))
        .await;
    assert!(matches!(error, HttpError::Variables(_)), "{error}");
    assert!(server.received().is_empty());
}

#[tokio::test]
async fn a_mock_needs_no_server() {
    let (server, _) = start_server().await;
    let mut project = Project::new();
    project.private_environment(
        r#"{"dev": {"Security": {"Auth": {"my id": {"Type": "Mock", "Token": "pretend"}}}}}"#,
    );
    let response = project.send(&request(&server)).await;
    assert_eq!(super::body_text(&response).await, "Bearer pretend");
    assert_eq!(server.paths(), ["/resource"]);
}
