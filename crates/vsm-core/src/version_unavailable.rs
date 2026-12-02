//! Port of `internal/core/version_unavailable.go` (piece 4).

use std::{fmt, path::PathBuf};

use crate::{Activator, Resolution};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionUnavailableError {
    pub tool: String,
    pub spec: String,
    pub source: String,
    pub install_root: PathBuf,
    pub installed: Vec<String>,
}

impl std::error::Error for VersionUnavailableError {}

impl fmt::Display for VersionUnavailableError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let root = self.install_root.display();
        let tool = &self.tool;
        if self.spec.is_empty() {
            return write!(
                output,
                "{tool} 未找到可用版本：尚未配置版本；当前安装目录：{root}"
            );
        }
        let available = if self.installed.is_empty() {
            "无".into()
        } else {
            self.installed[..self.installed.len().min(8)].join("、")
        };
        write!(output, "{tool} 未找到可用版本：要求 {}（来源：{}）；当前安装目录：{root}；该目录可见版本：{available}", self.spec, self.source)
    }
}

impl Activator {
    pub fn unavailable_version(
        &self,
        tool: &str,
        resolution: &Resolution,
    ) -> VersionUnavailableError {
        VersionUnavailableError {
            tool: tool.into(),
            spec: resolution.spec.clone(),
            source: resolution.source.clone(),
            install_root: self.paths.installs(),
            installed: self.registry.installed(tool).unwrap_or_default(),
        }
    }
}
