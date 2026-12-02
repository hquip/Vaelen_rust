//! Port of `internal/cli/lock.go` (piece 11).

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use vsm_core::lockfile::{check_installed_artifact, create_lock, load_lock, parse_target};
use vsm_plugin::{registry::get, Target};

use crate::{app::App, extra::print_json};

impl App {
    pub(crate) fn lock(&self, args: &[String]) -> Result<()> {
        let (mut update, mut check, mut as_json) = (false, false, false);
        let mut targets = Vec::new();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--update" => update = true,
                "--check" => check = true,
                "--json" => as_json = true,
                "--platform" => {
                    for raw in args
                        .next()
                        .context("--platform requires os/arch")?
                        .split(',')
                    {
                        targets.push(parse_target(raw)?);
                    }
                }
                _ => bail!("用法: vsm lock [--platform os/arch,...] [--update|--check] [--json]"),
            }
        }
        if check && update {
            bail!("--check cannot be combined with --update");
        }
        if check {
            let lock = load_lock(&self.cwd)?;
            lock.validate_requirements(&self.cwd)?;
            if as_json {
                return print_json(&lock);
            }
            println!("vsm.lock 与项目要求一致");
        } else {
            if self.paths.project_mode == "docker" {
                bail!("Docker 项目由镜像提供工具；工具包锁定请使用 local/versions 项目");
            }
            let lock = create_lock(
                &self.cwd,
                &targets,
                update,
                Some(&|msg| eprintln!("[vsm] {msg}")),
            )?;
            if as_json {
                return print_json(&lock);
            }
            println!("已锁定 {} 个工具到 vsm.lock", lock.tools.len());
        }
        Ok(())
    }

    pub(crate) fn use_lock(&mut self, install: bool) -> Result<()> {
        if self.paths.project_mode == "docker" {
            bail!("--locked 工具包安装适用于 local/versions；Docker 请固定镜像摘要");
        }
        let lock = load_lock(&self.cwd)?;
        lock.validate_requirements(&self.cwd)?;
        let target = Target::current();
        let key = format!("{}/{}", target.os, target.arch);
        let mut pins = BTreeMap::new();
        for (name, entry) in lock.tools {
            let artifact = entry.platforms.get(&key).with_context(|| {
                format!("vsm.lock 缺少 {name}/{key}；运行 vsm lock --platform {key}")
            })?;
            if install {
                let plugin =
                    get(&name).with_context(|| format!("工具定义 {name} 已变更，请重试"))?;
                let mut installer = self.inst.clone();
                installer.pinned = Some(artifact.clone());
                installer.require_checksum = true;
                installer.install(
                    &*plugin,
                    &entry.version,
                    "",
                    Some(&|msg| eprintln!("[vsm] {msg}")),
                )?;
            } else if let Err(err) =
                check_installed_artifact(self.paths.install_dir(&name, &entry.version), artifact)
            {
                bail!("{name}: {err:#}；使用 vsm install --locked");
            }
            pins.insert(name, entry.version);
        }
        self.res.pinned = pins;
        self.act.resolver = self.res.clone();
        if install {
            self.act.generate_shims()?;
        }
        Ok(())
    }
}
