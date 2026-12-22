use http::Method;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE};

use crate::auth::basic;
use crate::body::BodySegment;
use crate::client::PreparedRequest;
use crate::encoding::{encode_data, encode_form};
use crate::error::HttpError;
use crate::parser::HttpVersion;
use crate::variables::Segment;

/// A longer body is of no use in a command line.
const MAXIMUM_BODY: usize = 1024 * 1024;
const FORM: &str = "application/x-www-form-urlencoded";

/// Writes a request as a command for a POSIX shell.
pub(crate) fn to_curl(request: &PreparedRequest) -> Result<String, HttpError> {
    let has_body = !request.body.is_empty();
    let mut arguments = Vec::new();
    match (&request.method, has_body) {
        (&Method::GET, false) | (&Method::POST, true) => {}
        (&Method::HEAD, _) => arguments.push("--head".to_string()),
        (method, _) => arguments.push(format!("-X {method}")),
    }
    arguments.push(quote(&request.target.to_string()));
    if request.target.path_and_query == "*" {
        arguments.push("--request-target '*'".to_string());
    }
    match request.version {
        Some(HttpVersion::Http10) => arguments.push("--http1.0".to_string()),
        Some(HttpVersion::Http11) => arguments.push("--http1.1".to_string()),
        Some(HttpVersion::Http2) => arguments.push("--http2".to_string()),
        Some(HttpVersion::Http2PriorKnowledge) => {
            arguments.push("--http2-prior-knowledge".to_string());
        }
        Some(HttpVersion::Unknown) | None => {}
    }
    if request.follow_redirects {
        arguments.push("-L".to_string());
    }
    if let Some((user, password)) = &request.digest {
        arguments.push(format!(
            "--digest -u {}",
            quote(&format!("{user}:{password}"))
        ));
    }
    for (name, value) in &request.headers {
        if *name == CONTENT_LENGTH {
            continue;
        }
        let value = String::from_utf8_lossy(value.as_bytes());
        // Without a value, curl takes `Name:` as the wish to leave the header out.
        let header = if value.is_empty() {
            format!("{name};")
        } else {
            format!("{name}: {value}")
        };
        arguments.push(format!("-H {}", quote(&header)));
    }
    if has_body {
        if !request
            .headers
            .iter()
            .any(|(name, _)| *name == CONTENT_TYPE)
        {
            // curl would add the type of a form.
            arguments.push("-H 'Content-Type:'".to_string());
        }
        arguments.push(body_argument(request.body.segments())?);
    }
    Ok(format!("curl {}", arguments.join(" \\\n  ")))
}

fn body_argument(segments: &[BodySegment]) -> Result<String, HttpError> {
    if let [BodySegment::File { path, .. }] = segments {
        return Ok(format!(
            "--data-binary {}",
            quote(&format!("@{}", path.display()))
        ));
    }
    let mut content = Vec::new();
    for segment in segments {
        match segment {
            BodySegment::Bytes(bytes) => content.extend_from_slice(bytes),
            BodySegment::File { path, length } => {
                if *length <= MAXIMUM_BODY as u64 {
                    content.extend(std::fs::read(path).map_err(|error| {
                        HttpError::file(
                            path,
                            format!("The file of the body can't be read ({error})"),
                        )
                    })?);
                } else {
                    content.resize(MAXIMUM_BODY + 1, 0);
                }
            }
        }
        if content.len() > MAXIMUM_BODY {
            return Err(HttpError::Request(
                "The body is too long for a cURL command.".to_string(),
            ));
        }
    }
    match String::from_utf8(content) {
        Ok(text) if !text.contains('\0') => Ok(format!("--data-raw {}", quote(&text))),
        _ => Err(HttpError::Request(
            "The body has binary data, which can't stand in a cURL command.".to_string(),
        )),
    }
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// A request made from a cURL command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConvertedCurl {
    /// The text for a request file, without a separator.
    pub request: String,
    /// What the command says and the request can't.
    pub notes: Vec<String>,
}

/// Turns a cURL command, as documentation and browsers show it, into the text of a request.
/// Commands for the Windows prompt, with `^` before line ends and quotation marks, work too.
pub fn curl_to_request(command: &str) -> Result<ConvertedCurl, HttpError> {
    let words = split_words(command).map_err(|message| HttpError::Request(message.to_string()))?;
    let mut words = words.into_iter();
    let program = words.next().unwrap_or_default();
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    if !name.eq_ignore_ascii_case("curl") && !name.eq_ignore_ascii_case("curl.exe") {
        return Err(HttpError::Request(
            "This is not a cURL command. It must start with \"curl\".".to_string(),
        ));
    }
    let mut options = CurlOptions::default();
    while let Some(word) = words.next() {
        let mut value = || words.next();
        if word == "--" {
            continue;
        }
        if word.starts_with("--") {
            let kind = long_option(&word);
            options.apply(kind, &word, &mut value)?;
        } else if word.len() > 1 && word.starts_with('-') {
            options.apply_short(&word, &mut value)?;
        } else {
            options.set_url(word);
        }
    }
    options.finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Request,
    Header,
    User,
    Basic,
    Digest,
    Bearer,
    Data,
    DataRaw,
    DataBinary,
    DataUrlEncoded,
    Json,
    Form,
    FormText,
    Url,
    Get,
    Head,
    Cookie,
    UserAgent,
    Referer,
    ConnectTimeout,
    Version(&'static str),
    /// Has no meaning for the request.
    Silent,
    SilentWithValue,
    /// Matters, but can't be written into a request.
    Lost,
    LostWithValue,
    Unknown,
}

fn long_option(option: &str) -> Kind {
    match option {
        "--request" => Kind::Request,
        "--header" => Kind::Header,
        "--user" => Kind::User,
        "--basic" => Kind::Basic,
        "--digest" => Kind::Digest,
        "--oauth2-bearer" => Kind::Bearer,
        "--data" | "--data-ascii" => Kind::Data,
        "--data-raw" => Kind::DataRaw,
        "--data-binary" => Kind::DataBinary,
        "--data-urlencode" => Kind::DataUrlEncoded,
        "--json" => Kind::Json,
        "--form" => Kind::Form,
        "--form-string" => Kind::FormText,
        "--url" => Kind::Url,
        "--get" => Kind::Get,
        "--head" => Kind::Head,
        "--cookie" => Kind::Cookie,
        "--user-agent" => Kind::UserAgent,
        "--referer" => Kind::Referer,
        "--connect-timeout" => Kind::ConnectTimeout,
        "--http1.0" => Kind::Version("HTTP/1.0"),
        "--http1.1" => Kind::Version("HTTP/1.1"),
        "--http2" => Kind::Version("HTTP/2"),
        "--http2-prior-knowledge" => Kind::Version("HTTP/2 (Prior Knowledge)"),
        "--include"
        | "--verbose"
        | "--location"
        | "--location-trusted"
        | "--silent"
        | "--show-error"
        | "--compressed"
        | "--fail"
        | "--fail-with-body"
        | "--globoff"
        | "--no-buffer"
        | "--progress-bar"
        | "--no-progress-meter"
        | "--ipv4"
        | "--ipv6" => Kind::Silent,
        "--write-out" | "--output" | "--dump-header" | "--stderr" | "--trace" | "--trace-ascii"
        | "--cookie-jar" => Kind::SilentWithValue,
        "--insecure" | "--remote-name" | "--ntlm" | "--negotiate" | "--anyauth" => Kind::Lost,
        "--max-time" | "--proxy" | "--proxy-user" | "--cert" | "--key" | "--cacert"
        | "--resolve" | "--connect-to" | "--upload-file" | "--retry" | "--config" => {
            Kind::LostWithValue
        }
        _ => Kind::Unknown,
    }
}

fn short_option(option: char) -> Kind {
    match option {
        'X' => Kind::Request,
        'H' => Kind::Header,
        'u' => Kind::User,
        'd' => Kind::Data,
        'F' => Kind::Form,
        'G' => Kind::Get,
        'I' => Kind::Head,
        'b' => Kind::Cookie,
        'A' => Kind::UserAgent,
        'e' => Kind::Referer,
        '0' => Kind::Version("HTTP/1.0"),
        'i' | 'v' | 'L' | 's' | 'S' | 'f' | 'g' | 'N' | '#' | '4' | '6' => Kind::Silent,
        'w' | 'o' | 'D' | 'c' => Kind::SilentWithValue,
        'k' | 'O' => Kind::Lost,
        'm' | 'x' | 'U' | 'E' | 'T' | 'K' => Kind::LostWithValue,
        _ => Kind::Unknown,
    }
}

#[derive(Debug, Default)]
struct CurlOptions {
    method: Option<String>,
    url: Option<String>,
    version: Option<&'static str>,
    headers: Vec<(String, String)>,
    user: Option<String>,
    uses_digest: bool,
    data: Vec<Data>,
    form: Vec<FormField>,
    is_json: bool,
    uses_get: bool,
    is_head: bool,
    connect_timeout: Option<String>,
    notes: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Data {
    Text(String),
    File(String),
}

#[derive(Debug)]
struct FormField {
    name: String,
    content: Data,
    file_name: Option<String>,
    content_type: Option<String>,
}

type NextWord<'a> = &'a mut dyn FnMut() -> Option<String>;

impl CurlOptions {
    /// Reads `-sSL`, `-XPOST` and `-H value`.
    fn apply_short(&mut self, word: &str, value: NextWord<'_>) -> Result<(), HttpError> {
        let mut characters = word.char_indices().skip(1);
        while let Some((index, character)) = characters.next() {
            let kind = short_option(character);
            let rest = &word[index + character.len_utf8()..];
            let name = format!("-{character}");
            if kind.takes_value() && !rest.is_empty() {
                let mut attached = Some(rest.to_string());
                return self.apply(kind, &name, &mut || attached.take());
            }
            self.apply(kind, &name, &mut *value)?;
            if kind.takes_value() {
                break;
            }
        }
        Ok(())
    }

    fn apply(&mut self, kind: Kind, option: &str, next: NextWord<'_>) -> Result<(), HttpError> {
        let value = if kind.takes_value() {
            next().ok_or_else(|| {
                HttpError::Request(format!("The cURL option {option} has no value."))
            })?
        } else {
            String::new()
        };
        match kind {
            Kind::Request => self.method = Some(value),
            Kind::Header => self.add_header(&value),
            Kind::User => self.user = Some(value),
            Kind::Basic => self.uses_digest = false,
            Kind::Digest => self.uses_digest = true,
            Kind::Bearer => self.set_header("Authorization", format!("Bearer {value}")),
            Kind::Data | Kind::DataBinary => match value.strip_prefix('@') {
                Some(path) => self.data.push(Data::File(path.to_string())),
                None => self.data.push(Data::Text(value)),
            },
            Kind::DataRaw => self.data.push(Data::Text(value)),
            Kind::DataUrlEncoded => self.add_encoded(&value),
            Kind::Json => {
                self.is_json = true;
                match value.strip_prefix('@') {
                    Some(path) => self.data.push(Data::File(path.to_string())),
                    None => self.data.push(Data::Text(value)),
                }
            }
            Kind::Form => self.add_form_field(&value, true),
            Kind::FormText => self.add_form_field(&value, false),
            Kind::Url => self.set_url(value),
            Kind::Get => self.uses_get = true,
            Kind::Head => self.is_head = true,
            Kind::Cookie => {
                if value.contains('=') {
                    self.set_header("Cookie", value);
                } else {
                    self.notes
                        .push(format!("The cookies of the file {value} are not taken over."));
                }
            }
            Kind::UserAgent => self.set_header("User-Agent", value),
            Kind::Referer => self.set_header("Referer", value),
            Kind::ConnectTimeout => {
                if value.parse::<u64>().is_ok() {
                    self.connect_timeout = Some(value);
                }
            }
            Kind::Version(version) => self.version = Some(version),
            Kind::Silent | Kind::SilentWithValue => {}
            Kind::Lost | Kind::LostWithValue => self.notes.push(match option {
                "-k" | "--insecure" => {
                    "To skip the check of the certificate, set \"verifyHostCertificate\" to false in the private environment file."
                        .to_string()
                }
                _ => format!("The cURL option {option} is not taken over."),
            }),
            Kind::Unknown => self
                .notes
                .push(format!("The cURL option {option} is not known.")),
        }
        Ok(())
    }

    fn set_url(&mut self, url: String) {
        if self.url.is_none() {
            self.url = Some(url);
        } else {
            self.notes
                .push("The command has more than one address. The first one is taken.".to_string());
        }
    }

    fn add_header(&mut self, header: &str) {
        if let Some((name, value)) = header.split_once(':') {
            // `Name:` only removes a header that curl would add itself.
            if !value.trim().is_empty() {
                self.headers
                    .push((name.trim().to_string(), value.trim().to_string()));
            }
        } else if let Some(name) = header.strip_suffix(';') {
            self.headers.push((name.trim().to_string(), String::new()));
        }
    }

    fn set_header(&mut self, name: &str, value: String) {
        self.headers
            .retain(|(known, _)| !known.eq_ignore_ascii_case(name));
        self.headers.push((name.to_string(), value));
    }

    fn has_header(&self, name: &str) -> bool {
        self.headers
            .iter()
            .any(|(known, _)| known.eq_ignore_ascii_case(name))
    }

    /// `text`, `=text` and `name=text`. A file can't be encoded here.
    fn add_encoded(&mut self, value: &str) {
        let encode = |text: &str| encode_data(&text.replace('%', "%25")).replace('+', "%2B");
        let (name, content) = value.split_once('=').unwrap_or(("", value));
        if value.contains('@') && !value.contains('=') {
            self.notes.push(
                "--data-urlencode with a file is not taken over, because the file would have to be encoded."
                    .to_string(),
            );
            return;
        }
        self.data.push(Data::Text(if name.is_empty() {
            encode(content)
        } else {
            format!("{name}={}", encode(content))
        }));
    }

    fn add_form_field(&mut self, value: &str, reads_files: bool) {
        let Some((name, content)) = value.split_once('=') else {
            self.notes
                .push(format!("The form field \"{value}\" has no value."));
            return;
        };
        let mut field = FormField {
            name: name.to_string(),
            content: Data::Text(content.to_string()),
            file_name: None,
            content_type: None,
        };
        if reads_files {
            let mut pieces = content.split(';');
            let first = pieces.next().unwrap_or_default();
            let mut has_options = false;
            for piece in pieces {
                if let Some(content_type) = piece.trim().strip_prefix("type=") {
                    field.content_type = Some(content_type.trim_matches('"').to_string());
                    has_options = true;
                } else if let Some(file_name) = piece.trim().strip_prefix("filename=") {
                    field.file_name = Some(file_name.trim_matches('"').to_string());
                    has_options = true;
                }
            }
            if let Some(path) = first.strip_prefix('@') {
                let path = path.trim_matches('"');
                if field.file_name.is_none() {
                    field.file_name = path.rsplit(['/', '\\']).next().map(str::to_string);
                }
                field.content = Data::File(path.to_string());
            } else if let Some(path) = first.strip_prefix('<') {
                field.content = Data::File(path.trim_matches('"').to_string());
            } else if has_options {
                field.content = Data::Text(first.to_string());
            }
        }
        self.form.push(field);
    }

    fn finish(mut self) -> Result<ConvertedCurl, HttpError> {
        let Some(mut url) = self.url.take() else {
            return Err(HttpError::Request(
                "The cURL command has no address.".to_string(),
            ));
        };
        let mut data = std::mem::take(&mut self.data);
        if self.uses_get {
            for item in data.drain(..) {
                match item {
                    Data::Text(text) => {
                        url.push(if url.contains('?') { '&' } else { '?' });
                        url.push_str(&text);
                    }
                    Data::File(_) => self
                        .notes
                        .push("A file as the query of the address is not taken over.".to_string()),
                }
            }
        }
        // In the address, braces would start a variable.
        let url = url.replace("{{", "%7B%7B").replace("}}", "%7D%7D");

        if self.is_json {
            for name in ["Content-Type", "Accept"] {
                if !self.has_header(name) {
                    self.headers
                        .push((name.to_string(), "application/json".to_string()));
                }
            }
        }
        if let Some(user) = &self.user {
            let (user, password) = user.split_once(':').unwrap_or((user.as_str(), ""));
            let value = if self.uses_digest {
                format!("Digest {user} {password}")
            } else if user.contains(char::is_whitespace) || user.is_empty() || password.is_empty() {
                basic(user, password)
            } else {
                format!("Basic {user} {password}")
            };
            if !self.has_header("Authorization") {
                self.headers.push(("Authorization".to_string(), value));
            }
        }

        let mut tags = String::new();
        if let Some(timeout) = &self.connect_timeout {
            tags.push_str(&format!("# @connection-timeout {timeout}\n"));
        }
        let has_body = !data.is_empty() || !self.form.is_empty();
        let body = if !self.form.is_empty() {
            const BOUNDARY: &str = "WebAppBoundary";
            self.set_header(
                "Content-Type",
                format!("multipart/form-data; boundary={BOUNDARY}"),
            );
            write_form(&self.form, BOUNDARY)
        } else {
            if has_body && !self.has_header("Content-Type") {
                self.headers
                    .push(("Content-Type".to_string(), FORM.to_string()));
            }
            write_data(&data, &mut self.notes)
        };
        let is_form = self.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("content-type") && value.starts_with(FORM)
        });
        if is_form && self.form.is_empty() {
            let segments = [Segment {
                text: body.clone(),
                from_variable: false,
            }];
            if encode_form(&segments) != body {
                tags.push_str("# @no-auto-encoding\n");
            }
        }
        if body.contains("{{") {
            self.notes
                .push("The body has {{ in it, which starts a variable here.".to_string());
        }
        if body.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with('#') || line.starts_with("//") || line.starts_with("> ")
        }) {
            self.notes.push(
                "The body has a line that is read as a comment or a script here. Put the body in a file."
                    .to_string(),
            );
        }

        let method = match (self.method, self.is_head, has_body) {
            (Some(method), _, _) => method.to_ascii_uppercase(),
            (None, true, _) => "HEAD".to_string(),
            (None, false, true) => "POST".to_string(),
            (None, false, false) => "GET".to_string(),
        };
        let mut request = format!("{tags}{method} {url}");
        if let Some(version) = self.version {
            request.push(' ');
            request.push_str(version);
        }
        request.push('\n');
        for (name, value) in &self.headers {
            request.push_str(format!("{name}: {value}").trim_end());
            request.push('\n');
        }
        if has_body {
            request.push('\n');
            request.push_str(&body);
            request.push('\n');
        }
        Ok(ConvertedCurl {
            request,
            notes: self.notes,
        })
    }
}

impl Kind {
    fn takes_value(self) -> bool {
        matches!(
            self,
            Self::Request
                | Self::Header
                | Self::User
                | Self::Bearer
                | Self::Data
                | Self::DataRaw
                | Self::DataBinary
                | Self::DataUrlEncoded
                | Self::Json
                | Self::Form
                | Self::FormText
                | Self::Url
                | Self::Cookie
                | Self::UserAgent
                | Self::Referer
                | Self::ConnectTimeout
                | Self::SilentWithValue
                | Self::LostWithValue
        )
    }
}

fn write_data(data: &[Data], notes: &mut Vec<String>) -> String {
    if let [Data::File(path)] = data {
        return format!("< {path}");
    }
    let mut texts = Vec::new();
    for item in data {
        match item {
            Data::Text(text) => texts.push(text.as_str()),
            Data::File(path) => notes.push(format!(
                "The file {path} is not taken over, because it stands next to other data."
            )),
        }
    }
    texts.join("&")
}

fn write_form(fields: &[FormField], boundary: &str) -> String {
    let mut body = String::new();
    for field in fields {
        body.push_str(&format!(
            "--{boundary}\nContent-Disposition: form-data; name=\"{}\"",
            field.name
        ));
        if let Some(file_name) = &field.file_name {
            body.push_str(&format!("; filename=\"{file_name}\""));
        }
        body.push('\n');
        if let Some(content_type) = &field.content_type {
            body.push_str(&format!("Content-Type: {content_type}\n"));
        }
        body.push('\n');
        match &field.content {
            Data::Text(text) => body.push_str(text),
            Data::File(path) => body.push_str(&format!("< {path}")),
        }
        body.push('\n');
    }
    body.push_str(&format!("--{boundary}--"));
    body
}

/// Splits a command the way a POSIX shell does, and takes away the `^` of the Windows prompt.
fn split_words(command: &str) -> Result<Vec<String>, &'static str> {
    let command = command.trim();
    let is_windows =
        command.contains("^\"") || command.lines().any(|line| line.trim_end().ends_with('^'));
    let command = if is_windows {
        remove_carets(command)
    } else {
        command.to_string()
    };

    const OPEN: &str = "A quotation mark is missing in the cURL command.";
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut characters = command.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match characters.next().ok_or(OPEN)? {
                        '\'' => break,
                        other => word.push(other),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match characters.next().ok_or(OPEN)? {
                        '"' => break,
                        '\\' => match characters.next().ok_or(OPEN)? {
                            escaped @ ('"' | '\\' | '$' | '`') => word.push(escaped),
                            '\n' => {}
                            other => {
                                word.push('\\');
                                word.push(other);
                            }
                        },
                        other => word.push(other),
                    }
                }
            }
            '$' if characters.peek() == Some(&'\'') => {
                characters.next();
                let word = word.get_or_insert_default();
                loop {
                    match characters.next().ok_or(OPEN)? {
                        '\'' => break,
                        '\\' => {
                            let escaped = characters.next().ok_or(OPEN)?;
                            word.push(match escaped {
                                'n' => '\n',
                                'r' => '\r',
                                't' => '\t',
                                'u' | 'x' => {
                                    let length = if escaped == 'u' { 4 } else { 2 };
                                    let mut code = 0;
                                    for _ in 0..length {
                                        let Some(digit) =
                                            characters.peek().and_then(|digit| digit.to_digit(16))
                                        else {
                                            break;
                                        };
                                        characters.next();
                                        code = code * 16 + digit;
                                    }
                                    char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
                                }
                                other => other,
                            });
                        }
                        other => word.push(other),
                    }
                }
            }
            '\\' => match characters.next() {
                Some('\n') => {}
                Some('\r') => {
                    if characters.peek() == Some(&'\n') {
                        characters.next();
                    }
                }
                Some(other) => word.get_or_insert_default().push(other),
                None => {}
            },
            _ if character.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(character),
        }
    }
    words.extend(word);
    Ok(words)
}

fn remove_carets(command: &str) -> String {
    let mut text = String::with_capacity(command.len());
    let mut characters = command.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '^' {
            text.push(character);
            continue;
        }
        match characters.next() {
            Some('\r') => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                text.push(' ');
            }
            Some('\n') => text.push(' '),
            Some(escaped) => text.push(escaped),
            None => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_of_the_documentation() {
        let converted = curl_to_request(
            "curl 'https://httpbin.org/' -H 'Connection: keep-alive' -H 'Accept: text/html' \\\n -H \"Accept-Language: en-US,en;q=0.9\" --compressed -sSL",
        )
        .unwrap();
        assert_eq!(
            converted.request,
            "GET https://httpbin.org/\nConnection: keep-alive\nAccept: text/html\nAccept-Language: en-US,en;q=0.9\n"
        );
        assert!(converted.notes.is_empty());
    }

    #[test]
    fn data_makes_a_form_that_is_sent_unchanged() {
        let converted =
            curl_to_request("curl -d a=1 --data 'b=2' -u me:secret example.test/x").unwrap();
        assert_eq!(
            converted.request,
            "POST example.test/x\nAuthorization: Basic me secret\nContent-Type: application/x-www-form-urlencoded\n\na=1&b=2\n"
        );
        let converted = curl_to_request("curl -d '{\"a\": 1}' example.test").unwrap();
        assert!(converted.request.starts_with("# @no-auto-encoding\nPOST "));
        let converted =
            curl_to_request("curl -G --data-urlencode 'q=a b&c' -d d=1 http://x.test/s").unwrap();
        assert_eq!(converted.request, "GET http://x.test/s?q=a%20b%26c&d=1\n");
    }

    #[test]
    fn commands_of_browsers() {
        let converted = curl_to_request(
            "curl ^\"https://x.test/a?b=1^&c=2^\" ^\r\n  -H ^\"x-name: a ^\\^\"b^\\^\"^\" ^\r\n  --data-raw ^\"^{^\\^\"k^\\^\":1^}^\" ^\r\n  -H ^\"Content-Type: application/json^\"",
        )
        .unwrap();
        assert_eq!(
            converted.request,
            "POST https://x.test/a?b=1&c=2\nx-name: a \"b\"\nContent-Type: application/json\n\n{\"k\":1}\n"
        );
        let converted = curl_to_request(
            "curl 'https://x.test' -XPUT --json $'{\"text\":\"it\\'s\\u0021\"}' -k",
        )
        .unwrap();
        assert_eq!(
            converted.request,
            "PUT https://x.test\nContent-Type: application/json\nAccept: application/json\n\n{\"text\":\"it's!\"}\n"
        );
        assert_eq!(converted.notes.len(), 1);
    }

    #[test]
    fn a_form_with_files() {
        let converted = curl_to_request(
            "curl -F 'name=Ada; the first' -F 'photo=@/tmp/me.png;type=image/png' http://x.test",
        )
        .unwrap();
        assert_eq!(
            converted.request,
            "POST http://x.test\nContent-Type: multipart/form-data; boundary=WebAppBoundary\n\n\
             --WebAppBoundary\nContent-Disposition: form-data; name=\"name\"\n\nAda; the first\n\
             --WebAppBoundary\nContent-Disposition: form-data; name=\"photo\"; filename=\"me.png\"\nContent-Type: image/png\n\n< /tmp/me.png\n\
             --WebAppBoundary--\n"
        );
    }

    #[test]
    fn broken_commands_are_refused_with_a_reason() {
        for command in ["", "wget x", "curl", "curl 'http://x", "curl -H", "curl -d"] {
            assert!(curl_to_request(command).is_err(), "{command}");
        }
    }
}
