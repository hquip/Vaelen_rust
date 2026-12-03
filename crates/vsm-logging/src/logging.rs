//! Port of `internal/logging/logging.go` (piece 1). `Fields`/`Entry` are cross-crate contracts;
//! piece 1 adds `record`, `start`, `Store`, rotation and redaction.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::lock_unix::try_lock;
#[cfg(windows)]
use crate::lock_windows::try_lock;
use crate::redact::{redact, sensitive_key};
use crate::time::utc_now;
use anyhow::{bail, Context, Result};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{ambient_authority, fs as cap};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env, fmt, fs,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{self, Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FILE_NAME: &str = "vsm.jsonl";
const MAX_ENTRY_BYTES: u64 = 16 << 10;
pub const MAX_TAIL: usize = 1000;
static OPERATION_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn try_lock(file: &fs::File) -> io::Result<()> {
    fs2::FileExt::try_lock_exclusive(file)
}

pub type Fields = BTreeMap<String, serde_json::Value>;

/// One JSON line in the log files.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub time: String,
    pub level: String,
    pub component: String,
    pub event: String,
    pub pid: u32,
    pub version: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: Fields,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub name: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub directory: PathBuf,
    pub level: String,
    pub files: Vec<File>,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
    max_bytes: u64,
    backups: usize,
}

pub fn default() -> Result<Store> {
    let root = match env::var_os("VSM_HOME").filter(|value| !value.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => {
            let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            PathBuf::from(
                env::var_os(key)
                    .filter(|value| !value.is_empty())
                    .with_context(|| format!("{key} is not defined"))?,
            )
            .join(".vsm")
        }
    };
    Ok(Store {
        dir: path::absolute(root.join("logs"))?,
        max_bytes: 2 << 20,
        backups: 3,
    })
}

pub fn new_operation_id() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let sequence = OPERATION_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
    format!(
        "{:x}-{:x}-{sequence:x}",
        process::id(),
        timestamp.as_nanos()
    )
}

fn priority(level: &str) -> i8 {
    match level {
        "debug" => 0,
        "info" => 1,
        "warn" => 2,
        "error" => 3,
        "off" => 4,
        _ => -1,
    }
}

pub fn level() -> &'static str {
    match env::var("VSM_LOG_LEVEL")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "debug" => "debug",
        "warn" => "warn",
        "error" => "error",
        "off" => "off",
        _ => "info",
    }
}

pub fn valid_filter(level: &str) -> bool {
    level.is_empty() || (0..4).contains(&priority(level))
}

pub fn record(level_name: &str, component: &str, event: &str, fields: Fields) {
    if !level_name.is_empty()
        && valid_filter(level_name)
        && priority(level_name) >= priority(level())
    {
        if let Ok(store) = default() {
            let _ = store.write(level_name, component, event, fields);
        }
    }
}

/// Safe diagnostic text attachable to an anyhow error without replacing the caller's error.
#[derive(Debug)]
pub struct LogMessage(pub String);

impl fmt::Display for LogMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LogMessage {}

pub fn error_message(error: Option<&anyhow::Error>) -> String {
    error.map_or_else(String::new, |error| {
        error
            .downcast_ref::<LogMessage>()
            .map_or_else(|| error.to_string(), |safe| safe.0.clone())
    })
}

pub fn start(component: &str, event: &str, mut fields: Fields) -> impl Fn(Option<&anyhow::Error>) {
    fields
        .entry("operation_id".to_owned())
        .or_insert_with(|| json!(new_operation_id()));
    let (component, event) = (component.to_owned(), event.to_owned());
    let started = Instant::now();
    record(
        "info",
        &component,
        &format!("{event}.started"),
        fields.clone(),
    );
    move |error| {
        let mut result = fields.clone();
        result.insert(
            "duration_ms".into(),
            json!(started.elapsed().as_millis() as u64),
        );
        let (level, status) = if error.is_some() {
            result.insert("error".into(), json!(error_message(error)));
            ("error", "failed")
        } else {
            ("info", "completed")
        };
        record(level, &component, &format!("{event}.{status}"), result);
    }
}

fn safe_fields(fields: Fields) -> Fields {
    let mut safe = Fields::new();
    for (key, value) in fields {
        let value = if sensitive_key(&key) {
            json!("[REDACTED]")
        } else {
            match value {
                Value::String(text) => json!(redact(&text)),
                Value::Bool(_) | Value::Number(_) => value,
                Value::Array(values) => {
                    let strings: Option<Vec<_>> = values
                        .iter()
                        .take(24)
                        .map(|value| {
                            let mut item = redact(value.as_str()?);
                            if item.len() > 512 {
                                let mut end = 512;
                                while !item.is_char_boundary(end) {
                                    end -= 1;
                                }
                                item.truncate(end);
                                item.push_str(" [truncated]");
                            }
                            Some(item)
                        })
                        .collect();
                    match strings {
                        Some(strings) => {
                            if values.len() > 24 {
                                safe.insert(format!("{key}_omitted"), json!(values.len() - 24));
                            }
                            json!(strings)
                        }
                        None => json!("[omitted]"),
                    }
                }
                _ => json!("[omitted]"),
            }
        };
        safe.insert(key, value);
    }
    safe
}

fn json_line(entry: &Entry) -> Result<Vec<u8>> {
    let data = serde_json::to_string(entry)?;
    let mut bytes = Vec::with_capacity(data.len() + 1);
    for ch in data.chars() {
        match ch {
            '<' => bytes.extend_from_slice(br"\u003c"),
            '>' => bytes.extend_from_slice(br"\u003e"),
            '&' => bytes.extend_from_slice(br"\u0026"),
            '\u{2028}' => bytes.extend_from_slice(br"\u2028"),
            '\u{2029}' => bytes.extend_from_slice(br"\u2029"),
            _ => bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    bytes.push(b'\n');
    Ok(bytes)
}

fn log_options() -> cap::OpenOptions {
    let mut opts = cap::OpenOptions::new();
    opts.follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts
}

fn ignore_missing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

impl Store {
    pub fn directory(&self) -> &Path {
        &self.dir
    }

    fn names(&self) -> impl Iterator<Item = String> {
        (0..=self.backups).rev().map(Self::name)
    }

    fn name(index: usize) -> String {
        if index == 0 {
            FILE_NAME.to_owned()
        } else {
            format!("{FILE_NAME}.{index}")
        }
    }

    fn locked<T>(&self, run: impl FnOnce(&cap::Dir) -> Result<T>) -> Result<T> {
        let parent = self.dir.parent().context("日志目录无效")?;
        let mut mkdir = fs::DirBuilder::new();
        let mut log_mkdir = cap::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            mkdir.mode(0o700);
            cap::DirBuilderExt::mode(&mut log_mkdir, 0o700);
        }
        #[cfg(not(unix))]
        log_mkdir.recursive(false);
        mkdir.recursive(true).create(parent)?;
        let parent = cap::Dir::open_ambient_dir(parent, ambient_authority())?;
        match parent.create_dir_with("logs", &log_mkdir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        if !parent.symlink_metadata("logs")?.is_dir() || parent.read_link("logs").is_ok() {
            bail!("日志目录不能是链接: logs");
        }
        let root = parent
            .open_dir_nofollow("logs")
            .context("日志目录不能是链接: logs")?;
        Self::regular_file(&root, ".lock")?;
        let mut options = log_options();
        options.read(true).write(true);
        // On macOS, a nonexclusive openat with O_CREAT can fail with ENOENT
        // when it loses a creation race.
        let lock = root
            .open_with(".lock", &options)
            .or_else(|error| {
                if error.kind() != io::ErrorKind::NotFound {
                    return Err(error);
                }
                match root.open_with(".lock", options.clone().create_new(true)) {
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        root.open_with(".lock", &options)
                    }
                    result => result,
                }
            })
            .context("无法打开日志锁: .lock")?
            .into_std();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match try_lock(&lock) {
                Ok(()) => break,
                Err(error)
                    if error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
                        || error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
            if Instant::now() >= deadline {
                bail!("日志正忙，请稍后重试");
            }
            thread::sleep(Duration::from_millis(5));
        }
        for name in self.names() {
            Self::regular_file(&root, &name)?;
        }
        run(&root)
    }

    fn regular_file(root: &cap::Dir, name: &str) -> Result<()> {
        if let Some(metadata) = ignore_missing(root.symlink_metadata(name))? {
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                bail!("日志文件不能是链接或特殊文件: {name}");
            }
        }
        Ok(())
    }

    fn rotate(&self, root: &cap::Dir) -> Result<()> {
        ignore_missing(root.remove_file(Self::name(self.backups)))?;
        for i in (0..self.backups).rev() {
            ignore_missing(root.rename(Self::name(i), root, Self::name(i + 1)))?;
        }
        Ok(())
    }

    fn write(&self, level: &str, component: &str, event: &str, fields: Fields) -> Result<()> {
        let mut entry = Entry {
            time: utc_now(),
            level: level.to_owned(),
            component: component.to_owned(),
            event: event.to_owned(),
            pid: process::id(),
            version: vsm_buildinfo::display_version(),
            fields: safe_fields(fields),
        };
        let mut data = json_line(&entry)?;
        if data.len() as u64 > MAX_ENTRY_BYTES + 1 {
            entry.fields = Fields::from([("truncated".into(), json!(true))]);
            data = json_line(&entry)?;
            if data.len() as u64 > MAX_ENTRY_BYTES + 1 {
                bail!("日志条目过大");
            }
        }
        self.locked(|root| {
            if let Some(metadata) = ignore_missing(root.symlink_metadata(FILE_NAME))? {
                if metadata.len().saturating_add(data.len() as u64) > self.max_bytes {
                    self.rotate(root)?;
                }
            }
            let mut file = root.open_with(
                FILE_NAME,
                log_options().create(true).append(true).read(true),
            )?;
            if file.metadata()?.len() > 0 {
                file.seek(SeekFrom::End(-1))?;
                let mut last = [0];
                file.read_exact(&mut last)?;
                if last[0] != b'\n' {
                    data.insert(0, b'\n');
                }
            }
            file.write_all(&data)?;
            Ok(())
        })
    }

    pub fn read(&self, tail: usize, level: &str) -> Result<Snapshot> {
        if !(1..=MAX_TAIL).contains(&tail) || !valid_filter(level) {
            bail!("tail 必须为 1–{MAX_TAIL}，level 为 debug/info/warn/error");
        }
        self.read_retained(tail, level)
    }

    fn read_retained(&self, tail: usize, filter: &str) -> Result<Snapshot> {
        let mut out = Snapshot {
            directory: self.dir.clone(),
            level: level().to_owned(),
            files: Vec::new(),
            entries: Vec::new(),
        };
        self.locked(|root| {
            for name in self.names() {
                let Some(file) = ignore_missing(root.open_with(&name, log_options().read(true)))?
                else {
                    continue;
                };
                let bytes = file.metadata()?.len();
                if bytes > self.max_bytes + MAX_ENTRY_BYTES {
                    bail!("日志文件过大: {name}");
                }
                out.files.push(File { name, bytes });
                let mut reader = BufReader::new(file.take(bytes));
                let mut line = Vec::new();
                while reader
                    .by_ref()
                    .take(MAX_ENTRY_BYTES + 1)
                    .read_until(b'\n', &mut line)?
                    != 0
                {
                    if line.len() as u64 > MAX_ENTRY_BYTES && !line.ends_with(b"\n") {
                        bail!("bufio.Scanner: token too long");
                    }
                    if let Ok(mut entry) = serde_json::from_slice::<Entry>(&line) {
                        if priority(&entry.level) >= priority(filter) {
                            entry.fields = safe_fields(entry.fields);
                            out.entries.push(entry);
                        }
                    }
                    line.clear();
                }
            }
            Ok(())
        })?;
        if tail != 0 && out.entries.len() > tail {
            out.entries.drain(..out.entries.len() - tail);
        }
        Ok(out)
    }

    pub fn export(&self, destination: impl AsRef<Path>) -> Result<()> {
        let snapshot = self.read_retained(0, "")?;
        let path = path::absolute(destination)?;
        let parent = fs::canonicalize(path.parent().context("导出路径无效")?)?;
        if parent == fs::canonicalize(&self.dir)? {
            bail!("请导出到日志目录之外");
        }
        let parent = cap::Dir::open_ambient_dir(parent, ambient_authority())?;
        let name = path.file_name().context("导出路径无效")?;
        let mut file = parent
            .open_with(name, log_options().create_new(true).write(true))
            .context("导出失败，请选择不存在的新文件")?;
        let written = (|| -> Result<()> {
            for entry in snapshot.entries {
                file.write_all(&json_line(&entry)?)?;
            }
            file.sync_all()?;
            Ok(())
        })();
        drop(file);
        if written.is_err() {
            let _ = parent.remove_file(name);
        }
        written
    }

    pub fn clear(&self) -> Result<()> {
        self.locked(|root| {
            for name in self.names() {
                ignore_missing(root.remove_file(name))?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, Mutex, MutexGuard};
    use tempfile::TempDir;

    static ENV: Mutex<()> = Mutex::new(());

    struct TestStore {
        _lock: MutexGuard<'static, ()>,
        _home: TempDir,
        prior: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl TestStore {
        fn new() -> Self {
            let lock = ENV.lock().unwrap_or_else(|error| error.into_inner());
            let home = tempfile::tempdir().unwrap();
            let prior = ["VSM_HOME", "VSM_LOG_LEVEL", "VSM_TEST_API_TOKEN"]
                .map(|key| (key, env::var_os(key)))
                .to_vec();
            env::set_var("VSM_HOME", home.path());
            env::set_var("VSM_LOG_LEVEL", "info");
            Self {
                _lock: lock,
                _home: home,
                prior,
            }
        }
    }

    impl Drop for TestStore {
        fn drop(&mut self) {
            for (key, value) in &self.prior {
                if let Some(value) = value {
                    env::set_var(key, value);
                } else {
                    env::remove_var(key);
                }
            }
        }
    }

    fn fields(pairs: &[(&str, Value)]) -> Fields {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    #[test]
    fn go_logs_round_trip_through_store_export() {
        let fixture = include_bytes!("../../../tests/fixtures/go-formats/vsm.jsonl");
        let _env = TestStore::new();
        let store = default().unwrap();
        let logs = _env._home.path().join("logs");
        fs::create_dir(&logs).unwrap();
        let path = logs.join("vsm.jsonl");
        fs::write(&path, fixture).unwrap();

        let entries = store.read(10, "").unwrap().entries;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].event, "started");
        assert!(entries[0].fields.is_empty());
        assert_eq!(entries[1].event, "finished");
        assert_eq!(entries[1].fields["paths"], json!(["first", "second"]));
        assert_eq!(entries[1].fields["api_token"], "[REDACTED]");
        assert_eq!(store.read(10, "warn").unwrap().entries, entries[1..]);

        let export = store.directory().parent().unwrap().join("export.jsonl");
        store.export(&export).unwrap();
        assert_eq!(fs::read(&export).unwrap(), fixture);
        fs::copy(export, path).unwrap();
        assert_eq!(store.read(10, "").unwrap().entries, entries);
    }

    #[test]
    fn levels_redaction_and_failed_operation() {
        let _env = TestStore::new();
        let store = default().unwrap();
        env::set_var("VSM_TEST_API_TOKEN", "secret-from-environment");
        record("debug", "test", "hidden", Fields::new());
        let finish = start("test", "download", fields(&[
            ("url", json!("https://user:private@example.org/archive?signature=secret-query#secret-fragment")),
            ("access_token", json!("private-token")),
        ]));
        finish(Some(&anyhow::anyhow!(
            "Bearer abcdefgh; password=private-password; secret-from-environment"
        )));
        let snapshot = store.read(100, "").unwrap();
        assert_eq!(snapshot.entries.len(), 2);
        assert_eq!(snapshot.entries[1].level, "error");
        assert_eq!(snapshot.entries[1].event, "download.failed");
        let raw = serde_json::to_string(&snapshot).unwrap();
        for secret in [
            "user:",
            "private",
            "secret-query",
            "secret-fragment",
            "abcdefgh",
            "secret-from-environment",
        ] {
            assert!(!raw.contains(secret));
        }
        assert!(snapshot
            .entries
            .iter()
            .all(|entry| entry.pid == process::id()
                && !entry.version.is_empty()
                && !entry.time.is_empty()));
        env::set_var("VSM_LOG_LEVEL", "off");
        record("error", "test", "disabled", Fields::new());
        assert_eq!(store.read(100, "").unwrap().entries.len(), 2);
        env::set_var("VSM_LOG_LEVEL", "debug");
        record("debug", "test", "visible", Fields::new());
        assert_eq!(store.read(100, "").unwrap().entries.len(), 3);
        assert_eq!(store.read(100, "error").unwrap().entries.len(), 1);
    }

    #[test]
    fn operation_correlation_and_redacted_diagnostic_lists() {
        let _env = TestStore::new();
        let store = default().unwrap();
        env::set_var("VSM_TEST_API_TOKEN", "hidden-list-credential");
        let mut original = fields(&[
            ("cmd_modes", json!(["OFF", "ON"])),
            (
                "candidates",
                json!([
                    "/tools/java",
                    "https://user:password@example.test/a?token=secret",
                    "/hidden-list-credential/tool"
                ]),
            ),
        ]);
        let finish = start("activation", "snapshot", original.clone());
        original.insert("unexpected".into(), json!("caller mutation"));
        original.get_mut("cmd_modes").unwrap()[0] = json!("caller mutation");
        finish(None);
        let snapshot = store.read(100, "").unwrap();
        assert_eq!(snapshot.entries.len(), 2);
        let first = &snapshot.entries[0].fields;
        let last = &snapshot.entries[1].fields;
        assert!(!first["operation_id"].as_str().unwrap().is_empty());
        assert_eq!(first["operation_id"], last["operation_id"]);
        assert!(!last.contains_key("unexpected"));
        assert_eq!(last["cmd_modes"], json!(["OFF", "ON"]));
        let raw = serde_json::to_string(&snapshot).unwrap();
        for secret in [
            "user:",
            "password@",
            "token=secret",
            "hidden-list-credential",
        ] {
            assert!(!raw.contains(secret));
        }
    }

    #[test]
    fn rotation_export_and_clear() {
        let _env = TestStore::new();
        let mut store = default().unwrap();
        store.max_bytes = 650;
        store.backups = 2;
        for index in 0..30 {
            store
                .write("info", "test", "entry", fields(&[("index", json!(index))]))
                .unwrap();
        }
        let snapshot = store.read(3, "").unwrap();
        assert_eq!(snapshot.files.len(), 3);
        assert_eq!(snapshot.entries.len(), 3);
        assert_eq!(snapshot.entries[2].fields["index"], 29);
        assert!(snapshot
            .files
            .iter()
            .all(|file| file.bytes <= store.max_bytes));
        let outside = tempfile::tempdir().unwrap();
        let path = outside.path().join("中文 diagnostics.jsonl");
        store.export(&path).unwrap();
        let data = fs::read_to_string(&path).unwrap();
        assert!(data.lines().count() > snapshot.entries.len());
        for line in data.lines() {
            serde_json::from_str::<Entry>(line).unwrap();
        }
        assert!(store.export(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), data);
        assert!(store.export(store.dir.join("other.jsonl")).is_err());
        let keep = store.dir.join("unrelated.txt");
        fs::write(&keep, "keep").unwrap();
        store.clear().unwrap();
        let snapshot = store.read(100, "").unwrap();
        assert!(snapshot.entries.is_empty() && snapshot.files.is_empty());
        assert!(keep.is_file());
    }

    #[test]
    fn concurrent_first_open_of_log_lock() {
        let stores: Vec<_> = (0..64)
            .map(|_| {
                let home = tempfile::tempdir().unwrap();
                let dir = home.path().join("logs");
                fs::create_dir(&dir).unwrap();
                (
                    home,
                    Store {
                        dir,
                        max_bytes: 2 << 20,
                        backups: 3,
                    },
                )
            })
            .collect();
        let start = Barrier::new(8);
        thread::scope(|scope| {
            let writers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let mut result = Ok(());
                        for (_, store) in &stores {
                            start.wait();
                            result = result.and(store.locked(|_| Ok(())));
                        }
                        result
                    })
                })
                .collect();
            for writer in writers {
                writer.join().unwrap().unwrap();
            }
        });
    }

    #[test]
    fn concurrent_processes_and_goroutines() {
        let _env = TestStore::new();
        let store = default().unwrap();
        let children: Vec<_> = (0..4)
            .map(|_| {
                process::Command::new(env::current_exe().unwrap())
                    .args(["--exact", "logging::tests::log_writer_process"])
                    .env("VSM_TEST_LOG_WRITER", "1")
                    .stdout(process::Stdio::piped())
                    .stderr(process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..20 {
                        store
                            .write("info", "test", "concurrent", Fields::new())
                            .unwrap();
                    }
                });
            }
        });
        let outputs: Vec<_> = children
            .into_iter()
            .map(|child| (child.id(), child.wait_with_output()))
            .collect();
        for (pid, output) in outputs {
            let output = output.unwrap();
            assert!(
                output.status.success(),
                "log writer child {pid} exited with {}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
        }
        assert_eq!(store.read(1000, "").unwrap().entries.len(), 160);
    }

    #[test]
    fn log_writer_process() {
        if env::var("VSM_TEST_LOG_WRITER").as_deref() == Ok("1") {
            let store = default().unwrap();
            for _ in 0..20 {
                store.write("info", "test", "child", Fields::new()).unwrap();
            }
        }
    }

    #[test]
    fn bounds_partial_lines_and_permissions() {
        let _env = TestStore::new();
        let store = default().unwrap();
        store
            .write(
                "error",
                "test",
                "large",
                fields(&[("error", json!("a".repeat(MAX_ENTRY_BYTES as usize * 2)))]),
            )
            .unwrap();
        let snapshot = store.read(100, "").unwrap();
        assert_eq!(snapshot.entries.len(), 1);
        assert_eq!(snapshot.entries[0].fields["truncated"], true);
        let path = store.dir.join(FILE_NAME);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(br#"{"truncated"#)
            .unwrap();
        assert_eq!(store.read(100, "").unwrap().entries.len(), 1);
        store
            .write("info", "test", "after_crash", Fields::new())
            .unwrap();
        let snapshot = store.read(100, "").unwrap();
        assert_eq!(snapshot.entries.len(), 2);
        assert_eq!(snapshot.entries[1].event, "after_crash");
        for tail in [usize::MAX, 0, 1001] {
            assert!(store.read(tail, "").is_err());
        }
        assert!(store.read(1, "invalid").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for (path, mode) in [(&store.dir, 0o700), (&path, 0o600)] {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    mode
                );
            }
        }
    }

    #[test]
    fn refuses_linked_log_directory_and_files() {
        let _env = TestStore::new();
        let store = default().unwrap();
        let outside = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        assert!(process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&store.dir)
            .arg(outside.path())
            .output()
            .unwrap()
            .status
            .success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), &store.dir).unwrap();
        assert!(store
            .write("error", "test", "unsafe", Fields::new())
            .is_err());
        assert!(outside.path().read_dir().unwrap().next().is_none());
        #[cfg(windows)]
        fs::remove_dir(&store.dir).unwrap();
        #[cfg(unix)]
        fs::remove_file(&store.dir).unwrap();
        fs::create_dir(&store.dir).unwrap();
        fs::create_dir(store.dir.join(FILE_NAME)).unwrap();
        assert!(store.clear().is_err());
    }

    #[test]
    fn log_storage_and_export_stay_utc() {
        let _env = TestStore::new();
        let store = default().unwrap();
        record("info", "test", "timezone", Fields::new());
        let snapshot = store.read(1, "").unwrap();
        assert_eq!(snapshot.entries.len(), 1);
        let stamp = &snapshot.entries[0].time;
        assert!(chrono::DateTime::parse_from_rfc3339(stamp).is_ok() && stamp.ends_with('Z'));
        let export_dir = tempfile::tempdir().unwrap();
        let dest = export_dir.path().join("logs.jsonl");
        store.export(&dest).unwrap();
        assert!(fs::read_to_string(&dest).unwrap().contains(stamp));
    }
}
