use super::*;
use crate::detect::build_env;
use crate::detect::tests::{build_fixture, maven_fixture, text, TestEnv};
use crate::detect_conda::detect_conda_python;
use crate::detect_path::inspect_tool_path;
use crate::install_root::find_executable;
use crate::paths::Paths;
use std::collections::BTreeMap;
use std::process::Command;

fn installer(root: &Path) -> Installer {
    Installer {
        paths: Paths {
            root: root.to_path_buf(),
            ..Paths::default()
        },
        ..Installer::default()
    }
}

#[test]
fn inspect_tool_path_rejects_wrong_language_and_invalid_alias() {
    let _env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = text(&maven_fixture(dir.path(), "3.9.6"));
    assert!(
        inspect_tool_path("python", &bin).is_err(),
        "Maven accepted as Python"
    );
    let home = tempfile::tempdir().unwrap();
    let inst = installer(home.path());
    assert!(
        inst.adopt_path("maven", &bin, "../escape").is_err(),
        "invalid alias accepted"
    );
    assert!(
        !inst.paths.installs().exists(),
        "invalid input wrote installation state"
    );
    let adopted = inst.adopt_path("maven", &bin, "office-maven").unwrap();
    assert_eq!(adopted.registry_version(), "office-maven");
    let dest = inst.paths.install_dir("maven", "office-maven");
    assert!(is_link(&dest), "manual adoption did not create a link");
    let (target, owned) = install_target(&dest);
    assert!(!owned, "adopted runtime reported as vsm-owned");
    assert!(target.join("lib").is_dir());
    assert!(
        inst.adopt_path("maven", &bin, "office-maven").is_err(),
        "re-adopting an existing version must fail"
    );
}

#[test]
fn adopt_rejects_docker_and_local_project_modes() {
    let _env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = text(&maven_fixture(dir.path(), "3.9.6"));
    let home = tempfile::tempdir().unwrap();
    for mode in ["docker", "local"] {
        let mut inst = installer(home.path());
        inst.paths.project_mode = mode.into();
        assert!(
            inst.adopt_path("maven", &bin, "office").is_err(),
            "{mode} mode adopted"
        );
    }
    assert!(!home.path().join("installs").exists());
}

const PYTHON_FIXTURE: &str = r#"
fn main() {
    if !std::env::var("PYTHONHOME").unwrap_or_default().is_empty() { std::process::exit(42) }
    if std::env::args().nth(1).as_deref() == Some("--version") { println!("Python 3.12.8"); return }
    println!("prefix={}", std::env::var("CONDA_PREFIX").unwrap_or_default());
}
"#;

#[test]
fn conda_environments_keep_separate_identities_and_dependencies() {
    let env = TestEnv::new();
    let home = tempfile::tempdir().unwrap();
    let build = tempfile::tempdir().unwrap();
    let data = fs::read(build_fixture(build.path(), "fixture", PYTHON_FIXTURE)).unwrap();
    env.set(
        if cfg!(windows) { "USERPROFILE" } else { "HOME" },
        home.path(),
    );
    let mut roots = Vec::new();
    for name in ["science", "web"] {
        let root = home.path().join("miniconda3").join("envs").join(name);
        fs::create_dir_all(root.join("conda-meta")).unwrap();
        let bin = if cfg!(windows) {
            root.join("python.exe")
        } else {
            root.join("bin").join("python")
        };
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, &data).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(root.join("dependencies.txt"), format!("{name} packages")).unwrap();
        roots.push(text(&root));
    }
    env.set("CONDA_PREFIX", &roots[0]);
    env.unset("CONDA_EXE");
    env.set("PYTHONHOME", "invalid-inherited-home");
    fs::create_dir_all(home.path().join(".conda")).unwrap();
    fs::write(
        home.path().join(".conda").join("environments.txt"),
        roots.join("\n"),
    )
    .unwrap();

    let python = BTreeMap::from([("python".to_owned(), vec!["python".to_owned()])]);
    let list = detect_conda_python(&python);
    assert!(
        list.len() == 2
            && list[0].version == "3.12.8"
            && list[0].registry_version() != list[1].registry_version(),
        "Conda environments collapsed: {list:?}"
    );
    let vsm = tempfile::tempdir().unwrap();
    let inst = installer(vsm.path());
    let p = vsm_plugin::registry::get("python").unwrap();
    for s in &list {
        inst.adopt(p.as_ref(), s.registry_version(), &s.path)
            .unwrap();
        let root = inst.paths.install_dir("python", s.registry_version());
        let root_text = text(&root);
        let exec_env = p.exec_env(&root_text);
        let prefix = exec_env.get("CONDA_PREFIX").cloned().unwrap_or_default();
        assert!(
            !prefix.is_empty(),
            "Conda prefix not preserved through link"
        );
        let exe = find_executable(&p.bin_paths(&root_text), "python").unwrap();
        let mut process = Command::new(exe);
        process
            .env_clear()
            .envs(build_env(&p.bin_paths(&root_text), &exec_env));
        process.env_remove("PYTHONHOME");
        let out = process.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains(&format!("prefix={prefix}")),
            "wrong Conda execution environment: {stdout} {:?}",
            out.status
        );
        let (target, owned) = install_target(&root);
        assert!(
            !owned && target.join("dependencies.txt").exists(),
            "external dependencies lost"
        );
    }
    inst.adopt(p.as_ref(), "science", &list[0].path).unwrap();
    assert!(is_link(&inst.paths.install_dir("python", "science")));
}
