//! Port of `gui/logs.go` (piece 12).

use anyhow::{bail, Result};
use serde_json::{json, Value};
use tauri::WebviewWindow;
use tauri_plugin_dialog::DialogExt;

use crate::app::App;
use crate::bridge::arguments;

impl App {
    pub(crate) fn log_command(
        &self,
        window: &WebviewWindow,
        method: &str,
        args: Vec<Value>,
    ) -> Result<Value> {
        match method {
            "Logs" => read_logs(args),
            "ClearLogs" => {
                vsm_logging::default()?.clear()?;
                Ok(Value::Null)
            }
            "ExportLogs" => {
                let Some(path) = window
                    .dialog()
                    .file()
                    .set_parent(window)
                    .set_title("导出 VSM 诊断日志（请选择新文件）")
                    .set_file_name("vsm-logs.jsonl")
                    .add_filter("JSON Lines 日志", &["jsonl"])
                    .blocking_save_file()
                else {
                    return Ok(json!(""));
                };
                let path = path.into_path()?;
                if let Ok(c) = self.components() {
                    c.activator(String::new()).log_activation_snapshot(
                        "gui-process",
                        "before-log-export",
                        "",
                        &c.dir,
                        &[],
                    );
                }
                vsm_logging::default()?.export(&path)?;
                Ok(json!(path))
            }
            _ => bail!("未知日志操作：{method}"),
        }
    }
}

fn read_logs(args: Vec<Value>) -> Result<Value> {
    let (tail, level): (usize, String) = arguments(args)?;
    Ok(serde_json::to_value(
        vsm_logging::default()?.read(tail, &level)?,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_survive_broken_project_and_redact_proxy() {
        crate::app::isolated_home(
            "logs::tests::logs_survive_broken_project_and_redact_proxy",
            |home| {
                let dir = tempfile::tempdir().unwrap();
                let app = App::with_project(dir.path().to_path_buf());
                std::fs::create_dir(dir.path().join(".vsm")).unwrap();
                std::fs::write(dir.path().join(".vsm/project.json"), "broken").unwrap();
                assert!(app.components().is_err());
                vsm_logging::record(
                    "error",
                    "gui",
                    "command.failed",
                    [(
                        "error".into(),
                        json!("https://private-user:private-password@%invalid"),
                    )]
                    .into(),
                );
                let logs = read_logs(vec![json!(200), json!("error")]).unwrap();
                assert_eq!(logs["directory"], json!(home.join("logs")));
                assert!(!logs["entries"].as_array().unwrap().is_empty());
                assert!(!logs.to_string().contains("private-password"));
                vsm_logging::default().unwrap().clear().unwrap();
                let logs = read_logs(vec![json!(200), json!("")]).unwrap();
                assert!(logs["entries"].as_array().unwrap().is_empty());
            },
        );
    }
}
