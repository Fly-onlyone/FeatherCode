use std::fmt;

use url::{Host, Url};

use crate::parser::RequestKind;
use crate::variables::Segment;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scheme {
    Http,
    Https,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// Where a request goes, in the form that is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub scheme: Scheme,
    /// ASCII, with brackets around an IPv6 address.
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

impl Target {
    /// The host, with the port unless it is the usual one.
    pub fn authority(&self) -> String {
        if self.port == self.scheme.default_port() {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn host_without_brackets(&self) -> &str {
        self.host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(&self.host)
    }

    /// Whether credentials for `other` may also go here: the same server, or the same host after
    /// the usual step from HTTP to HTTPS.
    pub fn shares_credentials_with(&self, other: &Target) -> bool {
        self.host.eq_ignore_ascii_case(&other.host)
            && ((self.scheme == other.scheme && self.port == other.port)
                || (other.scheme == Scheme::Http
                    && other.port == 80
                    && self.scheme == Scheme::Https
                    && self.port == 443))
    }

    /// The target of a `Location` header.
    pub fn redirect(&self, location: &str) -> Result<Target, String> {
        let base = Url::parse(&self.to_string()).map_err(|error| error.to_string())?;
        let url = base.join(location).map_err(|error| error.to_string())?;
        Self::from_url(&url)
    }

    pub fn from_url(url: &Url) -> Result<Target, String> {
        let scheme = match url.scheme() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            other => return Err(format!("\"{other}\" addresses can't be opened here")),
        };
        let mut path_and_query = url.path().to_string();
        if let Some(query) = url.query() {
            path_and_query.push('?');
            path_and_query.push_str(query);
        }
        Ok(Target {
            scheme,
            host: url.host_str().ok_or("the host is missing")?.to_string(),
            port: url.port().unwrap_or(scheme.default_port()),
            path_and_query,
        })
    }
}

impl fmt::Display for Target {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}://{}", self.scheme.as_str(), self.authority())?;
        // `OPTIONS *` has no path.
        if self.path_and_query != "*" {
            formatter.write_str(&self.path_and_query)?;
        }
        Ok(())
    }
}

/// The user and password of a URL such as `http://user:password@host/`.
pub(crate) type UserInformation = Option<(String, String)>;

/// Reads the address of a request line. `host_header` completes an address that is only a path.
pub(crate) fn parse_target(
    segments: &[Segment],
    host_header: Option<&str>,
    encode: bool,
    kind: RequestKind,
) -> Result<(Target, UserInformation), String> {
    let (head, query) = split_query(segments, encode);
    let head = head.trim();
    let (scheme, rest) = split_scheme(head, kind)?;

    let is_path = scheme.is_none() && (rest.starts_with('/') || rest == "*");
    let (scheme, authority, path) = if is_path {
        let host = host_header
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .ok_or("The address is only a path, so the request needs a Host header.")?;
        let (scheme, host) = split_scheme(host, kind)?;
        let host = host.split(['/', '?', '#']).next().unwrap_or_default();
        (scheme.unwrap_or(Scheme::Http), host, rest)
    } else {
        let end = rest.find(['/', '#']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        (scheme.unwrap_or(Scheme::Http), authority, path)
    };

    let (user_information, address) = match authority.rsplit_once('@') {
        Some((user, address)) => (Some(split_user_information(user)), address),
        None => (None, authority),
    };
    let (host, port) = split_port(address)?;
    if host.is_empty() {
        return Err("The address has no host.".to_string());
    }
    let host = Host::parse(host)
        .map_err(|error| format!("\"{host}\" is not a possible host: {error}."))?
        .to_string();
    let port = port.unwrap_or(scheme.default_port());

    let path = path.split('#').next().unwrap_or_default();
    let mut path_and_query = if path.is_empty() {
        "/".to_string()
    } else if encode {
        encode_path(path)
    } else {
        encode_impossible(path, true)
    };
    if let Some(query) = query {
        path_and_query.push('?');
        path_and_query.push_str(&query);
    }
    Ok((
        Target {
            scheme,
            host,
            port,
            path_and_query,
        },
        user_information,
    ))
}

/// The scheme and what follows it. `ws://` and `grpc://` are plain connections like `http://`.
fn split_scheme(text: &str, kind: RequestKind) -> Result<(Option<Scheme>, &str), String> {
    let Some((scheme, rest)) = text.split_once("://") else {
        return Ok((None, text));
    };
    if scheme.contains(['/', '?', '#']) {
        return Ok((None, text));
    }
    let scheme = scheme.to_ascii_lowercase();
    let has_sockets = matches!(kind, RequestKind::WebSocket | RequestKind::GraphQl);
    let is_grpc = kind == RequestKind::Grpc;
    let known = match scheme.as_str() {
        "http" => Some(Scheme::Http),
        "https" => Some(Scheme::Https),
        "ws" if has_sockets => Some(Scheme::Http),
        "wss" if has_sockets => Some(Scheme::Https),
        "grpc" if is_grpc => Some(Scheme::Http),
        "grpcs" if is_grpc => Some(Scheme::Https),
        _ => None,
    };
    if known.is_some() {
        return Ok((known, rest));
    }
    Err(match (kind, scheme.as_str()) {
        (RequestKind::Http, "ws" | "wss") => {
            format!("Write WEBSOCKET before an address that starts with \"{scheme}://\".")
        }
        (RequestKind::Http, "grpc" | "grpcs") => {
            format!("Write GRPC before an address that starts with \"{scheme}://\".")
        }
        _ => {
            let possible = match kind {
                RequestKind::Http | RequestKind::RSocket => "http:// and https://",
                RequestKind::WebSocket => "ws:// and wss://",
                RequestKind::GraphQl => "http://, https://, ws:// and wss://",
                RequestKind::Grpc => "grpc:// and grpcs://",
            };
            format!("The address starts with \"{scheme}://\", but only {possible} can be sent.")
        }
    })
}

fn split_port(address: &str) -> Result<(&str, Option<u16>), String> {
    let end_of_host = address.rfind(']').map_or(0, |index| index + 1);
    let Some(index) = address[end_of_host..].rfind(':') else {
        return Ok((address, None));
    };
    let (host, port) = address.split_at(end_of_host + index);
    let port = &port[1..];
    if port.is_empty() {
        return Ok((host, None));
    }
    match port.parse() {
        Ok(port) => Ok((host, Some(port))),
        Err(_) => Err(format!("\"{port}\" is not a possible port.")),
    }
}

fn split_user_information(text: &str) -> (String, String) {
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(text)
            .decode_utf8_lossy()
            .into_owned()
    };
    let (user, password) = text.split_once(':').unwrap_or((text, ""));
    (decode(user), decode(password))
}

/// Splits at the first question mark and encodes the query. The value of a variable that stands
/// behind `name=` is data, so that `&` and `=` in it do not start another parameter.
fn split_query(segments: &[Segment], encode: bool) -> (String, Option<String>) {
    let mut head = String::new();
    let mut query: Option<String> = None;
    let mut is_in_value = false;
    for segment in segments {
        let mut text = segment.text.as_str();
        if query.is_none() {
            match text.split_once('?') {
                Some((before, after)) => {
                    head.push_str(before);
                    query = Some(String::new());
                    text = after;
                }
                None => {
                    head.push_str(text);
                    continue;
                }
            }
        }
        let is_data = segment.from_variable && is_in_value;
        if !is_data {
            for character in text.chars() {
                match character {
                    '=' => is_in_value = true,
                    '&' => is_in_value = false,
                    _ => {}
                }
            }
        }
        if let Some(query) = &mut query {
            if encode {
                encode_query(text, is_data, query);
            } else {
                query.push_str(&encode_impossible(text, false));
            }
        }
    }
    (head, query)
}

fn is_unreserved(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '.' | '_' | '~' | '*')
}

/// Whether the text at the index is `%` and two hexadecimal digits.
fn is_encoded(bytes: &[u8], index: usize) -> bool {
    bytes.get(index) == Some(&b'%')
        && bytes
            .get(index + 1..index + 3)
            .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
}

fn push_encoded(character: char, target: &mut String) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut buffer = [0; 4];
    for byte in character.encode_utf8(&mut buffer).bytes() {
        target.push('%');
        target.push(char::from(DIGITS[usize::from(byte >> 4)]));
        target.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
}

fn encode_query(text: &str, is_data: bool, target: &mut String) {
    for (index, character) in text.char_indices() {
        let is_kept = is_unreserved(character)
            || character == '+'
            || (matches!(character, '&' | '=') && !is_data)
            || is_encoded(text.as_bytes(), index);
        if is_kept {
            target.push(character);
        } else {
            push_encoded(character, target);
        }
    }
}

/// Text as the value of a query parameter.
pub(crate) fn encode_data(text: &str) -> String {
    let mut target = String::new();
    encode_query(text, true, &mut target);
    target
}

fn encode_path(text: &str) -> String {
    let mut target = String::with_capacity(text.len());
    for (index, character) in text.char_indices() {
        let is_kept = is_unreserved(character)
            || matches!(
                character,
                '/' | ':' | '@' | '!' | '$' | '&' | '\'' | '(' | ')' | '+' | ',' | ';' | '='
            )
            || is_encoded(text.as_bytes(), index);
        if is_kept {
            target.push(character);
        } else {
            push_encoded(character, &mut target);
        }
    }
    target
}

/// For `@no-auto-encoding`: only what would break the request line, or what hyper refuses to
/// send, is encoded.
fn encode_impossible(text: &str, is_path: bool) -> String {
    let mut target = String::with_capacity(text.len());
    for character in text.chars() {
        let is_impossible = character.is_whitespace()
            || character.is_control()
            || matches!(character, '#' | '<' | '>')
            || (is_path && character == '`')
            || (!is_path && character == '"');
        if is_impossible {
            push_encoded(character, &mut target);
        } else {
            target.push(character);
        }
    }
    target
}

/// The body of an `application/x-www-form-urlencoded` request. Spaces and line breaks around `=`
/// and `&` are layout. `%` before `%`, `&`, `=` or `+` makes that character a part of the value.
pub(crate) fn encode_form(segments: &[Segment]) -> String {
    let mut form = FormEncoder::default();
    for segment in segments {
        let is_data = segment.from_variable && form.is_in_value;
        let bytes = segment.text.as_bytes();
        let mut characters = segment.text.char_indices().peekable();
        while let Some((index, character)) = characters.next() {
            match character {
                '%' if is_encoded(bytes, index) => form.token.push_text("%"),
                '%' if !segment.from_variable => {
                    let escaped = characters
                        .next_if(|(_, next)| matches!(next, '%' | '&' | '=' | '+'))
                        .map_or('%', |(_, next)| next);
                    form.token.push_encoded(escaped);
                }
                '&' if !is_data => form.end_pair(),
                '=' if !is_data && !form.is_in_value => form.end_name(),
                '+' => form.token.push_text("+"),
                _ if is_unreserved(character) => {
                    form.token.push_text(character.encode_utf8(&mut [0; 4]));
                }
                _ if character.is_whitespace() && !is_data => form.token.push_space(character),
                _ => form.token.push_encoded(character),
            }
        }
    }
    form.token.finish(&mut form.text);
    form.text
}

#[derive(Default)]
struct FormEncoder {
    text: String,
    token: FormToken,
    is_in_value: bool,
}

impl FormEncoder {
    fn end_name(&mut self) {
        self.token.finish(&mut self.text);
        self.text.push('=');
        self.is_in_value = true;
    }

    fn end_pair(&mut self) {
        self.token.finish(&mut self.text);
        self.text.push('&');
        self.is_in_value = false;
    }
}

#[derive(Default)]
struct FormToken {
    encoded: String,
    /// Spaces that count only when more text follows them.
    spaces: usize,
}

impl FormToken {
    fn push_text(&mut self, text: &str) {
        self.use_spaces();
        self.encoded.push_str(text);
    }

    fn push_encoded(&mut self, character: char) {
        self.use_spaces();
        push_encoded(character, &mut self.encoded);
    }

    fn push_space(&mut self, character: char) {
        if !self.encoded.is_empty() && !matches!(character, '\n' | '\r') {
            self.spaces += 1;
        }
    }

    fn use_spaces(&mut self) {
        for _ in 0..std::mem::take(&mut self.spaces) {
            self.encoded.push('+');
        }
    }

    fn finish(&mut self, target: &mut String) {
        self.spaces = 0;
        target.push_str(&self.encoded);
        self.encoded.clear();
    }
}
