//! Port of `internal/plugin/util.go` (piece 3).

use anyhow::{anyhow, bail, Context, Result};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::{StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize};
use std::{cmp::Ordering, env, io::Read, path::PathBuf, sync::LazyLock, thread, time::Duration};
use vsm_netcfg::{client, direct_client, route_for_url, Client};

use crate::mirror::mirror_url;

pub(crate) const MAX_METADATA_BYTES: usize = 16 << 20;
pub(crate) const MAX_GITHUB_PAGES: usize = 10;
const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b':')
    .remove(b'=')
    .remove(b'@');

pub(crate) fn path_escape(value: &str) -> String {
    utf8_percent_encode(value, PATH_SEGMENT).to_string()
}

pub(crate) fn path_unescape(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .into_owned()
}

pub(crate) fn vsm_home() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(home) = crate::fixtures::test_env("VSM_HOME") {
        return Some(home.into());
    }
    env::var_os("VSM_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".vsm")))
}

pub(crate) fn env_value(key: &str) -> String {
    #[cfg(test)]
    if let Some(value) = crate::fixtures::test_env(key) {
        return value;
    }
    env::var(key).unwrap_or_default()
}

pub(crate) fn proxy_setting() -> String {
    #[cfg(test)]
    if let Some(setting) = crate::fixtures::test_env("VSM_PROXY") {
        return setting;
    }
    vsm_netcfg::proxy_setting()
}

pub(crate) fn uses_proxy(raw: &str) -> bool {
    #[cfg(test)]
    if let Some(setting) = crate::fixtures::test_env("VSM_PROXY") {
        return vsm_netcfg::normalize(&setting)
            .is_ok_and(|normalized| !normalized.is_empty() && normalized != "off");
    }
    route_for_url(raw).is_ok_and(|route| !route.proxy.is_empty())
}

pub(crate) const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const SLOW_METADATA_TIMEOUT: Duration = Duration::from_secs(120);
static METADATA_CLIENT: LazyLock<Client> = LazyLock::new(|| client(METADATA_TIMEOUT));
static SLOW_METADATA_CLIENT: LazyLock<Client> = LazyLock::new(|| client(SLOW_METADATA_TIMEOUT));
static METADATA_DIRECT_CLIENT: LazyLock<Client> = LazyLock::new(|| direct_client(METADATA_TIMEOUT));

pub(crate) struct MetadataResponse {
    pub status: StatusCode,
    pub body: Box<dyn Read>,
}

pub(crate) fn metadata_response(raw: &str, timeout: Duration) -> Result<MetadataResponse> {
    let url = Url::parse(raw)?;
    let send = |direct| -> Result<MetadataResponse> {
        #[cfg(test)]
        if let Some(response) = crate::fixtures::respond(&url, direct) {
            return Ok(response);
        }
        let client = if direct {
            &*METADATA_DIRECT_CLIENT
        } else if timeout == SLOW_METADATA_TIMEOUT {
            &*SLOW_METADATA_CLIENT
        } else {
            &*METADATA_CLIENT
        };
        let response = client.get(raw).header("User-Agent", "vsm").send()?;
        Ok(MetadataResponse {
            status: response.status(),
            body: Box::new(response),
        })
    };
    let response = send(false)?;
    if url.scheme() == "https"
        && url.host_str() == Some("api.github.com")
        && matches!(
            response.status,
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
        )
        && uses_proxy(raw)
    {
        drop(response);
        #[cfg(not(test))]
        vsm_logging::record(
            "info",
            "plugin",
            "metadata.direct.fallback",
            vsm_logging::Fields::from([
                ("reason".into(), "proxy API rate limit".into()),
                ("url".into(), raw.into()),
            ]),
        );
        return send(true);
    }
    Ok(response)
}

pub(crate) fn fetch_json<T: DeserializeOwned>(url: &str) -> Result<T> {
    fetch_json_with_timeout(&mirror_url(url), METADATA_TIMEOUT)
}

pub(crate) fn fetch_json_slow<T: DeserializeOwned>(url: &str) -> Result<T> {
    fetch_json_with_timeout(&mirror_url(url), SLOW_METADATA_TIMEOUT)
}

#[derive(Debug, thiserror::Error)]
#[error("元数据超过 16 MiB 上限，请减小分页大小")]
pub(crate) struct MetadataTooLarge;

pub(crate) fn fetch_json_with_timeout<T: DeserializeOwned>(
    raw: &str,
    timeout: Duration,
) -> Result<T> {
    for attempt in 0..3 {
        let result = (|| {
            let response = metadata_response(raw, timeout)?;
            if response.status != StatusCode::OK {
                bail!("请求 {raw} 失败: HTTP {}", response.status.as_u16());
            }
            let mut data = Vec::new();
            response
                .body
                .take((MAX_METADATA_BYTES + 1) as u64)
                .read_to_end(&mut data)
                .context("读取响应失败")?;
            if data.len() > MAX_METADATA_BYTES {
                return Err(anyhow!(MetadataTooLarge).context(raw.to_owned()));
            }
            serde_json::from_slice(&data).context("元数据 JSON 不完整或无效")
        })();
        match result {
            Ok(value) => return Ok(value),
            Err(err) if err.is::<MetadataTooLarge>() => return Err(err),
            Err(err) if attempt == 2 => {
                return Err(err.context(format!(
                    "获取元数据 {raw} 失败（已尝试 3 次；请检查 vsm proxy / mirror）"
                )));
            }
            Err(_) => thread::sleep(Duration::from_millis((attempt + 1) * 200)),
        }
    }
    unreachable!()
}

pub(crate) fn ext_for(os: &str) -> &'static str {
    if os == "windows" {
        ".zip"
    } else {
        ".tar.gz"
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct GhAsset {
    pub name: String,
    #[serde(rename = "browser_download_url")]
    pub url: String,
    pub digest: Option<String>,
    pub size: i64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct GhRelease {
    pub tag_name: String,
    pub prerelease: bool,
    pub draft: bool,
    pub assets: Vec<GhAsset>,
}

pub(crate) fn github_releases(owner: &str, repo: &str) -> Result<Vec<GhRelease>> {
    github_pages(owner, repo, "releases")
}

pub(crate) fn github_latest(owner: &str, repo: &str) -> Result<GhRelease> {
    fetch_json(&format!(
        "https://api.github.com/repos/{owner}/{repo}/releases/latest"
    ))
}

pub(crate) fn github_tags(owner: &str, repo: &str) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Tag {
        name: String,
    }
    Ok(github_pages::<Tag>(owner, repo, "tags")?
        .into_iter()
        .map(|tag| tag.name)
        .collect())
}

fn github_pages<T: DeserializeOwned>(owner: &str, repo: &str, endpoint: &str) -> Result<Vec<T>> {
    let mut all = Vec::new();
    for page in 1..=MAX_GITHUB_PAGES {
        let result = fetch_json::<Vec<T>>(&format!(
            "https://api.github.com/repos/{owner}/{repo}/{endpoint}?per_page=100&page={page}"
        ));
        let batch = match result {
            Ok(batch) => batch,
            Err(err) if page == 1 => return Err(err),
            Err(_) => break,
        };
        let count = batch.len();
        all.extend(batch);
        if count < 100 {
            break;
        }
    }
    Ok(all)
}

pub(crate) fn compare_ver(a: &str, b: &str) -> Ordering {
    let mut a = a.split('.');
    let mut b = b.split('.');
    loop {
        let (x, y) = (a.next(), b.next());
        if x.is_none() && y.is_none() {
            return Ordering::Equal;
        }
        let ord = leading_int(x.unwrap_or_default()).cmp(&leading_int(y.unwrap_or_default()));
        if !ord.is_eq() {
            return ord;
        }
    }
}

fn leading_int(s: &str) -> isize {
    s.bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0isize, |n, digit| {
            n.wrapping_mul(10).wrapping_add((digit - b'0').into())
        })
}

pub(crate) fn joined(root: &str, parts: &[&str]) -> String {
    let mut path = PathBuf::from(root);
    path.extend(parts);
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixtures::{environment, fixture, set_env},
        python::PythonPlugin,
        registry::detect_commands,
        Plugin, Target,
    };
    use serde_json::Value;
    use std::{cell::Cell, rc::Rc};
    #[test]
    fn compare_ver() {
        assert!(super::compare_ver("1.22.0", "1.21.0").is_gt());
        assert!(super::compare_ver("1.0", "1.0.0").is_eq());
        assert!(super::compare_ver("2.0", "10.0").is_lt());
    }
    #[test]
    fn detect_commands_aliases() {
        let cmds = detect_commands();
        assert!(cmds.contains_key("go"));
        assert!(cmds["python"].contains(&"python3".into()));
    }
    #[test]
    fn python_metadata_recovers_from_proxy_rate_limit() {
        let _home = environment();
        set_env("VSM_PROXY", "http://127.0.0.1:7897");
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        fixture(move |url, direct| {
            if direct {
                count.set(count.get() + 1);
                assert_eq!(
                    (url.scheme(), url.host_str()),
                    ("https", Some("api.github.com"))
                );
                (200, r#"{"value":42}"#)
            } else {
                (403, "")
            }
        });
        let url = "https://api.github.com/repos/astral-sh/python-build-standalone/releases";
        let got: Value = fetch_json(url).unwrap();
        assert_eq!(got["value"], 42);
        assert_eq!(calls.get(), 1);
        set_env("VSM_PROXY", "off");
        assert!(fetch_json::<Value>(url).is_err());
        assert_eq!(calls.get(), 1);
        set_env("VSM_PROXY", "http://127.0.0.1:7897");
        assert!(fetch_json::<Value>("https://example.com/metadata").is_err());
        assert_eq!(calls.get(), 1);
    }
    #[test]
    fn metadata_too_large_is_not_unexpected_eof() {
        fixture(|_, _| {
            (
                200,
                format!("{{\"padding\":\"{}\"}}", "x".repeat(MAX_METADATA_BYTES)),
            )
        });
        assert!(fetch_json::<Value>("http://localhost/")
            .unwrap_err()
            .is::<MetadataTooLarge>());
    }
    #[test]
    fn metadata_retries_broken_json() {
        let attempts = Rc::new(Cell::new(0));
        let count = attempts.clone();
        fixture(move |_, _| {
            count.set(count.get() + 1);
            (
                200,
                if count.get() == 1 {
                    r#"{"value":"#
                } else {
                    r#"{"value":42}"#
                },
            )
        });
        let got: Value = fetch_json("http://localhost/").unwrap();
        assert_eq!(got["value"], 42);
        assert_eq!(attempts.get(), 2);
    }
    #[test]
    fn python_install_stops_after_matching_release_without_truncating_catalog() {
        let _home = environment();
        let pages = Rc::new(Cell::new(0));
        let count = pages.clone();
        fixture(move |url, _| {
            count.set(count.get() + 1);
            let page = url.query_pairs().find(|(k, _)| k == "page").unwrap().1;
            (
                200,
                if page == "1" {
                    r#"[{"assets":[{"name":"cpython-3.12.10+20261013-x86_64-pc-windows-msvc-install_only.tar.gz","browser_download_url":"https://github.com/test/python.tar.gz"}]},{},{},{},{}]"#
                } else {
                    r#"[{"assets":[{"name":"cpython-3.11.9+20251013-x86_64-pc-windows-msvc-install_only.tar.gz"}]}]"#
                },
            )
        });
        let p = PythonPlugin::default();
        for _ in 0..2 {
            p.download_url("3.12.10", &Target::new("windows", "amd64"))
                .unwrap();
        }
        assert_eq!(pages.get(), 1);
        assert_eq!(p.list_all().unwrap(), ["3.12.10", "3.11.9"]);
        assert_eq!(pages.get(), 3);
    }
    #[test]
    fn python_uses_small_pages_and_reuses_metadata() {
        let _home = environment();
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        fixture(move |url, _| {
            count.set(count.get() + 1);
            assert_eq!(
                url.query_pairs().find(|(k, _)| k == "per_page").unwrap().1,
                "5"
            );
            (
                200,
                r#"[{"tag_name":"20261013","assets":[{"name":"cpython-3.12.10+20261013-x86_64-pc-windows-msvc-install_only.tar.gz","browser_download_url":"https://github.com/test/python/releases/download/v/file.tar.gz"}]}]"#,
            )
        });
        let p = PythonPlugin::default();
        assert_eq!(p.list_all().unwrap(), ["3.12.10"]);
        p.download_url("3.12.10", &Target::new("windows", "amd64"))
            .unwrap();
        assert_eq!(calls.get(), 1);
    }
}
