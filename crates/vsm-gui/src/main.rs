//! Desktop GUI (port of `gui/main.go`, piece 12).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod activation_cli;
mod app;
mod bridge;
mod command_setup;
mod database;
#[cfg(target_os = "macos")]
mod link_darwin;
mod logs;
mod workbench;

use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

fn main() {
    let outcome = tauri::Builder::default()
        .manage(app::App::new())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            bridge::app_call,
            bridge::runtime_call
        ])
        .setup(|app| {
            let version = vsm_buildinfo::display_version();
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title(format!("VSM · 多语言版本管理器 · {version}"))
                .inner_size(960.0, 680.0)
                .min_inner_size(720.0, 520.0)
                .background_color(tauri::webview::Color(17, 18, 23, 255))
                .on_navigation(|url| {
                    matches!(
                        (url.scheme(), url.host_str()),
                        ("tauri", Some("localhost")) | ("http" | "https", Some("tauri.localhost"))
                    ) && url.port().is_none()
                })
                .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                .initialization_script(bridge::SCRIPT);
            #[cfg(target_os = "macos")]
            let window = window.title_bar_style(tauri::TitleBarStyle::Overlay);
            window.build()?;
            vsm_logging::record("info", "gui", "app.started", Default::default());
            Ok(())
        })
        .build(tauri::generate_context!());
    match outcome {
        Ok(app) => app.run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                app.state::<app::App>().cancel_workspace_task();
                vsm_logging::record("info", "gui", "app.stopped", Default::default());
            }
        }),
        Err(err) => {
            vsm_logging::record(
                "error",
                "gui",
                "app.failed",
                [("error".into(), serde_json::json!(err.to_string()))].into(),
            );
            eprintln!("Error: {err}");
        }
    }
}
