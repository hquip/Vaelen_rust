//! Port of `internal/core/resolver.go` (piece 4). `Resolver`/`Resolution` are cross-crate contracts.

use crate::{
    constraints::version_matches,
    paths::Paths,
    registry::Registry,
    resolution_scan::ResolutionScan,
    versions::{compare_versions, version_base},
};
use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeMap;
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Selects tool versions from context (env, project files, global config).
#[derive(Debug, Clone, Default)]
pub struct Resolver {
    pub paths: Paths,
    pub registry: Registry,
    pub pinned: BTreeMap<String, String>,
    /// Limits project discovery without changing process-wide environment.
    pub boundary: Option<PathBuf>,
    #[doc(hidden)]
    pub scan: Option<Arc<ResolutionScan>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Resolution {
    pub tool: String,
    /// Requested spec such as `20`, `1.22.0` or `latest`.
    pub spec: String,
    /// Matched installed version; empty when not installed or not configured.
    pub version: String,
    /// Where the spec came from.
    pub source: String,
    /// Invalid configuration/registry; never silently fall back.
    pub error: String,
}

impl Resolver {
    pub(crate) fn boundary(&self) -> Option<PathBuf> {
        self.boundary
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
            .cloned()
            .or_else(|| {
                env::var_os("VSM_PROJECT_BOUNDARY")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            })
    }

    pub fn resolve(&self, tool: &str, start_dir: impl AsRef<Path>) -> Resolution {
        self.resolve_with_env(tool, start_dir.as_ref(), |name| env::var(name).ok())
    }

    pub(crate) fn resolve_with_env(
        &self,
        tool: &str,
        start_dir: &Path,
        env_value: impl FnOnce(&str) -> Option<String>,
    ) -> Resolution {
        let empty = || Resolution {
            tool: tool.into(),
            ..Default::default()
        };
        if let Some(version) = self.pinned.get(tool).filter(|s| !s.is_empty()) {
            return self.match_version(tool, version, "vsm.lock");
        }
        let isolated = matches!(self.paths.project_mode.as_str(), "local" | "docker");
        let env_key = format!("VSM_{}_VERSION", tool.to_uppercase());
        if !isolated {
            if let Some(spec) = env_value(&env_key).filter(|v| !v.is_empty()) {
                return self.match_version(tool, &spec, &format!("环境变量 {env_key}"));
            }
        }
        match self.project_requirement(tool, start_dir) {
            Ok(Some((spec, path))) => {
                return self.match_version(tool, &spec, &path.to_string_lossy())
            }
            Ok(None) => {}
            Err(e) => {
                return Resolution {
                    error: e.to_string(),
                    ..empty()
                }
            }
        }
        if !isolated {
            match self.load_tool_versions(&self.paths.global_tool_versions()) {
                Ok(Some(versions)) => {
                    if let Some(spec) = versions.get(tool) {
                        return self.match_version(tool, spec, "全局");
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    return Resolution {
                        error: e.to_string(),
                        ..empty()
                    }
                }
            }
        }
        empty()
    }

    pub(crate) fn match_version(&self, tool: &str, spec: &str, source: &str) -> Resolution {
        let mut resolution = Resolution {
            tool: tool.into(),
            spec: spec.into(),
            source: source.into(),
            ..Default::default()
        };
        match self.installed(tool) {
            Ok(mut installed) => {
                if tool == "python" {
                    installed.retain(|version| {
                        let dir = self.paths.install_dir(tool, version);
                        version == spec
                            || !(dir.join("conda-meta").is_dir()
                                || dir.join("pyvenv.cfg").is_file())
                    });
                }
                resolution.version = best_match(spec, &installed).into();
            }
            Err(e) => resolution.error = e.to_string(),
        }
        resolution
    }
}

pub fn find_tool_version(tool: &str, start_dir: impl AsRef<Path>) -> Option<(String, PathBuf)> {
    find_tool_version_checked(tool, start_dir).ok().flatten()
}

pub fn find_tool_version_checked(
    tool: &str,
    start_dir: impl AsRef<Path>,
) -> Result<Option<(String, PathBuf)>> {
    Resolver::default().project_requirement(tool, start_dir.as_ref())
}

pub fn find_tool_version_bounded(
    tool: &str,
    start_dir: impl AsRef<Path>,
    boundary: Option<&Path>,
) -> Result<Option<(String, PathBuf)>> {
    ResolutionScan::new(start_dir.as_ref(), boundary.map(Path::to_path_buf)).find(tool)
}

pub fn best_match<'a>(spec: &str, candidates: &'a [impl AsRef<str>]) -> &'a str {
    let candidates = candidates.iter().map(AsRef::as_ref);
    if let Some(exact) = candidates.clone().find(|v| *v == spec) {
        return exact;
    }
    candidates
        .filter(|v| version_matches(spec, v))
        .reduce(|best, current| {
            if compare_versions(current, best).is_gt() {
                current
            } else {
                best
            }
        })
        .unwrap_or("")
}

pub fn version_has_prefix(version: &str, prefix: &str) -> bool {
    let mut version = version_base(version).split('.');
    version_base(prefix)
        .split('.')
        .all(|part| version.next() == Some(part))
}

#[cfg(test)]
mod tests {
    #[test]
    fn best_match() {
        let installed = ["1.22.0", "1.21.5", "1.20.10", "20.11.1"];
        for (spec, want) in [
            ("1.22.0", "1.22.0"),
            ("1.21", "1.21.5"),
            ("1", "1.22.0"),
            ("latest", "20.11.1"),
            ("", "20.11.1"),
            ("9", ""),
        ] {
            assert_eq!(super::best_match(spec, &installed), want);
        }
        assert_eq!(super::best_match("1", &[] as &[&str]), "");
    }

    #[test]
    fn version_has_prefix() {
        assert!(super::version_has_prefix("20.11.1", "20"));
        assert!(!super::version_has_prefix("2.0.1", "20"));
        assert!(super::version_has_prefix("1.22.0", "1.22"));
    }
}
