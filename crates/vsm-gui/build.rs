fn main() {
    println!("cargo:rerun-if-env-changed=VSM_VERSION");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if let Ok(version) = std::env::var("VSM_VERSION") {
            let mut config = match std::env::var("TAURI_CONFIG") {
                Ok(config) => serde_json::from_str(&config).expect("invalid TAURI_CONFIG"),
                Err(_) => serde_json::json!({}),
            };
            config["version"] = serde_json::json!(version.strip_prefix('v').unwrap_or(&version));
            std::env::set_var("TAURI_CONFIG", config.to_string());
        }
    }
    tauri_build::build();
}
