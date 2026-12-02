//! Port of `internal/core/detect_conda.go` (piece 6).

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::detect::{file_name, getenv, home_dir, probe_version, real_path, SystemVersion};
use crate::install_root::find_executable;

pub(crate) fn binary_identity(path: &str) -> String {
    let path = real_path(path);
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path
    }
}

/// The directory that contains a Python launcher's `bin`/`Scripts` folder.
pub(crate) fn python_root(path: &str) -> String {
    let mut root = Path::new(path).parent().unwrap_or(Path::new(""));
    if root
        .file_name()
        .is_some_and(|b| b.eq_ignore_ascii_case("bin") || b.eq_ignore_ascii_case("Scripts"))
    {
        root = root.parent().unwrap_or(Path::new(""));
    }
    root.to_string_lossy().into_owned()
}

pub(crate) fn runtime_identity(tool: &str, path: &str) -> String {
    if tool == "python" {
        let prefix = vsm_plugin::python::python_venv_prefix(&python_root(path));
        if !prefix.is_empty() {
            return format!("{tool}|venv|{}", binary_identity(&prefix));
        }
    }
    format!("{tool}|{}", binary_identity(path))
}

pub(crate) fn describe_runtime(
    tool: &str,
    command: &str,
    path: &str,
    version: &str,
) -> SystemVersion {
    let mut s = SystemVersion {
        tool: tool.into(),
        command: command.into(),
        path: path.into(),
        version: version.into(),
        ..SystemVersion::default()
    };
    if tool != "python" {
        return s;
    }
    let root = python_root(path);
    let (mut prefix, mut kind, mut label_prefix) =
        (vsm_plugin::python::conda_prefix(&root), "Conda", "conda");
    let venv = vsm_plugin::python::python_venv_prefix(&root);
    if !venv.is_empty() {
        (prefix, kind, label_prefix) = (venv, "venv", "venv");
    }
    if !prefix.is_empty() {
        let name = file_name(&prefix);
        let mut label: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if label.is_empty() {
            label = "env".into();
        }
        label.truncate(32);
        let digest = Sha256::digest(binary_identity(&prefix).as_bytes());
        let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
        s.environment = format!("{kind}: {name}");
        s.managed_version = format!("{label_prefix}-{label}-{hex}");
    }
    s
}

/// Discovers existing Conda environments without running conda or traversing
/// disks: `environments.txt` is Conda's per-user registry, `envs` folders supplement it.
pub(crate) fn detect_conda_python(commands: &BTreeMap<String, Vec<String>>) -> Vec<SystemVersion> {
    if !commands.contains_key("python") {
        return Vec::new();
    }
    let mut roots: Vec<String> = Vec::new();
    let mut add = |path: String| {
        if !path.is_empty() {
            roots.push(path);
        }
    };
    add(getenv("CONDA_PREFIX"));
    let exe = getenv("CONDA_EXE");
    if !exe.is_empty() {
        let mut root = Path::new(&exe).parent().unwrap_or(Path::new(""));
        let name = file_name(&root.to_string_lossy()).to_lowercase();
        if name == "scripts" || name == "bin" || name == "condabin" {
            root = root.parent().unwrap_or(Path::new(""));
        }
        add(root.to_string_lossy().into_owned());
    }
    let home = home_dir();
    if !home.is_empty() {
        let registry = Path::new(&home).join(".conda").join("environments.txt");
        if let Ok(data) = vsm_config::workspace::read_bounded(&registry, 1 << 20) {
            for line in String::from_utf8_lossy(&data).split('\n') {
                let line = line.trim();
                if Path::new(line).is_absolute() {
                    add(line.to_owned());
                }
            }
        }
        for name in [
            "miniconda3",
            "anaconda3",
            "miniforge3",
            "mambaforge",
            ".conda",
        ] {
            add(Path::new(&home).join(name).to_string_lossy().into_owned());
        }
    }
    if cfg!(windows) {
        for base in [getenv("LOCALAPPDATA"), getenv("ProgramData")] {
            if !base.is_empty() {
                for name in ["miniconda3", "anaconda3", "miniforge3"] {
                    add(Path::new(&base).join(name).to_string_lossy().into_owned());
                }
            }
        }
    }
    // Only inspect immediate environment directories, never a recursive search.
    for root in roots.clone() {
        let envs = Path::new(&root).join("envs");
        if let Ok(entries) = fs::read_dir(&envs) {
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries.into_iter().take(256) {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    roots.push(envs.join(entry.file_name()).to_string_lossy().into_owned());
                }
            }
        }
    }
    let Some(python) = vsm_plugin::registry::get("python") else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for root in roots {
        if seen.len() >= 256 {
            break;
        }
        let prefix = vsm_plugin::python::conda_prefix(&root);
        if prefix.is_empty() || !seen.insert(binary_identity(&prefix)) {
            continue;
        }
        let Some(bin) = find_executable(&python.bin_paths(&prefix), "python") else {
            continue;
        };
        let bin = bin.to_string_lossy().into_owned();
        let (version, err) = match probe_version("python", &bin) {
            Ok(v) => (v, None),
            Err(e) => (String::new(), Some(e)),
        };
        let mut s = describe_runtime("python", &file_name(&bin), &bin, &version);
        if let Some(e) = err {
            s.version_error = e.to_string();
        }
        out.push(s);
    }
    out
}
