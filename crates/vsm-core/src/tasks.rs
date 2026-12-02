//! Port of `internal/core/tasks.go` (piece 8).

use anyhow::{bail, Context, Result};
use cap_std::fs::Dir;
use regex::Regex;
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use vsm_config::{
    root_write::write_root_atomic,
    workspace::{decode_strict, read_bounded, WORKSPACE_NAME},
    Task,
};
use vsm_mcpserver::server::CancellationToken;
use vsm_plugin::{github_backend::definition_id, registry::get, Target};

use crate::{
    lockfile::{
        check_installed_artifact, load_lock_from_root, workspace_root_bounded,
        ARTIFACT_RECEIPT_NAME, LOCK_NAME,
    },
    project::{find_project_bounded, paths_for_directory_bounded},
    project_command::{append_bounded, capture, success, ExitCodeError},
    safety::{canonical_path, not_found, open_root, relative_within},
    workspace::{find_workspace, find_workspace_bounded, Workspace},
    Activator, Paths, Registry, Resolution, Resolver, ToolchainLock,
};

#[derive(Debug, Clone, Serialize)]
pub struct TaskPlan {
    pub root: PathBuf,
    pub trusted: bool,
    pub tasks: Vec<PlannedTask>,
}

#[derive(Debug, Clone)]
pub struct PlannedTask {
    pub name: String,
    pub definition: Task,
}

impl Serialize for PlannedTask {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Public<'a> {
            name: &'a str,
            definition: Task,
        }
        let mut definition = self.definition.clone();
        for value in definition.env.values_mut() {
            "[REDACTED]".clone_into(value);
        }
        Public {
            name: &self.name,
            definition,
        }
        .serialize(serializer)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskEvent {
    pub task: String,
    pub state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub output: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TaskResult {
    pub name: String,
    pub state: String,
    pub exit_code: i32,
    pub duration_ms: u128,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub output: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TaskReport {
    pub root: PathBuf,
    pub tasks: Vec<TaskResult>,
    pub success: bool,
}

#[derive(Default)]
pub struct TaskOptions<'a> {
    pub request_id: String,
    pub jobs: usize,
    pub no_cache: bool,
    pub locked: bool,
    pub args: Vec<String>,
    pub on_event: Option<&'a (dyn Fn(TaskEvent) + Sync)>,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct TaskRunError {
    pub code: i32,
    pub message: String,
}

impl TaskRunError {
    pub fn exit_code(&self) -> i32 {
        self.code
    }
}

pub fn plan_tasks(dir: impl AsRef<Path>, names: &[String]) -> Result<TaskPlan> {
    let workspace = task_workspace(dir.as_ref())?;
    plan(&workspace, names)
}

fn task_workspace(dir: &Path) -> Result<Workspace> {
    find_workspace(dir)?.context("没有 vsm.json；运行 vsm project configure")
}

fn plan(workspace: &Workspace, names: &[String]) -> Result<TaskPlan> {
    fn add(
        workspace: &Workspace,
        name: &str,
        seen: &mut HashSet<String>,
        tasks: &mut Vec<PlannedTask>,
    ) -> Result<()> {
        if !seen.insert(name.to_owned()) {
            return Ok(());
        }
        let task = workspace
            .config
            .tasks
            .get(name)
            .with_context(|| format!("未知任务 {name}"))?;
        for dep in &task.depends {
            add(workspace, dep, seen, tasks)?;
        }
        tasks.push(PlannedTask {
            name: name.into(),
            definition: task.clone(),
        });
        Ok(())
    }
    let mut tasks = Vec::new();
    let mut seen = HashSet::new();
    let selected: Box<dyn Iterator<Item = &String>> = if names.is_empty() {
        Box::new(workspace.config.tasks.keys())
    } else {
        Box::new(names.iter())
    };
    for name in selected {
        add(workspace, name, &mut seen, &mut tasks)?;
    }
    Ok(TaskPlan {
        root: workspace.root.clone(),
        trusted: workspace.trusted(),
        tasks,
    })
}

pub fn run_tasks(
    parent: &CancellationToken,
    dir: impl AsRef<Path>,
    executable: impl AsRef<Path>,
    names: &[String],
    options: TaskOptions<'_>,
) -> (TaskReport, Result<()>) {
    run_tasks_with_workspace(
        parent,
        task_workspace(dir.as_ref()),
        executable.as_ref(),
        names,
        options,
    )
}

pub fn run_tasks_in_project(
    parent: &CancellationToken,
    root: impl AsRef<Path>,
    executable: impl AsRef<Path>,
    names: &[String],
    options: TaskOptions<'_>,
) -> (TaskReport, Result<()>) {
    let root = root.as_ref();
    let workspace = find_workspace_bounded(root, Some(root))
        .and_then(|workspace| workspace.context("没有 vsm.json；运行 vsm project configure"));
    run_tasks_with_workspace(parent, workspace, executable.as_ref(), names, options)
}

fn run_tasks_with_workspace(
    parent: &CancellationToken,
    workspace: Result<Workspace>,
    executable: &Path,
    names: &[String],
    options: TaskOptions<'_>,
) -> (TaskReport, Result<()>) {
    let mut report = TaskReport::default();
    let result = workspace.and_then(|workspace| {
        run_tasks_inner(parent, workspace, executable, names, &options, &mut report)
    });
    report.success = result.is_ok();
    (report, result)
}

fn run_tasks_inner(
    parent: &CancellationToken,
    workspace: Workspace,
    executable: &Path,
    names: &[String],
    options: &TaskOptions<'_>,
    report: &mut TaskReport,
) -> Result<()> {
    let plan = plan(&workspace, names)?;
    report.root = plan.root;
    if names.is_empty() {
        bail!("至少指定一个任务");
    }
    if !plan.trusted {
        bail!("任务配置尚未信任或已变更；检查 vsm.json 后运行 vsm project trust");
    }
    workspace.environment()?;
    let jobs = if options.jobs == 0 { 4 } else { options.jobs };
    if jobs > 16 {
        bail!("jobs 必须为 1–16");
    }
    let token = CancellationToken::new();
    if parent.is_cancelled() {
        token.cancel();
    }
    let done = AtomicBool::new(false);
    let failed = Mutex::new(0);
    let results = Mutex::new(BTreeMap::<String, TaskResult>::new());
    let events = Mutex::new(());
    let emit = |event| {
        if let Some(callback) = options.on_event {
            let _event = events.lock().unwrap();
            callback(event);
        }
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                if parent.wait_timeout(Duration::from_millis(20)) {
                    token.cancel();
                    break;
                }
            }
        });
        struct SignalDone<'a>(&'a AtomicBool);
        impl Drop for SignalDone<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let _signal = SignalDone(&done);
        while !token.is_cancelled() {
            let ready: Vec<_> = {
                let completed = results.lock().unwrap();
                plan.tasks
                    .iter()
                    .filter(|task| {
                        !completed.contains_key(&task.name)
                            && task.definition.depends.iter().all(|dep| {
                                completed.get(dep).is_some_and(|r| {
                                    matches!(r.state.as_str(), "success" | "cached")
                                })
                            })
                    })
                    .collect()
            };
            if ready.is_empty() {
                break;
            }
            let next = AtomicUsize::new(0);
            thread::scope(|batch| {
                for _ in 0..jobs.min(ready.len()) {
                    batch.spawn(|| {
                        while let Some(task) = ready.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let result = if token.is_cancelled() {
                                terminal_task(&task.name, "cancelled")
                            } else {
                                let args = if names.contains(&task.name) {
                                    options.args.as_slice()
                                } else {
                                    &[]
                                };
                                run_workspace_task(
                                    &token, &workspace, executable, task, options, args, &emit,
                                )
                            };
                            if result.exit_code != 0 {
                                let mut failed = failed.lock().unwrap();
                                if *failed == 0 {
                                    *failed = result.exit_code;
                                    token.cancel();
                                }
                            }
                            results.lock().unwrap().insert(task.name.clone(), result);
                        }
                    });
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    report.tasks = plan
        .tasks
        .into_iter()
        .map(|task| {
            results
                .remove(&task.name)
                .unwrap_or_else(|| terminal_task(&task.name, "skipped"))
        })
        .collect();
    if parent.is_cancelled() {
        bail!("context canceled");
    }
    let code = failed.into_inner().unwrap();
    if code != 0 {
        return Err(TaskRunError {
            code,
            message: "项目任务执行失败".into(),
        }
        .into());
    }
    if report.tasks.iter().any(|task| task.state == "skipped") {
        bail!("任务依赖未完成");
    }
    Ok(())
}

fn terminal_task(name: &str, state: &str) -> TaskResult {
    TaskResult {
        name: name.into(),
        state: state.into(),
        exit_code: 1,
        ..TaskResult::default()
    }
}

fn run_workspace_task(
    token: &CancellationToken,
    workspace: &Workspace,
    executable: &Path,
    task: &PlannedTask,
    options: &TaskOptions<'_>,
    args: &[String],
    emit: &impl Fn(TaskEvent),
) -> TaskResult {
    let start = Instant::now();
    let mut result = TaskResult {
        name: task.name.clone(),
        state: "running".into(),
        ..TaskResult::default()
    };
    let event = |state: &str, output| {
        emit(TaskEvent {
            task: task.name.clone(),
            state: state.into(),
            output,
        })
    };
    event("running", String::new());
    let outcome = (|| -> Result<()> {
        if !workspace.trusted() {
            bail!("任务启动前配置已变更，请重新检查并信任");
        }
        let definition = &task.definition;
        if definition.command.is_empty() {
            return Ok(());
        }
        let mut dir = workspace.root.clone();
        if !definition.dir.is_empty() {
            let real_root = canonical_path(&workspace.root)?;
            let real_dir = canonical_path(dir.join(&definition.dir))?;
            let relative = relative_within(&real_root, &real_dir)
                .context("task working directory escapes project")?;
            dir = workspace.root.join(relative);
        }
        let project = find_project_bounded(&dir, Some(&workspace.root))?;
        let lock = options
            .locked
            .then(|| task_lock(&dir, &workspace.root))
            .transpose()?;
        let cacheable = project.is_none_or(|p| p.mode != "docker");
        let key = if cacheable
            && !options.no_cache
            && args.is_empty()
            && !definition.inputs.is_empty()
            && !definition.outputs.is_empty()
        {
            let key = task_fingerprint(workspace, task, lock.as_ref(), &dir)?;
            if task_cache_hit(workspace, task, &key) {
                result.state = "cached".into();
                return Ok(());
            }
            Some(key)
        } else {
            None
        };
        let timeout = if definition.timeout_seconds == 0 {
            600
        } else {
            definition.timeout_seconds as u64
        };
        let mut cmd = Command::new(executable);
        cmd.arg("run");
        for (key, value) in &definition.env {
            cmd.arg("--env").arg(format!("{key}={value}"));
        }
        if options.locked {
            cmd.arg("--locked");
        }
        cmd.arg("--")
            .args(&definition.command)
            .args(args)
            .current_dir(dir)
            .envs(&definition.env)
            .env("VSM_PROJECT_BOUNDARY", &workspace.root);
        if !options.request_id.is_empty() {
            cmd.env("VSM_MCP_REQUEST_ID", &options.request_id);
        }
        let mut output = Vec::new();
        let status = capture(
            &mut cmd,
            Some(token),
            Some(Duration::from_secs(timeout)),
            true,
            |chunk| {
                result.truncated |= append_bounded(&mut output, chunk, 64 << 10);
                event("output", String::from_utf8_lossy(chunk).into_owned());
            },
        );
        result.output = String::from_utf8_lossy(&output).into_owned();
        success(status?)?;
        if let Some(key) = key {
            if let Err(err) = write_task_cache(workspace, task, &key) {
                result.error = format!("cache: {err}");
            }
        }
        Ok(())
    })();
    result.duration_ms = start.elapsed().as_millis();
    if let Err(err) = outcome {
        result.state = "failed".into();
        result.exit_code = err
            .downcast_ref::<ExitCodeError>()
            .map_or(1, ExitCodeError::exit_code)
            .max(1);
        result.error = err.to_string();
    } else if result.state != "cached" {
        result.state = "success".into();
    }
    vsm_logging::record(
        if result.exit_code == 0 {
            "info"
        } else {
            "error"
        },
        "tasks",
        &format!("task.{}", result.state),
        [
            ("task".into(), serde_json::json!(task.name)),
            ("exit_code".into(), serde_json::json!(result.exit_code)),
            ("duration_ms".into(), serde_json::json!(result.duration_ms)),
        ]
        .into(),
    );
    event(&result.state, String::new());
    result
}

fn hash_workspace_files(root: &Path, patterns: &[String]) -> Result<String> {
    let root = open_root(root)?;
    let mut names = Vec::new();
    for pattern in patterns {
        let found = workspace_glob(&root, pattern)?;
        if found.is_empty() {
            bail!("cache pattern matched no files: {pattern}");
        }
        names.extend(found);
        if names.len() > 10000 {
            bail!("cache file limit exceeded");
        }
    }
    names.sort();
    let mut total = 0;
    let mut digest = Sha256::new();
    for name in names {
        if !root.metadata(&name)?.is_file() {
            bail!("cache patterns must select regular files: {name}");
        }
        let mut file = root.open(&name)?;
        let mut hash = Sha256::new();
        use std::io::Read;
        total += io::copy(&mut (&mut file).take((512 << 20) + 1 - total), &mut hash)?;
        if total > 512 << 20 {
            bail!("cache input size limit exceeded");
        }
        digest.update((name.len() as u64).to_be_bytes());
        digest.update(name.as_bytes());
        digest.update(hash.finalize());
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn component_pattern(part: &str) -> Result<Regex> {
    let mut regex = String::from("(?s)\\A");
    let mut chars = part.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => regex.push_str(".*"),
            '?' => regex.push('.'),
            '[' => {
                regex.push('[');
                if chars.as_str().starts_with('^') {
                    regex.push('^');
                    chars.next();
                }
                let mut members = 0;
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == ']' {
                        closed = true;
                        break;
                    }
                    if matches!(c, '[' | '\\' | '^' | '&' | '~') {
                        regex.push('\\');
                    }
                    regex.push(c);
                    members += 1;
                }
                if members == 0 || !closed {
                    bail!("syntax error in pattern");
                }
                regex.push(']');
            }
            ch => regex.push_str(&regex::escape(&ch.to_string())),
        }
    }
    regex.push_str("\\z");
    Ok(Regex::new(&regex)?)
}

fn workspace_glob(root: &Dir, pattern: &str) -> Result<Vec<String>> {
    let recursive = pattern.contains("**");
    let parts = pattern
        .split('/')
        .map(|part| {
            if part == "**" {
                Ok(None)
            } else {
                component_pattern(part).map(Some)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let mut todo = vec![(String::new(), vec![0])];
    let mut matches = Vec::new();
    let mut visited = 1;
    while let Some((dir, positions)) = todo.pop() {
        let contents = root.read_dir(if dir.is_empty() { "." } else { &dir })?;
        for entry in contents {
            let entry = entry?;
            visited += 1;
            if recursive && visited > 30000 {
                bail!("recursive cache scan limit exceeded");
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let file = if dir.is_empty() {
                name.into()
            } else {
                format!("{dir}/{name}")
            };
            let mut next = vec![false; parts.len() + 1];
            for mut i in positions.iter().copied() {
                while i < parts.len() {
                    if let Some(pattern) = &parts[i] {
                        if pattern.is_match(name) {
                            next[i + 1] = true;
                        }
                        break;
                    }
                    next[i] = true;
                    i += 1;
                }
            }
            let mut matched = next[parts.len()];
            for (i, part) in parts.iter().enumerate().rev() {
                if part.is_some() {
                    break;
                }
                matched |= next[i];
            }
            let is_dir = entry.file_type()?.is_dir();
            if matched && (!recursive || !is_dir) {
                matches.push(file.clone());
            }
            if recursive && matches!(name, ".git" | ".vsm" | "node_modules" | ".venv") && is_dir {
                continue;
            }
            if next[..parts.len()].iter().any(|state| *state)
                && (is_dir || (!recursive && root.metadata(&file).is_ok_and(|m| m.is_dir())))
            {
                todo.push((
                    file,
                    next.into_iter()
                        .enumerate()
                        .filter_map(|(i, set)| set.then_some(i))
                        .collect(),
                ));
            }
        }
    }
    Ok(matches)
}

fn task_fingerprint(
    workspace: &Workspace,
    task: &PlannedTask,
    lock: Option<&ToolchainLock>,
    dir: &Path,
) -> Result<String> {
    let inputs = hash_workspace_files(&workspace.root, &task.definition.inputs)?;
    let vars = workspace.environment()?;
    let mut base: Vec<_> = env::vars_os()
        .map(|(key, value)| format!("{}={}", key.to_string_lossy(), value.to_string_lossy()))
        .collect();
    base.sort();
    let toolchain = task_toolchain(dir, &workspace.root, lock)?;
    let target = Target::current();
    let data = serde_json::to_vec(&(
        task,
        inputs,
        vars,
        base,
        toolchain,
        lock,
        target.os,
        target.arch,
        vsm_buildinfo::VERSION,
    ))?;
    let mut hash = Sha256::new_with_prefix(data);
    for name in [WORKSPACE_NAME, LOCK_NAME, ".tool-versions"] {
        if name == LOCK_NAME && lock.is_some() {
            continue;
        }
        match read_bounded(workspace.root.join(name), 4 << 20) {
            Ok(data) => hash.update(data),
            Err(err) if not_found(&err) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct ToolIdentity {
    tool: String,
    version: String,
    directory: PathBuf,
    definition: String,
    receipt: Option<Vec<u8>>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct ToolchainPlan {
    paths: Vec<String>,
    variables: BTreeMap<String, String>,
    versions: Vec<Resolution>,
    python_venv: String,
}

fn task_lock(dir: &Path, boundary: &Path) -> Result<ToolchainLock> {
    let root = workspace_root_bounded(dir, Some(boundary))?;
    let lock = load_lock_from_root(&root)?;
    lock.validate_requirements_bounded(dir, Some(boundary))?;
    let paths = paths_for_directory_bounded(Paths::default_paths()?, dir, Some(boundary))?;
    let target = Target::current();
    let target = format!("{}/{}", target.os, target.arch);
    for (tool, entry) in &lock.tools {
        let artifact = entry
            .platforms
            .get(&target)
            .with_context(|| format!("lock is missing platform {target}"))?;
        check_installed_artifact(paths.install_dir(tool, &entry.version), artifact)
            .with_context(|| tool.clone())?;
    }
    Ok(lock)
}

fn task_toolchain(
    dir: &Path,
    boundary: &Path,
    lock: Option<&ToolchainLock>,
) -> Result<(ToolchainPlan, Vec<ToolIdentity>)> {
    let paths = paths_for_directory_bounded(Paths::default_paths()?, dir, Some(boundary))?;
    let registry = Registry {
        paths: paths.clone(),
    };
    let mut resolver = Resolver {
        paths: paths.clone(),
        registry: registry.clone(),
        boundary: Some(boundary.into()),
        ..Resolver::default()
    };
    if let Some(lock) = lock {
        resolver.pinned = lock
            .tools
            .iter()
            .map(|(name, entry)| (name.clone(), entry.version.clone()))
            .collect();
    }
    let plan = Activator {
        paths: paths.clone(),
        resolver,
        registry,
        ..Activator::default()
    }
    .plan_project_environment(dir)?;
    let tools = plan
        .versions
        .iter()
        .map(|resolved| {
            let tool = &resolved.tool;
            let plugin = get(tool).with_context(|| format!("工具定义 {tool} 已变更，请重试"))?;
            let directory = canonical_path(paths.install_dir(tool, &resolved.version))?;
            let receipt = match read_bounded(directory.join(ARTIFACT_RECEIPT_NAME), 16 << 10) {
                Ok(receipt) => Some(receipt),
                Err(err) if not_found(&err) => None,
                Err(err) => return Err(err),
            };
            Ok(ToolIdentity {
                tool: tool.clone(),
                version: resolved.version.clone(),
                directory,
                definition: definition_id(plugin.as_ref()),
                receipt,
            })
        })
        .collect::<Result<_>>()?;
    Ok((
        ToolchainPlan {
            paths: plan.paths,
            variables: plan.variables,
            versions: plan.versions,
            python_venv: plan.python_venv,
        },
        tools,
    ))
}

fn task_cache_path(task: &PlannedTask) -> PathBuf {
    let name = Sha256::digest(task.name.as_bytes());
    Path::new(".vsm/task-cache").join(format!("{name:x}.json"))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskCache {
    key: String,
    outputs: String,
}

fn task_cache_hit(workspace: &Workspace, task: &PlannedTask, key: &str) -> bool {
    let receipt = (|| -> Result<TaskCache> {
        use std::io::Read;
        let root = open_root(&workspace.root)?;
        let file = root.open(task_cache_path(task))?;
        if !file.metadata()?.is_file() {
            bail!("invalid task cache");
        }
        let mut data = Vec::new();
        file.take(4097).read_to_end(&mut data)?;
        if data.len() > 4096 {
            bail!("invalid task cache");
        }
        decode_strict(&data)
    })();
    receipt.is_ok_and(|receipt| {
        receipt.key == key
            && hash_workspace_files(&workspace.root, &task.definition.outputs)
                .is_ok_and(|outputs| outputs == receipt.outputs)
    })
}

fn write_task_cache(workspace: &Workspace, task: &PlannedTask, key: &str) -> Result<()> {
    let outputs = hash_workspace_files(&workspace.root, &task.definition.outputs)?;
    let data = serde_json::to_vec(&TaskCache {
        key: key.into(),
        outputs,
    })?;
    let root = open_root(&workspace.root)?;
    write_root_atomic(&root, task_cache_path(task), &data, 0o600)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn workspace_cannot_use_external_environment_file_or_cache_directory() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        crate::adopt::link_dir(outside.path(), &root.path().join("linked")).unwrap();
        fs::write(outside.path().join(".env"), "TOKEN=fixture\n").unwrap();
        let file = root.path().join(WORKSPACE_NAME);
        let config = vsm_config::Workspace {
            schema: 1,
            env_files: vec!["linked/.env".into()],
            ..Default::default()
        };
        config.save(&file).unwrap();
        let w = Workspace {
            root: root.path().into(),
            file,
            config,
        };
        assert!(w.trust().is_err());
        fs::create_dir(root.path().join(".vsm")).unwrap();
        crate::adopt::link_dir(outside.path(), &root.path().join(".vsm/task-cache")).unwrap();
        fs::write(root.path().join("out.txt"), "output").unwrap();
        let task = PlannedTask {
            name: "build".into(),
            definition: Task {
                outputs: vec!["out.txt".into()],
                ..Task::default()
            },
        };
        assert!(write_task_cache(&w, &task, "key").is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
    }

    #[test]
    fn recursive_task_inputs_match_root_and_nested_files() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        for file in ["main.go", "src/child.go"] {
            fs::write(root.path().join(file), "package test").unwrap();
        }
        let pattern = ["**/*.go".into()];
        let digest = hash_workspace_files(root.path(), &pattern).unwrap();
        fs::write(root.path().join("src/child.go"), "package changed").unwrap();
        let changed = hash_workspace_files(root.path(), &pattern).unwrap();
        assert_ne!(digest, changed);
        fs::write(root.path().join("main.go"), "package changed").unwrap();
        assert_ne!(
            changed,
            hash_workspace_files(root.path(), &pattern).unwrap()
        );
    }

    #[test]
    fn task_file_digest_unambiguously_frames_binary_inputs() {
        let root = tempfile::tempdir().unwrap();
        let write = |a: &[u8], b: &[u8]| {
            fs::write(root.path().join("a.bin"), a).unwrap();
            fs::write(root.path().join("b.bin"), b).unwrap();
        };
        let pattern = ["*.bin".into()];
        write(b"X", b"Y\0b.bin\0Z");
        let before = hash_workspace_files(root.path(), &pattern).unwrap();
        write(b"X\0b.bin\0Y", b"Z");
        assert_ne!(before, hash_workspace_files(root.path(), &pattern).unwrap());
    }
}
