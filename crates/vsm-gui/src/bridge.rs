use anyhow::{bail, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tauri::{Emitter, WebviewWindow};
use tauri_plugin_opener::OpenerExt;

use crate::app::App;

pub const SCRIPT: &str = include_str!("bridge.js");

pub fn emit(window: &WebviewWindow, name: &str, payload: impl serde::Serialize + Clone) {
    let _ = window.emit(name, payload);
}

pub fn arguments<T: DeserializeOwned>(args: Vec<Value>) -> Result<T> {
    Ok(serde_json::from_value(Value::Array(args))?)
}

#[tauri::command]
pub async fn app_call(
    window: WebviewWindow,
    app: tauri::State<'_, App>,
    method: String,
    args: Vec<Value>,
) -> Result<Value, String> {
    let app = app.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app.dispatch(&window, &method, args);
        if let Err(err) = &result {
            vsm_logging::record(
                "error",
                "gui",
                "command.failed",
                [
                    ("method".into(), serde_json::json!(method)),
                    (
                        "error".into(),
                        serde_json::json!(vsm_logging::error_message(Some(err))),
                    ),
                ]
                .into(),
            );
        }
        result
    })
    .await
    .map_err(|err| err.to_string())?
    .map_err(|err| vsm_logging::redact::redact(&format!("{err:#}")))
}

#[tauri::command]
pub async fn runtime_call(
    window: WebviewWindow,
    method: String,
    args: Vec<Value>,
) -> Result<(), String> {
    runtime(&window, &method, args).map_err(|err| err.to_string())
}

fn runtime(window: &WebviewWindow, method: &str, args: Vec<Value>) -> Result<()> {
    match method {
        "BrowserOpenURL" => {
            let (url,): (String,) = arguments(args)?;
            let url = tauri::Url::parse(&url)?;
            if !matches!(url.scheme(), "http" | "https") {
                bail!("不支持的网址协议");
            }
            window.opener().open_url(url.as_str(), None::<&str>)?;
        }
        "Quit" => window.close()?,
        "WindowCenter" => window.center()?,
        "WindowHide" => window.hide()?,
        "WindowMaximise" => window.maximize()?,
        "WindowMinimise" => window.minimize()?,
        "WindowSetTitle" => {
            let (title,): (String,) = arguments(args)?;
            window.set_title(&title)?;
        }
        "WindowShow" => window.show()?,
        "WindowToggleMaximise" if window.is_maximized()? => window.unmaximize()?,
        "WindowToggleMaximise" => window.maximize()?,
        "WindowUnmaximise" => window.unmaximize()?,
        "WindowUnminimise" => window.unminimize()?,
        _ => bail!("未知界面操作：{method}"),
    }
    Ok(())
}
