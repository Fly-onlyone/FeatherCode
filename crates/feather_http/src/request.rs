use std::path::{Path, PathBuf};

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use http::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use http::{HeaderName, HeaderValue, Method};

use crate::auth::{Credentials, basic, parse_authorization};
use crate::body::RequestBody;
use crate::client::{ClientSettings, PreparedRequest, content_type_parameter, header_value};
use crate::encoding::{Scheme, Target, encode_form, parse_target};
use crate::error::HttpError;
use crate::parser::{Body, BodyPart, FileReference, HttpRequest, HttpVersion, RequestKind, Tag};
use crate::paths;
use crate::source::SourceText;
use crate::template::{TemplatePart, has_expression, template_parts};
use crate::variables::{Globals, Resolver, Segment};

/// A larger body file is sent as it is while it is read, without looking for variables.
const MAXIMUM_TEMPLATE_FILE: u64 = 16 * 1024 * 1024;

/// A request that is ready to be sent, and what the history shows of it.
pub(crate) struct BuiltRequest {
    pub prepared: PreparedRequest,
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
    if request.kind != RequestKind::Http {
        return Err(HttpError::OtherProtocol(request.kind));
    }
    let directory = path.parent().unwrap_or(path);
    let encodes = !request.tags.no_auto_encoding;
    let mut logged = String::new();
    for tag in &request.tags.written {
        push_logged_tag(&tag.value, &mut logged);
    }

    // Everything is rendered before anything can fail, so that all missing variables are found.
    let (target_segments, target_text) = resolver.render_segments(&request.target, path);
    let method = Method::from_bytes(request.method_name().as_bytes());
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
        .map(|body| build_body(body, content_type.as_deref(), path, resolver, encodes))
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

    logged.push_str(method.as_str());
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
        parse_target(&target_segments, host, encodes).map_err(HttpError::Request)?;
    if let Some((user, password)) = user_information
        && digest.is_none()
        && !headers.iter().any(|(name, _)| *name == AUTHORIZATION)
    {
        headers.push((AUTHORIZATION, header_value(&basic(&user, &password))?));
    }

    let notes = notes(request, &target);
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
        },
        logged,
        output,
        sent,
        notes,
    })
}

fn notes(request: &HttpRequest, target: &Target) -> Vec<String> {
    let mut notes = Vec::new();
    let version = request.version.as_ref().map(|version| version.value);
    if version == Some(HttpVersion::Http2) && target.scheme == Scheme::Http {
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
    let has_only_variables = has_expression(rest)
        && template_parts(rest).iter().all(|part| match part {
            TemplatePart::Text(range) => rest[range.clone()].trim().is_empty(),
            TemplatePart::Expression { .. } => true,
        });
    let rest = if has_only_variables || rest.is_empty() {
        rest
    } else {
        "***"
    };
    format!("{scheme} {rest}").trim().to_string()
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

enum Piece {
    Text(Vec<Segment>, String),
    Bytes(Vec<u8>),
    File(PathBuf, u64),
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
