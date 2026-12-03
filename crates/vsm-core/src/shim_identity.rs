//! Port of `internal/core/shim_identity.go` (piece 7).

use std::{fs, path::Path};

use vsm_config::workspace::read_bounded;
use vsm_plugin::registry::shim_commands;

use crate::{
    activation_status::same_command_file,
    activator::executable_file,
    safety::{absolute_path, same_dir},
    Activator,
};

impl Activator {
    pub fn command_matches(
        &self,
        tool: &str,
        actual: impl AsRef<Path>,
        expected: impl AsRef<Path>,
    ) -> bool {
        let actual = actual.as_ref();
        let expected = expected.as_ref();
        if !executable_file(actual) || !executable_file(expected) {
            return false;
        }
        if same_command_file(actual, expected) {
            return true;
        }
        if self.vsm_exe.is_empty()
            || !actual
                .parent()
                .is_some_and(|p| same_dir(p, self.paths.shims()))
            || !fs::symlink_metadata(actual).is_ok_and(|m| m.is_file())
        {
            return false;
        }
        let Some(name) = actual.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        let mut owner = self.clone();
        let Ok(root) = absolute_path(&self.paths.root) else {
            return false;
        };
        owner.paths.root = root;
        let aliases = shim_commands(tool);
        for command in std::iter::once(tool).chain(aliases.iter().map(String::as_str)) {
            let (candidate, script) =
                owner.shim_script(tool, if command == tool { "" } else { command });
            if candidate == name || cfg!(windows) && candidate.eq_ignore_ascii_case(name) {
                return read_bounded(actual, 64 << 10).is_ok_and(|data| {
                    data == script.as_bytes()
                        || (command == tool && data == owner.legacy_primary_shim(tool).as_bytes())
                });
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use crate::activator::tests::{fixture, write_executable};

    #[test]
    fn command_matches_checks_owned_dispatcher_contents() {
        let home = tempfile::tempdir().unwrap();
        let a = fixture(&home.path().join("owner's tools"));
        a.generate_shims().unwrap();
        let command = if cfg!(windows) { "java.exe" } else { "java" };
        let expected = a
            .paths
            .install_dir("java", "17.0.12")
            .join("bin")
            .join(command);
        let (name, script) = a.shim_script("java", "");
        let actual = a.paths.shims().join(&name);
        assert!(a.command_matches("java", &actual, &expected));
        let root = a.paths.root.to_string_lossy();
        let vsm = &a.vsm_exe;
        let legacy = if cfg!(windows) {
            use crate::env_state::quote_cmd;
            format!("@echo off\r\nsetlocal DisableDelayedExpansion\r\nset \"VSM_HOME={}\"\r\n\"{}\" exec java %*\r\n", quote_cmd(&root), quote_cmd(vsm))
        } else {
            use crate::env_state::quote_posix;
            format!(
                "#!/bin/sh\nexport VSM_HOME={}\nexec {} exec java \"$@\"\n",
                quote_posix(&root),
                quote_posix(vsm)
            )
        };
        write_executable(&actual, &legacy);
        assert!(a.command_matches("java", &actual, &expected));
        assert!(a.command_matches("java", &expected, &expected));
        let other = home.path().join(&name);
        write_executable(&other, &script);
        assert!(!a.command_matches("java", &other, &expected));
        let mut foreign = a.clone();
        foreign.paths.root = home.path().join("foreign");
        let mut stale = a.clone();
        stale.vsm_exe = "old-vsm".into();
        for bad in [
            stale.shim_script("java", "").1,
            foreign.shim_script("java", "").1,
            foreign.legacy_primary_shim("java"),
            script.replace(" exec java ", " exec python "),
            format!("{script}echo unexpected"),
        ] {
            write_executable(&actual, &bad);
            assert!(!a.command_matches("java", &actual, &expected));
        }
    }

    #[test]
    fn command_matches_recognizes_generated_alias() {
        let home = tempfile::tempdir().unwrap();
        let a = fixture(home.path());
        let expected = a
            .paths
            .install_dir("python", "3.13.0")
            .join(if cfg!(windows) {
                "python.exe"
            } else {
                "bin/python"
            });
        write_executable(&expected, "runtime");
        a.generate_shims().unwrap();
        let (name, _) = a.shim_script("python", "python3");
        assert!(a.command_matches("python", a.paths.shims().join(name), expected));
    }
}
