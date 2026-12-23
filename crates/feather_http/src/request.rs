use std::path::{Path, PathBuf};

use bytes::Bytes;
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, COOKIE, HOST};
use http::{HeaderName, HeaderValue, Method};

use crate::auth::{Credentials, basic, parse_authorization};
use crate::body::RequestBody;
use crate::client::{
    ClientSettings, PreparedRequest, Transport, content_type_parameter, header_value,
};
use crate::encoding::{Scheme, Target, encode_form, parse_target};
use crate::error::HttpError;
use crate::graphql::{self, GraphQlRequest};
use crate::parser::{Body, BodyPart, FileReference, HttpRequest, HttpVersion, RequestKind, Tag};
use crate::paths;
use crate::source::SourceText;
use crate::stream::{OutgoingMessage, StreamStep};
use crate::template::{TemplatePart, has_expression, template_parts};
use crate::variables::{Globals, Resolver, Segment};
use crate::websocket;

/// A larger body file is sent as it is while it is read, without looking for variables.
const MAXIMUM_TEMPLATE_FILE: u64 = 16 * 1024 * 1024;

/// What happens once there is a connection.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Protocol {
    /// One request and its response, for GraphQL over HTTP, too.
    Http,
    WebSocket(Vec<StreamStep<OutgoingMessage>>),
    /// GraphQL over a WebSocket.
    GraphQl(GraphQlRequest),
    Grpc(Vec<StreamStep<OutgoingMessage>>),
}

/// A request that is ready to be sent, and what the history shows of it.
pub(crate) struct BuiltRequest {
    pub prepared: PreparedRequest,
    pub protocol: Protocol,
    /// The request in the format of the file, without private values.
    pub logged: String,
    pub output: Option<OutputPlan>,
    pub sent: SentTexts,
    /// What the user should know about how the request is sent.
    pub notes: Vec<String>,
}

/// The request as text with the values that were sent, for the script after it.
#[derive(Default)]
pub(crate) struct SentTexts {
    pub url: String,
    /// In the order of the headers in the file.
    pub headers: Vec<String>,
    pub body: String,
}

pub(crate) struct OutputPlan {
    pub path: PathBuf,
    pub overwrite: bool,
}

/// Replaces the variables of a request and turns it into what is sent. An error here can be the
/// result of a missing variable, so the caller asks the resolver for problems first.
pub(crate) fn build_request(
    request: &HttpRequest,
    path: &Path,
    resolver: &mut Resolver<'_>,
    globals: &Globals,
    settings: &ClientSettings,
) -> Result<BuiltRequest, HttpError> {
    let kind = request.kind;
    let directory = path.parent().unwrap_or(path);
    let encodes = !request.tags.no_auto_encoding;
    let mut logged = String::new();
    for tag in &request.tags.written {
        push_logged_tag(&tag.value, &mut logged);
    }

    // Everything is rendered before anything can fail, so that all missing variables are found.
    let (target_segments, target_text) = resolver.render_segments(&request.target, path);
    let method = match kind {
        RequestKind::Http => Method::from_bytes(request.method_name().as_bytes()),
        RequestKind::WebSocket => Ok(Method::GET),
        RequestKind::GraphQl | RequestKind::Grpc => Ok(Method::POST),
        RequestKind::RSocket => return Err(HttpError::OtherProtocol(kind)),
    };
    let mut rendered_headers = Vec::new();
    for header in &request.headers {
        let name = resolver.render(
            &SourceText::new(&header.name.value, header.name.range.start),
            path,
        );
        rendered_headers.push((name, resolver.render(&header.value, path)));
    }
    let content_type = rendered_headers
        .iter()
        .find(|(name, _)| name.text.eq_ignore_ascii_case(CONTENT_TYPE.as_str()))
        .map(|(_, value)| value.text.trim().to_string());
    let body = request
        .body
        .as_ref()
        .map(|body| {
            if kind == RequestKind::Http {
                build_body(body, content_type.as_deref(), path, resolver, encodes)
                    .map(|(body, texts)| (BuiltBody::Ready(body), texts))
            } else {
                read_pieces(body, false, UTF_8, path, resolver)
                    .map(|(pieces, texts)| (BuiltBody::Pieces(pieces), texts))
            }
        })
        .transpose();
    let output = request.output.as_ref().map(|output| OutputPlan {
        path: paths::resolve(directory, &resolver.render(&output.path, path).text),
        overwrite: output.overwrite,
    });
    let (body, texts) = body?.unwrap_or_default();
    let sent = SentTexts {
        url: target_text.text.clone(),
        headers: rendered_headers
            .iter()
            .map(|(_, value)| value.text.clone())
            .collect(),
        body: texts.sent,
    };

    let method = method.map_err(|_| {
        HttpError::Request(format!(
            "\"{}\" is not a possible method.",
            request.method_name()
        ))
    })?;
    if method == Method::CONNECT {
        return Err(HttpError::Request(
            "CONNECT can't be sent, because it opens a tunnel and has no response.".to_string(),
        ));
    }
    let version = request.version.as_ref().map(|version| version.value);
    if version == Some(HttpVersion::Unknown) {
        return Err(HttpError::Request(
            "Only HTTP/1.1, HTTP/2 and HTTP/2 (Prior Knowledge) can be sent.".to_string(),
        ));
    }

    logged.push_str(request.method_name());
    logged.push(' ');
    logged.push_str(&hide_password(&target_text.logged));
    if let Some(version) = version {
        logged.push_str(match version {
            HttpVersion::Http10 => " HTTP/1.0",
            HttpVersion::Http11 | HttpVersion::Unknown => " HTTP/1.1",
            HttpVersion::Http2 => " HTTP/2",
            HttpVersion::Http2PriorKnowledge => " HTTP/2 (Prior Knowledge)",
        });
    }
    logged.push('\n');

    let mut headers: Vec<(HeaderName, HeaderValue)> = Vec::new();
    let mut digest = None;
    for (name, value) in &rendered_headers {
        let header_name = HeaderName::from_bytes(name.text.trim().as_bytes()).map_err(|_| {
            HttpError::Request(format!(
                "\"{}\" is not a possible name of a header.",
                name.text
            ))
        })?;
        let is_authorization =
            header_name == AUTHORIZATION || header_name == http::header::PROXY_AUTHORIZATION;
        let logged_value = if is_authorization {
            hide_credentials(&value.logged)
        } else if header_name == COOKIE {
            hide_cookies(&value.logged)
        } else {
            value.logged.clone()
        };
        logged.push_str(&format!("{}: {logged_value}\n", name.logged));
        if header_name == AUTHORIZATION {
            match parse_authorization(&value.text) {
                Credentials::Header(value) => headers.push((header_name, header_value(&value)?)),
                Credentials::Digest(user, password) => digest = Some((user, password)),
            }
        } else {
            headers.push((header_name, header_value(value.text.trim())?));
        }
    }
    for (name, value) in &globals.headers {
        let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        if !headers.iter().any(|(known, _)| *known == header_name) {
            headers.push((header_name, header_value(value)?));
        }
    }
    if !texts.logged.is_empty() {
        logged.push('\n');
        logged.push_str(&texts.logged);
        logged.push('\n');
    }

    let host = headers
        .iter()
        .find(|(name, _)| *name == HOST)
        .and_then(|(_, value)| value.to_str().ok());
    let (target, user_information) =
        parse_target(&target_segments, host, encodes, kind).map_err(HttpError::Request)?;
    let is_socket = kind == RequestKind::WebSocket
        || (kind == RequestKind::GraphQl
            && (has_socket_scheme(&target_text.text) || host.is_some_and(has_socket_scheme)));
    if let Some((user, password)) = user_information
        && digest.is_none()
        && !headers.iter().any(|(name, _)| *name == AUTHORIZATION)
    {
        headers.push((AUTHORIZATION, header_value(&basic(&user, &password))?));
    }

    let mut notes = notes(request, &target);
    let (mut method, mut version) = (method, version);
    let mut transport = Transport::Http;
    let (mut body, pieces) = match body {
        BuiltBody::Ready(body) => (body, Vec::new()),
        BuiltBody::Pieces(pieces) => (RequestBody::default(), pieces),
    };
    let protocol = match kind {
        RequestKind::Http | RequestKind::RSocket => Protocol::Http,
        RequestKind::WebSocket => Protocol::WebSocket(read_steps(pieces)?),
        RequestKind::Grpc => {
            if digest.is_some() {
                return Err(HttpError::Request(
                    "gRPC has no Digest sign-in, so nothing was sent.".to_string(),
                ));
            }
            transport = Transport::Grpc;
            version = Some(HttpVersion::Http2PriorKnowledge);
            Protocol::Grpc(read_steps(pieces)?)
        }
        RequestKind::GraphQl => {
            let name = request.name.as_ref().map(|name| name.value.as_str());
            let operation = graphql::read_request(&read_text(pieces)?, name)?;
            notes.extend(operation.note.clone());
            if is_socket {
                Protocol::GraphQl(operation)
            } else {
                body.push(operation.body.to_string());
                add_graphql_headers(&mut headers, operation.is_subscription);
                Protocol::Http
            }
        }
    };
    if is_socket {
        transport = Transport::WebSocket;
        method = Method::GET;
        // The change to a WebSocket is a part of HTTP/1.1.
        version = Some(HttpVersion::Http11);
        let protocols = (kind == RequestKind::GraphQl).then_some(graphql::SUBPROTOCOLS);
        websocket::add_handshake_headers(&mut headers, protocols, &mut notes)?;
    }
    Ok(BuiltRequest {
        prepared: PreparedRequest {
            method,
            target,
            version,
            headers,
            body,
            digest,
            follow_redirects: !request.tags.no_redirect,
            store_cookies: !request.tags.no_cookie_jar,
            connect_timeout: request
                .tags
                .connection_timeout
                .unwrap_or(settings.connect_timeout),
            read_timeout: request.tags.timeout.unwrap_or(settings.read_timeout),
            stream_timeout: request.tags.timeout.filter(|timeout| !timeout.is_zero()),
            transport,
        },
        protocol,
        logged,
        output,
        sent,
        notes,
    })
}

fn notes(request: &HttpRequest, target: &Target) -> Vec<String> {
    let mut notes = Vec::new();
    let version = request.version.as_ref().map(|version| version.value);
    if version.is_some() && matches!(request.kind, RequestKind::WebSocket | RequestKind::Grpc) {
        notes.push(format!(
            "The HTTP version was ignored, because {} always uses the same one.",
            request.kind
        ));
    } else if version == Some(HttpVersion::Http2) && target.scheme == Scheme::Http {
        notes.push(
            "Sent with HTTP/1.1. Without TLS, HTTP/2 is only used for \"HTTP/2 (Prior Knowledge)\"."
                .to_string(),
        );
    }
    if request.tags.use_os_credentials {
        notes.push(
            "@use-os-credentials is not supported, so the request went out without them."
                .to_string(),
        );
    }
    notes
}

fn push_logged_tag(tag: &Tag, logged: &mut String) {
    let text = match tag {
        Tag::Name(_) | Tag::NoLog => return,
        Tag::NoRedirect => "no-redirect".to_string(),
        Tag::NoCookieJar => "no-cookie-jar".to_string(),
        Tag::NoAutoEncoding => "no-auto-encoding".to_string(),
        Tag::UseOsCredentials => "use-os-credentials".to_string(),
        Tag::Timeout(duration) => format!("timeout {} ms", duration.as_millis()),
        Tag::ConnectionTimeout(duration) => {
            format!("connection-timeout {} ms", duration.as_millis())
        }
    };
    logged.push_str(&format!("# @{text}\n"));
}

/// Keeps the scheme and the variables of an `Authorization` header, so that the request can be
/// sent again from the history, and hides everything that was written out.
fn hide_credentials(logged: &str) -> String {
    let (scheme, rest) = logged
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or(("", logged.trim()));
    let rest = if is_only_variables(rest) || rest.is_empty() {
        rest
    } else {
        "***"
    };
    format!("{scheme} {rest}").trim().to_string()
}

/// Keeps the names of the cookies and the values that are variables, and hides the others.
fn hide_cookies(logged: &str) -> String {
    logged
        .split(';')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((name, value)) if !value.trim().is_empty() && !is_only_variables(value) => {
                format!("{}=***", name.trim())
            }
            _ => pair.to_string(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn is_only_variables(text: &str) -> bool {
    has_expression(text)
        && template_parts(text).iter().all(|part| match part {
            TemplatePart::Text(range) => text[range.clone()].trim().is_empty(),
            TemplatePart::Expression { .. } => true,
        })
}

/// Hides the password in `http://user:password@host/`.
fn hide_password(logged: &str) -> String {
    let start = logged.find("://").map_or(0, |index| index + 3);
    let end = logged[start..]
        .find(['/', '?', '#'])
        .map_or(logged.len(), |index| index + start);
    let Some(at) = logged[start..end].rfind('@').map(|index| index + start) else {
        return logged.to_string();
    };
    match logged[start..at].find(':').map(|index| index + start) {
        Some(colon) => format!("{}:***{}", &logged[..colon], &logged[at..]),
        None => logged.to_string(),
    }
}

fn has_socket_scheme(address: &str) -> bool {
    let address = address.trim_start().to_ascii_lowercase();
    address.starts_with("ws://") || address.starts_with("wss://")
}

fn add_graphql_headers(headers: &mut Vec<(HeaderName, HeaderValue)>, is_subscription: bool) {
    let accept = if is_subscription {
        "text/event-stream, application/graphql-response+json, application/json;q=0.9"
    } else {
        "application/graphql-response+json, application/json;q=0.9"
    };
    for (name, value) in [(CONTENT_TYPE, "application/json"), (ACCEPT, accept)] {
        if !headers.iter().any(|(known, _)| *known == name) {
            headers.push((name, HeaderValue::from_static(value)));
        }
    }
}

enum BuiltBody {
    Ready(RequestBody),
    /// For the protocols that send something else than the text of the body.
    Pieces(Vec<Piece>),
}

impl Default for BuiltBody {
    fn default() -> Self {
        Self::Ready(RequestBody::default())
    }
}

#[derive(Default)]
struct BodyTexts {
    /// For the history.
    logged: String,
    /// For the script after the request.
    sent: String,
}

fn build_body(
    body: &Body,
    content_type: Option<&str>,
    path: &Path,
    resolver: &mut Resolver<'_>,
    encodes: bool,
) -> Result<(RequestBody, BodyTexts), HttpError> {
    let mime_type = content_type
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let charset = content_type.and_then(|value| content_type_parameter(value, "charset"));
    let encoding = charset
        .as_deref()
        .and_then(|charset| Encoding::for_label(charset.as_bytes()))
        .unwrap_or(UTF_8);
    let is_multipart = mime_type.starts_with("multipart/");
    let (pieces, texts) = read_pieces(body, is_multipart, encoding, path, resolver)?;

    if is_multipart {
        let boundary = content_type
            .and_then(|value| content_type_parameter(value, "boundary"))
            .filter(|boundary| !boundary.is_empty())
            .ok_or_else(|| {
                HttpError::Request(
                    "The Content-Type of a multipart body needs a boundary, for example \"multipart/form-data; boundary=part\"."
                        .to_string(),
                )
            })?;
        return Ok((build_multipart(pieces, &boundary, encoding)?, texts));
    }

    let is_form = mime_type == "application/x-www-form-urlencoded" && encodes;
    let mut built = RequestBody::default();
    let has_files = pieces.iter().any(|piece| !matches!(piece, Piece::Text(..)));
    for (index, piece) in pieces.into_iter().enumerate() {
        if index > 0 {
            built.push("\n");
        }
        match piece {
            Piece::Text(segments, _) if is_form && !has_files => {
                built.push(encode_form(&segments));
            }
            Piece::Text(_, text) => built.push(encode_text(text, encoding)?),
            Piece::Bytes(bytes) => built.push(bytes),
            Piece::File(path, length) => built.push_file(path, length),
        }
    }
    Ok((built, texts))
}

/// Reads the text and the files of a body and replaces the variables in them.
fn read_pieces(
    body: &Body,
    is_multipart: bool,
    encoding: &'static Encoding,
    path: &Path,
    resolver: &mut Resolver<'_>,
) -> Result<(Vec<Piece>, BodyTexts), HttpError> {
    let mut pieces = Vec::new();
    let mut logged = Vec::new();
    let mut sent = Vec::new();
    let mut multipart_part = PartKind::default();
    for part in &body.parts {
        match part {
            BodyPart::Text(text) => {
                let (segments, rendered) = resolver.render_segments(text, path);
                logged.push(rendered.logged);
                if is_multipart {
                    multipart_part.follow(&rendered.text);
                }
                sent.push(rendered.text.clone());
                pieces.push(Piece::Text(segments, rendered.text));
            }
            BodyPart::File(file) => {
                let rendered = resolver.render(&file.path, path);
                let directory = path.parent().unwrap_or(path);
                let file_path = paths::resolve(directory, &rendered.text);
                logged.push(if rendered.is_private {
                    format!("< {}", rendered.logged)
                } else {
                    format!("< {}", file_path.display())
                });
                // A part with a file name is an upload, which must arrive unchanged.
                let has_variables = !(is_multipart && multipart_part.has_file_name);
                let piece = read_file(file, file_path, resolver, encoding, has_variables)?;
                sent.push(match &piece {
                    Piece::Text(_, text) => text.clone(),
                    Piece::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
                    Piece::File(path, _) => format!("< {}", path.display()),
                });
                pieces.push(piece);
            }
        }
    }
    let texts = BodyTexts {
        logged: logged.join("\n"),
        sent: sent.join("\n"),
    };
    Ok((pieces, texts))
}

enum Piece {
    Text(Vec<Segment>, String),
    Bytes(Vec<u8>),
    File(PathBuf, u64),
}

fn read_text(pieces: Vec<Piece>) -> Result<String, HttpError> {
    let mut texts = Vec::new();
    for piece in pieces {
        texts.push(match piece {
            Piece::Text(_, text) => text,
            Piece::Bytes(bytes) => String::from_utf8(bytes).map_err(|_| {
                HttpError::Request("A file of the body is not UTF-8 text.".to_string())
            })?,
            Piece::File(path, _) => return Err(too_large_file(path)),
        });
    }
    Ok(texts.join("\n"))
}

fn too_large_file(path: PathBuf) -> HttpError {
    HttpError::file(path, "The file is too large for a message")
}

/// Splits a body at its `===` lines into messages and the places where the next one waits. Only
/// a line that is written in the request file counts, not one from a variable or another file.
fn read_steps(pieces: Vec<Piece>) -> Result<Vec<StreamStep<OutgoingMessage>>, HttpError> {
    let mut reader = StepReader::default();
    for piece in pieces {
        match piece {
            Piece::Text(segments, _) => {
                let mut line = String::new();
                let mut is_written = true;
                for segment in segments {
                    if segment.from_variable {
                        line.push_str(&segment.text);
                        is_written = false;
                        continue;
                    }
                    let mut lines = segment.text.split('\n');
                    line.push_str(lines.next().unwrap_or_default());
                    for next in lines {
                        reader.add_line(std::mem::take(&mut line), is_written)?;
                        line.push_str(next);
                        is_written = true;
                    }
                }
                reader.add_line(line, is_written)?;
            }
            Piece::Bytes(bytes) => reader.message.push(MessagePart::File(bytes)),
            Piece::File(path, _) => return Err(too_large_file(path)),
        }
    }
    reader.end_message();
    Ok(reader.steps)
}

enum MessagePart {
    Line(String),
    File(Vec<u8>),
}

#[derive(Default)]
struct StepReader {
    steps: Vec<StreamStep<OutgoingMessage>>,
    message: Vec<MessagePart>,
}

impl StepReader {
    fn add_line(&mut self, line: String, is_written: bool) -> Result<(), HttpError> {
        let marker = line
            .strip_prefix("===")
            .filter(|rest| is_written && (rest.is_empty() || rest.starts_with([' ', '\t'])));
        let Some(marker) = marker else {
            self.message.push(MessagePart::Line(line));
            return Ok(());
        };
        let marker = marker.split("//").next().unwrap_or_default().trim();
        match marker {
            "" => self.end_message(),
            "wait-for-server" => {
                self.end_message();
                self.steps.push(StreamStep::WaitForServer);
            }
            _ => {
                return Err(HttpError::Request(format!(
                    "Only \"wait-for-server\" can stand after \"===\", not \"{marker}\"."
                )));
            }
        }
        Ok(())
    }

    fn end_message(&mut self) {
        let is_blank =
            |part: &MessagePart| matches!(part, MessagePart::Line(line) if line.trim().is_empty());
        let mut parts = std::mem::take(&mut self.message);
        while parts.last().is_some_and(is_blank) {
            parts.pop();
        }
        let first = parts
            .iter()
            .position(|part| !is_blank(part))
            .unwrap_or(parts.len());
        parts.drain(..first);
        if parts.is_empty() {
            return;
        }
        let mut content = Vec::new();
        for (index, part) in parts.into_iter().enumerate() {
            if index > 0 {
                content.push(b'\n');
            }
            match part {
                MessagePart::Line(line) => content.extend_from_slice(line.as_bytes()),
                MessagePart::File(bytes) => content.extend_from_slice(&bytes),
            }
        }
        // A file that is not text makes the message a binary one.
        self.steps
            .push(StreamStep::Send(match String::from_utf8(content) {
                Ok(text) => OutgoingMessage::Text(text),
                Err(error) => OutgoingMessage::Binary(Bytes::from(error.into_bytes())),
            }));
    }
}

/// What the text before a file says about the multipart part the file belongs to.
#[derive(Default)]
struct PartKind {
    has_file_name: bool,
}

impl PartKind {
    fn follow(&mut self, text: &str) {
        for line in text.lines() {
            let line = line.trim_start().to_ascii_lowercase();
            if line.starts_with("--") {
                self.has_file_name = false;
            } else if line.starts_with("content-disposition:") {
                self.has_file_name = content_type_parameter(&line, "filename").is_some()
                    || content_type_parameter(&line, "filename*").is_some();
            }
        }
    }
}

fn read_file(
    reference: &FileReference,
    path: PathBuf,
    resolver: &mut Resolver<'_>,
    target_encoding: &'static Encoding,
    has_variables: bool,
) -> Result<Piece, HttpError> {
    let unreadable = |error: std::io::Error| {
        HttpError::file(
            &path,
            format!("The file of the body can't be read ({error})"),
        )
    };
    let encoding = match &reference.encoding {
        Some(name) => Some(Encoding::for_label(name.value.as_bytes()).ok_or_else(|| {
            HttpError::Request(format!("\"{}\" is not a known encoding.", name.value))
        })?),
        None => None,
    };
    let metadata = std::fs::metadata(&path).map_err(unreadable)?;
    if metadata.is_dir() {
        return Err(HttpError::file(&path, "The body is a folder, not a file"));
    }
    if encoding.is_none() && (!has_variables || metadata.len() > MAXIMUM_TEMPLATE_FILE) {
        return Ok(Piece::File(path, metadata.len()));
    }
    let content = std::fs::read(&path).map_err(unreadable)?;
    let text = match encoding {
        Some(encoding) => encoding.decode(&content).0.into_owned(),
        None => match String::from_utf8(content) {
            Ok(text) if has_expression(&text) => text,
            Ok(text) => return Ok(Piece::Bytes(text.into_bytes())),
            // Not text, so there can be no variables in it.
            Err(error) => return Ok(Piece::Bytes(error.into_bytes())),
        },
    };
    let text = if has_variables {
        resolver.render(&SourceText::new(&text, 0), &path).text
    } else {
        text
    };
    Ok(Piece::Bytes(encode_text(text, target_encoding)?))
}

fn encode_text(text: String, encoding: &'static Encoding) -> Result<Vec<u8>, HttpError> {
    if encoding == UTF_8 {
        return Ok(text.into_bytes());
    }
    // The encoder of the web standard writes UTF-8 for these two.
    if encoding == UTF_16LE {
        return Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect());
    }
    if encoding == UTF_16BE {
        return Ok(text.encode_utf16().flat_map(u16::to_be_bytes).collect());
    }
    let (encoded, _, has_unknown) = encoding.encode(&text);
    if has_unknown {
        return Err(HttpError::Request(format!(
            "The body has characters that {} can't hold.",
            encoding.name()
        )));
    }
    Ok(encoded.into_owned())
}

enum ContentItem {
    Line(String),
    Piece(Piece),
}

/// Puts the parts together with the line breaks that the format of the body wants, no matter how
/// the lines of the request file end.
fn build_multipart(
    pieces: Vec<Piece>,
    boundary: &str,
    encoding: &'static Encoding,
) -> Result<RequestBody, HttpError> {
    let delimiter = format!("--{boundary}");
    let end = format!("--{boundary}--");
    let mut body = RequestBody::default();
    let mut part: Option<MultipartPart> = None;
    for piece in pieces {
        let text = match piece {
            Piece::Text(_, text) => text,
            piece => {
                if let Some(part) = &mut part {
                    part.is_in_content = true;
                    part.content.push(ContentItem::Piece(piece));
                }
                continue;
            }
        };
        for line in text.split('\n') {
            let trimmed = line.trim();
            if trimmed == delimiter || trimmed == end {
                if let Some(part) = part.take() {
                    part.write(&delimiter, encoding, &mut body)?;
                }
                if trimmed == delimiter {
                    part = Some(MultipartPart::default());
                }
                continue;
            }
            let Some(part) = &mut part else {
                continue;
            };
            if part.is_in_content {
                part.content.push(ContentItem::Line(line.to_string()));
            } else if trimmed.is_empty() {
                part.is_in_content = true;
            } else {
                part.headers.push(trimmed.to_string());
            }
        }
    }
    if let Some(part) = part {
        part.write(&delimiter, encoding, &mut body)?;
    }
    if body.is_empty() {
        return Err(HttpError::Request(format!(
            "The body has no part that starts with \"{delimiter}\"."
        )));
    }
    body.push(format!("{end}\r\n"));
    Ok(body)
}

#[derive(Default)]
struct MultipartPart {
    headers: Vec<String>,
    content: Vec<ContentItem>,
    is_in_content: bool,
}

impl MultipartPart {
    fn write(
        mut self,
        delimiter: &str,
        encoding: &'static Encoding,
        body: &mut RequestBody,
    ) -> Result<(), HttpError> {
        let is_blank =
            |item: &ContentItem| matches!(item, ContentItem::Line(line) if line.trim().is_empty());
        while self.content.last().is_some_and(is_blank) {
            self.content.pop();
        }
        let first = self
            .content
            .iter()
            .position(|item| !is_blank(item))
            .unwrap_or(self.content.len());
        let mut head = format!("{delimiter}\r\n");
        for header in &self.headers {
            head.push_str(header);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        body.push(head);
        for (index, item) in self.content.into_iter().skip(first).enumerate() {
            if index > 0 {
                body.push("\n");
            }
            match item {
                ContentItem::Line(line) => body.push(encode_text(line, encoding)?),
                ContentItem::Piece(Piece::Text(_, text)) => {
                    body.push(encode_text(text, encoding)?);
                }
                ContentItem::Piece(Piece::Bytes(bytes)) => body.push(bytes),
                ContentItem::Piece(Piece::File(path, length)) => body.push_file(path, length),
            }
        }
        body.push("\r\n");
        Ok(())
    }
}
