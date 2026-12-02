//! Port of `internal/config/workspace.go` (piece 2). `Workspace`/`Task` are cross-crate contracts.

use crate::root_write::{file_name, is_local, parent, write_root_atomic};
use crate::toolversions::BOM;
use anyhow::{bail, Context, Result};
use cap_std::{ambient_authority, fs::Dir};
use serde::de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io::Read;
use std::path::Path;

pub const WORKSPACE_NAME: &str = "vsm.json";

/// Contents of `vsm.json`. Decoding is strict (unknown fields are errors).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    #[serde(default, rename = "schema_version")]
    pub schema: i32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_files: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tasks: BTreeMap<String, Task>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dir: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timeout_seconds: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

struct CheckedJson;

impl<'de> Deserialize<'de> for CheckedJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(Self)
    }
}

impl<'de> Visitor<'de> for CheckedJson {
    type Value = CheckedJson;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Self, M::Error> {
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if keys.contains(&key) {
                return Err(de::Error::custom(format!("duplicate JSON key {key:?}")));
            }
            keys.insert(key);
            map.next_value::<Self>()?;
        }
        Ok(self)
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<Self, S::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_unit<E: de::Error>(self) -> std::result::Result<Self, E> {
        Ok(self)
    }
}

/// Rejects unknown fields, duplicate keys and trailing documents.
pub fn decode_strict<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    let data = data.strip_prefix(BOM).unwrap_or(data);
    let mut check = serde_json::Deserializer::from_slice(data);
    CheckedJson::deserialize(&mut check)?;
    if check.end().is_err() {
        bail!("expected exactly one JSON document");
    }
    let mut decoder = serde_json::Deserializer::from_slice(data);
    let mut unknown = None;
    let value = serde_ignored::deserialize(&mut decoder, |path| {
        if unknown.is_none() {
            unknown = Some(path.to_string());
        }
    })?;
    if let Some(path) = unknown {
        bail!("unknown JSON field {path:?}");
    }
    Ok(value)
}

pub fn read_bounded(path: impl AsRef<Path>, limit: u64) -> Result<Vec<u8>> {
    let path = path.as_ref();
    let root = Dir::open_ambient_dir(parent(path), ambient_authority())?;
    let mut data = Vec::new();
    root.open(file_name(path)?)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        bail!("configuration exceeds {limit} bytes");
    }
    Ok(data)
}

pub fn load_workspace(path: impl AsRef<Path>) -> Result<Workspace> {
    let path = path.as_ref();
    let data = read_bounded(path, 1 << 20)?;
    let workspace = decode_workspace(&data).with_context(|| path.display().to_string())?;
    workspace
        .validate()
        .with_context(|| path.display().to_string())?;
    Ok(workspace)
}

fn decode_workspace(data: &[u8]) -> Result<Workspace> {
    const WORKSPACE_FIELDS: &[&str] = &["schema_version", "tools", "env", "env_files", "tasks"];
    const TASK_FIELDS: &[&str] = &[
        "description",
        "command",
        "depends",
        "env",
        "dir",
        "timeout_seconds",
        "inputs",
        "outputs",
    ];
    let mut value: Value = decode_strict(data)?;
    let workspace = value.as_object_mut().context("expected workspace object")?;
    normalize_fields(workspace, WORKSPACE_FIELDS, Some("schema_version"))?;
    if let Some(tasks) = workspace.get_mut("tasks").and_then(Value::as_object_mut) {
        for task in tasks.values_mut() {
            let task = task.as_object_mut().context("expected task object")?;
            normalize_fields(task, TASK_FIELDS, None)?;
        }
    }
    Ok(serde_json::from_value(value)?)
}

fn normalize_fields(
    object: &mut Map<String, Value>,
    fields: &[&str],
    required: Option<&str>,
) -> Result<()> {
    for (key, value) in std::mem::take(object) {
        let folded: String = key
            .chars()
            .map(|ch| match ch {
                'ſ' => 's',
                'K' => 'k',
                _ => ch.to_ascii_lowercase(),
            })
            .collect();
        let name = fields
            .iter()
            .copied()
            .find(|name| *name == folded)
            .unwrap_or(&key);
        if object.insert(name.to_owned(), value).is_some() {
            bail!("duplicate JSON key {name:?}");
        }
    }
    for &field in fields {
        if Some(field) != required && object.get(field).is_some_and(Value::is_null) {
            object.remove(field);
        }
    }
    Ok(())
}

fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

pub fn valid_user_env(key: &str, value: &str) -> bool {
    let mut chars = key.bytes();
    if !chars
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        || !chars.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || value.contains(['\0', '\r', '\n'])
    {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    if ["VSM_", "_VSM_", "LD_", "DYLD_"]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
    {
        return false;
    }
    !matches!(
        upper.as_str(),
        "PATH"
            | "GOROOT"
            | "GOPATH"
            | "GOBIN"
            | "GOCACHE"
            | "GOMODCACHE"
            | "GOTOOLCHAIN"
            | "GOENV"
            | "GOWORK"
            | "JAVA_HOME"
            | "VIRTUAL_ENV"
            | "PYTHONHOME"
            | "PYTHONPATH"
            | "PYTHONNOUSERSITE"
            | "PIP_CACHE_DIR"
            | "PIP_REQUIRE_VIRTUALENV"
            | "CARGO_HOME"
            | "RUSTUP_HOME"
            | "GRADLE_USER_HOME"
            | "NPM_CONFIG_CACHE"
            | "NPM_CONFIG_PREFIX"
            | "NPM_CONFIG_USERCONFIG"
            | "NODE_PATH"
            | "COMSPEC"
            | "SYSTEMROOT"
            | "PATHEXT"
    )
}

fn local_path(path: &str) -> bool {
    !path.contains(['\\', ':', '\0', '\r', '\n']) && is_local(Path::new(path))
}

impl Workspace {
    pub fn validate(&self) -> Result<()> {
        if self.schema != 1 {
            bail!("unsupported vsm.json schema_version");
        }
        if self.tools.len() > 256
            || self.tasks.len() > 128
            || self.env.len() > 256
            || self.env_files.len() > 16
        {
            bail!("project configuration exceeds entry limits");
        }
        for (tool, spec) in &self.tools {
            if !identifier(tool) || spec.is_empty() || spec.contains(['\0', '\r', '\n']) {
                bail!("invalid tool requirement {tool:?}");
            }
        }
        for (key, value) in &self.env {
            if !valid_user_env(key, value) {
                bail!("unsafe project environment key {key:?}");
            }
        }
        for path in &self.env_files {
            if !local_path(path) {
                bail!("env file must stay within project: {path:?}");
            }
        }
        for (name, task) in &self.tasks {
            if !identifier(name)
                || task.command.len() > 256
                || task.depends.len() > 128
                || !(0..=86400).contains(&task.timeout_seconds)
            {
                bail!("invalid task {name:?}");
            }
            if task.command.is_empty() && task.depends.is_empty() {
                bail!("task {name} needs command or depends");
            }
            if task.command.iter().any(|arg| arg.contains('\0')) {
                bail!("task {name} contains NUL");
            }
            if task
                .command
                .first()
                .is_some_and(|p| p.is_empty() || p.contains(['/', '\\', ':', '\r', '\n']))
            {
                bail!("task {name} command must be a program name");
            }
            if !task.dir.is_empty() && !local_path(&task.dir) {
                bail!("task {name} dir escapes project");
            }
            for (key, value) in &task.env {
                if !valid_user_env(key, value) {
                    bail!("unsafe task environment key {key:?}");
                }
            }
            if task.inputs.len() > 128 || task.outputs.len() > 128 {
                bail!("task cache pattern limit exceeded");
            }
            if task
                .inputs
                .iter()
                .chain(&task.outputs)
                .any(|path| !local_path(path))
            {
                bail!("task {name} cache path escapes project");
            }
        }
        let mut visiting = HashSet::new();
        let mut visited = HashSet::new();
        for name in self.tasks.keys() {
            self.visit_task(name, &mut visiting, &mut visited)?;
        }
        Ok(())
    }

    fn visit_task<'a>(
        &'a self,
        name: &'a str,
        visiting: &mut HashSet<&'a str>,
        visited: &mut HashSet<&'a str>,
    ) -> Result<()> {
        if visited.contains(name) {
            return Ok(());
        }
        if !visiting.insert(name) {
            bail!("task dependency cycle at {name}");
        }
        let task = self
            .tasks
            .get(name)
            .with_context(|| format!("unknown dependency {name}"))?;
        for dep in &task.depends {
            self.visit_task(dep, visiting, visited)?;
        }
        visiting.remove(name);
        visited.insert(name);
        Ok(())
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        self.validate()?;
        let path = path.as_ref();
        let mut data = serde_json::to_string_pretty(self)?
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('&', "\\u0026")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        data.push('\n');
        let root = Dir::open_ambient_dir(parent(path), ambient_authority())?;
        write_root_atomic(&root, file_name(path)?, data.as_bytes(), 0o644)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_accepts_null_for_optional_fields_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(WORKSPACE_NAME);
        for (raw, expected) in [
            (
                r#"{"schema_version":1,"tools":null,"env":null,"env_files":null,"tasks":null}"#,
                r#"{"schema_version":1}"#,
            ),
            (
                r#"{"schema_version":1,"tasks":{"build":{"command":["go"],"description":null,"depends":null,"env":null,"dir":null,"timeout_seconds":null,"inputs":null,"outputs":null},"all":{"command":null,"depends":["build"]}}}"#,
                r#"{"schema_version":1,"tasks":{"build":{"command":["go"]},"all":{"depends":["build"]}}}"#,
            ),
        ] {
            std::fs::write(&path, raw).unwrap();
            assert_eq!(
                load_workspace(&path).unwrap(),
                decode_strict(expected.as_bytes()).unwrap()
            );
        }
        for raw in [
            r#"{"schema_version":null}"#,
            r#"{"schema_version":1,"tools":{"go":null}}"#,
            r#"{"schema_version":1,"env":{"TOKEN":null}}"#,
            r#"{"schema_version":1,"tasks":{"build":null}}"#,
            r#"{"schema_version":1,"tasks":{"build":{"command":[null]}}}"#,
        ] {
            std::fs::write(&path, raw).unwrap();
            assert!(load_workspace(&path).is_err(), "accepted {raw}");
        }
    }

    #[test]
    fn workspace_matches_field_names_without_folding_map_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(WORKSPACE_NAME);
        std::fs::write(&path, r#"{"Schema_Version":1,"TOOLS":{"Go":"1","go":"2"},"ENV":{"Token":"a","TOKEN":"b"},"TASKS":{"Build":{"Command":["go"],"DeSCripTion":"build","ENV":{"Mixed_Key":"x"}},"All":{"DEPENDS":["Build"]}}}"#).unwrap();
        let workspace = load_workspace(&path).unwrap();
        assert_eq!(workspace.tools["Go"], "1");
        assert_eq!(workspace.tools["go"], "2");
        assert_eq!(workspace.env["Token"], "a");
        assert_eq!(workspace.env["TOKEN"], "b");
        assert_eq!(workspace.tasks["Build"].description, "build");
        assert_eq!(workspace.tasks["Build"].env["Mixed_Key"], "x");
        assert_eq!(workspace.tasks["All"].depends, ["Build"]);
        workspace.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for key in [
            "schema_version",
            "tools",
            "env",
            "tasks",
            "command",
            "description",
            "depends",
        ] {
            assert!(text.contains(&format!("\"{key}\"")));
        }
        for raw in [
            r#"{"schema_version":1,"UNRECOGNIZED":null}"#,
            r#"{"schema_version":1,"Tasks":{"Build":{"Command":["go"],"OUTPUS":[]}}}"#,
            r#"{"schema_version":1,"Schema_Version":2}"#,
        ] {
            std::fs::write(&path, raw).unwrap();
            assert!(load_workspace(&path).is_err(), "accepted {raw}");
        }
    }

    #[test]
    fn workspace_rejects_ambiguous_and_unsafe_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(WORKSPACE_NAME);
        for raw in [
            r#"{"schema_version":1,"tools":{"go":"1","go":"2"}}"#,
            r#"{"schema_version":1,"unknown":true}"#,
            r#"{"schema_version":1} {}"#,
            r#"{"schema_version":1,"env":{"PATH":"/outside"}}"#,
            r#"{"schema_version":1,"env":{"GOPATH":"/outside"}}"#,
            r#"{"schema_version":1,"env_files":["../secret"]}"#,
            r#"{"schema_version":1,"tasks":{"a":{"depends":["b"]},"b":{"depends":["a"]}}}"#,
            r#"{"schema_version":1,"tasks":{"a":{"depends":["missing"]}}}"#,
            r#"{"schema_version":1,"tasks":{"a":{"command":["go"],"dir":"../outside"}}}"#,
        ] {
            std::fs::write(&path, raw).unwrap();
            assert!(
                load_workspace(&path).is_err(),
                "unsafe config accepted: {raw}"
            );
        }
    }

    #[test]
    fn workspace_save_matches_go_file_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(WORKSPACE_NAME);
        let contents = concat!(
            "{\n",
            "  \"schema_version\": 1,\n",
            "  \"tools\": {\n",
            "    \"go\": \"1.23\"\n",
            "  },\n",
            "  \"tasks\": {\n",
            "    \"build\": {\n",
            "      \"description\": \"build \u{00e9} \\u0026 test\",\n",
            "      \"command\": [\n",
            "        \"go\",\n",
            "        \"build\"\n",
            "      ]\n",
            "    }\n",
            "  }\n",
            "}\n",
        );
        let mut bom_prefixed = BOM.to_vec();
        bom_prefixed.extend_from_slice(contents.as_bytes());
        std::fs::write(&path, bom_prefixed).unwrap();
        let workspace = load_workspace(&path).unwrap();
        assert_eq!(workspace.tasks["build"].description, "build é & test");
        workspace.save(&path).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), contents.as_bytes());
    }
}
