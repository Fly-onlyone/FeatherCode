use std::net::IpAddr;

use http::Uri;
use hyper_util::client::proxy::matcher::Matcher;

use crate::client::ProxyChoice;
use crate::encoding::Target;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProxyKind {
    Http,
    Https,
    Socks4,
    Socks5,
}

#[derive(Clone, Debug)]
pub(crate) struct ProxyServer {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    /// The value of `Proxy-Authorization`.
    pub authorization: Option<http::HeaderValue>,
    /// User and password for SOCKS.
    pub credentials: Option<(String, String)>,
}

impl ProxyServer {
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Finds the proxy the way the client of the IDE does: the address from the settings, else the
/// environment, else the setting of the system. A server on this computer is always asked
/// directly, because a proxy elsewhere can't reach it.
pub(crate) fn find_proxy(choice: &ProxyChoice, target: &Target) -> Option<ProxyServer> {
    if is_loopback(target.host_without_brackets()) {
        return None;
    }
    let matcher = match choice {
        ProxyChoice::Direct => return None,
        ProxyChoice::Url(url) => Matcher::builder()
            .all(url.as_str())
            .no(no_proxy_variable())
            .build(),
        ProxyChoice::System => system_matcher(target.host_without_brackets())?,
    };
    let uri = Uri::builder()
        .scheme(target.scheme.as_str())
        .authority(target.authority())
        .path_and_query("/")
        .build()
        .ok()?;
    let found = matcher.intercept(&uri)?;
    let kind = match found.uri().scheme_str()? {
        "https" => ProxyKind::Https,
        "socks4" | "socks4a" => ProxyKind::Socks4,
        "socks5" | "socks5h" => ProxyKind::Socks5,
        _ => ProxyKind::Http,
    };
    let usual_port = match kind {
        ProxyKind::Http => 80,
        ProxyKind::Https => 443,
        ProxyKind::Socks4 | ProxyKind::Socks5 => 1080,
    };
    Some(ProxyServer {
        host: found.uri().host()?.trim_matches(['[', ']']).to_string(),
        port: found.uri().port_u16().unwrap_or(usual_port),
        kind,
        authorization: found.basic_auth().cloned(),
        credentials: found
            .raw_auth()
            .map(|(user, password)| (user.to_string(), password.to_string())),
    })
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn no_proxy_variable() -> String {
    first_variable(&["NO_PROXY", "no_proxy"]).unwrap_or_default()
}

fn first_variable(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .filter(|value| !value.is_empty())
}

#[cfg(not(windows))]
fn system_matcher(_host: &str) -> Option<Matcher> {
    Some(Matcher::from_env())
}

#[cfg(windows)]
fn system_matcher(host: &str) -> Option<Matcher> {
    const NAMES: &[&str] = &["ALL_PROXY", "HTTPS_PROXY", "HTTP_PROXY"];
    if NAMES.iter().any(|name| first_variable(&[*name]).is_some()) {
        return Some(Matcher::from_env());
    }
    let settings = windows_registry::CURRENT_USER
        .open("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
        .ok()?;
    if settings.get_u32("ProxyEnable").unwrap_or(0) != 1 {
        return None;
    }
    let server = settings.get_string("ProxyServer").ok()?;
    let exceptions = settings.get_string("ProxyOverride").unwrap_or_default();
    windows_matcher(&server, &exceptions, host)
}

/// `server` is one address, or a list such as `http=proxy:80;https=proxy:443`. `exceptions` are
/// patterns with `*`, and `<local>` stands for names without a dot.
#[cfg(any(windows, test))]
fn windows_matcher(server: &str, exceptions: &str, host: &str) -> Option<Matcher> {
    let is_excepted = exceptions
        .split(';')
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty())
        .any(|pattern| {
            if pattern == "<local>" {
                !host.contains('.')
            } else {
                matches_pattern(&pattern.to_ascii_lowercase(), &host.to_ascii_lowercase())
            }
        });
    if is_excepted {
        return None;
    }
    let mut builder = Matcher::builder();
    if server.contains('=') {
        for entry in server.split(';') {
            let Some((protocol, address)) = entry.split_once('=') else {
                continue;
            };
            let address = address.trim().to_string();
            match protocol.trim().to_ascii_lowercase().as_str() {
                "http" => builder = builder.http(address),
                "https" => builder = builder.https(address),
                "socks" => builder = builder.all(format!("socks5h://{address}")),
                _ => {}
            }
        }
    } else {
        builder = builder.all(server.trim());
    }
    Some(builder.build())
}

#[cfg(any(windows, test))]
fn matches_pattern(pattern: &str, text: &str) -> bool {
    let mut pieces = pattern.split('*');
    let first = pieces.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let mut pieces: Vec<&str> = pieces.collect();
    let Some(last) = pieces.pop() else {
        return rest.is_empty();
    };
    for piece in pieces {
        match rest.find(piece) {
            Some(index) => rest = &rest[index + piece.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy_for(matcher: Option<Matcher>, url: &str) -> Option<String> {
        Some(matcher?.intercept(&url.parse().unwrap())?.uri().to_string())
    }

    #[test]
    fn reads_the_forms_of_the_windows_setting() {
        let one = |host| windows_matcher("proxy.test:8080", "*.corp.test;10.*;<local>", host);
        assert_eq!(
            proxy_for(one("example.test"), "https://example.test/"),
            Some("http://proxy.test:8080/".to_string())
        );
        for host in ["a.corp.test", "10.1.2.3", "intranet"] {
            assert!(one(host).is_none(), "{host}");
        }
        assert!(one("corp.test").is_some());

        let list = "http=plain.test:80;https=secure.test:443;socks=socks.test:1080";
        assert_eq!(
            proxy_for(windows_matcher(list, "", "x.test"), "http://x.test/"),
            Some("http://plain.test:80/".to_string())
        );
        assert_eq!(
            proxy_for(windows_matcher(list, "", "x.test"), "https://x.test/"),
            Some("http://secure.test:443/".to_string())
        );
    }

    #[test]
    fn servers_on_this_computer_need_no_proxy() {
        for host in ["localhost", "api.localhost", "127.0.0.1", "::1"] {
            assert!(is_loopback(host), "{host}");
        }
        assert!(!is_loopback("localhost.example.test"));
    }
}
