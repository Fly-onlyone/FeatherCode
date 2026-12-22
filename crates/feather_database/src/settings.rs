use crate::{DatabaseError, Engine, ErrorKind};
use std::{fmt, path::PathBuf, time::Duration};

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_KEEP_ALIVE: Duration = Duration::from_secs(240);

/// Everything a connection needs, apart from the password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionSettings {
    pub engine: Engine,
    pub location: Location,
    pub user: Option<String>,
    pub tls: TlsSettings,
    pub ssh: Option<SshSettings>,
    /// The session itself refuses to write, not only the user interface.
    pub read_only: bool,
    /// The time zone that `timestamptz` and `TIMESTAMP` values are shown in. `None` leaves what the
    /// server has set.
    pub time_zone: Option<String>,
    pub connect_timeout: Duration,
    /// PostgreSQL: the schemas that a name without a schema is looked up in. Empty leaves what the
    /// server has set.
    pub search_path: Vec<String>,
    /// How often an idle connection sends something, so that a firewall does not drop it.
    pub keep_alive: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    Server {
        /// Tried in this order.
        hosts: Vec<HostAddress>,
        database: Option<String>,
    },
    File(PathBuf),
    /// A database that only this connection sees and that ends with it.
    Memory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostAddress {
    pub host: String,
    pub port: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    Disable,
    Prefer,
    Require,
    VerifyAuthority,
    VerifyFull,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsSettings {
    pub mode: TlsMode,
    /// Replaces the certificate authorities of the system.
    pub authority_file: Option<PathBuf>,
    pub client_certificate_file: Option<PathBuf>,
    pub client_key_file: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshSettings {
    /// The `id` in `sshConfigs.xml`. `None` for a tunnel that is written into the data source, as
    /// old versions of the JetBrains IDEs did, and for a new one.
    pub config_id: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub key_file: Option<PathBuf>,
}

/// A password that does not show up in a log or an error by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl Password {
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Password(***)")
    }
}

impl TlsMode {
    pub const ALL: [Self; 5] = [
        Self::Disable,
        Self::Prefer,
        Self::Require,
        Self::VerifyAuthority,
        Self::VerifyFull,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Disable => "Off",
            Self::Prefer => "If the server has it",
            Self::Require => "Encrypted, server not checked",
            Self::VerifyAuthority => "Certificate checked, host name not",
            Self::VerifyFull => "Certificate and host name checked",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Disable => "Nothing is encrypted. Anyone on the way can read the data.",
            Self::Prefer => {
                "Encrypted when the server can do it, and in plain text when it cannot. Nobody checks who answers, so this does not stop an attacker."
            }
            Self::Require => {
                "Always encrypted, but any certificate is accepted. An attacker on the way can pretend to be the server."
            }
            Self::VerifyAuthority => {
                "The certificate must come from a trusted authority. It may belong to another host."
            }
            Self::VerifyFull => {
                "The certificate must come from a trusted authority and belong to this host. This is the only mode that is safe on a network you do not trust."
            }
        }
    }

    pub fn verifies_server(self) -> bool {
        matches!(self, Self::VerifyAuthority | Self::VerifyFull)
    }
}

impl TlsSettings {
    pub fn new(mode: TlsMode) -> Self {
        Self {
            mode,
            authority_file: None,
            client_certificate_file: None,
            client_key_file: None,
        }
    }
}

impl HostAddress {
    pub fn new(host: impl Into<String>, port: Option<u16>) -> Self {
        Self {
            host: host.into(),
            port,
        }
    }

    pub(crate) fn is_loopback(&self) -> bool {
        self.host.eq_ignore_ascii_case("localhost")
            || self
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    }
}

impl ConnectionSettings {
    /// Settings for a new data source: a server elsewhere must prove who it is, unless the user
    /// chooses otherwise.
    pub fn new(engine: Engine, location: Location) -> Self {
        let is_elsewhere = match &location {
            Location::Server { hosts, .. } => hosts.iter().any(|host| !host.is_loopback()),
            Location::File(_) | Location::Memory => false,
        };
        Self {
            engine,
            location,
            user: None,
            tls: TlsSettings::new(if is_elsewhere {
                TlsMode::VerifyFull
            } else {
                TlsMode::Prefer
            }),
            ssh: None,
            read_only: false,
            time_zone: None,
            search_path: Vec::new(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            keep_alive: Some(DEFAULT_KEEP_ALIVE),
        }
    }

    pub(crate) fn hosts(&self) -> Result<&[HostAddress], DatabaseError> {
        match &self.location {
            Location::Server { hosts, .. } if !hosts.is_empty() => Ok(hosts),
            _ => Err(DatabaseError::new(
                ErrorKind::Settings,
                format!("The {} data source has no host.", self.engine.name()),
            )),
        }
    }

    pub(crate) fn database(&self) -> Option<&str> {
        match &self.location {
            Location::Server { database, .. } => database.as_deref(),
            Location::File(_) | Location::Memory => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_is_never_printed() {
        let password = Password::new("made-up-secret");
        assert!(!format!("{password:?}").contains("secret"));
    }

    #[test]
    fn a_new_data_source_elsewhere_checks_the_server() {
        let settings = |host: &str| {
            ConnectionSettings::new(
                Engine::PostgreSql,
                Location::Server {
                    hosts: vec![HostAddress::new(host, None)],
                    database: None,
                },
            )
        };
        assert_eq!(settings("db.example.com").tls.mode, TlsMode::VerifyFull);
        assert_eq!(settings("localhost").tls.mode, TlsMode::Prefer);
        assert_eq!(settings("127.0.0.1").tls.mode, TlsMode::Prefer);
    }
}
