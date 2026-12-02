//! Port of `internal/cli/project_run.go` (piece 11).

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use vsm_config::workspace::valid_user_env;
use vsm_core::{
    environment::project_requirement, lockfile::resolve_tool_version, project::find_project,
    resolver::best_match,
};
use vsm_plugin::registry::{get, names};

use crate::app::App;

impl App {
    pub(crate) fn run_project(&mut self, args: &[String]) -> Result<()> {
        const USAGE: &str = "用法: vsm run [--install-missing] -- <command> [args...]";
        let (mut install, mut locked) = (false, false);
        let mut extra = BTreeMap::new();
        let mut args = args.iter();
        loop {
            match args.next().map(String::as_str).context(USAGE)? {
                "--" => break,
                "--locked" => locked = true,
                "--install-missing" => install = true,
                "--require-checksum" => (),
                "--env" => {
                    let assignment = args.next().context("--env requires KEY=VALUE")?;
                    let (key, value) = assignment
                        .split_once('=')
                        .filter(|(key, value)| valid_user_env(key, value))
                        .context("unsafe --env assignment")?;
                    extra.insert(key.to_owned(), value.to_owned());
                }
                _ => bail!("{USAGE}"),
            }
        }
        let command = args.next().context(USAGE)?;
        if locked {
            self.use_lock(install)?;
        } else if install
            && !find_project(&self.cwd)?.is_some_and(|project| project.mode == "docker")
        {
            let mut installer = self.inst.clone();
            installer.require_checksum = true;
            let external_python = self.act.project_python_venv(&self.cwd)?.is_some();
            for tool in names() {
                if tool == "python" && external_python {
                    continue;
                }
                let spec = if let Some((spec, _)) = project_requirement(&tool, &self.cwd)? {
                    spec
                } else {
                    let resolution = self.res.resolve(&tool, &self.cwd);
                    if !resolution.error.is_empty() {
                        bail!("{}", resolution.error);
                    }
                    resolution.spec
                };
                if spec.is_empty() || !best_match(&spec, &self.reg.installed(&tool)?).is_empty() {
                    continue;
                }
                let plugin =
                    get(&tool).with_context(|| format!("工具定义 {tool} 已变更，请重试"))?;
                let version = resolve_tool_version(&*plugin, &spec)?;
                installer.install(
                    &*plugin,
                    &version,
                    "",
                    Some(&|msg| eprintln!("[vsm] {msg}")),
                )?;
            }
            self.act.generate_shims()?;
        }
        self.act
            .run_project_environment(&self.cwd, command, args.as_slice(), &extra)
    }
}
