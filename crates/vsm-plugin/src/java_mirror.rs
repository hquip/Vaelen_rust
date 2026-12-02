//! Port of `internal/plugin/java_mirror.go` (piece 3).

use regex::Regex;
use reqwest::Url;
use std::sync::LazyLock;

use crate::{mirror::mirror_url, util::path_unescape};

pub(crate) const JAVA_CHINA_MIRROR: &str = "https://mirrors.tuna.tsinghua.edu.cn/Adoptium/";

pub(crate) fn temurin_mirror_path(raw: &str) -> Option<String> {
    static FILENAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^OpenJDK([0-9]+)U-jdk_(x64|aarch64|x86)_(windows|linux|mac)_hotspot_[A-Za-z0-9._+-]+\.(zip|tar\.gz)$",
    ).unwrap()
    });
    let url = Url::parse(raw).ok()?;
    if !raw.starts_with("https://github.com/")
        || url.query().is_some_and(|q| !q.is_empty())
        || url.fragment().is_some_and(|f| !f.is_empty())
    {
        return None;
    }
    let path = path_unescape(url.path());
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    if parts.len() != 6 || parts[0] != "adoptium" || parts[2..4] != ["releases", "download"] {
        return None;
    }
    let caps = FILENAME.captures(parts[5])?;
    if parts[1] != format!("temurin{}-binaries", &caps[1]) {
        return None;
    }
    Some(format!(
        "{}/jdk/{}/{}/{}",
        &caps[1], &caps[2], &caps[3], parts[5]
    ))
}

pub fn download_urls(original: &str) -> Vec<String> {
    let preferred = mirror_url(original);
    if preferred == original {
        vec![preferred]
    } else {
        vec![preferred, original.into()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{environment, set_env};
    #[test]
    fn temurin_mirror_path_and_download_urls() {
        let home = environment();
        let raw = "https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.12.1%2B1/OpenJDK21U-jdk_x64_windows_hotspot_21.0.12.1_1.zip";
        let path = temurin_mirror_path(raw).unwrap();
        assert_eq!(
            path,
            "21/jdk/x64/windows/OpenJDK21U-jdk_x64_windows_hotspot_21.0.12.1_1.zip"
        );
        set_env("VSM_MIRROR", "cn");
        assert_eq!(
            download_urls(raw),
            [format!("{JAVA_CHINA_MIRROR}{path}"), raw.into()]
        );
        for bad in [
            "https://github.com/adoptium/temurin21-binaries/releases/download/jdk/file.zip?token=x",
            "https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21/OpenJDK22U-jdk_x64_windows_hotspot_21.zip",
        ] {
            assert!(temurin_mirror_path(bad).is_none(), "{bad}");
        }
        for good in [
            "https://github.com/adoptium/temurin8-binaries/releases/download/jdk8u442-b06/OpenJDK8U-jdk_x64_linux_hotspot_8u442b06.tar.gz",
            "https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17/OpenJDK17U-jdk_aarch64_mac_hotspot_17.0.16_8.tar.gz",
        ] {
            assert!(temurin_mirror_path(good).is_some(), "{good}");
        }
        set_env("VSM_MIRROR", "off");
        assert_eq!(download_urls(raw), [raw]);
        set_env("VSM_MIRROR", "custom");
        std::fs::write(
            home.path().join("mirror-sources.json"),
            r#"{"java":"https://java.example/Adoptium/","github":"https://proxy.example/"}"#,
        )
        .unwrap();
        assert_eq!(
            mirror_url(raw),
            format!("https://java.example/Adoptium/{path}")
        );
    }
}
