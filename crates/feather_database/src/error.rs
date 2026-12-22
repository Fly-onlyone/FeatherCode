use std::{fmt, io};

pub type Result<T, E = DatabaseError> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    HostNotFound,
    /// The computer answers, but no server listens at the port, or the network does not reach it.
    Unreachable,
    TimedOut,
    /// The server refused the user name or the password, or it wants one.
    WrongPassword,
    DatabaseNotFound,
    Tls,
    Ssh,
    FileMissing,
    FileLocked,
    NotADatabase,
    AccessDenied,
    ReadOnly,
    ConnectionLost,
    Cancelled,
    /// The settings of the data source do not make sense together.
    Settings,
    /// Feather cannot do this, although the server could.
    Unsupported,
    /// The server refused the statement. The message is the server's.
    Statement,
    /// Writing the exported file, or another problem on this computer.
    Local,
}

/// A failure as a plain sentence. It can quote the data of the user, as servers do in messages such
/// as "Key (email)=(…) already exists", so it belongs on the screen and never in a log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseError {
    pub kind: ErrorKind,
    pub message: String,
    /// `SQLSTATE` or the number of the server's error.
    pub code: Option<String>,
    pub detail: Option<String>,
    pub hint: Option<String>,
    /// Where the server saw the error, in bytes from the start of the statement.
    pub position: Option<usize>,
}

impl DatabaseError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            code: None,
            detail: None,
            hint: None,
            position: None,
        }
    }

    pub(crate) fn with_detail(mut self, detail: impl fmt::Display) -> Self {
        self.detail = Some(detail.to_string()).filter(|detail| !detail.is_empty());
        self
    }

    pub(crate) fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "The statement was cancelled.")
    }

    pub(crate) fn connection_lost() -> Self {
        Self::new(
            ErrorKind::ConnectionLost,
            "The connection to the server was lost.",
        )
    }

    pub(crate) fn timed_out(address: &str) -> Self {
        Self::new(
            ErrorKind::TimedOut,
            format!("{address} did not answer in time. A firewall may block the way."),
        )
    }

    pub(crate) fn local(action: &str, error: impl fmt::Display) -> Self {
        Self::new(ErrorKind::Local, format!("{action} failed: {error}"))
    }

    /// A failure of the network while connecting to `address`.
    pub(crate) fn connecting(address: &str, error: &io::Error) -> Self {
        if let Some(error) = tls_error(error) {
            return Self::tls(address, error);
        }
        match error.kind() {
            io::ErrorKind::ConnectionRefused => Self::new(
                ErrorKind::Unreachable,
                format!(
                    "Nothing listens at {address}. Check the port, and whether the server is running."
                ),
            ),
            io::ErrorKind::TimedOut => Self::timed_out(address),
            io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => Self::new(
                ErrorKind::Unreachable,
                format!("There is no way to {address} from this network."),
            ),
            io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof => Self::new(
                ErrorKind::ConnectionLost,
                format!("{address} closed the connection."),
            ),
            _ => Self::new(
                ErrorKind::Unreachable,
                format!("Connecting to {address} failed."),
            )
            .with_detail(error),
        }
    }

    pub(crate) fn tls(address: &str, error: &rustls::Error) -> Self {
        use rustls::CertificateError as Certificate;
        let message = match error {
            rustls::Error::InvalidCertificate(certificate) => match certificate {
                Certificate::NotValidForName | Certificate::NotValidForNameContext { .. } => {
                    format!("The certificate of {address} belongs to another host.")
                }
                Certificate::Expired | Certificate::ExpiredContext { .. } => {
                    format!("The certificate of {address} has expired.")
                }
                Certificate::NotValidYet | Certificate::NotValidYetContext { .. } => {
                    format!("The certificate of {address} is not valid yet.")
                }
                Certificate::UnknownIssuer => format!(
                    "The certificate of {address} does not come from an authority this computer trusts. Choose the certificate file of the authority, or another TLS mode."
                ),
                _ => format!("The certificate of {address} is not valid."),
            },
            _ => format!("The encrypted connection to {address} could not be set up."),
        };
        Self::new(ErrorKind::Tls, message).with_detail(error)
    }
}

impl fmt::Display for DatabaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DatabaseError {}

/// The TLS failure inside an input/output error, where tokio-rustls puts it.
pub(crate) fn tls_error(error: &io::Error) -> Option<&rustls::Error> {
    let inner = error.get_ref()?;
    inner.downcast_ref::<rustls::Error>().or_else(|| {
        inner
            .downcast_ref::<io::Error>()
            .and_then(|error| error.get_ref()?.downcast_ref::<rustls::Error>())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_failures_are_sentences() {
        let error = |kind| DatabaseError::connecting("db:5432", &io::Error::from(kind));
        assert_eq!(
            error(io::ErrorKind::ConnectionRefused).message,
            "Nothing listens at db:5432. Check the port, and whether the server is running."
        );
        assert_eq!(error(io::ErrorKind::TimedOut).kind, ErrorKind::TimedOut);
        assert_eq!(
            error(io::ErrorKind::ConnectionReset).kind,
            ErrorKind::ConnectionLost
        );
    }

    #[test]
    fn a_tls_failure_is_found_inside_other_errors() {
        let inner = io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
        );
        let error = DatabaseError::connecting("db", &io::Error::other(inner));
        assert_eq!(error.kind, ErrorKind::Tls);
        assert!(error.message.contains("does not come from an authority"));
    }
}
