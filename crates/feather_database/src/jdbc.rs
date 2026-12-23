//! Reads and changes the JDBC URLs that JetBrains IDEs store. The parts Feather does not change,
//! unknown parameters among them, stay exactly as they were.

use crate::{Engine, HostAddress, Location, Password, TlsMode};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use std::{borrow::Cow, fmt, path::PathBuf};

const ENCODED: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'+')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'=')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b']');
const MEMORY: &str = ":memory:";
const FILE_SCHEME: &str = "file:";

#[derive(Clone, PartialEq, Eq)]
pub struct JdbcUrl {
    engine: Engine,
    /// `jdbc:postgresql:` as it was written.
    prefix: String,
    /// What is between the prefix and the `?`.
    body: String,
    parameters: Vec<Parameter>,
    location: Location,
}

#[derive(Clone, PartialEq, Eq)]
struct Parameter {
    name: String,
    /// Still percent-encoded. `None` when there was no `=`.
    value: Option<String>,
}

/// Why Feather cannot use a URL, as a sentence.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UnsupportedUrl(pub String);

impl JdbcUrl {
    pub fn parse(text: &str) -> Result<Self, UnsupportedUrl> {
        let unsupported = |reason: &str| UnsupportedUrl(reason.to_string());
        let rest = strip_prefix_ignoring_case(text, "jdbc:")
            .ok_or_else(|| unsupported("This is not a JDBC URL."))?;
        let (scheme, rest) = rest
            .split_once(':')
            .ok_or_else(|| unsupported("The JDBC URL names no database system."))?;
        let engine = match scheme.to_ascii_lowercase().as_str() {
            "postgresql" => Engine::PostgreSql,
            "mysql" => Engine::MySql,
            "mariadb" => Engine::MariaDb,
            "sqlite" => Engine::Sqlite,
            _ => {
                return Err(UnsupportedUrl(format!(
                    "Feather does not support {scheme} databases yet."
                )));
            }
        };
        let (body, query) = match rest.split_once('?') {
            Some((body, query)) => (body, Some(query)),
            None => (rest, None),
        };
        let location = if engine == Engine::Sqlite {
            parse_file(body)?
        } else {
            parse_server(engine, body)?
        };
        Ok(Self {
            engine,
            prefix: text
                .get(..text.len() - rest.len())
                .unwrap_or_default()
                .to_string(),
            body: body.to_string(),
            parameters: query
                .into_iter()
                .flat_map(|query| query.split('&'))
                .map(|parameter| match parameter.split_once('=') {
                    Some((name, value)) => Parameter {
                        name: name.to_string(),
                        value: Some(value.to_string()),
                    },
                    None => Parameter {
                        name: parameter.to_string(),
                        value: None,
                    },
                })
                .collect(),
            location,
        })
    }

    pub fn new(engine: Engine, location: Location) -> Self {
        let scheme = match engine {
            Engine::PostgreSql => "postgresql",
            Engine::MySql => "mysql",
            Engine::MariaDb => "mariadb",
            Engine::Sqlite => "sqlite",
        };
        Self {
            engine,
            prefix: format!("jdbc:{scheme}:"),
            body: render_location(&location, None),
            parameters: Vec::new(),
            location,
        }
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    pub fn location(&self) -> &Location {
        &self.location
    }

    pub fn set_location(&mut self, location: Location) {
        if self.location != location {
            self.body = render_location(&location, self.user_information());
            self.location = location;
        }
    }

    pub fn parameter(&self, name: &str) -> Option<String> {
        self.parameters
            .iter()
            .find(|parameter| parameter.name.eq_ignore_ascii_case(name))
            .map(|parameter| decode(parameter.value.as_deref().unwrap_or("")))
    }

    pub fn set_parameter(&mut self, name: &str, value: Option<&str>) {
        if self.parameter(name).as_deref() == value {
            return;
        }
        let Some(value) = value else {
            self.parameters
                .retain(|parameter| !parameter.name.eq_ignore_ascii_case(name));
            return;
        };
        let encoded = utf8_percent_encode(value, ENCODED).to_string();
        match self
            .parameters
            .iter_mut()
            .find(|parameter| parameter.name.eq_ignore_ascii_case(name))
        {
            Some(parameter) => parameter.value = Some(encoded),
            None => self.parameters.push(Parameter {
                name: name.to_string(),
                value: Some(encoded),
            }),
        }
    }

    /// The part before the `@`, as it was written.
    fn user_information(&self) -> Option<&str> {
        let authority = self.body.strip_prefix("//")?;
        let authority = authority.split('/').next()?;
        authority
            .rsplit_once('@')
            .map(|(information, _)| information)
    }

    pub fn user(&self) -> Option<String> {
        self.parameter("user")
            .or_else(|| {
                let information = self.user_information()?;
                Some(decode(information.split(':').next()?))
            })
            .filter(|user| !user.is_empty())
    }

    pub fn password(&self) -> Option<Password> {
        self.parameter("password")
            .or_else(|| {
                let (_, password) = self.user_information()?.split_once(':')?;
                Some(decode(password))
            })
            .filter(|password| !password.is_empty())
            .map(Password::new)
    }

    /// The same URL without a password, wherever it stood.
    pub fn without_password(&self) -> Self {
        let mut url = self.clone();
        url.parameters
            .retain(|parameter| !parameter.name.eq_ignore_ascii_case("password"));
        if let Some(information) = url.user_information().map(str::to_string)
            && let Some((user, _)) = information.split_once(':')
        {
            url.body = url.body.replacen(&information, user, 1);
        }
        url
    }

    pub fn tls_mode(&self) -> Option<TlsMode> {
        let is_true = |name: &str| {
            self.parameter(name)
                .map(|value| value.is_empty() || value.eq_ignore_ascii_case("true"))
        };
        let mode = self.parameter("sslmode").and_then(|mode| {
            Some(match mode.to_ascii_lowercase().replace('_', "-").as_str() {
                "disable" | "disabled" => TlsMode::Disable,
                "allow" | "prefer" | "preferred" => TlsMode::Prefer,
                "require" | "required" | "trust" => TlsMode::Require,
                "verify-ca" => TlsMode::VerifyAuthority,
                "verify-full" | "verify-identity" => TlsMode::VerifyFull,
                _ => return None,
            })
        });
        mode.or_else(|| match self.engine {
            Engine::PostgreSql => is_true("ssl").map(|on| {
                if on {
                    TlsMode::VerifyFull
                } else {
                    TlsMode::Prefer
                }
            }),
            Engine::MySql | Engine::MariaDb => is_true("useSSL").map(|on| {
                if !on {
                    TlsMode::Disable
                } else if is_true("verifyServerCertificate") == Some(true) {
                    TlsMode::VerifyAuthority
                } else if is_true("trustServerCertificate") == Some(true)
                    || is_true("requireSSL") == Some(true)
                {
                    TlsMode::Require
                } else if self.engine == Engine::MariaDb {
                    TlsMode::VerifyFull
                } else {
                    TlsMode::Prefer
                }
            }),
            Engine::Sqlite => None,
        })
    }

    pub fn set_tls_mode(&mut self, mode: TlsMode) {
        if self.tls_mode() == Some(mode) {
            return;
        }
        let (name, value) = match (self.engine, mode) {
            (Engine::PostgreSql, TlsMode::Disable) => ("sslmode", "disable"),
            (Engine::PostgreSql, TlsMode::Prefer) => ("sslmode", "prefer"),
            (Engine::PostgreSql, TlsMode::Require) => ("sslmode", "require"),
            (Engine::PostgreSql, TlsMode::VerifyAuthority) => ("sslmode", "verify-ca"),
            (Engine::PostgreSql, TlsMode::VerifyFull) => ("sslmode", "verify-full"),
            (Engine::MySql, TlsMode::Disable) => ("sslMode", "DISABLED"),
            (Engine::MySql, TlsMode::Prefer) => ("sslMode", "PREFERRED"),
            (Engine::MySql, TlsMode::Require) => ("sslMode", "REQUIRED"),
            (Engine::MySql, TlsMode::VerifyAuthority) => ("sslMode", "VERIFY_CA"),
            (Engine::MySql, TlsMode::VerifyFull) => ("sslMode", "VERIFY_IDENTITY"),
            // MariaDB's driver has no "prefer", so leave its default in place.
            (Engine::MariaDb, TlsMode::Prefer) => {
                self.set_parameter("sslMode", None);
                return;
            }
            (Engine::MariaDb, TlsMode::Disable) => ("sslMode", "disable"),
            (Engine::MariaDb, TlsMode::Require) => ("sslMode", "trust"),
            (Engine::MariaDb, TlsMode::VerifyAuthority) => ("sslMode", "verify-ca"),
            (Engine::MariaDb, TlsMode::VerifyFull) => ("sslMode", "verify-full"),
            (Engine::Sqlite, _) => return,
        };
        self.set_parameter(name, Some(value));
    }

    /// The URL for the file it came from. It can hold a password; [`fmt::Debug`] hides it.
    pub fn to_text(&self) -> String {
        self.render(&self.body, |parameter| {
            parameter.value.as_deref().map(Cow::Borrowed)
        })
    }

    fn render<'a>(
        &'a self,
        body: &str,
        value: impl Fn(&'a Parameter) -> Option<Cow<'a, str>>,
    ) -> String {
        let mut text = format!("{}{body}", self.prefix);
        for (index, parameter) in self.parameters.iter().enumerate() {
            text.push(if index == 0 { '?' } else { '&' });
            text.push_str(&parameter.name);
            if let Some(value) = value(parameter) {
                text.push('=');
                text.push_str(&value);
            }
        }
        text
    }
}

impl fmt::Debug for JdbcUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let body = match self.user_information() {
            Some(information) => self.body.replacen(information, "***", 1),
            None => self.body.clone(),
        };
        formatter.write_str(&self.render(&body, |parameter| {
            let name = parameter.name.to_ascii_lowercase();
            let is_secret = ["password", "pwd", "secret", "token", "key"]
                .iter()
                .any(|secret| name.contains(secret));
            if is_secret {
                Some(Cow::Borrowed("***"))
            } else {
                parameter.value.as_deref().map(Cow::Borrowed)
            }
        }))
    }
}

fn strip_prefix_ignoring_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|start| start.eq_ignore_ascii_case(prefix))
        .and_then(|_| text.get(prefix.len()..))
}

fn decode(text: &str) -> String {
    percent_decode_str(text).decode_utf8_lossy().into_owned()
}

fn parse_file(body: &str) -> Result<Location, UnsupportedUrl> {
    let path = strip_prefix_ignoring_case(body, FILE_SCHEME).unwrap_or(body);
    if path.is_empty() || path == MEMORY {
        return Ok(Location::Memory);
    }
    if path.starts_with(':') {
        return Err(UnsupportedUrl(
            "Feather opens SQLite databases from files only.".to_string(),
        ));
    }
    let path = if path.len() == body.len() {
        path.to_string()
    } else {
        decode(path)
    };
    Ok(Location::File(PathBuf::from(path)))
}

fn parse_server(engine: Engine, body: &str) -> Result<Location, UnsupportedUrl> {
    let Some(rest) = body.strip_prefix("//") else {
        // `jdbc:postgresql:shop` is the database `shop` on this computer.
        let database = body.trim_start_matches('/');
        if engine != Engine::PostgreSql || database.contains([':', '/']) {
            return Err(UnsupportedUrl(
                "Feather does not support this form of JDBC URL.".to_string(),
            ));
        }
        return Ok(Location::Server {
            hosts: vec![HostAddress::new("localhost", None)],
            database: Some(decode(database)).filter(|database| !database.is_empty()),
        });
    };
    let (authority, database) = match rest.split_once('/') {
        Some((authority, database)) => (authority, decode(database)),
        None => (rest, String::new()),
    };
    let hosts = authority
        .rsplit_once('@')
        .map_or(authority, |(_, hosts)| hosts);
    if hosts.contains('(') {
        return Err(UnsupportedUrl(
            "Feather does not support this form of JDBC URL.".to_string(),
        ));
    }
    Ok(Location::Server {
        hosts: hosts.split(',').map(parse_host).collect::<Result<_, _>>()?,
        database: Some(database).filter(|database| !database.is_empty()),
    })
}

fn parse_host(text: &str) -> Result<HostAddress, UnsupportedUrl> {
    let (host, port) = match text.strip_prefix('[') {
        Some(rest) => {
            let (host, port) = rest
                .split_once(']')
                .ok_or_else(|| UnsupportedUrl("The IPv6 address in the URL has no “]”.".into()))?;
            (host, port.strip_prefix(':'))
        }
        None => match text.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (text, None),
        },
    };
    let port = port
        .filter(|port| !port.is_empty())
        .map(|port| {
            port.parse::<u16>()
                .map_err(|_| UnsupportedUrl("The port in the URL is not a number.".into()))
        })
        .transpose()?;
    let host = if host.is_empty() { "localhost" } else { host };
    Ok(HostAddress::new(host, port))
}

fn render_location(location: &Location, user_information: Option<&str>) -> String {
    match location {
        Location::Memory => MEMORY.to_string(),
        Location::File(path) => path.to_string_lossy().into_owned(),
        Location::Server { hosts, database } => {
            let hosts: Vec<String> = hosts
                .iter()
                .map(|address| {
                    let host = if address.host.contains(':') {
                        format!("[{}]", address.host)
                    } else {
                        address.host.clone()
                    };
                    match address.port {
                        Some(port) => format!("{host}:{port}"),
                        None => host,
                    }
                })
                .collect();
            let user_information = user_information
                .map(|information| format!("{information}@"))
                .unwrap_or_default();
            format!(
                "//{user_information}{}/{}",
                hosts.join(","),
                utf8_percent_encode(database.as_deref().unwrap_or(""), ENCODED)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(host: &str, port: Option<u16>, database: Option<&str>) -> Location {
        Location::Server {
            hosts: vec![HostAddress::new(host, port)],
            database: database.map(str::to_string),
        }
    }

    #[test]
    fn urls_of_every_engine() {
        for (text, engine, location) in [
            (
                "jdbc:postgresql://db.example.com:5433/shop?sslmode=require&x=1",
                Engine::PostgreSql,
                server("db.example.com", Some(5433), Some("shop")),
            ),
            (
                "jdbc:postgresql:shop",
                Engine::PostgreSql,
                server("localhost", None, Some("shop")),
            ),
            (
                "jdbc:postgresql://[::1]:5432/",
                Engine::PostgreSql,
                server("::1", Some(5432), None),
            ),
            (
                "jdbc:postgresql://h/a%20b",
                Engine::PostgreSql,
                server("h", None, Some("a b")),
            ),
            ("jdbc:mysql://h", Engine::MySql, server("h", None, None)),
            (
                "JDBC:mariadb://h:3307/shop?useSsl",
                Engine::MariaDb,
                server("h", Some(3307), Some("shop")),
            ),
            (
                "jdbc:sqlite:C:\\data\\shop.db?foreign_keys=on",
                Engine::Sqlite,
                Location::File("C:\\data\\shop.db".into()),
            ),
            ("jdbc:sqlite::memory:", Engine::Sqlite, Location::Memory),
            ("jdbc:sqlite:", Engine::Sqlite, Location::Memory),
            (
                "jdbc:sqlite:file:a%20b.db?mode=ro",
                Engine::Sqlite,
                Location::File("a b.db".into()),
            ),
        ] {
            let url = JdbcUrl::parse(text).unwrap();
            assert_eq!(url.engine(), engine, "{text}");
            assert_eq!(url.location(), &location, "{text}");
            assert_eq!(url.to_text(), text);
        }
    }

    #[test]
    fn several_hosts() {
        let url = JdbcUrl::parse("jdbc:postgresql://a:1,b/shop").unwrap();
        assert_eq!(
            url.location(),
            &Location::Server {
                hosts: vec![HostAddress::new("a", Some(1)), HostAddress::new("b", None)],
                database: Some("shop".into()),
            }
        );
    }

    #[test]
    fn urls_that_are_not_supported() {
        for text in [
            "jdbc:oracle:thin:@h:1521:x",
            "jdbc:mysql:loadbalance://a,b/c",
            "jdbc:mysql://(host=a)/b",
            "jdbc:postgresql://h:port/x",
            "jdbc:sqlite::resource:a.db",
            "postgresql://h/x",
            "",
        ] {
            assert!(JdbcUrl::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_change_keeps_what_feather_does_not_know() {
        let mut url = JdbcUrl::parse(
            "jdbc:postgresql://h:1/a?ApplicationName=x%26y&sslmode=require&flag&targetServerType=any",
        )
        .unwrap();
        url.set_location(server("other", None, Some("b/c")));
        url.set_tls_mode(TlsMode::VerifyFull);
        assert_eq!(
            url.to_text(),
            "jdbc:postgresql://other/b%2Fc?ApplicationName=x%26y&sslmode=verify-full&flag&targetServerType=any"
        );
        url.set_parameter("flag", None);
        url.set_parameter("options", Some("-c a=b"));
        assert_eq!(
            url.to_text(),
            "jdbc:postgresql://other/b%2Fc?ApplicationName=x%26y&sslmode=verify-full&targetServerType=any&options=-c%20a%3Db"
        );
        assert_eq!(JdbcUrl::parse(&url.to_text()).unwrap(), url);
    }

    #[test]
    fn a_new_url() {
        let mut url = JdbcUrl::new(Engine::MySql, server("::1", Some(3306), Some("shop")));
        url.set_tls_mode(TlsMode::Disable);
        assert_eq!(
            url.to_text(),
            "jdbc:mysql://[::1]:3306/shop?sslMode=DISABLED"
        );
    }

    #[test]
    fn tls_modes_of_every_driver() {
        for (text, mode) in [
            ("jdbc:postgresql://h/d", None),
            ("jdbc:postgresql://h/d?ssl=true", Some(TlsMode::VerifyFull)),
            (
                "jdbc:postgresql://h/d?sslmode=verify-ca",
                Some(TlsMode::VerifyAuthority),
            ),
            ("jdbc:mysql://h/d?useSSL=false", Some(TlsMode::Disable)),
            ("jdbc:mysql://h/d?useSSL=true", Some(TlsMode::Prefer)),
            (
                "jdbc:mysql://h/d?sslMode=VERIFY_IDENTITY",
                Some(TlsMode::VerifyFull),
            ),
            ("jdbc:mariadb://h/d?sslMode=trust", Some(TlsMode::Require)),
        ] {
            assert_eq!(JdbcUrl::parse(text).unwrap().tls_mode(), mode, "{text}");
        }
        for engine in [Engine::PostgreSql, Engine::MySql] {
            for mode in TlsMode::ALL {
                let mut url = JdbcUrl::new(engine, server("h", None, None));
                url.set_tls_mode(mode);
                assert_eq!(url.tls_mode(), Some(mode));
            }
        }
    }

    #[test]
    fn a_password_in_a_url_is_read_but_never_printed() {
        for text in [
            "jdbc:mysql://anna:made-up@h/d",
            "jdbc:postgresql://h/d?user=anna&password=made-up",
        ] {
            let mut url = JdbcUrl::parse(text).unwrap();
            assert_eq!(url.user().as_deref(), Some("anna"));
            assert_eq!(url.password(), Some(Password::new("made-up")));
            assert!(!format!("{url:?}").contains("made-up"));
            url.set_location(server("other", None, Some("d")));
            assert_eq!(url.password(), Some(Password::new("made-up")));
            let clean = url.without_password();
            assert_eq!(clean.password(), None);
            assert_eq!(clean.user().as_deref(), Some("anna"));
            assert!(!clean.to_text().contains("made-up"), "{}", clean.to_text());
        }
    }
}
