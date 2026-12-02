//! Port of `internal/core/project.go` (piece 8). `Project` is a cross-crate contract.

use anyhow::{bail, Result};
use cap_std::fs::{Dir, OpenOptions};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use vsm_config::root_write::write_root_atomic;

use crate::{
    safety::{canonical_path, create_dir, open_root},
    Paths,
};

pub use crate::resolution_scan::find_project_bounded;

/// Project isolation settings (`local`, `versions` or `docker` mode).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    #[serde(rename = "schema_version")]
    pub schema: i32,
    pub mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub root: String,
}

pub fn project_directory(dir: impl AsRef<Path>) -> Result<PathBuf> {
    let dir = canonical_path(dir)?;
    if !fs::metadata(&dir)?.is_dir() {
        bail!("project must be a directory");
    }
    Ok(dir)
}

pub fn init_project(dir: impl AsRef<Path>, mode: &str, image: &str) -> Result<Project> {
    let dir = project_directory(dir)?;
    let stored = Project {
        schema: 1,
        mode: if mode.is_empty() { "local" } else { mode }.into(),
        image: image.into(),
        root: String::new(),
    };
    stored.validate()?;
    let root = open_root(&dir)?;
    create_dir(&root, ".vsm")?;
    let state = project_state_dir(&root)?;
    let project = Project {
        root: dir.to_string_lossy().into_owned(),
        ..stored.clone()
    };
    match state.open("project.json") {
        Ok(file) => {
            let mut data = Vec::new();
            file.take(65537).read_to_end(&mut data)?;
            if data.len() > 65536 {
                bail!("project config too large");
            }
            let existing: Project = serde_json::from_slice(&data)?;
            if existing.mode != project.mode || existing.image != image {
                bail!(
                    "project already uses {}; refusing to replace its environment",
                    existing.mode
                );
            }
            existing.validate()?;
            return Ok(project);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut data = serde_json::to_vec_pretty(&stored)?;
    data.push(b'\n');
    write_root_atomic(&state, "project.json", &data, 0o644)?;
    match state.open_with(
        ".gitignore",
        OpenOptions::new().write(true).create_new(true),
    ) {
        Ok(mut file) => file.write_all(b"*\n!.gitignore\n!project.json\n")?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    Ok(project)
}

fn project_state_dir(root: &Dir) -> Result<Dir> {
    if root.symlink_metadata(".vsm")?.is_symlink() || root.read_link_contents(".vsm").is_ok() {
        bail!("project .vsm directory cannot be a link");
    }
    Ok(root.open_dir(".vsm")?)
}

pub(crate) fn project_boundary() -> Option<PathBuf> {
    env::var_os("VSM_PROJECT_BOUNDARY")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

pub fn find_project(start: impl AsRef<Path>) -> Result<Option<Project>> {
    find_project_bounded(start.as_ref(), project_boundary().as_deref())
}

pub fn paths_for_directory(global: Paths, dir: impl AsRef<Path>) -> Result<Paths> {
    paths_for_directory_bounded(global, dir.as_ref(), project_boundary().as_deref())
}

pub(crate) fn paths_for_directory_bounded(
    global: Paths,
    dir: &Path,
    boundary: Option<&Path>,
) -> Result<Paths> {
    if let Some(project) = find_project_bounded(dir, boundary)? {
        project.validate_state_root()?;
        return Ok(project.paths(global));
    }
    Ok(global)
}

impl Project {
    pub fn paths(&self, global: Paths) -> Paths {
        let project_root = PathBuf::from(&self.root);
        let project_mode = self.mode.clone();
        if self.mode == "versions" {
            return Paths {
                project_root,
                project_mode,
                ..global
            };
        }
        Paths {
            root: project_root.join(".vsm").join("env"),
            project_root,
            project_mode,
            ..Paths::default()
        }
    }

    pub fn validate_state_root(&self) -> Result<()> {
        let root = open_root(&self.root)?;
        match root.symlink_metadata(".vsm") {
            Ok(_) => {
                project_state_dir(&root)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        for name in [".vsm/env", ".vsm/docker-cache"] {
            match root.symlink_metadata(name) {
                Ok(meta) if !meta.is_dir() || meta.is_symlink() => {
                    bail!("project environment state cannot be a link: {name}");
                }
                Ok(_) if root.read_link_contents(name).is_ok() => {
                    bail!("project environment state cannot be a junction: {name}");
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub fn prepare_variables(&self) -> Result<()> {
        self.validate_state_root()?;
        let root = open_root(&self.root)?;
        for (key, value) in self.variables() {
            if matches!(
                key.as_str(),
                "VSM_HOME" | "VSM_PROJECT_ROOT" | "npm_config_userconfig"
            ) || !value.contains(['/', '\\'])
            {
                continue;
            }
            root.create_dir_all(Path::new(&value).strip_prefix(&self.root)?)?;
        }
        Ok(())
    }
}
