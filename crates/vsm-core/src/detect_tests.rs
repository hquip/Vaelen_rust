use super::*;
use crate::detect_go::{go_probe_env, probe_go_version, probe_go_version_command};
use crate::detect_path::inspect_tool_path;
use std::process::Command;

/// Compiles a single-file Rust program into `dir` as a fake runtime.
pub(crate) fn build_fixture(dir: &Path, name: &str, source: &str) -> PathBuf {
    let src = dir.join(format!("{name}.rs"));
    fs::write(&src, source).unwrap();
    let bin = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let out = Command::new(rustc)
        .args(["--edition", "2021", "-O", "-o"])
        .arg(&bin)
        .arg(&src)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    bin
}

pub(crate) fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Resets the per-thread detection environment when a test ends.
pub(crate) struct TestEnv;

impl TestEnv {
    pub(crate) fn new() -> Self {
        clear_test_env();
        TestEnv
    }
    pub(crate) fn set(&self, key: &str, value: impl AsRef<std::ffi::OsStr>) {
        set_test_env(key, Some(&value.as_ref().to_string_lossy()));
    }
    pub(crate) fn unset(&self, key: &str) {
        set_test_env(key, None);
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        clear_test_env();
    }
}

pub(crate) fn maven_fixture(dir: &Path, version: &str) -> PathBuf {
    let root = dir.join("Maven & tools");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::create_dir_all(root.join("lib")).unwrap();
    let name = if cfg!(windows) { "mvn.cmd" } else { "mvn" };
    let bin = root.join("bin").join(name);
    fs::write(&bin, "not a runnable launcher").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let jar = fs::File::create(root.join("lib").join(format!("maven-core-{version}.jar"))).unwrap();
    let mut zip = zip::ZipWriter::new(jar);
    zip.start_file(
        "META-INF/maven/org.apache.maven/maven-core/pom.properties",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(
        format!("# Maven\ngroupId=org.apache.maven\nartifactId=maven-core\nversion={version}\n")
            .as_bytes(),
    )
    .unwrap();
    zip.finish().unwrap();
    bin
}

fn commands(tool: &str, names: &[&str]) -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([(
        tool.to_owned(),
        names.iter().map(|n| (*n).to_owned()).collect(),
    )])
}

#[test]
fn detect_from_env_finds_goroot() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let name = format!("go{}", std::env::consts::EXE_SUFFIX);
    fs::write(bin.join(name), "placeholder").unwrap();
    env.set("GOROOT", dir.path());
    let found = detect_from_env(None)
        .into_iter()
        .any(|sv| sv.tool == "go" && Path::new(&sv.path).parent() == Some(bin.as_path()));
    assert!(found, "should discover go under GOROOT/bin");
}

#[test]
fn registry_version_prefers_managed_alias() {
    let mut sv = SystemVersion {
        version: "3.12.8".into(),
        ..SystemVersion::default()
    };
    assert_eq!(sv.registry_version(), "3.12.8");
    sv.managed_version = "conda-web-1234abcd".into();
    assert_eq!(sv.registry_version(), "conda-web-1234abcd");
}

#[test]
fn windows_executable_exts_parses_pathext() {
    assert_eq!(
        windows_executable_exts(""),
        [".com", ".exe", ".bat", ".cmd"]
    );
    assert_eq!(windows_executable_exts("EXE; .Cmd ;;"), [".exe", ".cmd"]);
    assert_eq!(windows_executable_exts(";;"), [".exe"]);
}

#[test]
fn normalize_probe_text_decodes_utf16() {
    let utf16le: Vec<u8> = "Version 1.2"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(normalize_probe_text(&utf16le), "Version 1.2");
    let mut bom = vec![0xfe, 0xff];
    bom.extend("v 2.0".encode_utf16().flat_map(u16::to_be_bytes));
    assert_eq!(normalize_probe_text(&bom), "v 2.0");
    assert_eq!(normalize_probe_text(b"plain 3.1\n"), "plain 3.1\n");
}

#[test]
fn go_detection_reports_bundled_version_inside_newer_project() {
    let env = TestEnv::new();
    let Ok(out) = Command::new("go")
        .args(["env", "GOROOT", "GOVERSION"])
        .env("GOTOOLCHAIN", "local")
        .output()
    else {
        eprintln!("go not installed; skipping");
        return;
    };
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = stdout.lines();
    let (Some(goroot), Some(goversion)) = (lines.next(), lines.next()) else {
        eprintln!("go env failed; skipping");
        return;
    };
    let bin = Path::new(goroot)
        .join("bin")
        .join(format!("go{}", std::env::consts::EXE_SUFFIX));
    let want = crate::detect_go::go_toolchain_version(goversion);
    let project = tempfile::tempdir().unwrap();
    fs::write(
        project.path().join("go.mod"),
        "module example.test/probe\n\ngo 99.0.0\n",
    )
    .unwrap();
    let user = tempfile::tempdir().unwrap();
    let user_env = user.path().join("env");
    fs::write(
        &user_env,
        "GOTOOLCHAIN=go99.0.0+auto\nGOROOT=/does/not/exist\n",
    )
    .unwrap();
    set_test_dir(Some(project.path().to_path_buf()));
    env.set("GOTOOLCHAIN", "go99.0.0+auto");
    env.set("GOROOT", project.path().join("not-a-toolchain"));
    env.set("GOENV", &user_env);
    env.set("GOWORK", project.path().join("missing.work"));
    env.set("GOFLAGS", "-invalid-probe-flag");
    let bin = text(&bin);
    assert_eq!(probe_go_version(&bin).unwrap(), want, "metadata");
    assert_eq!(
        probe_go_version_command(&bin).unwrap(),
        want,
        "local command fallback"
    );
    assert_eq!(
        getenv("GOTOOLCHAIN"),
        "go99.0.0+auto",
        "probe changed the parent environment"
    );
}

#[test]
fn go_probe_env_has_one_local_override() {
    let input: Vec<(String, String)> = [
        ("Path", "/bin"),
        ("GOROOT", "/old"),
        ("goroot", "/other"),
        ("GoToolChain", "auto"),
        ("GOENV", "/user/env"),
        ("GOWORK", "/project/go.work"),
        ("GOFLAGS", "-x"),
        ("HOME", "/home/test"),
    ]
    .iter()
    .map(|(k, v)| ((*k).into(), (*v).into()))
    .collect();
    let got: Vec<String> = go_probe_env(&input)
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    assert_eq!(
        got,
        [
            "Path=/bin",
            "HOME=/home/test",
            "GOTOOLCHAIN=local",
            "GOENV=off",
            "GOWORK=off"
        ]
    );
}

const GO_PROBE_FIXTURE: &str = r#"
fn main() {
    match std::env::var("VSM_TEST_PROBE_MODE").unwrap_or_default().as_str() {
        "failure" => { println!("go: downloading go1.99.0; requires go >= 1.99.0"); std::process::exit(1) }
        "diagnostic" => println!("warning: requires go1.99.0"),
        "wrong-command" => println!("other tool 1.99.0"),
        "prerelease" => println!("go version go1.27rc1 linux/amd64"),
        "vendor" => println!("go version go1.26.2+vendor.1 linux/amd64"),
        "experiment" => println!("go version go1.26.2 X:boringcrypto linux/amd64"),
        "gccgo" => println!("go version go1.18 gccgo (GCC) 14.2.0 linux/amd64"),
        "unknown" => println!("go version unknown linux/amd64"),
        "extra-diagnostic" => println!("go version go1.22.3 linux/amd64\nwarning: go1.99.0"),
        _ => println!("go version go1.22.3 linux/amd64"),
    }
}
"#;

#[test]
fn go_probe_does_not_parse_failures_as_versions() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = text(&build_fixture(dir.path(), "go-probe", GO_PROBE_FIXTURE));
    for (mode, want) in [
        ("failure", ""),
        ("diagnostic", ""),
        ("wrong-command", ""),
        ("prerelease", "1.27rc1"),
        ("stable", "1.22.3"),
        ("vendor", "1.26.2+vendor.1"),
        ("experiment", "1.26.2"),
        ("gccgo", "1.18"),
        ("unknown", ""),
        ("extra-diagnostic", ""),
    ] {
        env.set("VSM_TEST_PROBE_MODE", mode);
        for got in [
            probe_go_version(&bin),
            probe_version_command("go", &bin, None, ""),
        ] {
            match got {
                Ok(v) => assert_eq!(v, want, "mode {mode}"),
                Err(e) => assert!(want.is_empty(), "mode {mode}: {e}"),
            }
        }
    }
}

const LUA_FIXTURE: &str = r#"
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 || args[1] != "-v" { eprintln!("unrecognized option"); std::process::exit(1) }
    match std::env::var("VSM_TEST_LUA_PROBE").unwrap_or_default().as_str() {
        "luajit" => eprintln!("LuaJIT 2.1.0-beta3 -- Copyright (C) 2005-2025 Mike Pall"),
        "unrelated" => println!("linked library 5.4.7"),
        "failed" => { eprintln!("Lua 5.4.7"); std::process::exit(1) }
        _ => eprintln!("Lua 5.4.7  Copyright (C) 1994-2024 Lua.org, PUC-Rio"),
    }
}
"#;

#[test]
fn lua_probe_uses_read_only_version_flag() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = text(&build_fixture(dir.path(), "lua", LUA_FIXTURE));
    for (mode, want) in [
        ("standard", "5.4.7"),
        ("luajit", "2.1.0-beta3"),
        ("unrelated", ""),
        ("failed", ""),
    ] {
        env.set("VSM_TEST_LUA_PROBE", mode);
        for got in [
            probe_version("lua", &bin),
            probe_version_command("lua", &bin, None, ""),
        ] {
            match got {
                Ok(v) => assert_eq!(v, want, "mode {mode}"),
                Err(e) => assert!(want.is_empty(), "mode {mode}: {e}"),
            }
        }
    }
}

#[test]
fn native_lua_runtime_discovery() {
    let env = TestEnv::new();
    let requested = std::env::var("VSM_TEST_LUA").unwrap_or_default();
    if requested.is_empty() {
        eprintln!("set VSM_TEST_LUA to verify an installed Lua interpreter");
        return;
    }
    let bin = PathBuf::from(&requested);
    let want = probe_version("lua", &text(&bin)).unwrap();
    env.set("PATH", bin.parent().unwrap());
    let name = bin.file_stem().unwrap().to_string_lossy().into_owned();
    let versions = detect_system(&commands("lua", &[&name]), "");
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert_eq!(versions[0].version, want);
    assert!(versions[0].version_error.is_empty());
}

const REDIS_FIXTURE: &str = r#"
use std::{env, fs, process};
fn main() {
    let a: Vec<String> = env::args().collect();
    if a.len() != 2 || (a[1] != "--version" && a[1] != "-v") {
        let _ = fs::write(env::var("VSM_REDIS_UNSAFE").unwrap_or_default(), "unsafe");
        process::exit(90)
    }
    let mode = env::var("VSM_REDIS_MODE").unwrap_or_default();
    if mode == "failed" { eprintln!("{} startup failure", a[1]); process::exit(1) }
    if mode == "unrelated" { println!("jemalloc-5.2.1 on Windows 10.0.26100"); return }
    if mode == "fallback" && a[1] == "--version" { eprintln!("unknown argument: version"); process::exit(1) }
    if mode == "stderr" { eprintln!("Redis server v=5.0.14.1 sha=abc malloc=jemalloc-5.2.1 bits=64"); return }
    println!("Redis server v=3.0.504 sha=0 malloc=jemalloc-3.6.0 bits=64")
}
"#;

#[test]
fn redis_probe_uses_only_version_flags_and_keeps_failure_details() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = text(&build_fixture(dir.path(), "redis-server", REDIS_FIXTURE));
    let marker = dir.path().join("unsafe");
    env.set("VSM_REDIS_UNSAFE", &marker);
    for (mode, want) in [
        ("normal", "3.0.504"),
        ("fallback", "3.0.504"),
        ("stderr", "5.0.14.1"),
        ("failed", ""),
        ("unrelated", ""),
    ] {
        env.set("VSM_REDIS_MODE", mode);
        match probe_version("redis", &bin) {
            Ok(v) => assert_eq!(v, want, "mode {mode}"),
            Err(e) => {
                let e = e.to_string();
                assert!(want.is_empty(), "mode {mode}: {e}");
                assert!(
                    e.contains("--version") && e.contains("-v"),
                    "probe lost an attempt's failure: {e}"
                );
                if mode == "failed" {
                    assert!(
                        e.contains("startup failure"),
                        "probe lost the server's diagnostic: {e}"
                    );
                }
            }
        }
    }
    assert!(
        !marker.exists(),
        "probe tried an argument that could start/configure the server"
    );
}

#[test]
fn redis_portable_detection() {
    let env = TestEnv::new();
    for (var, version) in [
        ("VSM_TEST_REDIS_3", "3.0.504"),
        ("VSM_TEST_REDIS_5", "5.0.14.1"),
    ] {
        let bin = std::env::var(var).unwrap_or_default();
        if bin.is_empty() {
            eprintln!("{var} not configured");
            continue;
        }
        let parent = text(Path::new(&bin).parent().unwrap());
        for path in [&bin, &parent] {
            let v = inspect_tool_path("redis", path).unwrap();
            assert_eq!(v.version, version, "{path}");
        }
        env.set("PATH", &parent);
        let found = detect_system(&commands("redis", &["redis-server"]), "");
        assert!(
            found.len() == 1 && found[0].version == version && found[0].version_error.is_empty(),
            "PATH detection: {found:?}"
        );
    }
}

const REDIS_SLOW_FIXTURE: &str = r#"
fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 2 || (a[1] != "--version" && a[1] != "-v") { std::process::exit(90) }
    println!("Redis server v=5.0.14.1 sha=ec77f72d:0 malloc=jemalloc-5.2.1-redis bits=64 build=5627b8177c9289c");
    if std::env::var("VSM_TEST_REDIS_NONZERO").as_deref() == Ok("1") { std::process::exit(9) }
    std::thread::sleep(std::time::Duration::from_secs(60));
}
"#;

#[test]
fn redis_discovery_keeps_complete_version_before_exit_timeout() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = text(&build_fixture(
        dir.path(),
        "redis-server",
        REDIS_SLOW_FIXTURE,
    ));
    assert_eq!(
        probe_version("redis", &bin).unwrap(),
        "5.0.14.1",
        "discovery"
    );
    let inspected = inspect_tool_path("redis", &bin).unwrap();
    assert_eq!(inspected.version, "5.0.14.1", "manual path inspection");
    assert!(inspected.version_error.is_empty());
    let strict = probe_version_command("redis", &bin, None, "");
    assert!(
        strict
            .as_ref()
            .is_err_and(|e| e.to_string().contains("超时")),
        "execution timeout was treated as success: {strict:?}"
    );
    env.set("VSM_TEST_REDIS_NONZERO", "1");
    assert!(
        probe_version("redis", &bin).is_err(),
        "explicit Redis failure accepted"
    );
}

#[test]
fn redis_timeout_recovery_needs_complete_server_banner() {
    let banner = "Redis server v=5.0.14.1 sha=ec77f72d:0 malloc=jemalloc-5.2.1-redis bits=64 build=5627b8177c9289c";
    for (output, want) in [
        (format!("{banner}\r\n"), "5.0.14.1"),
        (format!("\x1b[32m{banner}\x1b[0m\n"), "5.0.14.1"),
        (banner.to_owned(), ""),
        ("Redis server v=5.0.".into(), ""),
        ("Redis server v=5.0.14.1\n".into(), ""),
        ("jemalloc-5.2.1 on Windows 10.0.26100\n".into(), ""),
        ("redis-cli 5.0.14.1\n".into(), ""),
        (format!("System error: {banner}\n"), ""),
    ] {
        assert_eq!(complete_redis_version_banner(&output), want, "{output:?}");
    }
}

#[cfg(windows)]
#[test]
fn batch_version_probe_handles_spaces_and_metacharacters() {
    let _env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Maven & bang!");
    fs::create_dir_all(&root).unwrap();
    let bin = root.join("mvn.cmd");
    fs::write(&bin, "@echo off\r\necho Apache Maven 3.9.8\r\n").unwrap();
    assert_eq!(probe_version("maven", &text(&bin)).unwrap(), "3.9.8");
}

#[test]
fn maven_detection_does_not_depend_on_java_or_project() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = maven_fixture(dir.path(), "3.9.6");
    let project = tempfile::tempdir().unwrap();
    env.set("JAVA_HOME", project.path().join("missing-java"));
    set_test_dir(Some(project.path().to_path_buf()));
    assert_eq!(probe_version("maven", &text(&bin)).unwrap(), "3.9.6");
    let root = bin.parent().unwrap().parent().unwrap();
    for path in [&bin, &root.to_path_buf()] {
        let s = inspect_tool_path("maven", &text(path)).unwrap();
        assert_eq!(s.version, "3.9.6");
    }
    let p = vsm_plugin::registry::get("maven").unwrap();
    let inferred = crate::adopt::infer_install_root(p.as_ref(), &text(&bin)).unwrap();
    use crate::detect_conda::binary_identity;
    assert_eq!(
        binary_identity(&inferred),
        binary_identity(&text(root)),
        "wrong Maven root"
    );
    env.unset("MAVEN_HOME");
    env.unset("M2_HOME");
    env.set("PATH", bin.parent().unwrap());
    let mut maven = vsm_plugin::registry::detect_commands();
    let maven = BTreeMap::from([("maven".to_owned(), maven.remove("maven").unwrap())]);
    let found = detect_system(&maven, "");
    assert!(
        found.len() == 1 && found[0].version == "3.9.6",
        "Maven command mapping failed: {found:?}"
    );
}

#[test]
fn single_tool_detection_never_includes_other_environment_tools() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = maven_fixture(dir.path(), "3.9.6");
    let empty = tempfile::tempdir().unwrap();
    env.set("MAVEN_HOME", bin.parent().unwrap().parent().unwrap());
    env.set("PATH", empty.path());
    env.set("USERPROFILE", empty.path());
    env.set("HOME", empty.path());
    env.unset("CONDA_PREFIX");
    env.unset("CONDA_EXE");
    for tool in ["node", "go", "python"] {
        for s in detect_system(&commands(tool, &[tool]), "") {
            assert_eq!(s.tool, tool, "{tool} contains {}", s.tool);
        }
    }
    let system = detect_system(&commands("maven", &["mvn"]), "");
    assert!(
        system.len() == 1 && system[0].version == "3.9.6",
        "Maven env discovery failed: {system:?}"
    );
}

#[test]
fn go_build_info_unframes_module_bytes_before_decoding() {
    let mut blob = b"\xff Go buildinf:\x08\x02".to_vec();
    blob.resize(32, 0);
    let version = b"go1.22.3";
    let mut module = b"0w\xaf\x0c\x92t\x08\x02A\xe1\xc1\x07\xe6\xd6\x18\xe6".to_vec();
    module.extend_from_slice(b"path\tcmd/go\nmod\tcmd\t(devel)\t\n");
    module.extend_from_slice(b"\xf92C1\x86\x18 r\x00\x82B\x10A\x16\xd8\xf2");
    for field in [&version[..], &module[..]] {
        blob.push(u8::try_from(field.len()).unwrap());
        blob.extend_from_slice(field);
    }
    let mut data = vec![0u8; 48];
    data.extend_from_slice(&blob);
    assert_eq!(
        crate::detect_go::parse_build_info(&data),
        Some(("go1.22.3".to_owned(), "cmd/go".to_owned()))
    );
}

const JAVA_FIXTURE: &str = r#"
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 || args[1] != "-version" { eprintln!("Unrecognized option"); std::process::exit(1) }
    let exe = std::env::current_exe().unwrap();
    let banner = std::fs::read_to_string(exe.parent().unwrap().join("banner.txt")).unwrap();
    eprint!("{banner}");
}
"#;

fn java_fixture(dir: &Path, bin: &Path, banner: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let dest = dir.join(bin.file_name().unwrap());
    fs::copy(bin, &dest).unwrap();
    fs::write(dir.join("banner.txt"), banner).unwrap();
    dest
}

#[test]
fn java_probe_keeps_update_and_feature_versions() {
    let _env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = build_fixture(dir.path(), "java", JAVA_FIXTURE);
    for (i, (banner, want)) in [
        (
            "java version \"1.8.0_392\"\nJava(TM) SE Runtime Environment (build 1.8.0_392-b08)\n",
            "8.0.392+8",
        ),
        ("openjdk version \"1.8.0_442\"\n", "8.0.442"),
        (
            "java version \"1.7.0_80\"\nJava(TM) SE Runtime Environment (build 1.7.0_80-b15)\n",
            "1.7.0.80",
        ),
        (
            "Picked up JAVA_TOOL_OPTIONS: -Xmx1g\nopenjdk version \"17\" 2021-09-14\nOpenJDK Runtime Environment (build 17+35-2724)\n",
            "17",
        ),
        (
            "openjdk version \"21.0.2\" 2024-01-16 LTS\n",
            "21.0.2",
        ),
        ("openjdk version \"22-ea\" 2024-03-19\n", "22-ea"),
        ("Runtime 11.0.1 without a banner\n", "11.0.1"),
    ]
    .into_iter()
    .enumerate()
    {
        let fixture = java_fixture(&dir.path().join(format!("jdk{i}")), &bin, banner);
        let got = probe_version("java", &text(&fixture)).unwrap();
        assert_eq!(got, want, "{banner}");
        crate::safety::validate_install("java", &got).unwrap();
    }
}

#[test]
fn java_discovery_keeps_distinct_update_releases() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = build_fixture(dir.path(), "java", JAVA_FIXTURE);
    let a = java_fixture(
        &dir.path().join("jdk8a"),
        &bin,
        "java version \"1.8.0_392\"\n",
    );
    let b = java_fixture(
        &dir.path().join("jdk8b"),
        &bin,
        "java version \"1.8.0_442\"\n",
    );
    let path = std::env::join_paths([a.parent().unwrap(), b.parent().unwrap()]).unwrap();
    env.set("PATH", &path);
    let found = detect_system(&commands("java", &["java"]), "");
    let mut versions: Vec<&str> = found
        .iter()
        .filter(|v| Path::new(&v.path).starts_with(dir.path()))
        .map(|v| v.version.as_str())
        .collect();
    versions.sort_unstable();
    assert_eq!(versions, ["8.0.392", "8.0.442"]);
}

#[test]
fn java8_identity_is_picked_by_latest_and_ranges() {
    use crate::constraints::version_matches;
    let _env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let bin = build_fixture(dir.path(), "java", JAVA_FIXTURE);
    let fixture = java_fixture(
        &dir.path().join("jdk8"),
        &bin,
        "openjdk version \"1.8.0_442\"\nOpenJDK Runtime Environment (Temurin)(build 1.8.0_442-b06)\n",
    );
    let version = probe_version("java", &text(&fixture)).unwrap();
    assert_eq!(version, "8.0.442+6");
    for spec in ["latest", "*", "8", "8.0", ">=8, <9", "^8.0.400", "~8.0"] {
        assert!(
            version_matches(spec, &version),
            "{spec} should pick {version}"
        );
    }
    assert!(!version_matches(">=11", &version));
}
