//! Port of `internal/core/activation_diagnostics.go` (piece 7).

use std::{
    collections::HashSet,
    env,
    path::{Path, PathBuf},
};

use serde_json::json;
use vsm_config::ToolVersions;
use vsm_logging::{error_message, level, new_operation_id, record, Fields};
use vsm_plugin::registry::{detect_commands, get, is_service_tool};

use crate::{
    activator::{not_found, path_dirs},
    safety::{clean_path, same_dir},
    Activator,
};

impl Activator {
    pub fn log_activation_snapshot(
        &self,
        scope: &str,
        phase: &str,
        mode: &str,
        dir: impl AsRef<Path>,
        tools: &[String],
    ) {
        if level() == "off" {
            return;
        }
        let dir = dir.as_ref();
        let mut common = self.activation_fields();
        if self.trace_id.is_empty() {
            common.insert("operation_id".into(), json!(new_operation_id()));
        }
        common.extend(fields([
            ("scope", json!(scope)),
            ("phase", json!(phase)),
            ("cmd_mode", json!(mode)),
            ("helper_session", json!(var("_VSM_CMD_TRACE_ID"))),
        ]));
        let paths = path_dirs();
        let index = paths
            .iter()
            .position(|path| same_dir(path, self.paths.shims()));
        let mut snapshot = common.clone();
        snapshot.extend(fields([
            ("directory", json!(dir)),
            ("path_entries", json!(paths.len())),
            ("shims_index", json!(index.map_or(-1, |i| i as i64))),
            ("path_head", json!(&paths[..paths.len().min(12)])),
            ("pathext", json!(var("PATHEXT"))),
            ("configured_home", json!(var("VSM_HOME"))),
            ("helper_scope", json!(var("_VSM_CMD_SCOPE"))),
        ]));
        record(
            if index == Some(0) { "info" } else { "warn" },
            "activation",
            "environment.snapshot",
            snapshot,
        );
        let global = match ToolVersions::load(self.paths.global_tool_versions()) {
            Ok(global) => Some(global),
            Err(e) => {
                if !not_found(&e) {
                    let mut event = common.clone();
                    event.insert("error".into(), json!(error_message(Some(&e))));
                    record("warn", "activation", "config.read.failed", event);
                }
                None
            }
        };
        let tools: &[String] = if tools.is_empty() {
            global.as_ref().map_or(&[], ToolVersions::tools)
        } else {
            tools
        };
        let commands = detect_commands();
        for tool in tools.iter().take(16) {
            if get(tool).is_none() || is_service_tool(tool) {
                continue;
            }
            let r = self.resolver.resolve(tool, dir);
            let name = commands
                .get(tool)
                .and_then(|names| names.first())
                .unwrap_or(tool);
            let key = format!("VSM_{}_VERSION", tool.to_ascii_uppercase());
            let limit = if matches!(phase, "manual" | "before-log-export") {
                16
            } else {
                1
            };
            let candidates = activation_candidates(dir, &paths, name, limit);
            let mut route = common.clone();
            route.extend(fields([
                ("tool", json!(tool)),
                ("effective_version", json!(r.version)),
                ("source", json!(r.source)),
                ("requested_version", json!(r.spec)),
                ("override_version", json!(var(&key))),
                ("override_key", json!(key)),
                ("candidate_limit", json!(limit)),
                ("candidates", json!(candidates)),
            ]));
            if let Ok(installed) = self.registry.installed(tool) {
                route.insert("installed_versions".into(), json!(installed));
            }
            if let Some(global) = &global {
                route.insert(
                    "global_version".into(),
                    json!(global.get(tool).unwrap_or_default()),
                );
            }
            if let Some(first) = candidates.first() {
                route.insert("command".into(), json!(first));
            }
            match self.which(tool, dir) {
                Ok(exe) => {
                    route.insert("selected_executable".into(), json!(exe));
                }
                Err(e) => {
                    route.insert("error".into(), json!(error_message(Some(&e))));
                }
            }
            match tool.as_str() {
                "go" => {
                    route.insert("goroot".into(), json!(var("GOROOT")));
                }
                "java" => {
                    route.insert("java_home".into(), json!(var("JAVA_HOME")));
                }
                _ => {}
            }
            record("info", "activation", "command.route", route);
        }
    }

    pub(crate) fn activation_fields(&self) -> Fields {
        fields([
            ("operation_id", json!(self.trace_id)),
            ("data_dir", json!(self.paths.root)),
            ("installs_dir", json!(self.paths.installs())),
            ("global_config", json!(self.paths.global_tool_versions())),
            ("shims_dir", json!(self.paths.shims())),
            ("cli", json!(self.vsm_exe)),
        ])
    }
}

fn fields<const N: usize>(pairs: [(&str, serde_json::Value); N]) -> Fields {
    pairs.into_iter().map(|(k, v)| (k.into(), v)).collect()
}

fn var(name: &str) -> String {
    env::var(name).unwrap_or_default()
}

fn activation_candidates(dir: &Path, paths: &[String], name: &str, limit: usize) -> Vec<PathBuf> {
    let dirs = cfg!(windows)
        .then_some(dir)
        .into_iter()
        .chain(paths.iter().map(Path::new));
    let extensions = if cfg!(windows) {
        windows_executable_exts(&var("PATHEXT"))
    } else {
        vec![String::new()]
    };
    let mut seen = HashSet::new();
    dirs.flat_map(|p| {
        extensions
            .iter()
            .map(move |ext| p.join(format!("{name}{ext}")))
    })
    .filter(|path| {
        let key = clean_path(path);
        let key = if cfg!(windows) {
            PathBuf::from(key.to_string_lossy().to_lowercase())
        } else {
            key
        };
        path.is_file() && seen.insert(key)
    })
    .take(limit)
    .collect()
}

pub(crate) fn windows_executable_exts(raw: &str) -> Vec<String> {
    let raw = if raw.is_empty() {
        ".COM;.EXE;.BAT;.CMD"
    } else {
        raw
    };
    let mut exts: Vec<String> = raw
        .split(';')
        .map(str::trim)
        .filter(|ext| !ext.is_empty())
        .map(|ext| {
            format!(
                "{}{}",
                if ext.starts_with('.') { "" } else { "." },
                ext.to_ascii_lowercase()
            )
        })
        .collect();
    if exts.is_empty() {
        exts.push(".exe".into());
    }
    exts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activator::tests::fixture;
    use std::process::Command;
    use vsm_config::toolversions::set_in;

    #[test]
    fn activation_snapshot_distinguishes_overrides_and_command_order() {
        const CHILD: &str = "VSM_ACTIVATION_SNAPSHOT_TEST";
        if let Some(root) = env::var_os(CHILD) {
            let root = Path::new(&root);
            let mut a = fixture(root);
            a.trace_id = "diagnostic-test-action".into();
            a.set_global_version("java", "17.0.12").unwrap();
            let project = tempfile::tempdir().unwrap();
            set_in(project.path().join(".tool-versions"), "java", "21.0.1").unwrap();
            a.log_activation_snapshot(
                "current-process",
                "manual",
                "",
                project.path(),
                &["java".into()],
            );
            let snapshot = vsm_logging::default().unwrap().read(100, "").unwrap();
            let environment = &snapshot
                .entries
                .iter()
                .find(|entry| entry.event == "environment.snapshot")
                .unwrap()
                .fields;
            assert_eq!(environment["shims_index"], 1);
            assert_eq!(environment["operation_id"], a.trace_id);
            assert_eq!(environment["scope"], "current-process");
            let route = &snapshot
                .entries
                .iter()
                .find(|entry| entry.event == "command.route")
                .unwrap()
                .fields;
            assert_eq!(route["global_version"], "17.0.12");
            assert_eq!(route["effective_version"], "21.0.1");
            assert_eq!(route["candidates"].as_array().unwrap().len(), 2);
            assert!(!serde_json::to_string(&snapshot)
                .unwrap()
                .contains("VSM_TEST_UNRELATED_VAR"));
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let out = Command::new(env::current_exe().unwrap())
            .args(["--exact", "activation_diagnostics::tests::activation_snapshot_distinguishes_overrides_and_command_order"])
            .env(CHILD, root).env("VSM_HOME", root).env("VSM_LOG_LEVEL", "info")
            .env("VSM_TEST_UNRELATED_VAR", "a sample value").env_remove("VSM_JAVA_VERSION")
            .env("PATH", env::join_paths([root.join("installs/java/21.0.1/bin"), root.join("shims")]).unwrap())
            .output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }
}
