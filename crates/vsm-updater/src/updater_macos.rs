use super::{command_output, verify_cli_version, Asset, Client, Context, Info, Result};
use crate::{lock::acquire_update_lock, progress::Operation};
use anyhow::{ensure, Context as _, Result as Fallible};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions, OpenOptionsExt},
};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path},
};
use tempfile::Builder;
use zip::ZipArchive;

pub(super) fn mac_bundle(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then_some(bundle)
}

impl Client {
    pub(super) fn apply_bundle(
        &self,
        ctx: &Context,
        op: &mut Operation,
        info: &Info,
        asset: &Asset,
        bundle: &Path,
    ) -> Fallible<Result> {
        let parent = bundle.parent().context("应用没有父目录")?;
        let stage = Builder::new()
            .prefix(".vsm-update-")
            .tempdir_in(parent)
            .context("应用目录不可写，请将应用移至可写目录")?;
        let _lock = acquire_update_lock(parent).context("已有应用更新任务或目录不可写")?;
        let archive = stage.path().join("update.zip");
        self.download_resolved(ctx, op, info, asset, &archive)?;
        op.completed = op.total;
        self.stage(op, "extracting");
        let extracted = stage.path().join("extracted");
        extract_zip(ctx, &archive, &extracted)?;
        let app = extracted.join("VSM.app");
        ensure!(fs::symlink_metadata(&app)?.is_dir(), "更新包缺少 VSM.app");
        let bundled_cli = app.join("Contents/MacOS/vsm");
        ensure!(
            bundled_cli.canonicalize()?.starts_with(app.canonicalize()?),
            "macOS 内置 CLI 版本校验失败"
        );
        self.stage(op, "validating");
        let (status, out) = command_output(
            ctx,
            Path::new("/usr/bin/codesign"),
            &[
                "--verify".as_ref(),
                "--deep".as_ref(),
                "--strict".as_ref(),
                app.as_os_str(),
            ],
            ctx.remaining()?,
            true,
        )
        .context("macOS 应用签名验证失败")?;
        ensure!(
            status.success(),
            "macOS 应用签名验证失败: {status} {:.2000}",
            out
        );
        verify_cli_version(ctx, &bundled_cli, &info.latest)
            .context("macOS 内置 CLI 版本校验失败")?;
        let mut name = bundle
            .file_name()
            .context("应用目录没有名称")?
            .to_os_string();
        name.push(".old-");
        name.push(stage.path().file_name().context("暂存目录没有名称")?);
        let backup = parent.join(name);
        ensure!(!backup.exists(), "旧应用备份已存在: {}", backup.display());
        ctx.remaining()?;
        self.stage(op, "replacing");
        ctx.remaining()?;
        fs::rename(bundle, &backup).context("备份应用失败")?;
        if let Err(err) = fs::rename(&app, bundle) {
            if let Err(restore) = fs::rename(&backup, bundle) {
                anyhow::bail!(
                    "替换失败 {err}，恢复失败 {restore}；旧应用位于 {}",
                    backup.display()
                );
            }
            return Err(err.into());
        }
        Ok(Result {
            version: info.latest.clone(),
            updated: vec![bundle.to_owned()],
            backups: vec![backup],
            restart_required: true,
        })
    }
}

fn extract_zip(ctx: &Context, archive: &Path, dest: &Path) -> Fallible<()> {
    const MAX_FILE: u64 = 256 << 20;
    const MAX_TOTAL: u64 = 512 << 20;
    fs::create_dir(dest)?;
    let root = Dir::open_ambient_dir(dest, ambient_authority())?;
    let mut zip = ZipArchive::new(File::open(archive)?)?;
    ensure!(zip.len() <= 2000, "archive has too many files");
    let mut total = 0;
    for i in 0..zip.len() {
        ctx.remaining()?;
        let mut entry = zip.by_index(i)?;
        let name = entry.enclosed_name().context("压缩包路径无效")?;
        ensure!(
            !entry.name().contains(['\\', ':'])
                && name.components().all(|c| matches!(c, Component::Normal(_))),
            "压缩包路径无效"
        );
        let size = entry.size();
        ensure!(
            size <= MAX_FILE,
            "archive file too large: {}",
            name.display()
        );
        total += size;
        ensure!(total <= MAX_TOTAL, "archive exceeds size limit");
        if entry.is_dir() {
            root.create_dir_all(&name)?;
            continue;
        }
        let parent = name.parent().context("压缩包路径无效")?;
        root.create_dir_all(parent)?;
        if entry.is_symlink() {
            ensure!(size <= 4096, "symlink target too long");
            let mut target = String::new();
            let count = entry.take(size + 1).read_to_string(&mut target)?;
            ensure!(
                count as u64 == size && !target.contains(['\\', ':', '\0']),
                "压缩包内存在越界符号链接"
            );
            let mut depth = parent.components().count();
            for part in Path::new(&target).components() {
                match part {
                    Component::Normal(_) => depth += 1,
                    Component::CurDir => {}
                    Component::ParentDir if depth > 0 => depth -= 1,
                    _ => anyhow::bail!("压缩包内存在越界符号链接"),
                }
            }
            root.symlink(target, name)?;
        } else {
            let mode = entry.unix_mode().unwrap_or(0o644);
            ensure!(
                matches!(mode & 0o170000, 0 | 0o100000),
                "unsupported zip entry"
            );
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true).mode(mode & 0o755);
            let mut file = root.open_with(&name, &opts)?;
            let count = io::copy(&mut entry.take(size + 1), &mut file)?;
            ensure!(
                count == size,
                "archive size mismatch for {}",
                name.display()
            );
        }
    }
    Ok(())
}
