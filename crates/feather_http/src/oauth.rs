use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use http::{HeaderName, HeaderValue, Method};
use oauth_callback_server::{OAuthCallbackServerConfig, start_oauth_callback_server_with_config};
use parking_lot::Mutex;
use rand::Rng as _;
use serde_json::Value;
use sha2::Digest as _;
use url::Url;

use crate::auth::basic;
use crate::body::RequestBody;
use crate::client::{ClientSettings, PreparedRequest, SendContext, Transport, header_value, send};
use crate::encoding::{Target, encode_data};
use crate::error::HttpError;
use crate::session::Interaction;
use crate::tls::TlsChoice;
use crate::variables::VariableMap;

/// A token that runs out while the request is on its way is of no use.
const EXPIRY_MARGIN: Duration = Duration::from_secs(10);
const DEFAULT_DEVICE_LIFETIME: u64 = 600;
const DEFAULT_POLL_INTERVAL: u64 = 5;
const MAXIMUM_ANSWER: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Access,
    Id,
}

/// What the user needs to sign in on another page or device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCode {
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: Duration,
}

#[derive(Clone, Debug)]
struct Token {
    access: String,
    id: Option<String>,
    refresh: Option<String>,
    expires_at: Option<Instant>,
}

impl Token {
    fn is_expired(&self) -> bool {
        self.expires_at
            .is_some_and(|expires_at| expires_at <= Instant::now() + EXPIRY_MARGIN)
    }
}

/// The tokens of this session. They are never written to a file.
#[derive(Default)]
pub(crate) struct TokenStore {
    /// Locked while a token is fetched, so that two requests do not open two sign-in pages.
    tokens: tokio::sync::Mutex<HashMap<String, Token>>,
    /// Every token that was seen, for the mask of the history.
    secrets: Mutex<HashSet<String>>,
}

pub(crate) struct TokenRequest<'a> {
    pub id: &'a str,
    pub kind: TokenKind,
    pub environment: Option<&'a str>,
    /// The `Security.Auth` entry with its variables replaced.
    pub configuration: &'a VariableMap,
    /// Fetch a new token although there is a valid one.
    pub is_forced: bool,
}

pub(crate) struct TokenContext<'a> {
    pub settings: &'a ClientSettings,
    pub tls: TlsChoice,
    pub interaction: &'a dyn Interaction,
}

impl TokenStore {
    pub fn secrets(&self) -> Vec<String> {
        self.secrets.lock().iter().cloned().collect()
    }

    pub async fn token(
        &self,
        request: TokenRequest<'_>,
        context: &TokenContext<'_>,
    ) -> Result<String, HttpError> {
        let sign_in = SignIn::read(request.id, request.configuration)?;
        let token = match &sign_in.grant {
            Grant::Mock { token, id_token } => Token {
                access: token.clone(),
                id: id_token.clone(),
                refresh: None,
                expires_at: None,
            },
            _ => self.fetch(&request, &sign_in, context).await?,
        };
        self.remember_secrets(&token);
        if request.kind == TokenKind::Id || sign_in.uses_id_token {
            token
                .id
                .ok_or_else(|| sign_in.error("the server sent no ID token"))
        } else {
            Ok(token.access)
        }
    }

    fn remember_secrets(&self, token: &Token) {
        let mut secrets = self.secrets.lock();
        secrets.insert(token.access.clone());
        secrets.extend(token.id.clone());
        secrets.extend(token.refresh.clone());
    }

    async fn fetch(
        &self,
        request: &TokenRequest<'_>,
        sign_in: &SignIn,
        context: &TokenContext<'_>,
    ) -> Result<Token, HttpError> {
        // A changed configuration is another sign-in, so it is a part of the key.
        let key = format!(
            "{}\n{}\n{}",
            request.environment.unwrap_or_default(),
            request.id,
            serde_json::to_string(request.configuration).unwrap_or_default()
        );
        let mut tokens = self.tokens.lock().await;
        let known = tokens.get(&key).cloned();
        if let Some(token) = &known
            && !request.is_forced
            && !token.is_expired()
        {
            return Ok(token.clone());
        }
        if !request.is_forced && !sign_in.acquires_automatically {
            return Err(sign_in.error(
                "\"Acquire Automatically\" is off and there is no valid token. Get one by hand first",
            ));
        }
        let refresh = known
            .filter(|_| !request.is_forced)
            .and_then(|token| token.refresh);
        let mut fetched = None;
        if let Some(refresh) = refresh {
            match sign_in.refresh(&refresh, context).await {
                Ok(mut token) => {
                    token.refresh.get_or_insert(refresh);
                    fetched = Some(token);
                }
                Err(error) => log::info!("a token could not be refreshed: {error}"),
            }
        }
        let token = match fetched {
            Some(token) => token,
            None => sign_in.authorize(context).await?,
        };
        tokens.insert(key, token.clone());
        Ok(token)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Everywhere,
    AuthRequest,
    TokenRequest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientCredentials {
    None,
    InBody,
    Basic,
}

#[derive(Clone, Debug)]
struct CodeProof {
    is_plain: bool,
    verifier: Option<String>,
}

#[derive(Clone, Debug)]
enum Grant {
    Mock {
        token: String,
        id_token: Option<String>,
    },
    AuthorizationCode {
        auth_url: String,
        redirect_url: Option<String>,
        proof: Option<CodeProof>,
    },
    ClientCredentials,
    Password {
        user: String,
        password: String,
    },
    Device {
        device_url: String,
        opens_complete_url: bool,
    },
}

#[derive(Clone, Debug)]
struct SignIn {
    id: String,
    grant: Grant,
    token_url: String,
    client_id: String,
    client_secret: Option<String>,
    client_credentials: ClientCredentials,
    scope: Option<String>,
    acquires_automatically: bool,
    uses_id_token: bool,
    parameters: Vec<(String, String, Use)>,
    headers: Vec<(String, String, Use)>,
}

struct Proof {
    verifier: String,
    challenge: String,
    method: &'static str,
}

impl SignIn {
    fn read(id: &str, configuration: &VariableMap) -> Result<Self, HttpError> {
        let error = |message: String| HttpError::SignIn {
            id: id.to_string(),
            message,
        };
        let text = |name: &str| {
            configuration
                .get(name)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        let required = |name: &str| {
            text(name).ok_or_else(|| error(format!("\"{name}\" is missing in its configuration")))
        };
        let flag = |name: &str, default: bool| {
            configuration
                .get(name)
                .and_then(Value::as_bool)
                .unwrap_or(default)
        };

        let is_mock = match text("Type").as_deref() {
            Some("OAuth2") | None => false,
            Some("Mock") => true,
            Some(other) => {
                return Err(error(format!("the type \"{other}\" is not known")));
            }
        };
        let grant = if is_mock {
            Grant::Mock {
                token: required("Token")?,
                id_token: text("ID Token"),
            }
        } else {
            match required("Grant Type")?.as_str() {
                "Authorization Code" => Grant::AuthorizationCode {
                    auth_url: required("Auth URL")?,
                    redirect_url: text("Redirect URL"),
                    proof: read_code_proof(configuration.get("PKCE")).map_err(error)?,
                },
                "Client Credentials" => Grant::ClientCredentials,
                "Password" => Grant::Password {
                    user: required("Username")?,
                    password: required("Password")?,
                },
                "Device Authorization" => Grant::Device {
                    device_url: required("Device Auth URL")?,
                    opens_complete_url: flag("Open Complete URI", false),
                },
                "Implicit" => {
                    return Err(error(
                        "the grant type \"Implicit\" only works in a browser inside the IDE. Use \"Authorization Code\" with PKCE instead"
                            .to_string(),
                    ));
                }
                other => return Err(error(format!("the grant type \"{other}\" is not known"))),
            }
        };
        let client_credentials = match text("Client Credentials").as_deref() {
            Some("none") => ClientCredentials::None,
            Some("in body") => ClientCredentials::InBody,
            Some("basic") | None => ClientCredentials::Basic,
            Some(other) => {
                return Err(error(format!(
                    "\"Client Credentials\" can be \"none\", \"in body\" or \"basic\", not \"{other}\""
                )));
            }
        };
        Ok(Self {
            id: id.to_string(),
            token_url: if is_mock {
                String::new()
            } else {
                required("Token URL")?
            },
            client_id: if is_mock {
                String::new()
            } else {
                required("Client ID")?
            },
            grant,
            client_secret: text("Client Secret"),
            client_credentials,
            scope: text("Scope"),
            acquires_automatically: flag("Acquire Automatically", true),
            uses_id_token: flag("Use ID Token", false),
            parameters: read_custom(configuration.get("Custom Request Parameters")),
            headers: read_custom(configuration.get("Custom Request Headers")),
        })
    }

    fn error(&self, message: impl Into<String>) -> HttpError {
        HttpError::SignIn {
            id: self.id.clone(),
            message: message.into(),
        }
    }

    fn custom_parameters(&self, place: Use) -> impl Iterator<Item = (String, String)> {
        self.parameters
            .iter()
            .filter(move |(_, _, scope)| *scope == Use::Everywhere || *scope == place)
            .map(|(name, value, _)| (name.clone(), value.clone()))
    }

    fn scope_parameter(&self) -> Option<(String, String)> {
        self.scope.clone().map(|scope| ("scope".to_string(), scope))
    }

    async fn authorize(&self, context: &TokenContext<'_>) -> Result<Token, HttpError> {
        match &self.grant {
            Grant::Mock { .. } => Err(self.error("a mock has no server")),
            Grant::ClientCredentials => {
                let mut form = vec![pair("grant_type", "client_credentials")];
                form.extend(self.scope_parameter());
                self.request_token(form, context).await
            }
            Grant::Password { user, password } => {
                let mut form = vec![
                    pair("grant_type", "password"),
                    pair("username", user),
                    pair("password", password),
                ];
                form.extend(self.scope_parameter());
                self.request_token(form, context).await
            }
            Grant::AuthorizationCode {
                auth_url,
                redirect_url,
                proof,
            } => {
                self.authorize_in_browser(
                    auth_url,
                    redirect_url.as_deref(),
                    proof.as_ref(),
                    context,
                )
                .await
            }
            Grant::Device {
                device_url,
                opens_complete_url,
            } => {
                self.authorize_device(device_url, *opens_complete_url, context)
                    .await
            }
        }
    }

    async fn refresh(&self, token: &str, context: &TokenContext<'_>) -> Result<Token, HttpError> {
        let form = vec![
            pair("grant_type", "refresh_token"),
            pair("refresh_token", token),
        ];
        self.request_token(form, context).await
    }

    async fn authorize_in_browser(
        &self,
        auth_url: &str,
        redirect_url: Option<&str>,
        proof: Option<&CodeProof>,
        context: &TokenContext<'_>,
    ) -> Result<Token, HttpError> {
        let configuration = match redirect_url {
            Some(url) => callback_configuration(url).map_err(|message| self.error(message))?,
            None => OAuthCallbackServerConfig::default(),
        };
        // It can wait for the port to become free.
        let (server_url, callback) = tokio::task::spawn_blocking(move || {
            start_oauth_callback_server_with_config(configuration)
        })
        .await
        .map_err(|error| self.error(error.to_string()))?
        .map_err(|error| self.error(format!("{error:#}")))?;
        // Servers compare the URL letter by letter with the one they know.
        let redirect_url = redirect_url.map_or(server_url, str::to_string);

        let state = random_text();
        let proof = proof.map(prove);
        let mut url = Url::parse(auth_url)
            .map_err(|error| self.error(format!("\"Auth URL\" is not valid ({error})")))?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &self.client_id)
                .append_pair("redirect_uri", &redirect_url)
                .append_pair("state", &state);
            if let Some(scope) = &self.scope {
                query.append_pair("scope", scope);
            }
            if let Some(proof) = &proof {
                query
                    .append_pair("code_challenge", &proof.challenge)
                    .append_pair("code_challenge_method", proof.method);
            }
            for (name, value) in self.custom_parameters(Use::AuthRequest) {
                query.append_pair(&name, &value);
            }
        }
        context
            .interaction
            .open_browser(url.as_str())
            .await
            .map_err(|message| self.error(format!("the browser can't be opened ({message})")))?;

        let answer = callback
            .await
            .map_err(|_| self.error("nobody signed in within two minutes"))?
            .map_err(|error| self.error(format!("{error:#}")))?;
        if answer.state != state {
            return Err(self.error("the answer of the browser belongs to another sign-in"));
        }
        let mut form = vec![
            pair("grant_type", "authorization_code"),
            pair("code", &answer.code),
            pair("redirect_uri", &redirect_url),
        ];
        if let Some(proof) = proof {
            form.push(pair("code_verifier", &proof.verifier));
        }
        self.request_token(form, context).await
    }

    async fn authorize_device(
        &self,
        device_url: &str,
        opens_complete_url: bool,
        context: &TokenContext<'_>,
    ) -> Result<Token, HttpError> {
        let mut form = vec![pair("client_id", &self.client_id)];
        form.extend(self.scope_parameter());
        form.extend(self.custom_parameters(Use::AuthRequest));
        let answer = self
            .post_form(device_url, form, Use::AuthRequest, false, context)
            .await?;
        let text = |name: &str| answer.get(name).and_then(Value::as_str);
        let number =
            |name: &str, default: u64| answer.get(name).and_then(Value::as_u64).unwrap_or(default);
        let (Some(device_code), Some(user_code), Some(verification_url)) = (
            text("device_code"),
            text("user_code"),
            text("verification_uri").or_else(|| text("verification_url")),
        ) else {
            return Err(self.error(describe_refusal(&answer)));
        };
        let lifetime = Duration::from_secs(number("expires_in", DEFAULT_DEVICE_LIFETIME));
        let mut interval =
            Duration::from_secs(number("interval", DEFAULT_POLL_INTERVAL).clamp(1, 60));
        context
            .interaction
            .show_device_code(&DeviceCode {
                user_code: user_code.to_string(),
                verification_url: verification_url.to_string(),
                expires_in: lifetime,
            })
            .await;
        let page = text("verification_uri_complete")
            .filter(|_| opens_complete_url)
            .unwrap_or(verification_url);
        context
            .interaction
            .open_browser(page)
            .await
            .map_err(|message| self.error(format!("the browser can't be opened ({message})")))?;

        let started = Instant::now();
        while started.elapsed() < lifetime {
            tokio::time::sleep(interval).await;
            let form = vec![
                pair("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                pair("device_code", device_code),
            ];
            let answer = self.post_token_form(form, context).await?;
            match answer.get("error").and_then(Value::as_str) {
                Some("authorization_pending") => {}
                Some("slow_down") => interval += Duration::from_secs(DEFAULT_POLL_INTERVAL),
                _ => return self.read_token(&answer),
            }
        }
        Err(self.error("the code expired before anybody signed in"))
    }

    async fn request_token(
        &self,
        form: Vec<(String, String)>,
        context: &TokenContext<'_>,
    ) -> Result<Token, HttpError> {
        let answer = self.post_token_form(form, context).await?;
        self.read_token(&answer)
    }

    async fn post_token_form(
        &self,
        mut form: Vec<(String, String)>,
        context: &TokenContext<'_>,
    ) -> Result<Value, HttpError> {
        let mut uses_basic = false;
        match (self.client_credentials, &self.client_secret) {
            (ClientCredentials::Basic, Some(_)) => uses_basic = true,
            (ClientCredentials::InBody, Some(secret)) => {
                form.push(pair("client_id", &self.client_id));
                form.push(pair("client_secret", secret));
            }
            // A client without a secret still has to say who it is.
            _ => form.push(pair("client_id", &self.client_id)),
        }
        form.extend(self.custom_parameters(Use::TokenRequest));
        self.post_form(
            &self.token_url,
            form,
            Use::TokenRequest,
            uses_basic,
            context,
        )
        .await
    }

    async fn post_form(
        &self,
        url: &str,
        form: Vec<(String, String)>,
        place: Use,
        uses_basic: bool,
        context: &TokenContext<'_>,
    ) -> Result<Value, HttpError> {
        let target = Url::parse(url)
            .map_err(|error| error.to_string())
            .and_then(|url| Target::from_url(&url))
            .map_err(|error| self.error(format!("\"{url}\" can't be opened ({error})")))?;
        let mut headers = vec![
            (ACCEPT, HeaderValue::from_static("application/json")),
            (
                CONTENT_TYPE,
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            ),
        ];
        if uses_basic {
            let secret = self.client_secret.as_deref().unwrap_or_default();
            let value = basic(
                &encode_component(&self.client_id),
                &encode_component(secret),
            );
            headers.push((AUTHORIZATION, header_value(&value)?));
        }
        for (name, value, scope) in &self.headers {
            if *scope != Use::Everywhere && *scope != place {
                continue;
            }
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| self.error(format!("\"{name}\" is not a possible header")))?;
            headers.retain(|(known, _)| *known != name);
            headers.push((name, header_value(value)?));
        }
        let mut body = RequestBody::default();
        body.push(
            form.iter()
                .map(|(name, value)| format!("{}={}", encode_data(name), encode_component(value)))
                .collect::<Vec<_>>()
                .join("&"),
        );
        let request = PreparedRequest {
            method: Method::POST,
            target,
            version: None,
            headers,
            body,
            digest: None,
            follow_redirects: false,
            store_cookies: false,
            connect_timeout: context.settings.connect_timeout,
            read_timeout: context.settings.read_timeout,
            stream_timeout: None,
            transport: Transport::Http,
        };
        let response = send(
            &request,
            &SendContext {
                settings: context.settings,
                tls: context.tls.clone(),
                cookies: None,
                observer: &|_| {},
            },
        )
        .await?;
        let content = response
            .body
            .read(MAXIMUM_ANSWER)
            .await
            .map_err(|error| self.error(error.to_string()))?;
        serde_json::from_slice(&content).map_err(|_| {
            self.error(format!(
                "the server answered {} without the expected data",
                response.status
            ))
        })
    }

    fn read_token(&self, answer: &Value) -> Result<Token, HttpError> {
        let text = |name: &str| answer.get(name).and_then(Value::as_str).map(str::to_string);
        let Some(access) = text("access_token") else {
            return Err(self.error(describe_refusal(answer)));
        };
        // Some servers write the number as text.
        let expires_in = answer.get("expires_in").and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        });
        Ok(Token {
            access,
            id: text("id_token"),
            refresh: text("refresh_token"),
            expires_at: expires_in
                .and_then(|seconds| Instant::now().checked_add(Duration::from_secs(seconds))),
        })
    }
}

/// `+` would mean a space in a form.
fn encode_component(text: &str) -> String {
    encode_data(&text.replace('%', "%25")).replace('+', "%2B")
}

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

fn describe_refusal(answer: &Value) -> String {
    let text = |name: &str| answer.get(name).and_then(Value::as_str);
    match (text("error"), text("error_description")) {
        (Some(error), Some(description)) => {
            format!("the server refused it: {description} ({error})")
        }
        (Some(error), None) => format!("the server refused it ({error})"),
        _ => "the server's answer has no token".to_string(),
    }
}

fn read_code_proof(value: Option<&Value>) -> Result<Option<CodeProof>, String> {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => Ok(None),
        Some(Value::Bool(true)) => Ok(Some(CodeProof {
            is_plain: false,
            verifier: None,
        })),
        Some(Value::Object(options)) => {
            let text = |name: &str| options.get(name).and_then(Value::as_str);
            let is_plain = match text("Code Challenge Method")
                .unwrap_or("SHA-256")
                .to_ascii_lowercase()
                .as_str()
            {
                "plain" => true,
                "sha-256" | "s256" => false,
                other => return Err(format!("the PKCE method \"{other}\" is not known")),
            };
            Ok(Some(CodeProof {
                is_plain,
                verifier: text("Code Verifier").map(str::to_string),
            }))
        }
        Some(_) => Err("\"PKCE\" must be true, false or an object".to_string()),
    }
}

fn prove(proof: &CodeProof) -> Proof {
    let verifier = proof.verifier.clone().unwrap_or_else(random_text);
    if proof.is_plain {
        Proof {
            challenge: verifier.clone(),
            verifier,
            method: "plain",
        }
    } else {
        Proof {
            challenge: BASE64_URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes())),
            verifier,
            method: "S256",
        }
    }
}

fn random_text() -> String {
    let random: [u8; 32] = rand::rng().random();
    BASE64_URL_SAFE_NO_PAD.encode(random)
}

/// Reads `{"name": "value", "name": ["a", "b"], "name": {"Value": ..., "Use": ...}}`.
fn read_custom(value: Option<&Value>) -> Vec<(String, String, Use)> {
    let mut found = Vec::new();
    for (name, value) in value.and_then(Value::as_object).into_iter().flatten() {
        let (value, place) = match value.get("Value") {
            Some(inner) => {
                let place = match value.get("Use").and_then(Value::as_str) {
                    Some("In Auth Request") => Use::AuthRequest,
                    Some("In Token Request") => Use::TokenRequest,
                    _ => Use::Everywhere,
                };
                (inner, place)
            }
            None => (value, Use::Everywhere),
        };
        let values = match value {
            Value::Array(values) => values.as_slice(),
            value => std::slice::from_ref(value),
        };
        for value in values {
            found.push((name.clone(), crate::variables::value_text(value), place));
        }
    }
    found
}

/// The browser has to come back to this computer, because the IDE has no browser of its own that
/// could watch where another page leads.
fn callback_configuration(redirect_url: &str) -> Result<OAuthCallbackServerConfig, String> {
    let url = Url::parse(redirect_url)
        .map_err(|error| format!("\"Redirect URL\" is not valid ({error})"))?;
    let host = match (url.scheme(), url.host_str()) {
        ("http", Some("localhost")) => "localhost",
        ("http", Some("127.0.0.1")) => "127.0.0.1",
        _ => {
            return Err(
                "\"Redirect URL\" must start with http://localhost or http://127.0.0.1, because Feather waits there for the browser"
                    .to_string(),
            );
        }
    };
    Ok(OAuthCallbackServerConfig {
        host,
        preferred_port: url.port().unwrap_or(80),
        fallback_port: None,
        path: static_text(url.path()),
    })
}

/// The callback server wants text that lives forever. Each path is kept once.
fn static_text(text: &str) -> &'static str {
    static KNOWN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock();
    if let Some(found) = known.iter().find(|known| **known == text) {
        return found;
    }
    let leaked: &'static str = Box::leak(text.to_string().into_boxed_str());
    known.push(leaked);
    leaked
}

#[cfg(test)]
mod tests {
    use super::*;

    // The example of RFC 7636, appendix B.
    #[test]
    fn proves_the_code_as_the_standard_says() {
        let proof = prove(&CodeProof {
            is_plain: false,
            verifier: Some("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_string()),
        });
        assert_eq!(
            proof.challenge,
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(proof.method, "S256");
    }

    #[test]
    fn the_browser_must_come_back_to_this_computer() {
        for url in [
            "https://localhost:1/x",
            "http://example.test/x",
            "myapp://callback",
        ] {
            assert!(callback_configuration(url).is_err(), "{url}");
        }
        let configuration = callback_configuration("http://localhost:12345/foo/bar").unwrap();
        assert_eq!(configuration.preferred_port, 12345);
        assert_eq!(configuration.path, "/foo/bar");
        assert!(std::ptr::eq(static_text("/foo/bar"), configuration.path));
    }
}
