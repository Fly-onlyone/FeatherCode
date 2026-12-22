//! Passwords live in the credential store of the system (Windows Credential Manager), under the id
//! of the data source and its server. They are never written into a file of the project.

use crate::{ConnectionSettings, Location, Password};
use anyhow::{Context as _, Result};
use credentials_provider::CredentialsProvider;
use gpui::AsyncApp;

/// The id and the server both come from a file of the project. With the server in the key, a changed
/// file cannot make Feather send the password of one server to another one.
fn location(data_source_id: &str, settings: &ConnectionSettings) -> String {
    let mut location = format!("feather-database://{data_source_id}");
    if let Location::Server { hosts, .. } = &settings.location {
        for host in hosts {
            let port = host.port.or(settings.engine.default_port()).unwrap_or(0);
            location.push_str(&format!("/{}:{port}", host.host.to_lowercase()));
        }
    }
    if let Some(ssh) = &settings.ssh {
        location.push_str(&format!(
            "/ssh/{}:{}",
            ssh.host.to_lowercase(),
            ssh.port.unwrap_or(22)
        ));
    }
    location
}

/// Whether a password that is stored for one of them is also found for the other.
pub fn is_same_server(one: &ConnectionSettings, other: &ConnectionSettings) -> bool {
    location("", one) == location("", other)
}

pub async fn read_password(
    provider: &dyn CredentialsProvider,
    data_source_id: &str,
    settings: &ConnectionSettings,
    cx: &AsyncApp,
) -> Result<Option<Password>> {
    let Some((_, password)) = provider
        .read_credentials(&location(data_source_id, settings), cx)
        .await?
    else {
        return Ok(None);
    };
    // The error of `from_utf8` holds the bytes, so it goes no further.
    let password = String::from_utf8(password)
        .ok()
        .context("the stored password is not text")?;
    Ok(Some(Password::new(password)))
}

pub async fn write_password(
    provider: &dyn CredentialsProvider,
    data_source_id: &str,
    settings: &ConnectionSettings,
    user: &str,
    password: &Password,
    cx: &AsyncApp,
) -> Result<()> {
    provider
        .write_credentials(
            &location(data_source_id, settings),
            user,
            password.expose().as_bytes(),
            cx,
        )
        .await
}

pub async fn delete_password(
    provider: &dyn CredentialsProvider,
    data_source_id: &str,
    settings: &ConnectionSettings,
    cx: &AsyncApp,
) -> Result<()> {
    provider
        .delete_credentials(&location(data_source_id, settings), cx)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, HostAddress, SshSettings};
    use credentials_provider::test_support::FakeCredentialsProvider;
    use gpui::TestAppContext;

    fn server(host: &str, port: Option<u16>) -> ConnectionSettings {
        ConnectionSettings::new(
            Engine::PostgreSql,
            Location::Server {
                hosts: vec![HostAddress::new(host, port)],
                database: None,
            },
        )
    }

    #[gpui::test]
    async fn a_password_belongs_to_one_data_source_and_server(cx: &mut TestAppContext) {
        let provider = FakeCredentialsProvider::default();
        let cx = cx.to_async();
        let password = Password::new("made-up");
        let settings = server("db.example.com", None);
        write_password(&provider, "one", &settings, "anna", &password, &cx)
            .await
            .unwrap();
        let read = async |id: &str, settings: &ConnectionSettings| {
            read_password(&provider, id, settings, &cx).await.unwrap()
        };
        assert_eq!(read("one", &settings).await, Some(password.clone()));
        assert_eq!(
            read("one", &server("DB.example.com", Some(5432))).await,
            Some(password)
        );
        assert_eq!(read("two", &settings).await, None);
        assert_eq!(read("one", &server("db.example.org", None)).await, None);
        assert_eq!(
            read("one", &server("db.example.com", Some(5433))).await,
            None
        );
        let mut tunnel = settings.clone();
        tunnel.ssh = Some(SshSettings {
            config_id: None,
            host: "jump.example.org".into(),
            port: None,
            user: None,
            key_file: None,
        });
        assert_eq!(read("one", &tunnel).await, None);

        delete_password(&provider, "one", &settings, &cx)
            .await
            .unwrap();
        assert_eq!(read("one", &settings).await, None);
    }
}
