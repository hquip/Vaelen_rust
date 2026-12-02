//! Port of `internal/core/shellenv_fish.go` (piece 7).

pub(crate) fn fish_path_base() -> &'static str {
    r#"if not set -q VSM_PATH_BASE
    set -gx --path VSM_PATH_BASE $PATH
else
    set -gx --path VSM_PATH_BASE $VSM_PATH_BASE
end
"#
}

#[cfg(all(test, unix))]
mod tests {
    use crate::{
        activator::{path_dirs, tests::write_executable},
        env_state::{quote_fish, quote_posix},
        install_root::find_executable,
        shellenv::{env_script, hook_script},
    };
    use std::{collections::BTreeMap, fs, path::Path, process::Command};

    fn fish() -> Option<std::path::PathBuf> {
        find_executable(&path_dirs(), "fish")
    }

    fn quote(path: &Path) -> String {
        quote_fish(&path.to_string_lossy())
    }

    fn run_script(fish: &Path, script: &str) {
        let out = Command::new(fish)
            .args(["--no-config", "-c", script])
            .env_remove("VIRTUAL_ENV")
            .env_remove("VSM_PATH_BASE")
            .env_remove("_VSM_ENV_KEYS")
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    }

    #[test]
    fn fish_nested_shell_keeps_path_lists_and_restores_variables() {
        let Some(fish) = fish() else {
            return;
        };
        let work = tempfile::tempdir().unwrap();
        let leave = env_script("fish", &[], &BTreeMap::new()).unwrap();
        let enter = env_script(
            "fish",
            &["tool bin".into()],
            &BTreeMap::from([
                ("JAVA_HOME".into(), "managed-java".into()),
                ("GOROOT".into(), "managed-go".into()),
            ]),
        )
        .unwrap();
        let child = work.path().join("child.fish");
        let base = quote(&work.path().join("base space ' $PATH"));
        fs::write(&child, format!("{leave}\ntest (count $PATH) -eq 3; or exit 11\ntest \"$PATH[1]\" = {base}; or exit 12\ncommand ls -d / >/dev/null; or exit 13\ntest \"$GOROOT\" = original-go; or exit 14\ntest \"$JAVA_HOME\" = original-java; or exit 15\n")).unwrap();
        run_script(&fish, &format!("set -gx PATH {base} /usr/bin /bin\nset -gx GOROOT original-go\nset -gx JAVA_HOME original-java\n{enter}\n{} --no-config {}; or exit $status\ntest \"$JAVA_HOME\" = managed-java; or exit 16\ntest \"$GOROOT\" = managed-go; or exit 17\n{leave}\ntest (count $PATH) -eq 3", quote(&fish), quote(&child)));
    }

    #[test]
    fn fish_path_base_repairs_colon_serialized_inheritance() {
        let Some(fish) = fish() else {
            return;
        };
        let leave = env_script("fish", &[], &BTreeMap::new()).unwrap();
        run_script(&fish, &format!("set -gx --unpath VSM_PATH_BASE '/usr/bin:/bin'\n{leave}\ntest (count $VSM_PATH_BASE) -eq 2; or exit 10\ntest (count $PATH) -eq 2; or exit 11\ncommand ls -d / >/dev/null"));
    }

    #[test]
    fn fish_nested_activation_keeps_commands_and_separate_environment() {
        let Some(fish) = fish() else {
            return;
        };
        let work = tempfile::tempdir().unwrap();
        let shims = work.path().join("shims with space");
        let enter = env_script(
            "fish",
            &["tool bin".into()],
            &BTreeMap::from([("JAVA_HOME".into(), "managed-java".into())]),
        )
        .unwrap();
        let leave = env_script("fish", &[], &BTreeMap::new()).unwrap();
        let state = work.path().join("env.fish");
        fs::write(&state, enter).unwrap();
        write_executable(
            &shims.join("vsm"),
            &format!(
                "#!/bin/sh\n/bin/cat {}\n",
                quote_posix(&state.to_string_lossy())
            ),
        );
        let hook = hook_script("fish", &shims.to_string_lossy(), "").unwrap();
        let child = work.path().join("child.fish");
        fs::write(&child, format!("{hook}\ntest (count $PATH) -eq 4; or exit 11\ncommand vsm env fish >/dev/null; or exit 12\ncommand ls -d / >/dev/null; or exit 13\n{leave}\ntest \"$JAVA_HOME\" = original-java; or exit 14\ntest (count $PATH) -eq 3")).unwrap();
        run_script(&fish, &format!("set -gx PATH /usr/bin /bin\nset -gx JAVA_HOME original-java\n{hook}\n{} --no-config {}; or exit $status\ntest \"$JAVA_HOME\" = managed-java; or exit 15\ntest (count $PATH) -eq 4; or exit 16\n{leave}\ntest \"$JAVA_HOME\" = original-java", quote(&fish), quote(&child)));
    }

    #[test]
    fn fish_hook_deduplicates_directory_and_prompt_refresh() {
        let Some(fish) = fish() else {
            return;
        };
        let work = tempfile::tempdir().unwrap();
        let shims = work.path().join("shims");
        fs::create_dir(&shims).unwrap();
        let calls = work.path().join("calls");
        let cli = work.path().join("fake cli");
        write_executable(
            &cli,
            &format!(
                "#!/bin/sh\nprintf 'call\\n' >> {}\n",
                quote_posix(&calls.to_string_lossy())
            ),
        );
        let hook = hook_script("fish", &shims.to_string_lossy(), &cli.to_string_lossy()).unwrap();
        let shims = quote(&shims);
        let next = quote(work.path());
        let calls = quote(&calls);
        let leave = env_script("fish", &[], &BTreeMap::new()).unwrap();
        run_script(
            &fish,
            &format!(
                r#"set -gx PATH /usr/bin {shims} /bin {shims}
set -gx --path VSM_PATH_BASE $PATH
set -l paths_before "$fish_user_paths"
{hook}
{leave}
test "$PATH[1]" = {shims}; or exit 11
test (count (string match -- {shims} $PATH)) -eq 1; or exit 12
emit fish_prompt
test (count (string match call < {calls})) -eq 1; or exit 13
cd {next}
emit fish_prompt
test (count (string match call < {calls})) -eq 2; or exit 14
emit fish_prompt
test (count (string match call < {calls})) -eq 3; or exit 15
test "$fish_user_paths" = "$paths_before"
"#
            ),
        );
    }
}
