use crate::{
    ConnectionSettings, DatabaseError, ErrorKind, HostAddress, error::Result, ssh::SshTunnel,
};
use std::net::IpAddr;

/// The way to one host of a data source, directly or through a tunnel.
pub(crate) struct Route {
    /// The name the certificate of the server must have, also behind a tunnel.
    pub server_name: String,
    /// Where to connect to when that is not `server_name`.
    pub address: Option<IpAddr>,
    pub port: u16,
    /// For messages.
    pub label: String,
    pub tunnel: Option<SshTunnel>,
}

impl Route {
    pub async fn find(settings: &ConnectionSettings, host: &HostAddress) -> Result<Self> {
        let port = host
            .port
            .or(settings.engine.default_port())
            .unwrap_or_default();
        let label = format!("{}:{port}", host.host);
        if let Some(ssh) = &settings.ssh {
            let tunnel = SshTunnel::open(ssh, host, port).await?;
            return Ok(Self {
                server_name: host.host.clone(),
                address: Some(IpAddr::from([127, 0, 0, 1])),
                port: tunnel.local_port,
                label: format!("{label} behind {}", ssh.host),
                tunnel: Some(tunnel),
            });
        }
        // The drivers look the name up themselves, but their errors do not say that this failed.
        let is_known = tokio::net::lookup_host((host.host.as_str(), port))
            .await
            .is_ok_and(|mut addresses| addresses.next().is_some());
        if !is_known {
            return Err(DatabaseError::new(
                ErrorKind::HostNotFound,
                format!(
                    "The host {} was not found. Check its name and your network.",
                    host.host
                ),
            ));
        }
        Ok(Self {
            server_name: host.host.clone(),
            address: None,
            port,
            label,
            tunnel: None,
        })
    }
}

/// Whether the next host of the list may do better.
pub(crate) fn is_worth_another_host(error: &DatabaseError) -> bool {
    matches!(
        error.kind,
        ErrorKind::HostNotFound
            | ErrorKind::Unreachable
            | ErrorKind::TimedOut
            | ErrorKind::ConnectionLost
    )
}

pub(crate) fn describe_hosts(settings: &ConnectionSettings) -> String {
    match settings.hosts() {
        Ok(hosts) => hosts
            .iter()
            .map(|host| host.host.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        Err(_) => "The server".to_string(),
    }
}
