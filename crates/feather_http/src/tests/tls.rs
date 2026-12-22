use pretty_assertions::assert_eq;

use super::server::{Server, ok, reply, server_config, tls_config};
use super::{Answers, Project, body_text, settings};
use crate::{CertificateCheck, ClientSettings, HttpError, RootCertificates};

const NO_CHECK: &str = r#"{"dev": {"SSLConfiguration": {"verifyHostCertificate": false}}}"#;

fn other_config() -> rustls::ServerConfig {
    tls_config(
        include_bytes!("../../test_data/other.pem"),
        include_bytes!("../../test_data/other.key"),
        false,
    )
}

#[tokio::test]
async fn accepts_a_certificate_of_a_known_authority() {
    let server = Server::start_tls(server_config(), |_| ok("secure")).await;
    let project = Project::new();
    let response = project.send(&format!("GET {}\n", server.url("/"))).await;
    assert_eq!(body_text(&response).await, "secure");
    assert_eq!(response.certificate(), CertificateCheck::Accepted);
    assert!(response.timing().tls.is_some());
}

#[tokio::test]
async fn refuses_an_unknown_authority_and_another_host() {
    let server = Server::start_tls(server_config(), |_| ok("")).await;
    let nobody = Project::with(
        ClientSettings {
            root_certificates: RootCertificates::Only(Vec::new()),
            ..settings()
        },
        None,
    );
    let error = nobody
        .send_error(&format!("GET {}\n", server.url("/")))
        .await;
    assert!(matches!(error, HttpError::Certificate { .. }), "{error}");
    assert!(error.to_string().contains("authority"), "{error}");

    let other = Server::start_tls(other_config(), |_| ok("")).await;
    let error = Project::new()
        .send_error(&format!("GET {}\n", other.url("/")))
        .await;
    assert!(error.to_string().contains("another host"), "{error}");
    assert!(server.received().is_empty());
    assert!(other.received().is_empty());
}

#[tokio::test]
async fn the_private_file_can_except_the_host_of_the_request_only() {
    let other = Server::start_tls(other_config(), |_| ok("unchecked")).await;
    let location = other.url("/there");
    let first = Server::start_tls(other_config(), move |received| match received.path() {
        "/away" => reply("302 Found", &format!("Location: {location}\r\n"), ""),
        _ => ok("unchecked"),
    })
    .await;

    // In the public file, the setting is an ordinary variable.
    let mut project = Project::new();
    project.write("http-client.env.json", NO_CHECK);
    project.environment = Some("dev".to_string());
    let error = project
        .send_error(&format!("GET {}\n", first.url("/")))
        .await;
    assert!(matches!(error, HttpError::Certificate { .. }), "{error}");

    project.private_environment(NO_CHECK);
    let response = project.send(&format!("GET {}\n", first.url("/"))).await;
    assert_eq!(body_text(&response).await, "unchecked");
    assert_eq!(response.certificate(), CertificateCheck::Skipped);

    let error = project
        .send_error(&format!("GET {}\n", first.url("/away")))
        .await;
    assert!(matches!(error, HttpError::Certificate { .. }), "{error}");
    assert!(other.received().is_empty());
}

#[tokio::test]
async fn shows_the_certificate_of_the_client() {
    let server = Server::start_tls(
        tls_config(
            include_bytes!("../../test_data/server.pem"),
            include_bytes!("../../test_data/server.key"),
            true,
        ),
        |_| ok("known client"),
    )
    .await;
    let mut project = Project::new();
    for (name, content) in [
        (
            "client.pem",
            include_bytes!("../../test_data/client.pem").as_slice(),
        ),
        (
            "client.key",
            include_bytes!("../../test_data/client.key").as_slice(),
        ),
        (
            "client.der",
            include_bytes!("../../test_data/client.der").as_slice(),
        ),
        (
            "client-key.der",
            include_bytes!("../../test_data/client-key.der").as_slice(),
        ),
        (
            "client-encrypted.key",
            include_bytes!("../../test_data/client-encrypted.key").as_slice(),
        ),
        (
            "client.p12",
            include_bytes!("../../test_data/client.p12").as_slice(),
        ),
        (
            "client-legacy.p12",
            include_bytes!("../../test_data/client-legacy.p12").as_slice(),
        ),
    ] {
        project.write(&format!("keys/{name}"), content);
    }
    let text = format!("GET {}\n", server.url("/"));

    let error = project.send_error(&text).await;
    assert!(
        matches!(error, HttpError::Connection { .. } | HttpError::Tls { .. }),
        "{error}"
    );

    let answers = Answers {
        passphrase: Some("open-sesame".to_string()),
        ..Answers::default()
    };
    for ssl in [
        r#""clientCertificate": "keys/client.pem", "clientCertificateKey": "keys/client.key""#,
        r#""clientCertificate": "keys/client.der", "clientCertificateKey": {"path": "keys/client-key.der", "format": "DER"}"#,
        r#""clientCertificate": "keys/client.pem", "clientCertificateKey": "keys/client-encrypted.key", "hasCertificatePassphrase": true"#,
        r#""clientCertificate": "keys/client.p12", "hasCertificatePassphrase": true"#,
        r#""clientCertificate": {"path": "keys/client-legacy.p12", "format": "P12"}, "hasCertificatePassphrase": true"#,
    ] {
        project.private_environment(&format!("{{\"dev\": {{\"SSLConfiguration\": {{{ssl}}}}}}}"));
        let report = project.run_with(&text, &answers).await.unwrap();
        let response = report.results[0]
            .response
            .as_ref()
            .unwrap_or_else(|error| panic!("{ssl}: {error}"));
        assert_eq!(body_text(response).await, "known client");
        assert!(server.received().last().unwrap().has_client_certificate);
    }
}

#[tokio::test]
async fn asks_again_for_a_wrong_passphrase() {
    let server = Server::start_tls(server_config(), |_| ok("")).await;
    let mut project = Project::new();
    project.write(
        "client.p12",
        include_bytes!("../../test_data/client.p12").as_slice(),
    );
    project.private_environment(
        r#"{"dev": {"SSLConfiguration": {"clientCertificate": "client.p12", "hasCertificatePassphrase": true}}}"#,
    );
    let text = format!("GET {}\n", server.url("/"));
    let error = project.send_error(&text).await.to_string();
    assert!(error.contains("passphrase"), "{error}");
    for (passphrase, works) in [("wrong", false), ("open-sesame", true)] {
        let answers = Answers {
            passphrase: Some(passphrase.to_string()),
            ..Answers::default()
        };
        let report = project.run_with(&text, &answers).await.unwrap();
        assert_eq!(report.results[0].response.is_ok(), works, "{passphrase}");
    }
    // Known now, so nobody is asked.
    project.send(&text).await;
    assert_eq!(server.received().len(), 2);
}
