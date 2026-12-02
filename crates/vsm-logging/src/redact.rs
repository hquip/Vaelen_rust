//! Port of `internal/logging/redact.go` (piece 1).

use regex::{Captures, Regex};
use std::{env, sync::LazyLock};
use url::Url;

static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(?:https?|socks5h?)://[^\s"'<>]+"#).unwrap());
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)((?:[\w-]*(?:password|passwd|token|secret|api[_-]?key)|authorization)\s*[=:]\s*)(?:"[^"]*"|'[^']*'|[^\s,;]+)"#).unwrap()
});
static BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]+").unwrap());
static USERINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[^\s:/@"'<>]+:[^\s@"'<>]+@"#).unwrap());

pub(crate) fn sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "token",
        "secret",
        "authorization",
        "api_key",
        "apikey",
        "api-key",
        "cookie",
    ]
    .iter()
    .any(|word| key.contains(word))
}

pub fn redact(value: &str) -> String {
    let mut value = value.to_owned();
    for (key, secret) in env::vars_os() {
        if let (Some(key), Some(secret)) = (key.to_str(), secret.to_str()) {
            if sensitive_key(key) && secret.len() >= 4 {
                value = value.replace(secret, "[REDACTED]");
            }
        }
    }
    let value = URL.replace_all(&value, |captures: &Captures<'_>| {
        let raw = &captures[0];
        if Url::parse(raw).is_err() {
            return "[REDACTED_URL]".to_owned();
        }
        let (scheme, rest) = raw.split_once("://").unwrap();
        let (rest, fragment) = rest.split_once('#').map_or((rest, ""), |(rest, fragment)| {
            (
                rest,
                if fragment.is_empty() {
                    "#"
                } else {
                    "#REDACTED"
                },
            )
        });
        let (rest, query) = rest
            .split_once('?')
            .map_or((rest, ""), |(rest, _)| (rest, "?REDACTED"));
        let end = rest.find('/').unwrap_or(rest.len());
        let (credentials, rest) = rest[..end]
            .rfind('@')
            .map_or(("", rest), |at| ("REDACTED@", &rest[at + 1..]));
        format!("{scheme}://{credentials}{rest}{query}{fragment}")
    });
    let value = USERINFO.replace_all(&value, "REDACTED@");
    let value = BEARER.replace_all(&value, "$1 [REDACTED]");
    SECRET.replace_all(&value, "${1}[REDACTED]").into_owned()
}
