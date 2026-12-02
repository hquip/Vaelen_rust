//! Port of `gui/database.go` (piece 12).

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::Value;
use tauri::WebviewWindow;
use vsm_core::Installer;
use vsm_database::{Context, Manager, Request, Status};

use crate::app::App;
use crate::bridge::{arguments, emit};

impl App {
    pub(crate) fn database_command(
        &self,
        window: Option<&WebviewWindow>,
        method: &str,
        args: Vec<Value>,
    ) -> Result<Value> {
        macro_rules! output {
            ($value:expr) => {
                Ok(serde_json::to_value($value)?)
            };
        }
        match method {
            "DatabaseEngines" => output!(vsm_database::engines()),
            "DatabaseList" => {
                let ctx = Context::background().with_timeout(Duration::from_secs(20));
                output!(self.database_manager()?.list(&ctx)?)
            }
            "DatabaseNativeVersions" => {
                let (engine,): (String,) = arguments(args)?;
                output!(self.database_manager()?.native_versions(&engine)?)
            }
            "DatabaseUse" => {
                let (request,): (Request,) = arguments(args)?;
                output!(self.database_action(window, |ctx, manager| manager.use_(ctx, request))?)
            }
            "DatabaseStart" => {
                let (name,): (String,) = arguments(args)?;
                output!(self.database_action(window, |ctx, manager| manager.start(ctx, &name))?)
            }
            "DatabaseStop" => {
                let (name,): (String,) = arguments(args)?;
                output!(self.database_action(window, |ctx, manager| manager.stop(ctx, &name))?)
            }
            "CancelDatabaseOperation" => {
                let guard = self.database_cancel().lock().unwrap();
                let canceled = if let Some(token) = guard.as_ref() {
                    token.cancel();
                    true
                } else {
                    false
                };
                output!(canceled)
            }
            "DatabaseLogs" => {
                let (name,): (String,) = arguments(args)?;
                let ctx = Context::background().with_timeout(Duration::from_secs(15));
                output!(self.database_manager()?.logs(&ctx, &name)?)
            }
            "DatabaseConnection" => {
                let (name,): (String,) = arguments(args)?;
                output!(self.database_manager()?.connection(&name)?)
            }
            "DatabaseAdoptNative" => {
                let (engine, path): (String, String) = arguments(args)?;
                let _guard = self.begin()?;
                let manager = self.database_manager()?;
                manager.native_versions(&engine)?;
                let installer = Installer {
                    paths: manager.tools.clone(),
                    ..Installer::default()
                };
                installer.adopt_path(&engine, &path, "")?;
                output!(manager.native_versions(&engine)?)
            }
            _ => bail!("未知数据库操作：{method}"),
        }
    }

    fn database_manager(&self) -> Result<Manager> {
        Ok(Manager::new(self.global_paths()?))
    }

    fn database_action(
        &self,
        window: Option<&WebviewWindow>,
        action: impl FnOnce(&Context, &Manager) -> Result<Status>,
    ) -> Result<Status> {
        let _guard = self.begin()?;
        let mut manager = self.database_manager()?;
        if let Some(window) = window.cloned() {
            manager.progress = Some(Arc::new(move |message| {
                emit(&window, "database:progress", message);
            }));
        }
        let (ctx, token) = Context::background()
            .with_timeout(Duration::from_secs(8 * 60))
            .with_cancel();
        *self.database_cancel().lock().unwrap() = Some(token);
        let result = action(&ctx, &manager);
        self.database_cancel().lock().unwrap().take();
        result
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::app::{test_app, BUSY};

    #[test]
    fn database_gui_busy_and_read_only_listing() {
        let (app, home, _) = test_app();
        let list = app.database_command(None, "DatabaseList", vec![]).unwrap();
        assert_eq!(list, json!([]));
        assert!(!home.path().join("databases").exists());
        let _guard = app.begin().unwrap();
        for (method, arg) in [
            (
                "DatabaseUse",
                json!({"engine": "postgres", "version": "17"}),
            ),
            ("DatabaseStart", json!("dev")),
            ("DatabaseStop", json!("dev")),
        ] {
            let error = app.database_command(None, method, vec![arg]).unwrap_err();
            assert_eq!(error.to_string(), BUSY);
        }
    }

    #[test]
    fn database_adoption_rejects_non_database_tools() {
        let (app, _, project) = test_app();
        let error = app
            .database_command(
                None,
                "DatabaseAdoptNative",
                vec![json!("node"), json!(project.path())],
            )
            .unwrap_err();
        assert!(error.to_string().contains("不支持的数据库"));
    }
}
