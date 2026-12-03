//! Port of `internal/core/receipt.go` (piece 4).

use anyhow::{bail, Context, Result};
use cap_std::fs::{Dir, OpenOptions};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use crate::safety::{absolute_path, open_root, same_dir, validate_install};

pub const INSTALL_MARKER: &str = ".vsm-install";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct InstallReceipt {
    pub tool: String,
    pub version: String,
    pub target: PathBuf,
    pub token: String,
}

pub fn receipt_name(version: &str) -> String {
    format!(".{version}.vsm.json")
}

pub fn create_receipt(
    root: &Path,
    dest: &Path,
    target: &Path,
    tool: &str,
    version: &str,
) -> Result<InstallReceipt> {
    validate_install(tool, version)?;
    let receipt = InstallReceipt {
        tool: tool.into(),
        version: version.into(),
        target: absolute_path(target)?,
        token: random_token()?,
    };
    let data = serde_json::to_string(&receipt)?
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    open_root(root)?
        .open_with(INSTALL_MARKER, &private_create_options())
        .context("写入安装标记失败")?
        .write_all(data.as_bytes())?;
    let dir = parent(dest)?;
    fs::create_dir_all(dir)?;
    let dir = open_root(dir)?;
    let name = receipt_name(version);
    let mut file = dir.open_with(&name, &private_create_options())?;
    let result = file.write_all(data.as_bytes());
    drop(file);
    if let Err(err) = result {
        let _ = dir.remove_file(&name);
        return Err(err.into());
    }
    Ok(receipt)
}

pub fn owned_receipt(
    dir: &Path,
    target: &Path,
    tool: &str,
    version: &str,
) -> Result<Option<InstallReceipt>> {
    validate_install(tool, version)?;
    let parent_dir = open_root(parent(dir)?)?;
    let Some(data) = optional_read(&parent_dir, &receipt_name(version))? else {
        return Ok(None);
    };
    let receipt: InstallReceipt = serde_json::from_slice(&data)?;
    if receipt.tool != tool
        || receipt.version != version
        || receipt.token.is_empty()
        || !same_dir(&receipt.target, target)
        || receipt
            .target
            .file_name()
            .is_none_or(|name| name != version)
        || receipt
            .target
            .parent()
            .and_then(Path::file_name)
            .is_none_or(|name| name != tool)
    {
        bail!("installation ownership receipt does not match target");
    }
    let root = match open_root(target) {
        Ok(root) => root,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Some(receipt)),
        Err(e) => return Err(e.into()),
    };
    let marker: InstallReceipt = serde_json::from_slice(&root.read(INSTALL_MARKER)?)?;
    if marker != receipt {
        bail!("installation marker does not match registry receipt");
    }
    Ok(Some(receipt))
}

pub fn remove_owned_target(receipt: &InstallReceipt) -> Result<()> {
    let root = match open_root(parent(&receipt.target)?) {
        Ok(root) => root,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let name = receipt
        .target
        .file_name()
        .context("owned target has no name")?;
    let metadata = match root.symlink_metadata(name) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if !metadata.is_dir() || metadata.is_symlink() {
        bail!("owned target was replaced by a link or non-directory");
    }
    if root.read_link_contents(name).is_ok() {
        bail!("owned target was replaced by a junction");
    }
    Ok(root.remove_dir_all(name)?)
}

fn parent(path: &Path) -> Result<&Path> {
    path.parent().context("path has no parent")
}

fn optional_read(dir: &Dir, name: &str) -> io::Result<Option<Vec<u8>>> {
    match dir.read(name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

fn private_create_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 26];
    getrandom::fill(&mut bytes).map_err(|err| anyhow::anyhow!("{err}"))?;
    Ok(bytes
        .into_iter()
        .map(|byte| char::from(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[(byte % 32) as usize]))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn go_ownership_receipts_round_trip() {
        let registry = include_bytes!("../../../tests/fixtures/go-formats/.1.2.3.vsm.json");
        let marker = include_bytes!("../../../tests/fixtures/go-formats/.vsm-install");
        assert_eq!(registry, marker);
        let original: InstallReceipt = serde_json::from_slice(registry).unwrap();
        let mut expected: Value = serde_json::from_slice(registry).unwrap();
        let (tool, version) = ("format_fixture", "1.2.3");
        assert_eq!(original.tool, tool);
        assert_eq!(original.version, version);
        assert!(original
            .target
            .to_str()
            .unwrap()
            .ends_with("/external&store/format_fixture/1.2.3"));

        let temp = tempfile::tempdir().unwrap();
        let installed = temp.path().join("installs").join(tool).join(version);
        let target = temp.path().join("external&store").join(tool).join(version);
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::create_dir_all(&target).unwrap();
        let registry_path = installed.with_file_name(".1.2.3.vsm.json");
        let marker_path = target.join(".vsm-install");
        expected["Target"] = json!(target);
        let relocated_go_receipt = serde_json::to_vec(&expected).unwrap();
        fs::write(&registry_path, &relocated_go_receipt).unwrap();
        fs::write(&marker_path, relocated_go_receipt).unwrap();
        let receipt = owned_receipt(&installed, &target, tool, version)
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt,
            InstallReceipt {
                target: target.clone(),
                ..original
            }
        );

        fs::remove_file(&registry_path).unwrap();
        fs::remove_file(&marker_path).unwrap();
        let written = create_receipt(
            &target,
            &installed,
            &receipt.target,
            &receipt.tool,
            &receipt.version,
        )
        .unwrap();
        let data = fs::read(&registry_path).unwrap();
        assert_eq!(data, fs::read(&marker_path).unwrap());
        expected["Token"] = json!(written.token);
        assert_eq!(serde_json::from_slice::<Value>(&data).unwrap(), expected);
        assert_eq!(
            owned_receipt(&installed, &target, tool, version).unwrap(),
            Some(written)
        );
    }

    #[test]
    fn receipt_requires_a_matching_marker_and_registry_entry() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("store").join("go").join("1.2.3");
        let installed = temp.path().join("registry").join("go").join("1.2.3");
        fs::create_dir_all(&target).unwrap();
        let receipt = create_receipt(&target, &installed, &target, "go", "1.2.3").unwrap();
        let marker = fs::read(target.join(INSTALL_MARKER)).unwrap();
        let json = String::from_utf8(marker).unwrap();
        assert!(json.starts_with(r#"{"Tool":"go","Version":"1.2.3","Target":"#));
        assert!(json.ends_with(&format!(r#","Token":"{}"}}"#, receipt.token)));
        assert_eq!(receipt.token.len(), 26);
        assert_eq!(
            owned_receipt(&installed, &target, "go", "1.2.3").unwrap(),
            Some(receipt)
        );
        fs::write(
            target.join(INSTALL_MARKER),
            json.replace(r#""Tool":"go""#, r#""Tool":"java""#),
        )
        .unwrap();
        assert!(owned_receipt(&installed, &target, "go", "1.2.3").is_err());
        fs::remove_file(installed.with_file_name(receipt_name("1.2.3"))).unwrap();
        assert!(owned_receipt(&installed, &target, "go", "1.2.3")
            .unwrap()
            .is_none());
    }
}
