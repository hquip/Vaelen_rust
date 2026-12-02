//! Port of `internal/core/workspace.go` (piece 8).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use vsm_config::{
    toolversions::{set_in, write_file_atomic},
    workspace::{decode_strict, read_bounded, WORKSPACE_NAME},
    Task, Workspace as Config,
};

use crate::{
    environment::{workspace_environment, workspace_input_digest, workspace_trust_file},
    lockfile::project_requirements,
    project::{find_project_bounded, project_boundary, project_directory},
    resolution_scan::ResolutionScan,
    safety::{absolute_path, open_root, same_dir},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Workspace {
    pub root: PathBuf,
    pub file: PathBuf,
    pub config: Config,
}

pub fn workspace_configuration_path(start: impl AsRef<Path>) -> Result<PathBuf> {
    let start = absolute_path(start.as_ref())?;
    let boundary = project_boundary();
    let project = find_project_bounded(&start, boundary.as_deref())?;
    for dir in start.ancestors() {
        let file = dir.join(WORKSPACE_NAME);
        match fs::symlink_metadata(&file) {
            Ok(_) => return Ok(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if project.as_ref().is_some_and(|p| same_dir(&p.root, dir))
            || boundary.as_ref().is_some_and(|b| same_dir(b, dir))
        {
            break;
        }
    }
    Err(io::Error::from(io::ErrorKind::NotFound).into())
}

pub fn find_workspace(start: impl AsRef<Path>) -> Result<Option<Workspace>> {
    find_workspace_bounded(start.as_ref(), project_boundary().as_deref())
}

pub fn find_workspace_bounded(start: &Path, boundary: Option<&Path>) -> Result<Option<Workspace>> {
    let found = ResolutionScan::new(start, boundary.map(Path::to_path_buf)).find_workspace()?;
    found
        .map(|(file, config)| {
            let root = file
                .parent()
                .context("workspace file has no parent")?
                .to_path_buf();
            Ok(Workspace { root, file, config })
        })
        .transpose()
}

pub fn set_project_version(dir: impl AsRef<Path>, tool: &str, version: &str) -> Result<()> {
    let dir = dir.as_ref();
    if let Some(mut workspace) = find_workspace(dir)?.filter(|w| same_dir(&w.root, dir)) {
        workspace.config.tools.insert(tool.into(), version.into());
        return workspace.config.save(workspace.file);
    }
    set_in(dir.join(".tool-versions"), tool, version)
}

pub fn initialize_workspace(dir: impl AsRef<Path>) -> Result<Workspace> {
    let root = project_directory(dir)?;
    let file = root.join(WORKSPACE_NAME);
    match fs::symlink_metadata(&file) {
        Ok(_) => return find_workspace(&root)?.context("workspace configuration disappeared"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut config = Config {
        schema: 1,
        tools: project_requirements(&root)?,
        ..Config::default()
    };
    let commands: &[(&str, &[&str])] = if root.join("go.mod").is_file() {
        &[
            ("test", &["go", "test", "./..."]),
            ("build", &["go", "build", "./..."]),
        ]
    } else if root.join("package.json").is_file() {
        &[
            ("test", &["npm", "test"]),
            ("build", &["npm", "run", "build"]),
        ]
    } else {
        &[]
    };
    for (name, command) in commands {
        config.tasks.insert(
            (*name).into(),
            Task {
                command: command.iter().map(|s| (*s).into()).collect(),
                ..Task::default()
            },
        );
    }
    write_new_workspace(&root, &config)?;
    Ok(Workspace { root, file, config })
}

pub(crate) fn write_new_workspace(root: &Path, config: &Config) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(config)?;
    data.push(b'\n');
    open_root(root)?
        .open_with(
            WORKSPACE_NAME,
            cap_std::fs::OpenOptions::new().write(true).create_new(true),
        )?
        .write_all(&data)?;
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TrustReceipt {
    digest: String,
}

impl Workspace {
    pub fn input_digest(&self) -> Result<String> {
        workspace_input_digest(&self.file, &self.config)
    }

    pub fn trusted(&self) -> bool {
        let read_receipt = || -> Result<TrustReceipt> {
            decode_strict(&read_bounded(workspace_trust_file(&self.root)?, 4096)?)
        };
        matches!((self.input_digest(), read_receipt()), (Ok(digest), Ok(receipt)) if digest == receipt.digest)
    }

    pub fn trust(&self) -> Result<()> {
        if env::var_os("VSM_MCP_REQUEST_ID").is_some_and(|id| !id.is_empty()) {
            bail!("MCP cannot grant project trust; review configuration in the CLI or GUI");
        }
        let receipt = TrustReceipt {
            digest: self.input_digest()?,
        };
        write_file_atomic(
            workspace_trust_file(&self.root)?,
            &serde_json::to_vec(&receipt)?,
            0o600,
        )
    }

    pub fn environment(&self) -> Result<BTreeMap<String, String>> {
        workspace_environment(&self.file, &self.config)
    }

    pub fn environment_keys(&self) -> Vec<String> {
        self.config.env.keys().cloned().collect()
    }
}
