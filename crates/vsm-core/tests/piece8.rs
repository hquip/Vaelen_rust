use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};
use tempfile::TempDir;
use vsm_config::{toolversions::set_in, Task, Workspace as Config};
use vsm_core::{
    adopt::link_dir,
    installer::DockerHostInstallError,
    lockfile::{ARTIFACT_RECEIPT_NAME, LOCK_NAME},
    project::{find_project, init_project, paths_for_directory},
    tasks::{plan_tasks, run_tasks, TaskOptions},
    workspace::{find_workspace, initialize_workspace, set_project_version},
    workspace_import::import_mise,
    Activator, Installer, LockedTool, Paths, Registry, Resolver, ToolchainLock,
};
use vsm_mcpserver::server::CancellationToken;
use vsm_plugin::{github_backend::definition_id, registry::get, Artifact, Target};

static ENV: Mutex<()> = Mutex::new(());

fn temp() -> TempDir {
    tempfile::tempdir_in(vsm_core::safety::canonical_path(env::temp_dir()).unwrap()).unwrap()
}

fn activator(paths: Paths) -> Activator {
    let registry = Registry {
        paths: paths.clone(),
    };
    let resolver = Resolver {
        paths: paths.clone(),
        registry: registry.clone(),
        ..Resolver::default()
    };
    Activator {
        paths,
        registry,
        resolver,
        ..Activator::default()
    }
}

struct EnvVar {
    key: &'static str,
    original: Option<std::ffi::OsString>,
}

impl EnvVar {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let original = env::var_os(key);
        env::set_var(key, value);
        Self { key, original }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match self.original.take() {
            Some(value) => env::set_var(self.key, value),
            None => env::remove_var(self.key),
        }
    }
}

fn executable(path: &Path, data: &str) {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn docker_rejects_host_installation_before_writes() {
    let root = temp();
    let project = init_project(root.path(), "docker", "golang:1.25.11").unwrap();
    let paths = project.paths(Paths::default());
    let installer = Installer {
        paths: paths.clone(),
        ..Installer::default()
    };
    let go = get("go").unwrap();
    for target in ["", &temp().path().to_string_lossy()] {
        assert!(installer
            .install(&*go, "1.0", target, None)
            .unwrap_err()
            .is::<DockerHostInstallError>());
    }
    assert_eq!(
        installer
            .adopt(&*go, "1.0", "/outside/go")
            .unwrap_err()
            .to_string(),
        DockerHostInstallError.to_string()
    );
    assert!(!paths.root.exists());
}

#[test]
fn npm_mirror_stays_in_project_child_environment() {
    let _lock = ENV.lock().unwrap();
    let home = temp();
    let _home = EnvVar::set("VSM_HOME", home.path());
    let _mirror = EnvVar::set("VSM_MIRROR", "custom");
    fs::write(
        home.path().join("mirror-sources.json"),
        r#"{"npm":"https://registry.example/"}"#,
    )
    .unwrap();
    let root = temp();
    let mut project = init_project(root.path(), "local", "").unwrap();
    let a = activator(project.paths(Paths::default()));
    let plan = a.plan_project_environment(root.path()).unwrap();
    assert_eq!(
        plan.variables["npm_config_registry"],
        "https://registry.example/"
    );
    assert!(!root.path().join(".npmrc").exists());
    project.mode = "docker".into();
    project.image = "node:22".into();
    let args = project
        .docker_args(root.path(), "sha256:test", "node", &[])
        .unwrap();
    assert!(args.contains(&"npm_config_registry=https://registry.example/".into()));
}

#[test]
fn projects_have_independent_installs_and_requirements() {
    let parent = temp();
    let global = Paths {
        root: parent.path().join("global"),
        ..Paths::default()
    };
    fs::write(parent.path().join(".tool-versions"), "node 99\n").unwrap();
    let paths = ["a", "b"].map(|name| {
        let root = parent.path().join(name);
        fs::create_dir(&root).unwrap();
        let project = init_project(&root, "local", "").unwrap();
        let paths = paths_for_directory(global.clone(), &root).unwrap();
        assert_eq!(paths, project.paths(global.clone()));
        let nested = root.join("nested");
        fs::create_dir(&nested).unwrap();
        assert_eq!(find_project(&nested).unwrap().unwrap(), project);
        assert!(activator(paths.clone())
            .resolver
            .project_requirement("node", &nested)
            .unwrap()
            .is_none());
        paths.ensure_dirs().unwrap();
        assert!(paths.installs().starts_with(&project.root));
        paths
    });
    assert_ne!(paths[0].installs(), paths[1].installs());
    fs::create_dir_all(paths[0].install_dir("go", "1.22.3")).unwrap();
    assert!(Registry {
        paths: paths[1].clone()
    }
    .installed("go")
    .unwrap()
    .is_empty());
}

#[test]
fn project_init_is_idempotent_and_mode_is_explicit() {
    let root = temp();
    let p = init_project(root.path(), "", "").unwrap();
    assert_eq!(p.mode, "local");
    assert_eq!(p, init_project(root.path(), "local", "").unwrap());
    assert!(init_project(root.path(), "versions", "").is_err());
    assert_eq!(
        fs::read(root.path().join(".vsm/project.json")).unwrap(),
        b"{\n  \"schema_version\": 1,\n  \"mode\": \"local\"\n}\n"
    );
    assert_eq!(
        fs::read(root.path().join(".vsm/.gitignore")).unwrap(),
        b"*\n!.gitignore\n!project.json\n"
    );
    let other = temp();
    assert!(init_project(other.path(), "docker", "").is_err());
    let versions = init_project(other.path(), "versions", "").unwrap();
    let global = Paths {
        root: root.path().join("global"),
        ..Paths::default()
    };
    assert_eq!(versions.paths(global.clone()).installs(), global.installs());
}

#[test]
fn local_project_rejects_external_state_and_links() {
    let root = temp();
    let outside = temp();
    let project = init_project(root.path(), "local", "").unwrap();
    let installer = Installer {
        paths: project.paths(Paths::default()),
        ..Installer::default()
    };
    assert!(installer
        .adopt(&*get("go").unwrap(), "1.0", "/outside/go")
        .is_err());
    assert!(installer
        .install(
            &*get("go").unwrap(),
            "1.0",
            &outside.path().to_string_lossy(),
            None
        )
        .is_err());
    link_dir(outside.path(), &root.path().join(".vsm/env")).unwrap();
    assert!(project.prepare_variables().is_err());
    let other = temp();
    link_dir(outside.path(), &other.path().join(".vsm")).unwrap();
    assert!(init_project(other.path(), "local", "").is_err());
}

#[test]
fn docker_arguments_do_not_mount_other_projects() {
    let root = temp();
    let project = init_project(root.path(), "docker", "busybox:1.37.0").unwrap();
    let args = project
        .docker_args(
            root.path(),
            "sha256:test",
            "sh",
            &["-c".into(), "printf hello".into()],
        )
        .unwrap();
    let joined = args.join("\n");
    for flag in [
        "--cap-drop=ALL",
        "--read-only",
        "--security-opt=no-new-privileges",
        "dst=/workspace",
        "GOTOOLCHAIN=local",
    ] {
        assert!(joined.contains(flag), "{joined}");
    }
    assert!(!joined.contains("docker.sock"));
    assert!(!joined.contains("--privileged"));
    assert!(project
        .docker_args(temp().path(), "sha256:test", "sh", &[])
        .is_err());
}

#[cfg(windows)]
#[test]
fn local_project_does_not_fall_back_for_executable_suffix() {
    let root = temp();
    let project = init_project(root.path(), "local", "").unwrap();
    let a = activator(project.paths(Paths::default()));
    assert!(a
        .run_project(root.path(), "go.exe", &["version".into()])
        .unwrap_err()
        .to_string()
        .contains("未配置"));
}

#[test]
fn initialize_workspace_preserves_project_requirements_and_sets_versions() {
    let root = temp();
    init_project(root.path(), "versions", "").unwrap();
    fs::write(
        root.path().join("go.mod"),
        "module example.com/demo\n\ngo 1.25.11\n",
    )
    .unwrap();
    let workspace = initialize_workspace(root.path()).unwrap();
    assert_eq!(workspace.config.tools["go"], "1.25.11");
    assert_eq!(
        workspace.config.tasks["test"].command,
        ["go", "test", "./..."]
    );
    set_project_version(root.path(), "go", "1.26").unwrap();
    assert_eq!(
        initialize_workspace(root.path()).unwrap().config.tools["go"],
        "1.26"
    );
}

#[test]
fn workspace_trust_tracks_dotenv_and_cannot_be_granted_by_mcp() {
    let _lock = ENV.lock().unwrap();
    let home = temp();
    let _home = EnvVar::set("VSM_HOME", home.path());
    let root = temp();
    let config = Config {
        schema: 1,
        env_files: vec![".env".into()],
        env: [("APP_MODE".into(), "test".into())].into(),
        ..Config::default()
    };
    config.save(root.path().join("vsm.json")).unwrap();
    fs::write(root.path().join(".env"), "TOKEN=private-fixture\n").unwrap();
    let w = find_workspace(root.path()).unwrap().unwrap();
    assert!(!w.trusted());
    assert!(w.environment().is_err());
    {
        let _request = EnvVar::set("VSM_MCP_REQUEST_ID", "request");
        assert!(w
            .trust()
            .unwrap_err()
            .to_string()
            .contains("MCP cannot grant"));
    }
    let _request = EnvVar::set("VSM_MCP_REQUEST_ID", "");
    w.trust().unwrap();
    let vars = w.environment().unwrap();
    assert_eq!(vars["TOKEN"], "private-fixture");
    assert_eq!(vars["APP_MODE"], "test");
    fs::write(root.path().join(".env"), "TOKEN=changed\n").unwrap();
    assert!(!w.trusted());
}

#[test]
fn stale_workspace_snapshot_cannot_use_new_trust() {
    let _lock = ENV.lock().unwrap();
    let home = temp();
    let _home = EnvVar::set("VSM_HOME", home.path());
    let root = temp();
    let path = root.path().join("vsm.json");
    let mut c = Config {
        schema: 1,
        env: [("MODE".into(), "old".into())].into(),
        ..Config::default()
    };
    c.save(&path).unwrap();
    let old = find_workspace(root.path()).unwrap().unwrap();
    c.env.insert("MODE".into(), "new".into());
    c.save(&path).unwrap();
    find_workspace(root.path())
        .unwrap()
        .unwrap()
        .trust()
        .unwrap();
    assert!(!old.trusted());
    assert!(old.environment().is_err());
}

#[test]
fn workspace_trust_digest_unambiguously_frames_environment_files() {
    let _lock = ENV.lock().unwrap();
    let home = temp();
    let _home = EnvVar::set("VSM_HOME", home.path());
    let root = temp();
    Config {
        schema: 1,
        env_files: vec!["a.env".into(), "b.env".into()],
        ..Config::default()
    }
    .save(root.path().join("vsm.json"))
    .unwrap();
    let write = |a: &[u8], b: &[u8]| {
        fs::write(root.path().join("a.env"), a).unwrap();
        fs::write(root.path().join("b.env"), b).unwrap();
    };
    write(b"#x", b"KEY=foo\n#\0b.env\0KEY=bar");
    let w = find_workspace(root.path()).unwrap().unwrap();
    w.trust().unwrap();
    assert_eq!(w.environment().unwrap()["KEY"], "foo");
    write(b"#x\0b.env\0KEY=foo\n#", b"KEY=bar");
    assert!(!w.trusted());
    assert!(w.environment().is_err());
}

#[test]
fn import_mise_preview_and_apply_do_not_overwrite() {
    let root = temp();
    let files = temp();
    let source = files.path().join("mise.json");
    fs::write(
        &source,
        r#"{"go":[{"version":"1.25.11","requested_version":"1.25"}]}"#,
    )
    .unwrap();
    let preview = import_mise(root.path(), Some(&source), false).unwrap();
    assert!(!preview.applied);
    assert_eq!(preview.tools["go"], "1.25.11");
    assert!(!root.path().join("vsm.json").exists());
    assert!(
        import_mise(root.path(), Some(&source), true)
            .unwrap()
            .applied
    );
    assert!(import_mise(root.path(), Some(&source), true).is_err());
}

#[test]
fn task_listing_redacts_environment_values() {
    let root = temp();
    let task = Task {
        command: vec!["go".into(), "test".into()],
        env: [("API_TOKEN".into(), "private-fixture".into())].into(),
        ..Task::default()
    };
    Config {
        schema: 1,
        tasks: [("test".into(), task)].into(),
        ..Config::default()
    }
    .save(root.path().join("vsm.json"))
    .unwrap();
    let plan = serde_json::to_value(plan_tasks(root.path(), &[]).unwrap()).unwrap();
    assert_eq!(
        plan["tasks"][0]["definition"]["env"]["API_TOKEN"],
        "[REDACTED]"
    );
}

fn python_fixture(parent: &Path, name: &str) -> (PathBuf, PathBuf) {
    let venv = parent.join(name).join(".venv");
    let bin = venv.join(if cfg!(windows) { "Scripts" } else { "bin" });
    executable(
        &bin.join(format!("python{}", env::consts::EXE_SUFFIX)),
        "fixture; never execute",
    );
    fs::write(venv.join("pyvenv.cfg"), "home = base\nversion = 3.12.10\n").unwrap();
    (venv, bin)
}

#[cfg(unix)]
#[test]
fn project_python3_alias_works_without_an_unversioned_interpreter() {
    let _lock = ENV.lock().unwrap();
    let _venv = EnvVar::set("VIRTUAL_ENV", "");
    let home = temp();
    let root = temp();
    let paths = Paths {
        root: home.path().into(),
        ..Paths::default()
    };
    executable(
        &paths.install_dir("python", "3.12.10").join("bin/python3"),
        "#!/bin/sh\nprintf 'selected-python3\\n'\n",
    );
    set_in(paths.global_tool_versions(), "python", "3.12.10").unwrap();
    let a = activator(paths);
    for command in ["python", "python3"] {
        let output = a
            .project_run_command(root.path(), command, &[], &Default::default(), None)
            .unwrap()
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"selected-python3\n");
    }
}

#[test]
fn active_ide_venv_takes_precedence_over_managed_python() {
    let _lock = ENV.lock().unwrap();
    let home = temp();
    let root = temp();
    let (venv, bin) = python_fixture(root.path(), "IDE project & space");
    let _venv = EnvVar::set("VIRTUAL_ENV", &venv);
    let _managed = EnvVar::set("_VSM_MANAGED_VIRTUAL_ENV", "");
    let paths = Paths {
        root: home.path().into(),
        ..Paths::default()
    };
    set_in(paths.global_tool_versions(), "python", "3.12.10").unwrap();
    let a = activator(paths);
    let plan = a.plan_environment(root.path()).unwrap();
    assert_eq!(Path::new(&plan.paths[0]), bin);
    assert!(!plan.variables.contains_key("VIRTUAL_ENV"));
    assert_eq!(
        a.which("python", root.path()).unwrap().parent().unwrap(),
        bin
    );
}

#[test]
fn broken_active_venv_does_not_fall_back_to_global_python() {
    let _lock = ENV.lock().unwrap();
    let root = temp();
    let (venv, bin) = python_fixture(root.path(), "IDE project");
    let _venv = EnvVar::set("VIRTUAL_ENV", &venv);
    let _managed = EnvVar::set("_VSM_MANAGED_VIRTUAL_ENV", "");
    fs::remove_dir_all(bin).unwrap();
    let a = activator(Paths {
        root: root.path().join("home"),
        ..Paths::default()
    });
    assert!(a
        .plan_environment(root.path())
        .unwrap_err()
        .to_string()
        .contains("venv"));
    assert!(a
        .project_run_command(root.path(), "python", &[], &Default::default(), None)
        .is_err());
    assert!(a.which("python", root.path()).is_err());
}

#[test]
fn damaged_python_venv_stops_before_base_interpreter() {
    let _lock = ENV.lock().unwrap();
    let root = temp();
    let project = init_project(root.path(), "local", "").unwrap();
    let paths = project.paths(Paths::default());
    paths.ensure_dirs().unwrap();
    let version = "3.12.10";
    let python = get("python").unwrap();
    let install = paths.install_dir("python", version);
    let bin = &python.bin_paths(&install.to_string_lossy())[0];
    executable(
        &Path::new(bin).join(format!("python{}", env::consts::EXE_SUFFIX)),
        "must never execute this base interpreter",
    );
    set_in(root.path().join(".tool-versions"), "python", version).unwrap();
    let venv = project.python_venv(version);
    fs::create_dir_all(&venv).unwrap();
    for (file, content) in [
        (".vsm-python-version", version),
        ("pyvenv.cfg", "home = test\n"),
        ("dependency-to-keep", "existing package data"),
    ] {
        fs::write(venv.join(file), content).unwrap();
    }
    let a = activator(paths);
    for err in [
        a.plan_environment(root.path()).unwrap_err(),
        a.plan_project_environment(root.path()).unwrap_err(),
        a.prepare_project(root.path()).unwrap_err(),
        a.run_project(root.path(), "python", &["--version".into()])
            .unwrap_err(),
    ] {
        assert!(err.to_string().contains("venv 缺少可执行文件"), "{err:#}");
    }
    assert_eq!(
        fs::read(venv.join("dependency-to-keep")).unwrap(),
        b"existing package data"
    );
}

#[test]
fn real_python_venv_is_project_local() {
    let _lock = ENV.lock().unwrap();
    let Some(python) = env::var_os("VSM_TEST_PYTHON").filter(|value| !value.is_empty()) else {
        return;
    };
    let query = Command::new(&python).args(["-c", "import json,sys; print(json.dumps({'root':sys.base_prefix,'version':'.'.join(map(str,sys.version_info[:3]))}))"]).output().unwrap();
    assert!(query.status.success());
    let base: serde_json::Value = serde_json::from_slice(&query.stdout).unwrap();
    let root = temp();
    let project = init_project(root.path(), "local", "").unwrap();
    let paths = project.paths(Paths::default());
    paths.ensure_dirs().unwrap();
    let version = base["version"].as_str().unwrap();
    let dest = paths.install_dir("python", version);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    link_dir(Path::new(base["root"].as_str().unwrap()), &dest).unwrap();
    set_in(root.path().join(".tool-versions"), "python", version).unwrap();
    let a = activator(paths);
    let _pythonhome = EnvVar::set("PYTHONHOME", root.path().join("wrong-parent-python"));
    a.prepare_project(root.path()).unwrap();
    a.prepare_project(root.path()).unwrap();
    let plan = a.plan_project_environment(root.path()).unwrap();
    let venv = project.python_venv(version);
    assert_eq!(Path::new(&plan.variables["VIRTUAL_ENV"]), venv);
    let output = a
        .project_run_command(
            root.path(),
            "python",
            &["-c".into(), "import sys;print(sys.prefix)".into()],
            &Default::default(),
            None,
        )
        .unwrap()
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains(venv.to_str().unwrap()));
    fs::remove_file(
        project
            .python_venv_bin(version)
            .join(format!("python{}", env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    assert!(a
        .run_project(root.path(), "python", &[])
        .unwrap_err()
        .to_string()
        .contains("venv 缺少可执行文件"));
    let managed = get("python").unwrap().bin_paths(&dest.to_string_lossy());
    let managed = managed
        .iter()
        .flat_map(|bin| {
            ["python", "python3"]
                .map(|name| Path::new(bin).join(format!("{name}{}", env::consts::EXE_SUFFIX)))
        })
        .find(|path| path.is_file())
        .unwrap();
    let repaired = Command::new(managed)
        .args(["-m", "venv"])
        .arg(venv)
        .envs(project.variables())
        .status()
        .unwrap();
    assert!(repaired.success());
    a.prepare_project(root.path()).unwrap();
}

fn task_cache_workspace(root: &Path) {
    let task = Task {
        command: vec!["go".into(), "build".into()],
        inputs: vec!["input.txt".into()],
        outputs: vec!["output.txt".into()],
        ..Task::default()
    };
    Config {
        schema: 1,
        tools: [("go".into(), "1".into())].into(),
        tasks: [("build".into(), task)].into(),
        ..Config::default()
    }
    .save(root.join("vsm.json"))
    .unwrap();
    fs::write(root.join("input.txt"), "input").unwrap();
    find_workspace(root).unwrap().unwrap().trust().unwrap();
}

fn task_fixture(dir: &Path) -> PathBuf {
    let source = dir.join("fixture.rs");
    fs::write(
        &source,
        r#"
fn main() {
    use std::{env, fs, path::Path};
    let args: Vec<_> = env::args().collect();
    if args.iter().any(|arg| arg == "fixture-failure") {
        std::process::exit(23);
    }
    let mode = if args.iter().any(|arg| arg == "--locked") { "locked" } else { "unlocked" };
    let home = env::var_os("VSM_HOME").unwrap();
    let version = fs::read_dir(Path::new(&home).join("installs/go")).unwrap()
        .map(|entry| entry.unwrap().file_name()).max().unwrap();
    fs::write("output.txt", format!("{mode}:{}", version.to_string_lossy())).unwrap();
}
"#,
    )
    .unwrap();
    let program = dir.join(format!("fixture{}", env::consts::EXE_SUFFIX));
    let output = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg(source)
        .arg("-o")
        .arg(&program)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    program
}

fn task_state(root: &Path, executable: &Path, locked: bool) -> String {
    let (report, result) = run_tasks(
        &CancellationToken::new(),
        root,
        executable,
        &["build".into()],
        TaskOptions {
            locked,
            ..TaskOptions::default()
        },
    );
    assert!(result.is_ok(), "{result:?} {report:?}");
    assert!(report.success);
    assert_eq!(report.tasks.len(), 1);
    report.tasks.into_iter().next().unwrap().state
}

#[test]
fn task_cache_separates_locked_execution() {
    let _lock = ENV.lock().unwrap();
    let home = temp();
    let _home = EnvVar::set("VSM_HOME", home.path());
    let root = temp();
    let program = task_fixture(home.path());
    task_cache_workspace(root.path());
    let artifact = Artifact {
        url: "https://example.com/go.zip".into(),
        sha256: "0".repeat(64),
        ..Artifact::default()
    };
    let install = home.path().join("installs/go/1.0.0");
    fs::create_dir_all(&install).unwrap();
    fs::write(
        install.join(ARTIFACT_RECEIPT_NAME),
        serde_json::to_vec(&artifact).unwrap(),
    )
    .unwrap();
    let go = get("go").unwrap();
    let target = Target::current();
    let lock = ToolchainLock {
        schema: 1,
        tools: [(
            "go".into(),
            LockedTool {
                definition: definition_id(&*go),
                requested: "1".into(),
                version: "1.0.0".into(),
                platforms: [(format!("{}/{}", target.os, target.arch), artifact)].into(),
            },
        )]
        .into(),
    };
    fs::write(
        root.path().join(LOCK_NAME),
        serde_json::to_vec(&lock).unwrap(),
    )
    .unwrap();
    for (locked, mode) in [(false, "unlocked"), (true, "locked")] {
        assert_eq!(task_state(root.path(), &program, locked), "success");
        assert_eq!(
            fs::read_to_string(root.path().join("output.txt")).unwrap(),
            format!("{mode}:1.0.0")
        );
        assert_eq!(task_state(root.path(), &program, locked), "cached");
    }
}

#[test]
fn task_cache_invalidates_when_selected_toolchain_changes() {
    let _lock = ENV.lock().unwrap();
    let home = temp();
    let _home = EnvVar::set("VSM_HOME", home.path());
    let root = temp();
    let program = task_fixture(home.path());
    task_cache_workspace(root.path());
    for version in ["1.0.0", "1.1.0"] {
        fs::create_dir_all(home.path().join("installs/go").join(version)).unwrap();
        assert_eq!(task_state(root.path(), &program, false), "success");
        assert_eq!(
            fs::read_to_string(root.path().join("output.txt")).unwrap(),
            format!("unlocked:{version}")
        );
        assert_eq!(task_state(root.path(), &program, false), "cached");
    }
}

#[test]
fn failed_task_preserves_exit_status_and_skips_dependents() {
    let _lock = ENV.lock().unwrap();
    let home = temp();
    let _home = EnvVar::set("VSM_HOME", home.path());
    let root = temp();
    let program = task_fixture(home.path());
    Config {
        schema: 1,
        tasks: [
            (
                "fail".into(),
                Task {
                    command: vec!["fixture-failure".into()],
                    ..Task::default()
                },
            ),
            (
                "after".into(),
                Task {
                    depends: vec!["fail".into()],
                    ..Task::default()
                },
            ),
        ]
        .into(),
        ..Config::default()
    }
    .save(root.path().join("vsm.json"))
    .unwrap();
    find_workspace(root.path())
        .unwrap()
        .unwrap()
        .trust()
        .unwrap();
    let (report, result) = run_tasks(
        &CancellationToken::new(),
        root.path(),
        &program,
        &["after".into()],
        TaskOptions::default(),
    );
    let err = result.unwrap_err();
    assert_eq!(
        err.downcast_ref::<vsm_core::tasks::TaskRunError>()
            .unwrap()
            .exit_code(),
        23
    );
    assert!(!report.success);
    assert_eq!(report.tasks[0].state, "failed");
    assert_eq!(report.tasks[1].state, "skipped");
}
