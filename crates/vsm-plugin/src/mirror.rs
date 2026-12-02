//! Port of `internal/plugin/mirror.go` (piece 3).

use anyhow::{anyhow, bail, Result};
use reqwest::Url;
use std::{collections::BTreeMap, fs, io::ErrorKind};

use crate::{
    java_mirror::{temurin_mirror_path, JAVA_CHINA_MIRROR},
    util::{env_value, uses_proxy, vsm_home},
};

const MIRROR_SOURCES: &[(&str, &str)] = &[
    ("go", "https://go.dev/dl/"),
    ("node", "https://nodejs.org/dist/"),
    ("java", "https://github.com/adoptium/"),
    ("npm", "https://registry.npmjs.org/"),
    ("github", "https://github.com/"),
    ("github-api", "https://api.github.com/"),
];

pub fn custom_mirrors() -> Result<BTreeMap<String, String>> {
    let path = vsm_home()
        .unwrap_or_else(|| ".vsm".into())
        .join("mirror-sources.json");
    match fs::read(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(err) => Err(err.into()),
        Ok(data) => serde_json::from_slice::<Option<_>>(&data)
            .map(Option::unwrap_or_default)
            .map_err(|err| anyhow!("自定义镜像配置无效: {err}")),
    }
}

pub fn validate_mirror(source: &str, raw: &str) -> Result<()> {
    if !MIRROR_SOURCES.iter().any(|&(name, _)| name == source) {
        bail!("未知镜像源 {source:?}（支持 go/node/java/npm/github/github-api）");
    }
    vsm_netcfg::validate_url(raw)?;
    let url = Url::parse(raw)?;
    if url.query().is_some_and(|q| !q.is_empty()) || url.fragment().is_some_and(|f| !f.is_empty()) {
        bail!("镜像基地址不能包含 query 或 fragment");
    }
    Ok(())
}

pub fn npm_registry() -> String {
    if mirror_mode() == "off" {
        return String::new();
    }
    custom_mirrors()
        .ok()
        .and_then(|mut values| values.remove("npm"))
        .filter(|raw| validate_mirror("npm", raw).is_ok())
        .unwrap_or_default()
}

pub fn mirror_mode() -> String {
    let mode = env_value("VSM_MIRROR");
    if !mode.trim().is_empty() {
        return mode.trim().to_lowercase();
    }
    vsm_home()
        .and_then(|home| fs::read_to_string(home.join("mirror")).ok())
        .map_or_else(String::new, |mode| mode.trim().to_lowercase())
}

pub fn mirror_url(raw: &str) -> String {
    let mut mode = mirror_mode();
    if mode.is_empty() || mode == "auto" {
        if uses_proxy(raw) {
            return raw.into();
        }
        mode = "cn".into();
    }
    if mode == "off" {
        return raw.into();
    }

    let java_path = temurin_mirror_path(raw);
    if let Ok(custom) = custom_mirrors() {
        if let Some((path, base)) = java_path
            .as_ref()
            .zip(custom.get("java"))
            .filter(|(_, base)| validate_mirror("java", base).is_ok())
        {
            return format!("{}/{path}", base.trim_end_matches('/'));
        }
        for &(source, prefix) in MIRROR_SOURCES {
            if source == "java" {
                continue;
            }
            if let Some((base, rest)) = custom
                .get(source)
                .zip(raw.strip_prefix(prefix))
                .filter(|(base, _)| validate_mirror(source, base).is_ok())
            {
                return format!(
                    "{}/{}",
                    base.trim_end_matches('/'),
                    if source == "github" { raw } else { rest }
                );
            }
        }
    }
    if mode == "cn" {
        if let Some(path) = java_path {
            return format!("{JAVA_CHINA_MIRROR}{path}");
        }
        for (prefix, mirror) in [
            ("https://go.dev/dl/", "https://golang.google.cn/dl/"),
            (
                "https://nodejs.org/dist/",
                "https://npmmirror.com/mirrors/node/",
            ),
            (
                "https://github.com/",
                "https://ghfast.top/https://github.com/",
            ),
        ] {
            if let Some(rest) = raw.strip_prefix(prefix) {
                return format!("{mirror}{rest}");
            }
        }
    }
    raw.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixtures::{environment, set_env},
        java_mirror::download_urls,
    };
    #[test]
    fn automatic_mirrors_prefer_proxy_then_domestic_source() {
        let _home = environment();
        set_env("VSM_MIRROR", "auto");
        set_env("VSM_PROXY", "http://127.0.0.1:7897");
        let urls = [
            "https://github.com/a/b/releases/download/v/file.zip",
            "https://nodejs.org/dist/index.json",
        ];
        for raw in urls {
            assert_eq!(mirror_url(raw), raw);
        }
        set_env("VSM_PROXY", "off");
        assert_eq!(
            mirror_url(urls[0]),
            format!("https://ghfast.top/{}", urls[0])
        );
        assert_eq!(
            download_urls(urls[0]),
            [mirror_url(urls[0]), urls[0].into()]
        );
        set_env("VSM_MIRROR", "off");
        assert_eq!(mirror_url(urls[0]), urls[0]);
    }
    #[test]
    fn custom_mirrors_are_per_source_and_off_overrides() {
        let home = environment();
        set_env("VSM_MIRROR", "custom");
        fs::write(home.path().join("mirror-sources.json"), r#"{"github":"https://mirror.example","github-api":"https://api.example/","node":"https://node.example/dist","npm":"https://npm.example/"}"#).unwrap();
        for (input, want) in [
            (
                "https://github.com/a/b/releases/download/v/file",
                "https://mirror.example/https://github.com/a/b/releases/download/v/file",
            ),
            (
                "https://api.github.com/repos/a/b/releases?per_page=5",
                "https://api.example/repos/a/b/releases?per_page=5",
            ),
            (
                "https://nodejs.org/dist/index.json",
                "https://node.example/dist/index.json",
            ),
            ("https://registry.npmjs.org/pkg", "https://npm.example/pkg"),
        ] {
            assert_eq!(mirror_url(input), want);
        }
        assert_eq!(npm_registry(), "https://npm.example/");
        set_env("VSM_MIRROR", "off");
        let input = "https://github.com/a/b/file";
        assert_eq!(mirror_url(input), input);
        assert!(npm_registry().is_empty());
        for bad in [
            "http://remote.example/",
            "https://user:pass@mirror.example",
            "https://mirror.example/?token=x",
        ] {
            assert!(validate_mirror("github", bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn mirror_url_cn() {
        let _home = environment();
        set_env("VSM_MIRROR", "cn");
        for (input, want) in [
            (
                "https://go.dev/dl/go1.22.0.windows-amd64.zip",
                "https://golang.google.cn/dl/go1.22.0.windows-amd64.zip",
            ),
            (
                "https://nodejs.org/dist/index.json",
                "https://npmmirror.com/mirrors/node/index.json",
            ),
            (
                "https://github.com/astral-sh/x/releases/download/a.tar.gz",
                "https://ghfast.top/https://github.com/astral-sh/x/releases/download/a.tar.gz",
            ),
            (
                "https://api.github.com/repos/x/y/releases",
                "https://api.github.com/repos/x/y/releases",
            ),
        ] {
            assert_eq!(mirror_url(input), want);
        }
    }
    #[test]
    fn mirror_url_off() {
        let _home = environment();
        let input = "https://go.dev/dl/go1.22.0.linux-amd64.tar.gz";
        assert_eq!(mirror_url(input), input);
    }
}
