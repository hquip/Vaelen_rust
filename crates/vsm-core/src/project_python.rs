//! Port of `internal/core/project_python.go` (piece 8).

use anyhow::{bail, Context, Result};
use std::{path::Path, process::Command, time::Duration};
use vsm_mcpserver::server::CancellationToken;
use vsm_plugin::registry::{detect_commands, get};

use crate::{
    install_root::find_executable,
    project::find_project_bounded,
    project_command::{append_bounded, capture},
    safety::{open_root, validate_install},
    Activator,
};

impl Activator {
    pub fn prepare_project(&self, dir: impl AsRef<Path>) -> Result<()> {
        self.prepare_project_context(dir, None)
    }

    pub fn prepare_project_context(
        &self,
        dir: impl AsRef<Path>,
        token: Option<&CancellationToken>,
    ) -> Result<()> {
        let dir = dir.as_ref();
        let boundary = self.resolver.boundary();
        let Some(project) =
            find_project_bounded(dir, boundary.as_deref())?.filter(|p| p.mode == "local")
        else {
            return Ok(());
        };
        project.prepare_variables()?;
        let resolver = self.resolver.snapshot(dir);
        let Some((spec, _)) = resolver.project_requirement("python", dir)? else {
            return Ok(());
        };
        let spec = resolver
            .pinned
            .get("python")
            .filter(|pin| !pin.is_empty())
            .unwrap_or(&spec);
        let resolution = resolver.match_version("python", spec, "项目环境");
        if !resolution.error.is_empty() {
            bail!("{}", resolution.error);
        }
        if resolution.version.is_empty() {
            bail!("项目 Python 尚未安装，请先执行 vsm run --install-missing -- python --version");
        }
        let version = resolution.version;
        validate_install("python", &version)?;
        if project.check_python_venv(&version)? {
            return Ok(());
        }
        let venv = project.python_venv(&version);
        let root = open_root(&project.root)?;
        let relative = venv.strip_prefix(Path::new(&project.root))?;
        root.create_dir_all(relative.parent().context("venv has no parent")?)?;
        root.create_dir(relative)?;
        let prepared = (|| -> Result<()> {
            let python = get("python").context("项目 Python 安装缺少主命令")?;
            let install = self.paths.install_dir("python", &version);
            let bins = python.bin_paths(&install.to_string_lossy());
            let exe = detect_commands()
                .get("python")
                .into_iter()
                .flatten()
                .find_map(|name| find_executable(&bins, name))
                .context("项目 Python 安装缺少主命令")?;
            let mut cmd = Command::new(exe);
            cmd.args(["-m", "venv"]).arg(&venv);
            for (key, _) in std::env::vars_os() {
                if ["PYTHONHOME", "VIRTUAL_ENV"]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
                {
                    cmd.env_remove(key);
                }
            }
            let mut output = Vec::new();
            let status = capture(
                &mut cmd,
                token,
                Some(Duration::from_secs(120)),
                true,
                |chunk| {
                    append_bounded(&mut output, chunk, 2000);
                },
            )
            .context("创建项目 Python venv 失败")?;
            if !status.success() {
                bail!(
                    "创建项目 Python venv 失败: {status}: {}",
                    String::from_utf8_lossy(&output)
                );
            }
            let bin = project
                .python_venv_bin(&version)
                .to_string_lossy()
                .into_owned();
            if !venv.join("pyvenv.cfg").is_file() || find_executable(&[bin], "python").is_none() {
                bail!(
                    "创建项目 Python venv 失败，缺少配置或可执行文件：{}",
                    venv.display()
                );
            }
            root.write(relative.join(".vsm-python-version"), format!("{version}\n"))?;
            Ok(())
        })();
        if prepared.is_err() {
            let _ = root.remove_dir_all(relative);
        }
        prepared
    }
}
