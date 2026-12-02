//! Port of `internal/plugin/language_sources.go` (piece 3).

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use reqwest::Url;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
    sync::LazyLock,
};

use crate::{
    checksum::{checksum_for, checksum_line, fetch_json_official, fetch_official, valid_hex},
    dotnet::SDK_VERSION,
    github_backend::asset_format,
    util::{compare_ver, github_releases, joined, path_escape, path_unescape, GhRelease},
    Artifact, ArtifactProvider, InstallPreparer, Plugin, Target,
};

#[derive(Debug, Clone, Copy)]
pub enum ReleaseLanguage {
    Godot,
    Vyper,
}

static RELEASE_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+(?:\.[0-9]+)?$").unwrap());

impl ReleaseLanguage {
    fn repo(self) -> &'static str {
        match self {
            Self::Godot => "godotengine/godot",
            Self::Vyper => "vyperlang/vyper",
        }
    }
}

fn godot_platform(target: &Target) -> Option<&'static str> {
    Some(match (target.os.as_str(), target.arch.as_str()) {
        ("windows", "amd64") => "win64",
        ("windows", "arm64") => "windows_arm64",
        ("linux", "amd64") => "linux.x86_64",
        ("linux", "arm64") => "linux.arm64",
        ("darwin", "amd64" | "arm64") => "macos.universal",
        _ => return None,
    })
}

impl Plugin for ReleaseLanguage {
    fn name(&self) -> &str {
        match self {
            Self::Godot => "godot",
            Self::Vyper => "vyper",
        }
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        let mut paths = vec![root.into(), joined(root, &["bin"])];
        if matches!(self, Self::Godot) {
            paths.extend([
                joined(root, &["Godot.app", "Contents", "MacOS"]),
                joined(root, &["Contents", "MacOS"]),
            ]);
        }
        paths
    }
    fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    fn list_all(&self) -> Result<Vec<String>> {
        let (owner, repo) = self.repo().split_once('/').unwrap();
        Ok(sorted_language_versions(
            github_releases(owner, repo)?
                .into_iter()
                .filter(|r| !r.prerelease)
                .filter_map(|r| {
                    let v = r.tag_name.strip_prefix('v').unwrap_or(&r.tag_name);
                    let v = if matches!(self, Self::Godot) {
                        v.strip_suffix("-stable")?
                    } else {
                        v
                    };
                    RELEASE_VERSION.is_match(v).then(|| v.to_owned())
                }),
        ))
    }
    fn latest_stable(&self) -> Result<String> {
        self.list_all()?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("{} 没有稳定发行版", self.name()))
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        Ok(self.artifact(v, t)?.url)
    }
    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        Some(self)
    }
    fn as_install_preparer(&self) -> Option<&dyn InstallPreparer> {
        Some(self)
    }
}

impl ArtifactProvider for ReleaseLanguage {
    fn artifact(&self, v: &str, target: &Target) -> Result<Artifact> {
        if !RELEASE_VERSION.is_match(v) {
            bail!("{} 需要完整稳定版本号", self.name());
        }
        if !matches!(target.arch.as_str(), "amd64" | "arm64") {
            bail!("{} 不支持架构 {}", self.name(), target.arch);
        }
        match self {
            Self::Godot => {
                let tag = format!("{v}-stable");
                let platform = godot_platform(target)
                    .ok_or_else(|| anyhow!("Godot 不支持 {}/{}", target.os, target.arch))?;
                let ext = if target.os == "windows" {
                    ".exe.zip"
                } else {
                    ".zip"
                };
                let want = format!("Godot_v{tag}_{platform}{ext}");
                publisher_release_artifact(self.repo(), &tag, "zip", |name| name == want)
            }
            Self::Vyper => {
                let platform = match (target.os.as_str(), target.arch.as_str()) {
                    ("windows", "amd64") => "windows.exe",
                    ("linux", "amd64") => "linux",
                    ("darwin", "amd64") => "darwin",
                    _ => bail!("Vyper 独立发行包仅适配 amd64；其它架构请纳管已有安装"),
                };
                let pattern = Regex::new(&format!(
                    r"^vyper\.{}\+commit\.[0-9a-f]+\.{}$",
                    regex::escape(v),
                    regex::escape(platform)
                ))?;
                publisher_release_artifact(self.repo(), &format!("v{v}"), "binary", |name| {
                    pattern.is_match(name)
                })
            }
        }
    }
}

pub(crate) fn publisher_release_artifact(
    repo: &str,
    tag: &str,
    format: &str,
    select: impl Fn(&str) -> bool,
) -> Result<Artifact> {
    let release = fetch_json_official(&format!(
        "https://api.github.com/repos/{repo}/releases/tags/{}",
        path_escape(tag)
    ))?;
    select_publisher_artifact(repo, tag, format, select, release)
}

fn select_publisher_artifact(
    repo: &str,
    tag: &str,
    format: &str,
    select: impl Fn(&str) -> bool,
    release: GhRelease,
) -> Result<Artifact> {
    if release.tag_name != tag || release.draft || release.prerelease {
        bail!("发行方返回了不同版本或非稳定发行版");
    }
    let mut selected = Vec::new();
    for a in release.assets.into_iter().filter(|a| select(&a.name)) {
        let digest = a
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|d| valid_hex(d, 64))
            .ok_or_else(|| anyhow!("{} 缺少有效的发行方 SHA256；请纳管已有安装", a.name))?;
        let valid = a.url.starts_with("https://github.com/")
            && Url::parse(&a.url).is_ok_and(|u| {
                !u.query().is_some_and(|q| !q.is_empty())
                    && !u.fragment().is_some_and(|f| !f.is_empty())
                    && path_unescape(u.path())
                        == format!("/{repo}/releases/download/{tag}/{}", a.name)
            });
        if !valid || !(1..=8 << 30).contains(&a.size) {
            bail!("发行方归档地址或大小无效");
        }
        selected.push(Artifact {
            url: a.url,
            version: tag.into(),
            format: format.into(),
            size: a.size,
            sha256: digest.to_ascii_lowercase(),
            ..Artifact::default()
        });
    }
    if selected.len() != 1 {
        bail!(
            "{repo} {tag} 匹配到 {} 个目标包；不支持的平台或历史版本可纳管已有安装",
            selected.len()
        );
    }
    Ok(selected.remove(0))
}

impl InstallPreparer for ReleaseLanguage {
    fn prepare_install(&self, root: &str, v: &str, target: &Target) -> Result<String> {
        let base = Path::new(root);
        if matches!(self, Self::Vyper) {
            let name = if target.os == "windows" {
                "vyper.exe"
            } else {
                "vyper"
            };
            validate_vyper_executable(&base.join(name), target)?;
            return Ok(root.into());
        }
        if !RELEASE_VERSION.is_match(v) {
            bail!("invalid Godot version");
        }
        let prefix = format!("Godot_v{v}-stable_");
        let regular = |name: &str| -> Result<()> {
            if !base.join(name).symlink_metadata()?.is_file() {
                bail!("Godot executable is not a regular file: {name}");
            }
            Ok(())
        };
        let rename = |old: &str, new: &str| -> Result<()> {
            regular(old)?;
            let dest = base.join(new);
            if !dest
                .symlink_metadata()
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
            {
                bail!("Godot command destination already exists");
            }
            fs::rename(base.join(old), dest)?;
            Ok(())
        };
        match target.os.as_str() {
            "windows" | "linux" => {
                let platform = godot_platform(target)
                    .ok_or_else(|| anyhow!("unsupported Godot architecture"))?;
                if target.os == "windows" {
                    rename(&format!("{prefix}{platform}.exe"), "godot.exe")?;
                    rename(
                        &format!("{prefix}{platform}_console.exe"),
                        "godot_console.exe",
                    )?;
                } else {
                    rename(&format!("{prefix}{platform}"), "godot")?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(base.join("godot"), fs::Permissions::from_mode(0o755))?;
                    }
                }
            }
            "darwin" => {
                if !base
                    .join("Godot.app")
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir())
                {
                    bail!("missing real Godot.app bundle");
                }
                let executable = "Godot.app/Contents/MacOS/Godot";
                regular(executable)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(executable, base.join("godot"))?;
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(executable, base.join("godot"))?;
            }
            _ => bail!("unsupported Godot platform"),
        }
        Ok(root.into())
    }
}

fn validate_vyper_executable(file: &Path, target: &Target) -> Result<()> {
    let mut data = Vec::new();
    fs::File::open(file)?.take(4096).read_to_end(&mut data)?;
    let arch = target.arch.as_str();
    let valid = match target.os.as_str() {
        "windows" if data.len() >= 64 && data.starts_with(b"MZ") => {
            let offset = u32::from_le_bytes(data[60..64].try_into().unwrap()) as usize;
            data.get(offset..).is_some_and(|pe| {
                pe.len() >= 6
                    && pe.starts_with(b"PE\0\0")
                    && matches!(
                        (arch, u16::from_le_bytes([pe[4], pe[5]])),
                        ("amd64", 0x8664) | ("arm64", 0xaa64)
                    )
            })
        }
        "linux" if data.len() >= 20 && data.starts_with(b"\x7fELF\x02\x01") => matches!(
            (arch, u16::from_le_bytes([data[18], data[19]])),
            ("amd64", 62) | ("arm64", 183)
        ),
        "darwin" if data.len() >= 8 && data.starts_with(&0xfeedfacfu32.to_le_bytes()) => matches!(
            (arch, u32::from_le_bytes(data[4..8].try_into().unwrap())),
            ("amd64", 0x1000007) | ("arm64", 0x100000c)
        ),
        _ => false,
    };
    if !valid {
        bail!(
            "Vyper 官方独立包与 {}/{} 的可执行格式不匹配；请纳管已有本机安装",
            target.os,
            target.arch
        );
    }
    Ok(())
}

pub struct NimSdk;

fn nim_archives() -> Result<BTreeMap<String, Vec<String>>> {
    parse_nim_archives(&String::from_utf8_lossy(&fetch_official(
        "https://nim-lang.org/install.html",
    )?))
}

fn parse_nim_archives(html: &str) -> Result<BTreeMap<String, Vec<String>>> {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"href="(https://[^"<>\s]+)""#).unwrap());
    static ARCHIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^nim-([0-9]+\.[0-9]+\.[0-9]+)(?:-(?:windows|linux|macosx))?_(?:x64|arm64)\.(?:zip|tar\.xz)$").unwrap()
    });
    let mut result = BTreeMap::<_, Vec<_>>::new();
    for cap in LINK.captures_iter(html) {
        let raw = &cap[1];
        let Ok(u) = Url::parse(raw) else {
            continue;
        };
        let path = path_unescape(u.path());
        if !u.username().is_empty()
            || u.password().is_some()
            || u.query().is_some_and(|q| !q.is_empty())
            || u.fragment().is_some_and(|f| !f.is_empty())
            || !(raw.starts_with("https://nim-lang.org/") && path.starts_with("/download/")
                || raw.starts_with("https://github.com/")
                    && path.starts_with("/nim-lang/nightlies/releases/download/"))
        {
            continue;
        }
        let Some(caps) = ARCHIVE.captures(path.rsplit('/').next().unwrap_or_default()) else {
            continue;
        };
        let v = &caps[1];
        let minor = v.split('.').nth(1).unwrap();
        if (minor.as_bytes().last().unwrap() - b'0') % 2 == 0 {
            result.entry(v.to_owned()).or_default().push(raw.to_owned());
        }
    }
    if result.is_empty() {
        bail!("Nim 官网未返回可识别的稳定版归档；请检查网络或纳管已有安装");
    }
    Ok(result)
}

pub(crate) fn sorted_language_versions(versions: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<_> = versions
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    out.sort_by(|a, b| compare_ver(b, a));
    out
}

impl Plugin for NimSdk {
    fn name(&self) -> &str {
        "nim"
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        vec![joined(root, &["bin"]), root.into()]
    }
    fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    fn list_all(&self) -> Result<Vec<String>> {
        Ok(sorted_language_versions(nim_archives()?.into_keys()))
    }
    fn latest_stable(&self) -> Result<String> {
        self.list_all()?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("Nim 官网未返回稳定二进制包"))
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        Ok(self.artifact(v, t)?.url)
    }
    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        Some(self)
    }
}

impl ArtifactProvider for NimSdk {
    fn artifact(&self, v: &str, target: &Target) -> Result<Artifact> {
        if !SDK_VERSION.is_match(v) {
            bail!("Nim 需要完整稳定版本号");
        }
        let platform = match (target.os.as_str(), target.arch.as_str()) {
            ("windows", "amd64") => "windows_x64.zip",
            ("linux", "amd64") => "linux_x64.tar.xz",
            ("linux", "arm64") => "linux_arm64.tar.xz",
            ("darwin", "amd64") => "macosx_x64.tar.xz",
            ("darwin", "arm64") => "macosx_arm64.tar.xz",
            _ => bail!("Nim 不支持 {}/{} 自动安装", target.os, target.arch),
        };
        let expected = format!("nim-{v}-{platform}");
        let legacy = format!("nim-{v}_x64.zip");
        for raw in nim_archives()?.remove(v).into_iter().flatten() {
            let name = raw.rsplit('/').next().unwrap_or_default();
            if name != expected && !(target.os == "windows" && name == legacy) {
                continue;
            }
            let sum = match fetch_official(&format!("{raw}.sha256")) {
                Ok(data) => checksum_line(&String::from_utf8_lossy(&data), name)?,
                Err(err)
                    if raw.starts_with("https://github.com/")
                        && err.to_string().contains("HTTP 404") =>
                {
                    checksum_for(self, v, target, &raw)?
                }
                Err(err) => return Err(err),
            };
            if !valid_hex(&sum, 64) {
                bail!("Nim 官方 SHA256 无效");
            }
            let format = asset_format(name).unwrap_or_default().into();
            return Ok(Artifact {
                url: raw,
                sha256: sum.to_ascii_lowercase(),
                format,
                version: v.into(),
                ..Artifact::default()
            });
        }
        bail!("Nim {v} 没有 {}/{} 的官方稳定归档", target.os, target.arch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixtures::{environment, fixture, path_text},
        github_backend::{catalog, catalog_for},
        registry::{get, Registry},
        support::{support, support_for},
    };
    use serde_json::json;
    use std::{cell::Cell, rc::Rc};
    #[test]
    fn support_reflects_override_source_and_avoids_contradictory_notes() {
        let home = environment();
        let dir = home.path().join("plugins");
        fs::create_dir(&dir).unwrap();
        let file = dir.join("override.json");
        let registry = Registry::new(None);
        let mut manifest = json!({"name":"go","source":{"type":"local"},"commands":["go"]});
        let configure = |manifest: &serde_json::Value| {
            fs::write(&file, manifest.to_string()).unwrap();
            registry.reload(Some(home.path())).unwrap();
        };
        let details = |os| {
            support_for(
                "go",
                &Target::new(os, "amd64"),
                registry.get("go").as_deref(),
            )
        };
        configure(&manifest);
        assert_eq!(details("linux").mode, "adopt");
        assert!(
            !catalog_for(&registry, "go")
                .iter()
                .find(|r| r.name == "go")
                .unwrap()
                .installable
        );
        manifest["source"] = json!({"type":"github-auto","repo":"publisher/compiler"});
        configure(&manifest);
        assert_eq!(details("linux").mode, "release");
        assert!(!details("linux").notes.contains("尚无"));
        manifest["source"]["type"] = json!("github-releases");
        manifest["assets"] = json!({"linux/amd64":"compiler.tar.gz"});
        configure(&manifest);
        assert_eq!(details("linux").mode, "install");
        assert!(!details("linux").notes.contains("尚无"));
        assert_eq!(details("windows").mode, "adopt");
    }
    #[test]
    fn vyper_executable_format_rejects_wrong_architecture_before_execution() {
        for os in ["windows", "linux", "darwin"] {
            for (arch, wrong) in [("amd64", "arm64"), ("arm64", "amd64")] {
                let mut data = [0; 128];
                match os {
                    "windows" => {
                        data[..2].copy_from_slice(b"MZ");
                        data[60..64].copy_from_slice(&64u32.to_le_bytes());
                        data[64..68].copy_from_slice(b"PE\0\0");
                        let machine: u16 = if arch == "amd64" { 0x8664 } else { 0xaa64 };
                        data[68..70].copy_from_slice(&machine.to_le_bytes());
                    }
                    "linux" => {
                        data[..6].copy_from_slice(b"\x7fELF\x02\x01");
                        let machine: u16 = if arch == "amd64" { 62 } else { 183 };
                        data[18..20].copy_from_slice(&machine.to_le_bytes());
                    }
                    _ => {
                        data[..4].copy_from_slice(&0xfeedfacfu32.to_le_bytes());
                        let machine: u32 = if arch == "amd64" {
                            0x1000007
                        } else {
                            0x100000c
                        };
                        data[4..8].copy_from_slice(&machine.to_le_bytes());
                    }
                }
                let tmp = tempfile::tempdir().unwrap();
                let file = tmp.path().join("binary");
                fs::write(&file, data).unwrap();
                validate_vyper_executable(&file, &Target::new(os, arch)).unwrap();
                assert!(validate_vyper_executable(&file, &Target::new(os, wrong)).is_err());
                fs::write(&file, "#!/bin/sh\necho fake\n").unwrap();
                assert!(validate_vyper_executable(&file, &Target::new(os, arch)).is_err());
            }
        }
    }
    #[test]
    fn godot_and_vyper_pin_exact_publisher_assets() {
        let bad = Rc::new(Cell::new(""));
        let mode = bad.clone();
        fixture(move |u, _| {
            let segments: Vec<_> = u.path().trim_matches('/').split('/').collect();
            let repo = format!("{}/{}", segments[1], segments[2]);
            let tag = segments.last().unwrap();
            let mut names = if repo == "vyperlang/vyper" {
                vec![
                    "vyper.0.4.3+commit.bff19ea2.windows.exe",
                    "vyper.0.4.3+commit.bff19ea2.linux",
                    "vyper.0.4.3+commit.bff19ea2.darwin",
                ]
            } else {
                vec![
                    "Godot_v4.7.2-stable_win64.exe.zip",
                    "Godot_v4.7.2-stable_windows_arm64.exe.zip",
                    "Godot_v4.7.2-stable_linux.x86_64.zip",
                    "Godot_v4.7.2-stable_linux.arm64.zip",
                    "Godot_v4.7.2-stable_macos.universal.zip",
                    "Godot_v4.7.2-stable_mono_win64.zip",
                    "godot-4.7.2-stable.tar.xz",
                ]
            };
            if mode.get() == "duplicate" {
                names.push(names[0]);
            }
            let assets: Vec<_> = names
                .into_iter()
                .map(|name| {
                    let digest = if mode.get() == "digest" {
                        String::new()
                    } else {
                        format!("sha256:{}", "a".repeat(64))
                    };
                    let url = if mode.get() == "url" {
                        format!("https://example.com/{name}")
                    } else {
                        format!("https://github.com/{repo}/releases/download/{tag}/{name}")
                    };
                    json!({"name":name,"browser_download_url":url,"size":123,"digest":digest})
                })
                .collect();
            (200, json!({"tag_name":if mode.get() == "tag" { "another-version" } else { tag },
                "draft":mode.get() == "draft","prerelease":mode.get() == "prerelease","assets":assets}).to_string())
        });
        for os in ["windows", "linux", "darwin"] {
            for arch in ["amd64", "arm64"] {
                let t = Target::new(os, arch);
                let a = ReleaseLanguage::Godot.artifact("4.7.2", &t).unwrap();
                assert_eq!(a.format, "zip");
                assert_eq!(a.sha256, "a".repeat(64));
                assert!(!a.url.contains("mono"));
                let a = ReleaseLanguage::Vyper.artifact("0.4.3", &t);
                if arch == "arm64" {
                    assert!(a.is_err());
                } else {
                    let a = a.unwrap();
                    assert_eq!(a.format, "binary");
                    assert_eq!(a.sha256, "a".repeat(64));
                }
            }
        }
        for mode in ["digest", "url", "tag", "draft", "prerelease", "duplicate"] {
            bad.set(mode);
            assert!(
                ReleaseLanguage::Godot
                    .artifact("4.7.2", &Target::new("windows", "amd64"))
                    .is_err(),
                "{mode}"
            );
        }
    }
    #[test]
    fn nim_uses_official_stable_table_and_exact_platform_sha256() {
        let state = Rc::new(Cell::new((false, false)));
        let current = state.clone();
        fixture(move |url, _| {
            let (bad, missing) = current.get();
            let path = url.path();
            if path == "/install.html" {
                let mut links = String::new();
                for name in [
                    "nim-2.2.12-windows_x64.zip",
                    "nim-2.2.12-linux_x64.tar.xz",
                    "nim-2.2.12-linux_arm64.tar.xz",
                    "nim-2.2.12-macosx_x64.tar.xz",
                    "nim-2.2.12-macosx_arm64.tar.xz",
                    "nim-2.3.1-linux_x64.tar.xz",
                ] {
                    links.push_str(&format!(r#"<a href="https://github.com/nim-lang/nightlies/releases/download/stable-tag/{name}">bin</a>"#));
                }
                links.push_str(r#"<a href="https://evil.test/nim-99.0.0-linux_x64.tar.xz">wrong publisher</a><a href="https://github.com/someone/else/releases/download/v1/nim-99.0.0-linux_x64.tar.xz">wrong repo</a>"#);
                return (200, links);
            }
            if missing && path.ends_with(".sha256") {
                return (404, String::new());
            }
            if path.contains("/releases/tags/") {
                let digest = if bad {
                    String::new()
                } else {
                    format!("sha256:{}", "d".repeat(64))
                };
                return (200, json!({"tag_name":"stable-tag","assets":[{"name":"nim-2.2.12-linux_x64.tar.xz","digest":digest}]}).to_string());
            }
            let sum = if bad {
                "invalid".into()
            } else {
                "c".repeat(64)
            };
            let file = path.rsplit('/').next().unwrap().trim_end_matches(".sha256");
            (200, format!("{sum}  {file}"))
        });
        assert_eq!(NimSdk.list_all().unwrap(), ["2.2.12"]);
        for (os, arch) in [
            ("windows", "amd64"),
            ("linux", "amd64"),
            ("linux", "arm64"),
            ("darwin", "amd64"),
            ("darwin", "arm64"),
        ] {
            assert_eq!(
                NimSdk
                    .artifact("2.2.12", &Target::new(os, arch))
                    .unwrap()
                    .sha256,
                "c".repeat(64)
            );
        }
        for (os, arch) in [("windows", "arm64"), ("linux", "386")] {
            assert!(NimSdk.artifact("2.2.12", &Target::new(os, arch)).is_err());
        }
        let linux = Target::new("linux", "amd64");
        state.set((true, false));
        assert!(NimSdk.artifact("2.2.12", &linux).is_err());
        state.set((false, true));
        assert_eq!(
            NimSdk.artifact("2.2.12", &linux).unwrap().sha256,
            "d".repeat(64)
        );
        state.set((true, true));
        assert!(NimSdk.artifact("2.2.12", &linux).is_err());
    }
    #[test]
    fn godot_archive_layout_uses_stable_commands_and_preserves_bundle() {
        let p = ReleaseLanguage::Godot;
        for (os, arch, platform) in [
            ("windows", "amd64", "win64"),
            ("windows", "arm64", "windows_arm64"),
            ("linux", "amd64", "linux.x86_64"),
            ("linux", "arm64", "linux.arm64"),
            ("darwin", "arm64", "macos.universal"),
        ] {
            if os == "darwin" && cfg!(windows) {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let prefix = format!("Godot_v4.7.2-stable_{platform}");
            let files = match os {
                "windows" => vec![format!("{prefix}.exe"), format!("{prefix}_console.exe")],
                "linux" => vec![prefix],
                _ => vec![
                    "Godot.app/Contents/MacOS/Godot".into(),
                    "Godot.app/Contents/_CodeSignature/CodeResources".into(),
                ],
            };
            for file in &files {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, file).unwrap();
            }
            let root_text = path_text(root);
            assert_eq!(
                p.prepare_install(root_text, "4.7.2", &Target::new(os, arch))
                    .unwrap(),
                root_text
            );
            assert!(root
                .join(if os == "windows" {
                    "godot.exe"
                } else {
                    "godot"
                })
                .is_file());
            if os == "windows" {
                assert!(root.join("godot_console.exe").is_file());
            }
            if os == "darwin" {
                assert_eq!(fs::read_to_string(root.join(&files[1])).unwrap(), files[1]);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = Target::new("linux", "amd64");
        assert!(p
            .prepare_install(path_text(root), "../bad", &target)
            .is_err());
        fs::write(root.join("Godot_v4.7.2-stable_linux.x86_64"), "source").unwrap();
        fs::write(root.join("godot"), "preserve").unwrap();
        assert!(p
            .prepare_install(path_text(root), "4.7.2", &target)
            .is_err());
        assert_eq!(fs::read_to_string(root.join("godot")).unwrap(), "preserve");
    }
    #[test]
    fn extended_languages_expose_real_capabilities_and_commands() {
        for (query, tool) in [
            ("GDScript", "godot"),
            ("Vyper", "vyper"),
            ("Arturo", "arturo"),
            ("Smalltalk", "smalltalk"),
            ("Forth", "gforth"),
            ("REXX", "regina"),
            ("APL", "gnu-apl"),
            ("Ballerina", "ballerina"),
            ("Factor", "factor"),
        ] {
            assert!(
                catalog(query).iter().any(|r| r.name == tool),
                "{query}: {tool}"
            );
        }
        assert!(get("nim").is_some());
        for name in ["haxe", "factor", "arturo", "nim", "godot", "vyper"] {
            assert_eq!(
                support(name, &Target::new("windows", "amd64")).mode,
                "install",
                "{name}"
            );
        }
        for name in ["vyper", "factor", "haxe", "nim"] {
            assert_eq!(
                support(name, &Target::new("windows", "arm64")).mode,
                "adopt",
                "{name}"
            );
        }
        for name in ["smalltalk", "gforth", "regina", "ballerina"] {
            assert_eq!(
                support(name, &Target::new("linux", "amd64")).mode,
                "adopt",
                "{name}"
            );
        }
    }
}
