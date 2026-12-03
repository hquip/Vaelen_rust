use std::{env, fs};

use serde_json::Value;
use vsm_config::workspace::WORKSPACE_NAME;
use vsm_core::lockfile::{create_lock, load_lock};
use vsm_plugin::{manifest::reload_external_tools, Target};

const GO_LOCK: &[u8] = include_bytes!("../../../tests/fixtures/go-formats/vsm.lock");
const GO_WORKSPACE: &[u8] = include_bytes!("../../../tests/fixtures/go-formats/vsm.json");
const GO_MANIFEST: &[u8] = include_bytes!("../../../tests/fixtures/go-formats/format_fixture.json");

#[test]
fn go_lock_round_trips_with_the_original_tool_definition() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("vsm-home");
    let project = temp.path().join("project");
    let plugins = home.join("plugins");
    fs::create_dir_all(&plugins).unwrap();
    fs::create_dir(&project).unwrap();
    fs::write(plugins.join("format_fixture.json"), GO_MANIFEST).unwrap();
    fs::write(project.join(WORKSPACE_NAME), GO_WORKSPACE).unwrap();
    let path = project.join("vsm.lock");
    fs::write(&path, GO_LOCK).unwrap();
    env::set_var("VSM_HOME", &home);
    env::set_var("VSM_PROJECT_BOUNDARY", temp.path());
    reload_external_tools().unwrap();

    let lock = load_lock(&project).unwrap();
    lock.validate_requirements(&project).unwrap();
    let entry = &lock.tools["format_fixture"];
    assert_eq!(entry.version, "1.2.3");
    assert_eq!(entry.platforms.len(), 2);
    assert_eq!(
        entry.platforms["linux/amd64"].url,
        "https://example.com/1.2.3/linux.tar.gz?download=1&source=fixture"
    );

    let written = create_lock(&project, &[Target::new("linux", "amd64")], false, None).unwrap();
    assert_eq!(written, lock);
    assert_eq!(load_lock(&project).unwrap(), lock);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
        serde_json::from_slice::<Value>(GO_LOCK).unwrap()
    );
}
