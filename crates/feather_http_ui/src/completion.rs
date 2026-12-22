//! What can stand at the cursor of a request file.

use crate::document::HttpDocument;
use anyhow::Result;
use editor::{CompletionContext, CompletionProvider, Editor};
use feather_http::{
    GrpcService, HttpFile, HttpRequest, KnownVariable, RequestKind, Script, ScriptContent, parse,
};
use gpui::{AppContext as _, Context, Entity, Task, WeakEntity, Window};
use language::{Anchor, Buffer, BufferSnapshot, CodeLabel, Point, ToOffset as _, Transaction};
use project::{Completion, CompletionDisplayOptions, CompletionResponse, CompletionSource};
use std::{cell::RefCell, ops::Range, rc::Rc, sync::Arc};
use util::ResultExt as _;

/// In a larger file nothing is suggested, because all of it is read for each suggestion.
const LARGEST_FILE: usize = 2 * 1024 * 1024;
const SHOWN_DETAIL: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub label: String,
    pub insert: String,
    pub detail: String,
}

/// What replaces a part of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Suggestions {
    Items(Range<usize>, Vec<Suggestion>),
    /// The services of the `.proto` files, or the methods of the named one.
    Grpc(Range<usize>, Option<String>),
}

fn suggestion(label: &str, insert: impl Into<String>, detail: impl Into<String>) -> Suggestion {
    Suggestion {
        label: label.to_string(),
        insert: insert.into(),
        detail: detail.into(),
    }
}

const METHODS: &[(&str, &str)] = &[
    ("GET", ""),
    ("POST", ""),
    ("PUT", ""),
    ("PATCH", ""),
    ("DELETE", ""),
    ("HEAD", ""),
    ("OPTIONS", ""),
    ("TRACE", ""),
    ("CONNECT", ""),
    (
        "GRAPHQL",
        "a query over HTTP or a subscription over WebSocket",
    ),
    ("WEBSOCKET", "messages in both directions"),
    ("GRPC", "a call with JSON messages"),
    ("import", "use the requests of another file"),
    ("run", "run a request, or all requests of a file"),
];

const TAGS: &[(&str, &str, &str)] = &[
    ("@name", "@name ", "names the request"),
    ("@no-redirect", "@no-redirect", "does not follow redirects"),
    ("@no-log", "@no-log", "keeps the request out of the history"),
    ("@no-cookie-jar", "@no-cookie-jar", "does not store cookies"),
    (
        "@no-auto-encoding",
        "@no-auto-encoding",
        "sends the address as it is written",
    ),
    (
        "@use-os-credentials",
        "@use-os-credentials",
        "signs in as the Windows user",
    ),
    (
        "@timeout",
        "@timeout ",
        "how long the server may stay silent, such as 30 s",
    ),
    (
        "@connection-timeout",
        "@connection-timeout ",
        "how long the connection may take",
    ),
];

const HEADERS: &[&str] = &[
    "Accept",
    "Accept-Charset",
    "Accept-Encoding",
    "Accept-Language",
    "Authorization",
    "Cache-Control",
    "Connection",
    "Content-Disposition",
    "Content-Encoding",
    "Content-Language",
    "Content-Length",
    "Content-Type",
    "Cookie",
    "Date",
    "ETag",
    "Expect",
    "Forwarded",
    "From",
    "Host",
    "If-Match",
    "If-Modified-Since",
    "If-None-Match",
    "If-Range",
    "If-Unmodified-Since",
    "Last-Event-ID",
    "Origin",
    "Pragma",
    "Prefer",
    "Proxy-Authorization",
    "Range",
    "Referer",
    "Sec-WebSocket-Protocol",
    "TE",
    "Traceparent",
    "Upgrade-Insecure-Requests",
    "User-Agent",
    "Via",
    "X-Api-Key",
    "X-Correlation-ID",
    "X-Forwarded-For",
    "X-Forwarded-Host",
    "X-Forwarded-Proto",
    "X-HTTP-Method-Override",
    "X-Request-ID",
    "X-Requested-With",
];

const MIME_TYPES: &[&str] = &[
    "application/json",
    "application/x-www-form-urlencoded",
    "multipart/form-data; boundary=boundary",
    "text/plain",
    "text/html",
    "text/css",
    "text/csv",
    "text/event-stream",
    "application/xml",
    "text/xml",
    "application/graphql",
    "application/graphql-response+json",
    "application/javascript",
    "application/ld+json",
    "application/merge-patch+json",
    "application/json-patch+json",
    "application/problem+json",
    "application/x-ndjson",
    "application/yaml",
    "application/pdf",
    "application/zip",
    "application/octet-stream",
    "image/png",
    "image/jpeg",
    "image/svg+xml",
    "image/webp",
];

fn header_values(name: &str) -> &'static [&'static str] {
    match name.to_ascii_lowercase().as_str() {
        "content-type" | "accept" => MIME_TYPES,
        "authorization" | "proxy-authorization" => &[
            "Basic ",
            "Bearer ",
            "Digest ",
            "Bearer {{$auth.token(\"\")}}",
        ],
        "accept-encoding" => &[
            "gzip",
            "deflate",
            "br",
            "zstd",
            "identity",
            "gzip, deflate, br",
        ],
        "content-encoding" => &["gzip", "deflate", "br", "zstd"],
        "accept-charset" => &["utf-8"],
        "accept-language" => &["en", "en-US", "de", "fr", "es", "*"],
        "cache-control" => &["no-cache", "no-store", "max-age=0", "only-if-cached"],
        "pragma" => &["no-cache"],
        "connection" => &["keep-alive", "close"],
        "expect" => &["100-continue"],
        "prefer" => &["return=minimal", "return=representation", "respond-async"],
        "range" => &["bytes=0-"],
        "te" => &["trailers"],
        "upgrade-insecure-requests" => &["1"],
        "x-requested-with" => &["XMLHttpRequest"],
        _ => &[],
    }
}

/// With what belongs behind the name.
const DYNAMIC_VARIABLES: &[(&str, &str, &str)] = &[
    ("$uuid", "", "a random UUID"),
    ("$timestamp", "", "the seconds since 1970"),
    ("$isoTimestamp", "", "the time as text"),
    ("$randomInt", "", "a number from 0 to 1000"),
    (
        "$random.integer",
        "(0, 100)",
        "a number from the first to below the second",
    ),
    ("$random.float", "(0, 1)", "a number with a fraction"),
    ("$random.alphabetic", "(10)", "letters"),
    ("$random.alphanumeric", "(10)", "letters and digits"),
    ("$random.hexadecimal", "(16)", "hexadecimal digits"),
    ("$random.uuid", "", "a random UUID"),
    ("$random.email", "", "a made-up address"),
    ("$random.name.firstName", "", "a made-up name"),
    ("$random.name.lastName", "", "a made-up name"),
    ("$random.name.fullName", "", "a made-up name"),
    ("$random.name.username", "", "a made-up name"),
    ("$random.address.city", "", "a made-up place"),
    ("$random.address.country", "", "a country"),
    ("$random.address.zipCode", "", "five digits"),
    ("$random.address.streetAddress", "", "a made-up address"),
    ("$random.address.fullAddress", "", "a made-up address"),
    ("$random.company.name", "", "a made-up company"),
    ("$random.internet.url", "", "a made-up address"),
    ("$random.internet.domainName", "", "a made-up domain"),
    (
        "$random.internet.ipV4Address",
        "",
        "an address for documentation",
    ),
    ("$random.phoneNumber.phoneNumber", "", "a made-up number"),
    ("$random.lorem.word", "", "a word"),
    ("$random.lorem.sentence", "", "a sentence"),
    ("$random.lorem.paragraph", "", "some sentences"),
    ("$random.color.name", "", "a color"),
    ("$random.bool.bool", "", "true or false"),
    ("$env.", "", "a variable of the system"),
    (
        "$auth.token",
        "(\"\")",
        "the access token of a sign-in of the environment",
    ),
    (
        "$auth.idToken",
        "(\"\")",
        "the ID token of a sign-in of the environment",
    ),
    ("$projectRoot", "", "the folder of the project"),
    ("$historyFolder", "", "the folder of the history"),
];

/// The members that a script sees, by the text before the last dot.
fn script_members(object: &str) -> Option<&'static [(&'static str, &'static str)]> {
    Some(match object {
        "" => &[
            ("client", ""),
            ("response", ""),
            ("request", ""),
            ("crypto", ""),
            ("jwt", ""),
            ("jsonPath(object, path)", "jsonPath("),
            ("xpath(document, path)", "xpath("),
            ("console", ""),
            ("sleep(ms)", "sleep("),
            ("btoa(text)", "btoa("),
            ("atob(text)", "atob("),
        ],
        "client" => &[
            ("test(name, function)", "test("),
            ("assert(condition, message)", "assert("),
            ("log(text)", "log("),
            ("exit()", "exit()"),
            ("global", ""),
            ("variables", ""),
        ],
        "client.global" => &[
            ("set(name, value)", "set("),
            ("get(name)", "get("),
            ("isEmpty()", "isEmpty()"),
            ("clear(name)", "clear("),
            ("clearAll()", "clearAll()"),
            ("headers", ""),
        ],
        "client.global.headers" => &[("set(name, value)", "set("), ("clear(name)", "clear(")],
        "client.variables" => &[
            ("global", ""),
            ("environment", ""),
            ("file", ""),
            ("request", ""),
        ],
        "client.variables.global" | "client.variables.request" | "request.variables" => &[
            ("set(name, value)", "set("),
            ("get(name)", "get("),
            ("isEmpty()", "isEmpty()"),
            ("clear(name)", "clear("),
            ("clearAll()", "clearAll()"),
        ],
        "client.variables.environment" | "client.variables.file" | "request.environment" => {
            &[("get(name)", "get(")]
        }
        "response" => &[
            ("status", ""),
            ("body", ""),
            ("headers", ""),
            ("contentType", ""),
            ("cookies()", "cookies()"),
            ("cookiesByName(name)", "cookiesByName("),
        ],
        "response.headers" => &[
            ("valueOf(name)", "valueOf("),
            ("valuesOf(name)", "valuesOf("),
        ],
        "response.contentType" => &[("mimeType", ""), ("charset", "")],
        "request" => &[
            ("method", ""),
            ("url", ""),
            ("body", ""),
            ("headers", ""),
            ("environment", ""),
            ("variables", ""),
            ("iteration()", "iteration()"),
            ("templateValue(index)", "templateValue("),
        ],
        "request.url" | "request.body" => &[
            ("getRaw()", "getRaw()"),
            ("tryGetSubstituted()", "tryGetSubstituted()"),
        ],
        "request.headers" => &[("all()", "all()"), ("findByName(name)", "findByName(")],
        "crypto" => &[
            ("md5()", "md5()"),
            ("sha1()", "sha1()"),
            ("sha256()", "sha256()"),
            ("sha512()", "sha512()"),
            ("hmac", ""),
            ("subtle", ""),
        ],
        "crypto.hmac" => &[
            ("md5()", "md5()"),
            ("sha1()", "sha1()"),
            ("sha256()", "sha256()"),
            ("sha512()", "sha512()"),
        ],
        "jwt" => &[
            ("sign(payload, key, options)", "sign("),
            ("verify(token, key, options)", "verify("),
            ("decode(token)", "decode("),
        ],
        "console" => &[("log(text)", "log(")],
        _ => return None,
    })
}

fn is_name_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '-' | '$' | '.')
}

/// `None` where the file has free text.
pub fn suggest(text: &str, offset: usize, variables: &[KnownVariable]) -> Option<Suggestions> {
    let line_start = text.get(..offset)?.rfind('\n').map_or(0, |index| index + 1);
    let rest = text.get(offset..)?;
    let line_end = offset + rest.find('\n').unwrap_or(rest.len());
    let before = text.get(line_start..offset)?;
    let after = text.get(offset..line_end)?;
    let word_end = |is_part: fn(char) -> bool| {
        offset
            + after
                .find(|character| !is_part(character))
                .unwrap_or(after.len())
    };

    if let Some(open) = before.rfind("{{")
        && !before[open..].contains("}}")
    {
        let inner = &before[open + 2..];
        let start = offset - inner.trim_start().len();
        let end = word_end(is_name_character);
        let close = if text[end..line_end].trim_start().starts_with(['}', '(']) {
            ""
        } else {
            "}}"
        };
        return Some(Suggestions::Items(
            start..end,
            variable_suggestions(variables, close),
        ));
    }

    let parsed = parse(text);
    if let Some(script) = script_at(&parsed, offset) {
        return suggest_member(text.get(script)?, offset, word_end(is_name_character));
    }

    let trimmed = before.trim_start();
    if !trimmed.starts_with("###")
        && let Some(comment) = trimmed
            .strip_prefix("//")
            .or_else(|| trimmed.strip_prefix('#'))
    {
        let tag = comment.trim_start();
        if tag.contains(char::is_whitespace) || (!tag.is_empty() && !tag.starts_with('@')) {
            return None;
        }
        let items = TAGS
            .iter()
            .map(|(name, insert, detail)| suggestion(name, *insert, *detail));
        return Some(Suggestions::Items(
            offset - tag.len()..word_end(is_name_character),
            items.collect(),
        ));
    }

    let request = parsed
        .requests
        .iter()
        .rfind(|request| request.request_line.start <= offset);
    if let Some(request) = request
        && request.request_line.end < line_start
    {
        return suggest_header(text, offset, line_start, before, after, request);
    }
    if request.is_none() || line_start <= request.map_or(0, |request| request.request_line.start) {
        if !trimmed.contains(char::is_whitespace) {
            if !trimmed
                .chars()
                .all(|character| character.is_ascii_alphabetic())
            {
                return None;
            }
            let has_space = after.starts_with(char::is_whitespace);
            let items = METHODS.iter().map(|(method, detail)| {
                let insert = if has_space {
                    method.to_string()
                } else {
                    format!("{method} ")
                };
                suggestion(method, insert, *detail)
            });
            return Some(Suggestions::Items(
                offset - trimmed.len()..word_end(|character| character.is_ascii_alphabetic()),
                items.collect(),
            ));
        }
        if request.is_some_and(|request| request.kind == RequestKind::Grpc) {
            return suggest_grpc(trimmed, offset, word_end(is_name_character));
        }
    }
    None
}

fn variable_suggestions(variables: &[KnownVariable], close: &str) -> Vec<Suggestion> {
    let known = variables.iter().map(|variable| {
        let name = &variable.name;
        let is_plain = name
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '_' | '-'));
        let written = if is_plain {
            name.clone()
        } else {
            format!("['{name}']")
        };
        suggestion(
            name,
            format!("{written}{close}"),
            variable.value.as_deref().unwrap_or("private"),
        )
    });
    let built_in = DYNAMIC_VARIABLES.iter().map(|(name, call, detail)| {
        // The name of a system variable is still missing.
        let close = if name.ends_with('.') { "" } else { close };
        suggestion(name, format!("{name}{call}{close}"), *detail)
    });
    known.chain(built_in).collect()
}

/// The script around an offset, up to the offset.
fn script_at(parsed: &HttpFile, offset: usize) -> Option<Range<usize>> {
    let of_requests = parsed.requests.iter().flat_map(|request| {
        let before = request.pre_request_scripts.iter();
        before.chain(&request.response_handlers)
    });
    let code = |script: &Script| match &script.content {
        ScriptContent::Inline(code) => {
            let start = code.position(0);
            Some(start..start + code.as_str().len())
        }
        ScriptContent::File(_) => None,
    };
    parsed
        .common_scripts
        .iter()
        .chain(of_requests)
        .filter_map(code)
        .find(|code| code.start <= offset && offset <= code.end)
        .map(|code| code.start..offset)
}

fn suggest_member(code: &str, offset: usize, end: usize) -> Option<Suggestions> {
    let is_part =
        |character: char| character.is_alphanumeric() || matches!(character, '_' | '$' | '.');
    let path_start = code
        .rfind(|character| !is_part(character))
        .map_or(0, |index| {
            index + code[index..].chars().next().map_or(1, char::len_utf8)
        });
    let path = &code[path_start..];
    // A call before the dot has a result that nothing is known about.
    if path.starts_with('.') {
        return None;
    }
    let (object, typed) = path.rsplit_once('.').unwrap_or(("", path));
    let items = script_members(object)?.iter().map(|(label, insert)| {
        let insert = if insert.is_empty() { label } else { insert };
        suggestion(label, *insert, "")
    });
    Some(Suggestions::Items(
        offset - typed.len()..end,
        items.collect(),
    ))
}

fn suggest_header(
    text: &str,
    offset: usize,
    line_start: usize,
    before: &str,
    after: &str,
    request: &HttpRequest,
) -> Option<Suggestions> {
    // The headers end at the first empty line.
    let above = text.get(request.request_line.end..line_start)?;
    if above.lines().skip(1).any(|line| line.trim().is_empty())
        || before.starts_with(char::is_whitespace)
        || before.starts_with(['<', '>'])
    {
        return None;
    }
    let Some((name, value)) = before.split_once(':') else {
        let name_end = after
            .find(|character: char| character == ':' || character.is_whitespace())
            .unwrap_or(after.len());
        let has_colon = after[name_end..].trim_start().starts_with(':');
        let items = HEADERS.iter().map(|name| {
            let insert = if has_colon {
                name.to_string()
            } else {
                format!("{name}: ")
            };
            suggestion(name, insert, "")
        });
        return Some(Suggestions::Items(
            line_start..offset + name_end,
            items.collect(),
        ));
    };
    let values = header_values(name.trim());
    if values.is_empty() {
        return None;
    }
    // Some headers are lists, and only the last element is being written.
    let typed = value.rsplit(',').next().unwrap_or(value).trim_start();
    Some(Suggestions::Items(
        offset - typed.len()..offset,
        values
            .iter()
            .map(|value| suggestion(value, *value, ""))
            .collect(),
    ))
}

fn suggest_grpc(line: &str, offset: usize, end: usize) -> Option<Suggestions> {
    let (_, target) = line.split_once(char::is_whitespace)?;
    let target = target.trim_start();
    let without_scheme = target.split_once("://").map_or(target, |(_, rest)| rest);
    let (_, path) = without_scheme.split_once('/')?;
    Some(match path.rsplit_once('/') {
        Some((service, typed)) => {
            Suggestions::Grpc(offset - typed.len()..end, Some(service.to_string()))
        }
        None => Suggestions::Grpc(offset - path.len()..end, None),
    })
}

fn grpc_suggestions(services: &[GrpcService], service: Option<&str>) -> Vec<Suggestion> {
    match service {
        None => services
            .iter()
            .map(|service| {
                suggestion(
                    &service.name,
                    service.name.clone(),
                    format!("{} methods", service.methods.len()),
                )
            })
            .collect(),
        Some(name) => services
            .iter()
            .filter(|service| service.name == name)
            .flat_map(|service| &service.methods)
            .map(|method| {
                let stream = |is_stream: bool| if is_stream { "stream " } else { "" };
                suggestion(
                    &method.name,
                    method.name.clone(),
                    format!(
                        "{}{} → {}{}",
                        stream(method.is_client_streaming),
                        method.input,
                        stream(method.is_server_streaming),
                        method.output
                    ),
                )
            })
            .collect(),
    }
}

/// The suggestions of a request file, next to what the editor suggests anyway.
pub struct HttpCompletions {
    pub document: WeakEntity<HttpDocument>,
    pub other: Option<Rc<dyn CompletionProvider>>,
}

fn to_response(
    range: Range<usize>,
    items: Vec<Suggestion>,
    snapshot: &BufferSnapshot,
) -> CompletionResponse {
    let start = snapshot.anchor_before(range.start);
    let replace_range = start..snapshot.anchor_after(range.end);
    let completions = items.into_iter().map(|item| {
        let detail: String = item
            .detail
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(SHOWN_DETAIL)
            .collect();
        let text = if detail.is_empty() {
            item.label.clone()
        } else {
            format!("{}  {detail}", item.label)
        };
        Completion {
            replace_range: replace_range.clone(),
            new_text: item.insert,
            label: CodeLabel::filtered(text, item.label.len(), Some(&item.label), Vec::new()),
            documentation: None,
            source: CompletionSource::Custom,
            icon_path: None,
            icon_color: None,
            match_start: Some(start),
            snippet_deduplication_key: None,
            insert_text_mode: None,
            confirm: None,
            group: None,
        }
    });
    CompletionResponse {
        completions: completions.collect(),
        display_options: CompletionDisplayOptions::default(),
        is_incomplete: false,
    }
}

impl CompletionProvider for HttpCompletions {
    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        buffer_position: Anchor,
        trigger: CompletionContext,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Vec<CompletionResponse>>> {
        let others = self
            .other
            .as_ref()
            .map(|other| other.completions(buffer, buffer_position, trigger, window, cx));
        let snapshot = buffer.read(cx).snapshot();
        let Some(document) = self
            .document
            .upgrade()
            .filter(|_| snapshot.len() <= LARGEST_FILE)
        else {
            return others.unwrap_or_else(|| Task::ready(Ok(Vec::new())));
        };
        let variables = document.read(cx).variables();
        let found = cx.background_spawn({
            let snapshot = snapshot.clone();
            async move {
                let offset = buffer_position.to_offset(&snapshot);
                suggest(&snapshot.text(), offset, &variables)
            }
        });
        cx.spawn(async move |_, cx| {
            let mut responses = Vec::new();
            match found.await {
                Some(Suggestions::Items(range, items)) => {
                    responses.push(to_response(range, items, &snapshot));
                }
                Some(Suggestions::Grpc(range, service)) => {
                    // From files only. A server is asked when the user wants it.
                    let known: Arc<Vec<GrpcService>> =
                        document.read_with(cx, |document, _| document.server_services());
                    let loading = document.update(cx, |document, cx| document.proto_services(cx));
                    let from_files = match loading {
                        Some(loading) => loading.await,
                        None => Arc::default(),
                    };
                    let mut services: Vec<GrpcService> = known.to_vec();
                    for found in from_files.iter() {
                        if !services.iter().any(|known| known.name == found.name) {
                            services.push(found.clone());
                        }
                    }
                    let items = grpc_suggestions(&services, service.as_deref());
                    responses.push(to_response(range, items, &snapshot));
                }
                None => {}
            }
            if let Some(others) = others {
                // Another provider that fails must not hide these.
                responses.extend(others.await.log_err().unwrap_or_default());
            }
            Ok(responses)
        })
    }

    fn resolve_completions(
        &self,
        buffer: Entity<Buffer>,
        completion_indices: Vec<usize>,
        completions: Rc<RefCell<Box<[Completion]>>>,
        cx: &mut Context<Editor>,
    ) -> Task<Result<bool>> {
        match &self.other {
            Some(other) => other.resolve_completions(buffer, completion_indices, completions, cx),
            None => Task::ready(Ok(false)),
        }
    }

    fn apply_additional_edits_for_completion(
        &self,
        buffer: Entity<Buffer>,
        completions: Rc<RefCell<Box<[Completion]>>>,
        completion_index: usize,
        push_to_history: bool,
        all_commit_ranges: Vec<Range<Anchor>>,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Option<Transaction>>> {
        match &self.other {
            Some(other) => other.apply_additional_edits_for_completion(
                buffer,
                completions,
                completion_index,
                push_to_history,
                all_commit_ranges,
                cx,
            ),
            None => Task::ready(Ok(None)),
        }
    }

    fn is_completion_trigger(
        &self,
        buffer: &Entity<Buffer>,
        position: Anchor,
        text: &str,
        trigger_in_words: bool,
        cx: &mut Context<Editor>,
    ) -> bool {
        let snapshot = buffer.read(cx).snapshot();
        let offset = position.to_offset(&snapshot);
        let row = snapshot.offset_to_point(offset).row;
        let line_start = snapshot.point_to_offset(Point::new(row, 0));
        let mut line: String = snapshot.text_for_range(line_start..offset).collect();
        if !line.ends_with(text) {
            line.push_str(text);
        }
        if is_trigger(&line, text, trigger_in_words) {
            return true;
        }
        self.other.as_ref().is_some_and(|other| {
            other.is_completion_trigger(buffer, position, text, trigger_in_words, cx)
        })
    }

    fn show_snippets(&self) -> bool {
        self.other
            .as_ref()
            .is_some_and(|other| other.show_snippets())
    }
}

/// `line` ends with the typed text.
fn is_trigger(line: &str, typed: &str, trigger_in_words: bool) -> bool {
    let mut characters = typed.chars();
    let (Some(character), None) = (characters.next(), characters.next()) else {
        return false;
    };
    let is_in_braces = line
        .rfind("{{")
        .is_some_and(|open| !line[open..].contains("}}"));
    match character {
        '{' => line.ends_with("{{"),
        '$' => is_in_braces,
        '.' => {
            let path_start = line
                .rfind(|character| !is_name_character(character))
                .map_or(0, |index| index + 1);
            let first = line
                .get(path_start..)
                .and_then(|path| path.split('.').next())
                .unwrap_or_default();
            is_in_braces || (!first.is_empty() && script_members(first).is_some())
        }
        '/' => line.trim_start().starts_with("GRPC "),
        '@' => line
            .trim_start()
            .trim_start_matches(['#', '/'])
            .trim_start()
            .starts_with('@'),
        ' ' => line
            .trim_end()
            .strip_suffix(':')
            .is_some_and(|name| !name.is_empty() && !name.contains(char::is_whitespace)),
        '-' | '_' => trigger_in_words,
        _ => trigger_in_words && character.is_alphanumeric(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use feather_http::VariableSource;

    /// The replaced text and the labels at the mark `|`.
    fn at(text: &str) -> Option<(String, Vec<String>)> {
        let offset = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        let variables = [KnownVariable {
            name: "host.name".to_string(),
            value: None,
            source: VariableSource::Global,
        }];
        match suggest(&text, offset, &variables)? {
            Suggestions::Items(range, items) => Some((
                text[range].to_string(),
                items.into_iter().map(|item| item.label).collect(),
            )),
            Suggestions::Grpc(range, service) => {
                Some((text[range].to_string(), service.into_iter().collect()))
            }
        }
    }

    fn assert_offers(text: &str, replaced: &str, label: &str) {
        let (range, labels) = at(text).unwrap_or_else(|| panic!("nothing for {text:?}"));
        assert_eq!(range, replaced, "{text:?}");
        assert!(
            labels.iter().any(|known| known == label),
            "{text:?}: {labels:?}"
        );
    }

    #[test]
    fn every_place_gets_what_belongs_there() {
        assert_offers("### a\nPO|", "PO", "POST");
        assert_offers("|", "", "GET");
        assert_offers("GET a\n###\nru|", "ru", "run");
        assert_offers("GET a\nCont|: x", "Cont", "Content-Type");
        assert_offers("GET a\nA: b\n|\n", "", "Accept");
        assert_offers("POST a\nContent-Type: app|", "app", "application/json");
        assert_offers("GET a\nAccept: text/html, |", "", "application/json");
        assert_offers("GET {{ho|st}}/x", "host", "host.name");
        assert_offers("POST a\n\n{\"a\": \"{{$ra|\"}", "$ra", "$uuid");
        assert_offers("# @no|\nGET a", "@no", "@no-log");
        assert_offers("GET a\n\n> {% client.gl| %}", "gl", "global");
        assert_offers("GET a\n\n> {%\n  if (response.| ", "", "status");
        assert_offers(
            "< {% request.variables.s|et() %}\nGET a",
            "set",
            "get(name)",
        );
        assert_eq!(
            at("GRPC localhost:1/pkg.Ser|\n"),
            Some(("pkg.Ser".to_string(), Vec::new()))
        );
        assert_offers("GRPC localhost:1/pkg.Service/D|o\n", "Do", "pkg.Service");
    }

    #[test]
    fn free_text_gets_nothing() {
        for text in [
            "GET a\n\nbo|dy",
            "### na|me",
            "# a co|mment",
            "GET a\nX-Mine: v|",
            "GET https://exa|",
            "GET a\n\n> {% response.body.items.| %}",
            "GET a\n\n> {% response.cookies().| %}",
        ] {
            assert_eq!(at(text), None, "{text:?}");
        }
    }

    #[test]
    fn names_are_written_so_that_they_work() {
        let text = "GET {{h";
        let variables = [KnownVariable {
            name: "a.b".to_string(),
            value: Some("1".to_string()),
            source: VariableSource::Global,
        }];
        let Some(Suggestions::Items(_, items)) = suggest(text, text.len(), &variables) else {
            panic!();
        };
        assert_eq!(items[0], suggestion("a.b", "['a.b']}}", "1"));
    }

    #[test]
    fn typing_opens_the_list_where_something_is_known() {
        assert!(is_trigger("GET {{", "{", false));
        assert!(!is_trigger("{", "{", true));
        assert!(is_trigger("Accept: ", " ", false));
        assert!(!is_trigger("some words ", " ", true));
        assert!(is_trigger("# @", "@", false));
        assert!(!is_trigger("mail@", "@", true));
        assert!(is_trigger("  (response.", ".", false));
        assert!(!is_trigger("A sentence.", ".", false));
    }
}
