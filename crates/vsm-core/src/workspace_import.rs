//! Port of `internal/core/workspace_import.go` (piece 8).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path, process::Command, time::Duration};
use vsm_config::{
    workspace::{read_bounded, WORKSPACE_NAME},
    Workspace,
};
use vsm_plugin::registry::get;

use crate::{
    project::project_directory,
    project_command::{append_bounded, capture, success},
    safety::validate_install,
    workspace::write_new_workspace,
};

#[derive(Debug, Clone, Serialize)]
pub struct ImportPreview {
    pub source: String,
    pub tools: BTreeMap<String, String>,
    pub unsupported: Vec<String>,
    pub applied: bool,
    pub notice: String,
}

pub fn import_mise(
    dir: impl AsRef<Path>,
    file: Option<&Path>,
    apply: bool,
) -> Result<ImportPreview> {
    let dir = dir.as_ref();
    let mut result = ImportPreview {
        source: "mise".into(),
        tools: BTreeMap::new(),
        unsupported: Vec::new(),
        applied: false,
        notice: "仅导入工具版本；不复制任务、秘密变量或安装脚本。".into(),
    };
    let error = "读取 mise 工具失败（可用 --file 导出的 JSON）";
    let data = if let Some(file) = file {
        read_bounded(file, 4 << 20).context(error)?
    } else {
        let mut cmd = Command::new("mise");
        cmd.args(["ls", "--current", "--json"])
            .current_dir(dir)
            .env("MISE_SAFE", "1");
        let mut data = Vec::new();
        let mut truncated = false;
        let status = capture(
            &mut cmd,
            None,
            Some(Duration::from_secs(30)),
            false,
            |chunk| {
                truncated |= append_bounded(&mut data, chunk, 64 << 10);
            },
        );
        if truncated {
            bail!("mise 输出过大，请从导出的 JSON 文件导入");
        }
        success(status.context(error)?).context(error)?;
        data
    };
    #[derive(Deserialize)]
    struct Version {
        #[serde(default)]
        version: String,
    }
    let tools: BTreeMap<String, Vec<Version>> =
        serde_json::from_slice(&data).context("无效的 mise ls --current --json 输出")?;
    for (name, versions) in tools {
        if versions.is_empty() {
            continue;
        }
        let normalized = match name.as_str() {
            "nodejs" => "node",
            "golang" => "go",
            name => name,
        };
        if get(normalized).is_none() {
            result.unsupported.push(name);
            continue;
        }
        if versions.len() != 1 {
            bail!("{name} 存在多个当前版本，请先明确选择");
        }
        let version = &versions[0].version;
        validate_install(normalized, version)?;
        result.tools.insert(normalized.into(), version.clone());
    }
    if !apply {
        return Ok(result);
    }
    if !result.unsupported.is_empty() {
        bail!(
            "尚未登记工具: {}；先用 vsm tools add 添加来源",
            result.unsupported.join(", ")
        );
    }
    if result.tools.is_empty() {
        bail!("没有可导入的工具");
    }
    let root = project_directory(dir)?;
    match fs::symlink_metadata(root.join(WORKSPACE_NAME)) {
        Ok(_) => bail!("vsm.json 已存在，不覆盖；先检查导入预览"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    write_new_workspace(
        &root,
        &Workspace {
            schema: 1,
            tools: result.tools.clone(),
            ..Workspace::default()
        },
    )?;
    result.applied = true;
    Ok(result)
}
