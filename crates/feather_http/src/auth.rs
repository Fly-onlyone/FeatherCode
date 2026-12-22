use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use http::HeaderMap;
use http::header::WWW_AUTHENTICATE;
use rand::Rng as _;
use sha2::Digest as _;

/// Credentials in an `Authorization` header the way the format writes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Credentials {
    /// The finished value of the header.
    Header(String),
    /// User and password, sent only as the answer to a challenge.
    Digest(String, String),
}

/// Reads `Basic user password`, `Basic user:password` and `Digest user password`. Everything
/// else, such as a digest header that is written out with its parameters, is sent as it is.
pub(crate) fn parse_authorization(value: &str) -> Credentials {
    let trimmed = value.trim();
    let (scheme, rest) = trimmed
        .split_once(char::is_whitespace)
        .unwrap_or((trimmed, ""));
    let rest = rest.trim();
    let pair = rest
        .split_once(char::is_whitespace)
        .map(|(user, password)| (user, password.trim_start()));
    if scheme.eq_ignore_ascii_case("basic") {
        let pair = pair.or_else(|| rest.split_once(':'));
        if let Some((user, password)) = pair {
            return Credentials::Header(basic(user, password));
        }
    } else if scheme.eq_ignore_ascii_case("digest")
        && let Some((user, password)) = pair
        && !user.contains('=')
    {
        return Credentials::Digest(user.to_string(), password.to_string());
    }
    Credentials::Header(value.to_string())
}

pub(crate) fn basic(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        BASE64_STANDARD.encode(format!("{user}:{password}"))
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Algorithm {
    Md5,
    Sha256,
}

impl Algorithm {
    fn hash(self, text: &str) -> String {
        match self {
            Self::Md5 => format!("{:x}", md5::Md5::digest(text.as_bytes())),
            Self::Sha256 => format!("{:x}", sha2::Sha256::digest(text.as_bytes())),
        }
    }
}

/// A `WWW-Authenticate: Digest` header (RFC 7616).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DigestChallenge {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    algorithm: Algorithm,
    /// The name as the server wrote it, because it must be sent back.
    algorithm_name: Option<String>,
    is_session: bool,
    has_quality: bool,
    pub stale: bool,
}

impl DigestChallenge {
    /// The strongest challenge that can be answered.
    pub fn parse(headers: &HeaderMap) -> Option<Self> {
        let challenges: Vec<Self> = headers
            .get_all(WWW_AUTHENTICATE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(split_challenges)
            .filter_map(|(scheme, parameters)| {
                if !scheme.eq_ignore_ascii_case("digest") {
                    return None;
                }
                Self::from_parameters(&parameters)
            })
            .collect();
        challenges
            .iter()
            .find(|challenge| challenge.algorithm == Algorithm::Sha256)
            .or_else(|| challenges.first())
            .cloned()
    }

    fn from_parameters(parameters: &[(String, String)]) -> Option<Self> {
        let get = |name: &str| {
            parameters
                .iter()
                .find(|(known, _)| known.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone())
        };
        let algorithm_name = get("algorithm");
        let (algorithm, is_session) = match algorithm_name
            .as_deref()
            .unwrap_or("MD5")
            .to_ascii_uppercase()
            .as_str()
        {
            "MD5" => (Algorithm::Md5, false),
            "MD5-SESS" => (Algorithm::Md5, true),
            "SHA-256" => (Algorithm::Sha256, false),
            "SHA-256-SESS" => (Algorithm::Sha256, true),
            _ => return None,
        };
        let has_quality = match get("qop") {
            Some(qualities) => {
                if !qualities
                    .split(',')
                    .any(|quality| quality.trim().eq_ignore_ascii_case("auth"))
                {
                    return None;
                }
                true
            }
            None => false,
        };
        Some(Self {
            realm: get("realm").unwrap_or_default(),
            nonce: get("nonce")?,
            opaque: get("opaque"),
            algorithm,
            algorithm_name,
            is_session,
            has_quality,
            stale: get("stale").is_some_and(|stale| stale.eq_ignore_ascii_case("true")),
        })
    }

    /// How often a request may be sent again for this challenge. A stale one says that only the
    /// nonce was too old, not that the password is wrong.
    pub fn attempts(&self) -> u32 {
        if self.stale { 3 } else { 1 }
    }

    pub fn answer(
        &self,
        user: &str,
        password: &str,
        method: &str,
        uri: &str,
        nonce_count: u32,
    ) -> String {
        let random: [u8; 16] = rand::rng().random();
        let client_nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        self.answer_with(user, password, method, uri, nonce_count, &client_nonce)
    }

    fn answer_with(
        &self,
        user: &str,
        password: &str,
        method: &str,
        uri: &str,
        nonce_count: u32,
        client_nonce: &str,
    ) -> String {
        let nonce = &self.nonce;
        let count = format!("{nonce_count:08x}");
        let mut secret = self
            .algorithm
            .hash(&format!("{user}:{}:{password}", self.realm));
        if self.is_session {
            secret = self
                .algorithm
                .hash(&format!("{secret}:{nonce}:{client_nonce}"));
        }
        let request = self.algorithm.hash(&format!("{method}:{uri}"));
        let response = if self.has_quality {
            self.algorithm.hash(&format!(
                "{secret}:{nonce}:{count}:{client_nonce}:auth:{request}"
            ))
        } else {
            self.algorithm.hash(&format!("{secret}:{nonce}:{request}"))
        };
        let mut header = format!(
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", response=\"{response}\"",
            quote(user),
            quote(&self.realm),
            quote(nonce)
        );
        if let Some(algorithm) = &self.algorithm_name {
            header.push_str(&format!(", algorithm={algorithm}"));
        }
        if self.has_quality {
            header.push_str(&format!(
                ", qop=auth, nc={count}, cnonce=\"{client_nonce}\""
            ));
        } else if self.is_session {
            header.push_str(&format!(", cnonce=\"{client_nonce}\""));
        }
        if let Some(opaque) = &self.opaque {
            header.push_str(&format!(", opaque=\"{}\"", quote(opaque)));
        }
        header
    }
}

fn quote(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Splits `Digest a="b, c", d=e, Basic realm="x"` into schemes with their parameters.
fn split_challenges(value: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut challenges: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for part in split_outside_quotes(value) {
        let part = part.trim();
        let name = part.split('=').next().unwrap_or_default().trim_end();
        let parameter = match name.split_once(char::is_whitespace) {
            Some((scheme, _)) => {
                challenges.push((scheme.to_string(), Vec::new()));
                part[scheme.len()..].trim_start()
            }
            None if !part.contains('=') => {
                if !part.is_empty() {
                    challenges.push((part.to_string(), Vec::new()));
                }
                continue;
            }
            None => part,
        };
        if let Some((name, value)) = parameter.split_once('=')
            && let Some((_, parameters)) = challenges.last_mut()
        {
            parameters.push((name.trim().to_string(), unquote(value.trim())));
        }
    }
    challenges
}

fn split_outside_quotes(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut is_quoted = false;
    let mut is_escaped = false;
    for (index, character) in text.char_indices() {
        match character {
            _ if is_escaped => is_escaped = false,
            '\\' if is_quoted => is_escaped = true,
            '"' => is_quoted = !is_quoted,
            ',' if !is_quoted => {
                parts.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

fn unquote(text: &str) -> String {
    let Some(inner) = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
    else {
        return text.to_string();
    };
    let mut result = String::with_capacity(inner.len());
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            result.extend(characters.next());
        } else {
            result.push(character);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn challenge(value: &str) -> DigestChallenge {
        let mut headers = HeaderMap::new();
        headers.insert(WWW_AUTHENTICATE, value.parse().unwrap());
        DigestChallenge::parse(&headers).unwrap()
    }

    // The examples of RFC 7616, section 3.9.1.
    #[test]
    fn digest_matches_the_examples_of_the_standard() {
        for (algorithm, response) in [
            ("MD5", "8ca523f5e9506fed4657c9700eebdbec"),
            (
                "SHA-256",
                "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1",
            ),
        ] {
            let header = challenge(&format!(
                "Digest realm=\"http-auth@example.org\", qop=\"auth, auth-int\", algorithm={algorithm}, \
                 nonce=\"7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v\", \
                 opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\""
            ))
            .answer_with(
                "Mufasa",
                "Circle of Life",
                "GET",
                "/dir/index.html",
                1,
                "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
            );
            assert!(
                header.contains(&format!("response=\"{response}\"")),
                "{header}"
            );
            assert!(header.contains("nc=00000001"));
            assert!(header.contains("opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\""));
        }
    }

    #[test]
    fn the_stronger_challenge_wins_and_unknown_ones_are_left_out() {
        let found = challenge(
            "Basic realm=\"a, b\", Digest realm=\"x\", nonce=\"1\", algorithm=MD5, \
             Digest realm=\"x\", nonce=\"2\", algorithm=SHA-256, stale=true",
        );
        assert_eq!(found.nonce, "2");
        assert!(found.stale);

        let mut headers = HeaderMap::new();
        headers.insert(
            WWW_AUTHENTICATE,
            "Digest realm=\"x\", nonce=\"1\", algorithm=SHA-512-256"
                .parse()
                .unwrap(),
        );
        assert_eq!(DigestChallenge::parse(&headers), None);
    }

    #[test]
    fn reads_the_written_forms_of_credentials() {
        let header = |text: &str| Credentials::Header(text.to_string());
        assert_eq!(
            parse_authorization("Basic user pass word"),
            header("Basic dXNlcjpwYXNzIHdvcmQ=")
        );
        assert_eq!(
            parse_authorization("Basic user:password"),
            header("Basic dXNlcjpwYXNzd29yZA==")
        );
        assert_eq!(
            parse_authorization("Basic dXNlcjpwYXNzd29yZA=="),
            header("Basic dXNlcjpwYXNzd29yZA==")
        );
        assert_eq!(
            parse_authorization("Digest user password"),
            Credentials::Digest("user".to_string(), "password".to_string())
        );
        assert_eq!(
            parse_authorization("Digest username=\"a\", realm=\"b\""),
            header("Digest username=\"a\", realm=\"b\"")
        );
        assert_eq!(parse_authorization("Bearer abc"), header("Bearer abc"));
    }
}
