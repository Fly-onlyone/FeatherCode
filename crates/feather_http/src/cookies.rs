use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, Utc};

use crate::encoding::{Scheme, Target};

const HEADER: &str = "# domain\tpath\tname\tvalue\tdate";
const MAXIMUM_COOKIES: usize = 300;
/// The form JetBrains writes, for example `Mon, 12-Apr-2021 02:34:25`.
const DATE_FORMAT: &str = "%a, %d-%b-%Y %H:%M:%S";
const NEVER: &str = "-1";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cookie {
    /// With a leading dot when the subdomains get the cookie too.
    domain: String,
    path: String,
    name: String,
    value: String,
    expires: Option<DateTime<Utc>>,
    /// The file has no column for this, so it is only known until the IDE closes.
    is_secure: bool,
}

/// The cookies of `http-client.cookies`.
#[derive(Clone, Debug, Default)]
pub(crate) struct CookieJar {
    cookies: Vec<Cookie>,
    /// Lines of the file that can't be read, kept as they are.
    unknown_lines: Vec<String>,
}

impl CookieJar {
    /// Takes over what the file says, because the user may edit it between two requests.
    /// `is_kept` names the values that were left out of the file on purpose.
    pub fn read(&mut self, text: &str, is_kept: impl Fn(&str) -> bool) {
        let known = std::mem::take(&mut self.cookies);
        self.unknown_lines.clear();
        for line in text.lines() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            match parse_line(line) {
                Some(mut cookie) => {
                    cookie.is_secure = known
                        .iter()
                        .any(|known| known.is_same(&cookie) && known.is_secure);
                    self.store(cookie);
                }
                None => self.unknown_lines.push(line.to_string()),
            }
        }
        for cookie in known {
            if is_kept(&cookie.value) {
                self.store(cookie);
            }
        }
    }

    /// The text for the file. Cookies whose value must not reach the disk are left out.
    pub fn write(&self, is_left_out: impl Fn(&str) -> bool) -> String {
        let now = Utc::now();
        let mut text = HEADER.to_string();
        text.push('\n');
        for cookie in &self.cookies {
            if cookie.is_expired(now) || is_left_out(&cookie.value) {
                continue;
            }
            let date = match cookie.expires {
                Some(expires) => expires.format(DATE_FORMAT).to_string(),
                None => NEVER.to_string(),
            };
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{date}\n",
                cookie.domain, cookie.path, cookie.name, cookie.value
            ));
        }
        for line in &self.unknown_lines {
            text.push_str(line);
            text.push('\n');
        }
        text
    }

    /// Names and values for a request, the longest path first.
    pub fn matching(&self, target: &Target) -> Vec<(String, String)> {
        let now = Utc::now();
        let path = target.path_and_query.split('?').next().unwrap_or("/");
        let mut found: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|cookie| {
                !cookie.is_expired(now)
                    && (!cookie.is_secure || target.scheme == Scheme::Https)
                    && matches_domain(&cookie.domain, &target.host)
                    && matches_path(&cookie.path, path)
            })
            .collect();
        found.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        found
            .into_iter()
            .map(|cookie| (cookie.name.clone(), cookie.value.clone()))
            .collect()
    }

    /// Stores a `Set-Cookie` header.
    pub fn receive(&mut self, header: &str, target: &Target) {
        if let Some(cookie) = parse_set_cookie(header, target) {
            self.store(cookie);
        }
    }

    fn store(&mut self, cookie: Cookie) {
        self.cookies.retain(|known| !known.is_same(&cookie));
        let now = Utc::now();
        if cookie.is_expired(now) {
            return;
        }
        self.cookies.push(cookie);
        if self.cookies.len() > MAXIMUM_COOKIES {
            self.cookies.remove(0);
        }
    }
}

impl Cookie {
    fn is_same(&self, other: &Cookie) -> bool {
        self.name == other.name && self.domain == other.domain && self.path == other.path
    }

    fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires.is_some_and(|expires| expires <= now)
    }
}

fn matches_domain(domain: &str, host: &str) -> bool {
    match domain.strip_prefix('.') {
        Some(domain) => {
            host.eq_ignore_ascii_case(domain)
                || host
                    .len()
                    .checked_sub(domain.len() + 1)
                    .and_then(|start| host.get(start..))
                    .is_some_and(|end| {
                        end.strip_prefix('.')
                            .is_some_and(|end| end.eq_ignore_ascii_case(domain))
                    })
        }
        None => host.eq_ignore_ascii_case(domain),
    }
}

fn matches_path(cookie_path: &str, path: &str) -> bool {
    path.strip_prefix(cookie_path)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || cookie_path.ends_with('/'))
}

fn parse_line(line: &str) -> Option<Cookie> {
    let mut fields: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
    if fields.len() != 5 {
        // The documentation shows the columns with spaces between them.
        fields = line.trim().splitn(5, ' ').map(str::trim).collect();
    }
    let [domain, path, name, value, date] = fields.as_slice() else {
        return None;
    };
    let expires = match date.trim() {
        NEVER => None,
        date => Some(parse_date(date)?),
    };
    Some(Cookie {
        domain: domain.trim().to_ascii_lowercase(),
        path: path.trim().to_string(),
        name: name.to_string(),
        value: value.to_string(),
        expires,
        is_secure: false,
    })
}

fn parse_set_cookie(header: &str, target: &Target) -> Option<Cookie> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let (name, value) = (name.trim(), value.trim());
    // A tab or a line break would become another column or row of the file.
    if name.is_empty() || name.contains(char::is_control) || value.contains(char::is_control) {
        return None;
    }
    let request_path = target.path_and_query.split('?').next().unwrap_or("/");
    let default_path = match request_path.rfind('/') {
        Some(0) | None => "/",
        Some(index) => &request_path[..index],
    };
    let mut cookie = Cookie {
        domain: target.host.to_ascii_lowercase(),
        path: default_path.to_string(),
        name: name.to_string(),
        value: value.to_string(),
        expires: None,
        is_secure: false,
    };
    let mut maximum_age = None;
    for attribute in parts {
        let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "domain" => {
                let domain = value.trim_start_matches('.').to_ascii_lowercase();
                if domain.is_empty() || domain == cookie.domain {
                    if !domain.is_empty() && domain.parse::<std::net::IpAddr>().is_err() {
                        cookie.domain = format!(".{domain}");
                    }
                    continue;
                }
                let with_dot = format!(".{domain}");
                // A server may only set cookies for itself and the domains above it, and not
                // for everything under a top level domain.
                if !matches_domain(&with_dot, &target.host) || !domain.contains('.') {
                    return None;
                }
                cookie.domain = with_dot;
            }
            "path" if value.starts_with('/') && !value.contains(char::is_control) => {
                cookie.path = value.to_string();
            }
            "expires" => cookie.expires = parse_date(value),
            "max-age" => maximum_age = value.parse::<i64>().ok(),
            "secure" => cookie.is_secure = true,
            _ => {}
        }
    }
    if let Some(seconds) = maximum_age {
        let now = Utc::now();
        cookie.expires = if seconds <= 0 {
            Some(DateTime::<Utc>::UNIX_EPOCH)
        } else {
            // An age beyond the calendar never ends.
            TimeDelta::try_seconds(seconds).and_then(|age| now.checked_add_signed(age))
        };
    }
    Some(cookie)
}

/// Reads the date forms that servers use: with spaces or hyphens, with two or four digits for
/// the year. The time zone is always GMT.
fn parse_date(text: &str) -> Option<DateTime<Utc>> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let mut day = None;
    let mut month = None;
    let mut year = None;
    let mut time = None;
    for token in text.split([' ', ',', '-', '\t']) {
        if token.is_empty() {
            continue;
        }
        if time.is_none() && token.contains(':') {
            let mut numbers = token.split(':').map(str::parse::<u32>);
            let hour = numbers.next()?.ok()?;
            let minute = numbers.next()?.ok()?;
            let second = numbers.next().and_then(Result::ok).unwrap_or(0);
            time = Some((hour, minute, second));
        } else if let Ok(number) = token.parse::<i32>() {
            if day.is_none() && token.len() <= 2 {
                day = u32::try_from(number).ok();
            } else if year.is_none() {
                year = Some(match number {
                    0..=69 => number + 2000,
                    70..=99 => number + 1900,
                    _ => number,
                });
            }
        } else if month.is_none() {
            let start = token.get(..3).unwrap_or_default().to_ascii_lowercase();
            month = MONTHS
                .iter()
                .position(|name| *name == start)
                .and_then(|index| u32::try_from(index + 1).ok());
        }
    }
    let (hour, minute, second) = time?;
    let date: NaiveDateTime =
        NaiveDate::from_ymd_opt(year?, month?, day?)?.and_hms_opt(hour, minute, second)?;
    Some(date.and_utc())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(url: &str) -> Target {
        Target::from_url(&url.parse().unwrap()).unwrap()
    }

    fn names(jar: &CookieJar, url: &str) -> Vec<String> {
        jar.matching(&target(url))
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    #[test]
    fn reads_and_writes_the_file_of_jetbrains() {
        let text = "# domain\tpath\tname\tvalue\tdate\n\
                    localhost\t/\tsession\tabc\t-1\n\
                    shop.example.test\t/cart\titem\ta b\tMon, 12-Apr-2100 02:34:25\n";
        let mut jar = CookieJar::default();
        jar.read(&text.replace('\n', "\r\n"), |_| false);
        assert_eq!(jar.write(|_| false), text);
        assert_eq!(names(&jar, "http://localhost:8080/x"), ["session"]);

        jar.read(".example.test / userId 0x4d2 -1", |_| false);
        assert_eq!(names(&jar, "http://a.example.test/"), ["userId"]);
        assert!(names(&jar, "http://localhost/").is_empty());
    }

    #[test]
    fn a_broken_line_survives_and_an_old_cookie_does_not() {
        let mut jar = CookieJar::default();
        jar.read(
            "what is this\nlocalhost\t/\told\t1\tMon, 12-Apr-2021 02:34:25\n",
            |_| false,
        );
        assert_eq!(jar.write(|_| false), format!("{HEADER}\nwhat is this\n"));
    }

    #[test]
    fn cookies_go_only_where_they_belong() {
        let mut jar = CookieJar::default();
        let origin = target("https://api.example.test/v1/login");
        jar.receive("host=1", &origin);
        jar.receive("domain=1; Domain=example.test; Path=/", &origin);
        jar.receive("secure=1; Path=/; Secure", &origin);
        jar.receive("foreign=1; Domain=other.test", &origin);
        jar.receive("top=1; Domain=test", &origin);
        jar.receive("tab=a\tb", &origin);
        assert_eq!(
            names(&jar, "https://api.example.test/v1/users"),
            ["host", "domain", "secure"]
        );
        assert_eq!(
            names(&jar, "http://api.example.test/v1"),
            ["host", "domain"]
        );
        assert_eq!(names(&jar, "http://api.example.test/v10"), ["domain"]);
        assert_eq!(names(&jar, "http://www.example.test/"), ["domain"]);
        assert!(names(&jar, "http://notexample.test/").is_empty());

        jar.receive("host=; Max-Age=0", &origin);
        jar.receive("domain=2; Domain=example.test; Path=/; Max-Age=60", &origin);
        assert_eq!(
            jar.matching(&target("http://api.example.test/v1/users")),
            [("domain".to_string(), "2".to_string())]
        );
    }

    #[test]
    fn reads_the_dates_that_servers_write() {
        let expected = parse_date("Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        assert_eq!(expected.timestamp(), 1_445_412_480);
        for text in [
            "Wed, 21-Oct-2015 07:28:00 GMT",
            "Wednesday, 21-Oct-15 07:28:00 GMT",
            "Wed Oct 21 07:28:00 2015",
        ] {
            assert_eq!(parse_date(text), Some(expected), "{text}");
        }
        assert_eq!(parse_date("soon"), None);
    }

    #[test]
    fn keeps_at_most_300_cookies() {
        let mut jar = CookieJar::default();
        let origin = target("http://localhost/");
        for index in 0..310 {
            jar.receive(&format!("c{index}=1"), &origin);
        }
        assert_eq!(names(&jar, "http://localhost/").len(), 300);
        assert!(!names(&jar, "http://localhost/").contains(&"c0".to_string()));
    }
}
