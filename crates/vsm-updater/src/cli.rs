//! Port of `internal/updater/cli.go` (piece 10).

use crate::{
    lock::acquire_update_lock,
    progress::Operation,
    updater::{cli_asset, replace_files, validate_binary, Component, Replacement},
    Client, Context,
};
use anyhow::{ensure, Context as _, Result};
use std::{
    fs::DirBuilder,
    path::{Path, PathBuf},
};
use tempfile::Builder;

impl Client {
    /// Install the CLI that matches the GUI's exact release without touching vsm on PATH.
    pub fn install_cli(&self, ctx: &Context, version: &str, directory: &Path) -> Result<PathBuf> {
        ensure!(!version.is_empty(), "更新版本必须为稳定版本号，例如 v1.0.5");
        let info = self.check(ctx, version, version)?;
        let mut directory_builder = DirBuilder::new();
        directory_builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory_builder.mode(0o700);
        }
        directory_builder.create(directory)?;
        let _lock = acquire_update_lock(directory).context("配套 CLI 正在准备或目录不可写")?;
        let stage = Builder::new().prefix(".cli-").tempdir_in(directory)?;
        let name = cli_asset();
        let staged = stage.path().join(&name);
        let asset = self.resolve_asset(ctx, &info, &name)?;
        let mut op = Operation {
            asset: name.clone(),
            size: asset.size,
            file_index: 1,
            file_count: 1,
            total: asset.size,
            ..Operation::default()
        };
        self.download_resolved(ctx, &mut op, &info, &asset, &staged)?;
        validate_binary(ctx, &staged, Component::Cli, &info.latest)?;
        ctx.remaining()?;
        let target = directory.join(name);
        replace_files(
            &info.latest,
            stage.path(),
            &[Replacement {
                target: target.clone(),
                staged,
            }],
        )?;
        Ok(target)
    }
}
