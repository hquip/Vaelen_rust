//! Port of `internal/plugin/python.go` (piece 3).

use crate::{
    language_sources::sorted_language_versions,
    mirror::mirror_url,
    util::{fetch_json_slow, joined, proxy_setting, GhRelease, MetadataTooLarge},
    Plugin, Target,
};
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct PythonPlugin {
    cache: Mutex<Option<ReleaseCache>>,
}

struct ReleaseCache {
    releases: Arc<Vec<GhRelease>>,
    key: String,
    until: Instant,
    complete: bool,
}

const MAX_RELEASES: usize = 80;

fn triple(t: &Target) -> Result<&'static str> {
    Ok(match (t.os.as_str(), t.arch.as_str()) {
        ("windows", "arm64") => "aarch64-pc-windows-msvc",
        ("windows", "amd64") => "x86_64-pc-windows-msvc",
        ("windows", "386") => "i686-pc-windows-msvc",
        ("linux", "amd64") => "x86_64-unknown-linux-gnu",
        ("linux", "arm64") => "aarch64-unknown-linux-gnu",
        ("darwin", "amd64") => "x86_64-apple-darwin",
        ("darwin", "arm64") => "aarch64-apple-darwin",
        _ => bail!("python 不支持的平台: {}/{}", t.os, t.arch),
    })
}

impl PythonPlugin {
    fn releases_until(&self, matches: impl Fn(&GhRelease) -> bool) -> Result<Arc<Vec<GhRelease>>> {
        let mut cache = self.cache.lock().unwrap();
        let key = mirror_url("https://api.github.com/") + &proxy_setting();
        if let Some(cache) = cache.as_ref() {
            if cache.key == key
                && Instant::now() < cache.until
                && (cache.complete || cache.releases.iter().any(&matches))
            {
                return Ok(cache.releases.clone());
            }
        }
        let mut all = Vec::new();
        let mut complete = false;
        let (mut page_size, mut page) = (5, 1);
        while page <= MAX_RELEASES / page_size {
            let url = format!("https://api.github.com/repos/astral-sh/python-build-standalone/releases?per_page={page_size}&page={page}");
            let batch = match fetch_json_slow::<Vec<GhRelease>>(&url) {
                Ok(batch) => batch,
                Err(err) if err.is::<MetadataTooLarge>() && page_size > 1 => {
                    page_size /= 2;
                    page = 1;
                    all.clear();
                    continue;
                }
                Err(err) if page == 1 => return Err(err),
                Err(_) => break,
            };
            complete = batch.len() < page_size;
            let found = batch.iter().any(&matches);
            all.extend(batch);
            if complete || found {
                break;
            }
            page += 1;
        }
        complete |= all.len() >= MAX_RELEASES;
        let releases = Arc::new(all);
        *cache = Some(ReleaseCache {
            key,
            releases: releases.clone(),
            until: Instant::now() + Duration::from_secs(300),
            complete,
        });
        Ok(releases)
    }
}

impl Plugin for PythonPlugin {
    fn name(&self) -> &str {
        "python"
    }
    fn list_all(&self) -> Result<Vec<String>> {
        static ASSET: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^cpython-([0-9]+\.[0-9]+\.[0-9]+)\+[0-9]+-(.+)-install_only\.tar\.gz$")
                .unwrap()
        });
        let releases = self.releases_until(|_| false)?;
        Ok(sorted_language_versions(
            releases
                .iter()
                .flat_map(|r| &r.assets)
                .filter_map(|a| ASSET.captures(&a.name).map(|c| c[1].to_owned())),
        ))
    }
    fn latest_stable(&self) -> Result<String> {
        self.list_all()?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("未找到 python 版本"))
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        let triple = triple(t)?;
        let prefix = format!("cpython-{v}+");
        let suffix = format!("-{triple}-install_only.tar.gz");
        let matches = |name: &str| name.starts_with(&prefix) && name.ends_with(&suffix);
        let releases = self.releases_until(|r| r.assets.iter().any(|a| matches(&a.name)))?;
        releases
            .iter()
            .flat_map(|r| &r.assets)
            .find(|a| matches(&a.name))
            .map(|a| a.url.clone())
            .ok_or_else(|| anyhow!("未找到 python {v} ({triple}) 的预编译包"))
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        if cfg!(windows) {
            let scripts = joined(root, &["Scripts"]);
            if !python_venv_prefix(root).is_empty() {
                return vec![scripts];
            }
            let mut paths = vec![root.into(), scripts];
            if !conda_prefix(root).is_empty() {
                paths.extend(
                    [
                        "Library/mingw-w64/bin",
                        "Library/usr/bin",
                        "Library/bin",
                        "bin",
                    ]
                    .map(|sub| joined(root, &sub.split('/').collect::<Vec<_>>())),
                );
            }
            return paths;
        }
        vec![joined(root, &["bin"])]
    }
    fn exec_env(&self, root: &str) -> BTreeMap<String, String> {
        let venv = python_venv_prefix(root);
        let mut env = BTreeMap::from([
            ("PYTHONHOME".into(), String::new()),
            ("VIRTUAL_ENV".into(), venv.clone()),
        ]);
        if venv.is_empty() {
            let conda = conda_prefix(root);
            if !conda.is_empty() {
                let name = Path::new(&conda)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                env.extend([
                    ("CONDA_PREFIX".into(), conda),
                    ("CONDA_DEFAULT_ENV".into(), name),
                    ("CONDA_SHLVL".into(), "1".into()),
                ]);
            }
        }
        env
    }
}

fn environment_prefix(dir: &str, is_environment: bool) -> String {
    if !is_environment {
        return String::new();
    }
    Path::new(dir).canonicalize().map_or_else(
        |_| dir.into(),
        |real| {
            #[cfg(windows)]
            if let Some(path) = real.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
                return path
                    .strip_prefix("UNC\\")
                    .map_or_else(|| path.into(), |unc| format!(r"\\{unc}"));
            }
            real.to_string_lossy().into_owned()
        },
    )
}

pub fn python_venv_prefix(dir: &str) -> String {
    environment_prefix(dir, Path::new(dir).join("pyvenv.cfg").is_file())
}

pub fn conda_prefix(dir: &str) -> String {
    environment_prefix(dir, Path::new(dir).join("conda-meta").is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::path_text;
    #[test]
    fn conda_python_environment_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = path_text(tmp.path());
        std::fs::create_dir(tmp.path().join("conda-meta")).unwrap();
        let p = PythonPlugin::default();
        let env = p.exec_env(root);
        let physical = tmp.path().canonicalize().unwrap();
        let text = path_text(&physical);
        let text = if cfg!(windows) {
            text.strip_prefix(r"\\?\").unwrap_or(text)
        } else {
            text
        };
        assert_eq!(env["CONDA_PREFIX"], text);
        assert_eq!(
            env["CONDA_DEFAULT_ENV"],
            physical.file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(env["CONDA_SHLVL"], "1");
        assert_eq!(env["PYTHONHOME"], "");
        if cfg!(windows) {
            let paths = p.bin_paths(root);
            for wanted in [
                root.into(),
                joined(root, &["Scripts"]),
                joined(root, &["Library", "bin"]),
            ] {
                assert!(paths.contains(&wanted), "{wanted}: {paths:?}");
            }
        }
    }
}
