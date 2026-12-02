//! Port of `internal/core/python_environment.go` (piece 8).

pub use crate::environment::external_python_venv;

pub const MANAGED_VIRTUAL_ENV_VAR: &str = "_VSM_MANAGED_VIRTUAL_ENV";

pub fn python_command_name(name: &str) -> String {
    if cfg!(windows) {
        let name = name.to_lowercase();
        for suffix in [".exe", ".cmd", ".bat", ".com"] {
            if let Some(base) = name.strip_suffix(suffix) {
                return base.into();
            }
        }
        return name;
    }
    name.into()
}

pub fn python_pip_command(name: &str) -> bool {
    matches!(python_command_name(name).as_str(), "pip" | "pip3")
}

pub fn python_command(name: &str) -> bool {
    matches!(
        python_command_name(name).as_str(),
        "python" | "python3" | "pip" | "pip3"
    )
}

#[cfg(test)]
mod tests {
    use crate::{detect_conda::describe_runtime, Installer, Paths, Registry, Resolver};
    use std::{env, fs, path::Path};
    use vsm_plugin::registry::get;

    #[test]
    fn adopted_venv_keeps_its_interpreter_and_package_prefix() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: root.path().join("home"),
            ..Paths::default()
        };
        let python = get("python").unwrap();
        let fixtures = ["one", "two"].map(|name| {
            let venv = root.path().join(name).join(".venv");
            let bin = venv.join(if cfg!(windows) { "Scripts" } else { "bin" });
            let exe = bin.join(format!("python{}", env::consts::EXE_SUFFIX));
            crate::activator::tests::write_executable(&exe, "fixture; never execute");
            fs::write(venv.join("pyvenv.cfg"), "home = base\n").unwrap();
            let dirs = python.bin_paths(&venv.to_string_lossy());
            assert_eq!(Path::new(&dirs[0]), bin);
            let vars = python.exec_env(&venv.to_string_lossy());
            assert_eq!(
                fs::canonicalize(&vars["VIRTUAL_ENV"]).unwrap(),
                fs::canonicalize(&venv).unwrap()
            );
            assert_eq!(vars["PYTHONHOME"], "");
            (
                venv,
                describe_runtime("python", "python", &exe.to_string_lossy(), "3.12.10"),
            )
        });
        let version = fixtures[0].1.registry_version();
        assert!(version.starts_with("venv-"));
        assert_ne!(version, fixtures[1].1.registry_version());
        let installer = Installer {
            paths: paths.clone(),
            ..Installer::default()
        };
        for (_, runtime) in &fixtures {
            installer
                .adopt(&*python, runtime.registry_version(), &runtime.path)
                .unwrap();
        }
        let resolver = Resolver {
            paths: paths.clone(),
            registry: Registry { paths },
            ..Resolver::default()
        };
        assert!(resolver
            .match_version("python", "latest", "test")
            .version
            .is_empty());
        assert_eq!(
            resolver.match_version("python", version, "test").version,
            version
        );
        installer.uninstall("python", version).unwrap();
        for (venv, _) in fixtures {
            assert!(venv.join("pyvenv.cfg").is_file());
        }
    }
}
