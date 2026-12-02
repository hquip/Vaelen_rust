//! Port of `internal/core/installer.go` (piece 5). `Installer` is a cross-crate contract.

use anyhow::{anyhow, bail, Result};
use cap_std::fs::Dir;
use std::collections::HashSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;
use vsm_logging::Fields;
use vsm_plugin::checksum::checksum_for;
use vsm_plugin::java_mirror::download_urls;
use vsm_plugin::registry::detect_commands;
use vsm_plugin::support::support;
use vsm_plugin::{Artifact, Plugin, Target};

use crate::archive::{archive_symlink, extract, write_archive_file};
use crate::download::{download_candidates, DownloadIntegrity};
use crate::install_location::remove_empty_install_parents;
use crate::install_root::find_executable;
use crate::lockfile::{check_installed_artifact, valid_artifact, write_artifact_receipt};
use crate::paths::Paths;
use crate::receipt::{
    create_receipt, owned_receipt, receipt_name, remove_owned_target, InstallReceipt,
};
use crate::safety::{
    canonical_path, not_found, open_root, path_within, relative_within, validate_install,
};

/// Progress callback for downloads and installs.
pub type ProgressFn<'a> = &'a (dyn Fn(&str) + Send + Sync);

#[derive(Debug, Error)]
#[error("Docker 项目的工具由镜像提供；请配置匹配镜像后用 vsm run 执行")]
pub struct DockerHostInstallError;

#[derive(Debug, Clone, Default)]
pub struct Installer {
    pub paths: Paths,
    pub require_checksum: bool,
    pub pinned: Option<Artifact>,
}

fn emit(progress: Option<ProgressFn<'_>>, msg: &str) {
    if let Some(f) = progress {
        f(msg);
    }
}

impl Installer {
    /// 下载并安装 `p` 的 `version`。`custom_dir` 为空时装到默认 installs 目录；
    /// 非空时装到 `custom_dir/<tool>/<version>` 并在 installs 下建链接指过去。
    pub fn install(
        &self,
        p: &dyn Plugin,
        version: &str,
        custom_dir: &str,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<()> {
        let target_plat = Target::current();
        let sup = support(p.name(), &target_plat);
        if sup.mode == "unavailable" {
            bail!("{}", sup.notes);
        }
        let mut fields = Fields::new();
        fields.insert("tool".into(), serde_json::Value::String(p.name().into()));
        fields.insert("version".into(), serde_json::Value::String(version.into()));
        fields.insert(
            "mode".into(),
            serde_json::Value::String(self.paths.project_mode.clone()),
        );
        let finish = vsm_logging::start("core", "install", fields);
        let res = self.install_inner(p, version, custom_dir, &target_plat, progress);
        finish(res.as_ref().err());
        res
    }

    fn install_inner(
        &self,
        p: &dyn Plugin,
        version: &str,
        custom_dir: &str,
        target_plat: &Target,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<()> {
        if self.paths.project_mode == "docker" {
            return Err(DockerHostInstallError.into());
        }
        validate_install(p.name(), version)?;
        let custom_dir = self.paths.normalize_install_base(p.name(), custom_dir)?;
        if self.paths.project_mode == "local" {
            if let Some(ref custom) = custom_dir {
                let project = canonical_path(&self.paths.project_root)?;
                if !path_within(&project, custom) {
                    bail!("项目隔离模式不允许安装到项目目录外");
                }
            }
        }
        self.paths.ensure_dirs()?;
        let guard = self.paths.open_installs(p.name(), true)?;
        drop(guard);

        let dest = self.paths.install_dir(p.name(), version);
        let target = match custom_dir {
            Some(ref c) => c.join(p.name()).join(version),
            None => dest.clone(),
        };
        let mut loc_fields = Fields::new();
        loc_fields.insert("tool".into(), serde_json::Value::String(p.name().into()));
        loc_fields.insert("version".into(), serde_json::Value::String(version.into()));
        loc_fields.insert(
            "registry".into(),
            serde_json::Value::String(dest.to_string_lossy().into_owned()),
        );
        loc_fields.insert(
            "target".into(),
            serde_json::Value::String(target.to_string_lossy().into_owned()),
        );
        vsm_logging::record("info", "core", "install.location", loc_fields);
        emit(progress, &format!("安装位置: {}", target.display()));

        if check_existing(&dest)? {
            if let Some(ref pinned) = self.pinned {
                check_installed_artifact(&dest, pinned)?;
            }
            let commands = detect_commands();
            let bin_paths = p.bin_paths(&dest.to_string_lossy());
            let usable = commands
                .get(p.name())
                .map(|names| {
                    names
                        .iter()
                        .any(|name| find_executable(&bin_paths, name).is_some())
                })
                .unwrap_or(false);
            if !usable {
                bail!(
                    "{} {version} 安装不完整，缺少主命令；请先卸载该损坏版本后重新安装",
                    p.name()
                );
            }
            emit(progress, &format!("{} {version} 已安装，跳过", p.name()));
            return Ok(());
        }
        self.paths.ensure_dirs()?;

        let (source, sum, sum512, size, format) = if let Some(ref pinned) = self.pinned {
            valid_artifact(pinned)?;
            (
                pinned.url.clone(),
                pinned.sha256.clone(),
                pinned.sha512.clone(),
                pinned.size,
                pinned.format.clone(),
            )
        } else if let Some(provider) = p.as_artifact_provider() {
            let artifact = provider
                .artifact(version, target_plat)
                .map_err(|e| anyhow!("获取官方安装包元数据失败: {e}"))?;
            (
                artifact.url,
                artifact.sha256,
                artifact.sha512,
                artifact.size,
                artifact.format,
            )
        } else {
            let src = p.download_url(version, target_plat)?;
            let sum = checksum_for(p, version, target_plat, &src)
                .map_err(|e| anyhow!("获取官方完整性元数据失败（安装已停止）: {e}"))?;
            (src, sum, String::new(), 0, String::new())
        };

        if sum.is_empty()
            && sum512.is_empty()
            && (self.require_checksum || env::var("VSM_REQUIRE_CHECKSUM").as_deref() == Ok("1"))
        {
            bail!(
                "publisher checksum unavailable (SHA256/SHA512); --require-checksum refuses installation"
            );
        }
        if !sum.is_empty() {
            let decoded = hex::decode(&sum);
            if decoded.map_or(true, |d| d.len() != 32) {
                bail!("invalid publisher SHA256 metadata");
            }
        }
        if !sum512.is_empty() {
            let decoded = hex::decode(&sum512);
            if decoded.map_or(true, |d| d.len() != 64) {
                bail!("invalid publisher SHA512 metadata");
            }
        }
        if sum.is_empty() && sum512.is_empty() {
            emit(
                progress,
                "警告：发布方未提供 SHA256；仅检查传输长度、归档格式与解压边界。可用 --require-checksum 拒绝此类安装。",
            );
        }

        let dl_path = download_candidates(
            &download_urls(&source),
            &self.paths.downloads(),
            &format!("{}-{version}", p.name()),
            progress,
            &DownloadIntegrity {
                sha256: sum.clone(),
                sha512: sum512.clone(),
                size,
                format: format.clone(),
            },
        )?;

        let tmp = tempfile::Builder::new()
            .prefix("extract-")
            .tempdir_in(&self.paths.root)?;
        let tmp_path = tmp.path().to_path_buf();

        emit(progress, "解压中 ...");
        if format == "binary" {
            let commands = detect_commands();
            let mut command = commands
                .get(p.name())
                .and_then(|v| v.first())
                .cloned()
                .ok_or_else(|| anyhow!("no command registered for {}", p.name()))?;
            if cfg!(windows)
                && !Path::new(&command)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                command.push_str(".exe");
            }
            let bin_paths = p.bin_paths(&tmp_path.to_string_lossy());
            let bin_dir = bin_paths
                .first()
                .map(PathBuf::from)
                .ok_or_else(|| anyhow!("plugin {} returned no bin paths", p.name()))?;
            if !path_within(&tmp_path, &bin_dir) {
                bail!("binary destination escapes installation");
            }
            fs::create_dir_all(&bin_dir)?;
            let mut src_file = File::open(&dl_path)?;
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o755);
            }
            let mut out = opts.open(bin_dir.join(&command))?;
            io::copy(&mut src_file, &mut out)?;
            drop(out);
        } else {
            extract(&dl_path, &tmp_path)?;
        }

        // 官方包通常带一层顶层目录（如 go/ 或 node-vX-os-arch/），剥掉它。
        let root = if let Some(preparer) = p.as_install_preparer() {
            let prepared = PathBuf::from(
                preparer
                    .prepare_install(&tmp_path.to_string_lossy(), version, target_plat)
                    .map_err(|e| anyhow!("准备安装目录失败: {e}"))?,
            );
            if !prepared.is_absolute() || !path_within(&tmp_path, &prepared) {
                bail!("prepared installation escapes extraction directory");
            }
            let physical_root = canonical_path(&prepared);
            let physical_tmp = canonical_path(&tmp_path);
            match (physical_root, physical_tmp) {
                (Ok(pr), Ok(pt)) if path_within(&pt, &pr) => {}
                _ => bail!("prepared installation resolves outside extraction directory"),
            }
            let info = fs::symlink_metadata(&prepared)?;
            if !info.is_dir() || info.file_type().is_symlink() {
                bail!("prepared installation is not a real directory");
            }
            prepared
        } else if format != "binary" {
            strip_single_dir(&tmp_path)
        } else {
            tmp_path.clone()
        };

        let commands = detect_commands();
        let bin_paths = p.bin_paths(&root.to_string_lossy());
        let valid_binary = commands
            .get(p.name())
            .map(|names| {
                names
                    .iter()
                    .any(|name| find_executable(&bin_paths, name).is_some())
            })
            .unwrap_or(false);
        if !valid_binary {
            bail!(
                "archive does not contain the expected {} executable",
                p.name()
            );
        }

        write_artifact_receipt(
            &root,
            &Artifact {
                version: String::new(),
                url: source,
                sha256: sum,
                sha512: sum512,
                size,
                format,
            },
        )?;
        place_install(&root, &dest, custom_dir.as_deref(), p.name(), version)?;
        if let Some(ref c) = custom_dir {
            emit(
                progress,
                &format!(
                    "已装到自定义目录并链接: {}",
                    c.join(p.name()).join(version).display()
                ),
            );
        }
        emit(progress, &format!("已安装 {} {version}", p.name()));
        Ok(())
    }

    /// 删除某版本的安装目录。对“纳管的外部版本”（链接）只删除链接本身，
    /// 绝不递归删除系统里的真实目录。
    pub fn uninstall(&self, tool: &str, version: &str) -> Result<()> {
        let mut fields = Fields::new();
        fields.insert("tool".into(), serde_json::Value::String(tool.into()));
        fields.insert("version".into(), serde_json::Value::String(version.into()));
        fields.insert(
            "mode".into(),
            serde_json::Value::String(self.paths.project_mode.clone()),
        );
        let finish = vsm_logging::start("core", "uninstall", fields);
        let res = self.uninstall_inner(tool, version);
        finish(res.as_ref().err());
        res
    }

    fn uninstall_inner(&self, tool: &str, version: &str) -> Result<()> {
        validate_install(tool, version)?;
        let guard = self.paths.open_installs(tool, false)?;
        let dest = self.paths.install_dir(tool, version);
        let tool_dir = self.paths.tool_installs(tool);
        let names = read_dir_names(&tool_dir)?;
        if install_storage_containers(&self.paths, tool, &names).contains(version) {
            bail!(
                "{} 是安装存储目录，不是 {tool} 版本；请卸载具体版本，保留其中其它安装",
                dest.display()
            );
        }
        if is_link(&dest) {
            let target = read_link_target(&dest);
            let receipt = match owned_receipt(&dest, &target, tool, version) {
                Ok(r) => r,
                Err(err) if not_found(&err) => None,
                Err(err) => bail!("refusing unsafe uninstall: {err}"),
            };
            // 删链接本身；删不掉就到此为止，不能在链接还在的情况下去删真实目录
            remove_link_in_dir(&guard, version)
                .map_err(|e| anyhow!("删除链接 {} 失败: {e}", dest.display()))?;
            if let Some(r) = receipt {
                remove_owned_target(&r)?;
                guard.remove_file(receipt_name(version))?;
                remove_empty_install_parents(&r.target, &tool_dir);
            }
            return Ok(());
        }
        if !dir_exists(&dest) {
            bail!("{tool} {version} 未安装");
        }
        guard.remove_dir_all(version)?;
        Ok(())
    }
}

fn remove_link_in_dir(guard: &Dir, name: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        guard.remove_dir(name).or_else(|_| guard.remove_file(name))
    }
    #[cfg(not(windows))]
    {
        guard.remove_file(name)
    }
}

fn read_dir_names(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    match fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if let Some(name) = entry.file_name().to_str() {
                    names.push(name.to_owned());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(names)
}

fn install_storage_containers(paths: &Paths, tool: &str, names: &[String]) -> HashSet<String> {
    let tool_dir = paths.tool_installs(tool);
    let mut containers = HashSet::new();
    for name in names {
        let Some(version) = name
            .strip_prefix('.')
            .and_then(|s| s.strip_suffix(".vsm.json"))
        else {
            continue;
        };
        if validate_install(tool, version).is_err() {
            continue;
        }
        let Ok(data) = fs::read(tool_dir.join(name)) else {
            continue;
        };
        let Ok(receipt) = serde_json::from_slice::<InstallReceipt>(&data) else {
            continue;
        };
        if receipt.tool != tool || receipt.version != version {
            continue;
        }
        if let Some(rel) = relative_within(&tool_dir, &receipt.target) {
            if let Some(Component::Normal(first)) = rel.components().next() {
                if let Some(first_str) = first.to_str() {
                    if first_str != version {
                        containers.insert(first_str.to_owned());
                    }
                }
            }
        }
    }
    containers
}

/// 判断 `dest` 处是否已有可用的安装。
/// 悬空链接会被清理并视为未安装。
pub(crate) fn check_existing(dest: &Path) -> Result<bool> {
    match fs::symlink_metadata(dest) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    match fs::metadata(dest) {
        Ok(meta) if meta.is_dir() => return Ok(true),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if is_link(dest) {
        remove_link(dest).map_err(|e| anyhow!("清理失效链接 {} 失败: {e}", dest.display()))?;
        return Ok(false);
    }
    bail!("{} 已存在但不是目录，请手动处理", dest.display());
}

/// 把解压好的 `root` 放到最终位置：默认装到 `dest`；
/// 指定 `custom_dir` 时装到 `custom_dir/<tool>/<version>`，再在 `dest` 建链接指过去。
pub(crate) fn place_install(
    root: &Path,
    dest: &Path,
    custom_dir: Option<&Path>,
    tool: &str,
    version: &str,
) -> Result<()> {
    validate_install(tool, version)?;
    let installs_root = dest
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new(""));
    let helper_paths = Paths {
        installs_root: Some(installs_root.to_path_buf()),
        ..Default::default()
    };
    let custom_str = custom_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let custom_dir = helper_paths.normalize_install_base(tool, &custom_str)?;
    let Some(custom_dir) = custom_dir else {
        return move_into(root, dest);
    };
    let real_dir = custom_dir.join(tool).join(version);
    if path_within(&real_dir, dest)
        || path_within(dest, &real_dir)
        || path_within(root, &real_dir)
        || path_within(&real_dir, root)
    {
        bail!("installation directories must not overlap");
    }
    let guard = Paths {
        installs_root: Some(custom_dir.clone()),
        ..Default::default()
    }
    .open_installs(tool, true)?;
    drop(guard);
    if path_exists(&real_dir) {
        bail!(
            "{} already exists; refusing to replace existing data",
            real_dir.display()
        );
    }
    // 标记在搬运之前写进 root，随安装文件一起就位：不会出现「文件在、标记缺」。
    let receipt = create_receipt(root, dest, &real_dir, tool, version)?;
    let receipt_path = dest
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(receipt_name(version));
    let mut committed = false;
    let res = (|| -> Result<()> {
        move_into(root, &real_dir)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Err(err) = link_dir(&real_dir, dest) {
            if let Err(cleanup_err) = remove_owned_target(&receipt) {
                bail!("link failed: {err}; rollback failed: {cleanup_err}");
            }
            return Err(err);
        }
        committed = true;
        Ok(())
    })();
    if !committed {
        let _ = fs::remove_file(receipt_path);
    }
    res
}

/// 把 `src` 目录移动到 `dst`。同卷时 rename 是原子的；跨卷时先完整复制到暂存目录，
/// 成功后再 rename 就位。
pub(crate) fn move_into(src: &Path, dst: &Path) -> Result<()> {
    move_into_with(
        src,
        dst,
        &mut |a, b| fs::rename(a, b).map_err(Into::into),
        &mut copy_dir,
    )
}

fn move_into_with(
    src: &Path,
    dst: &Path,
    rename_fn: &mut dyn FnMut(&Path, &Path) -> Result<()>,
    copy_fn: &mut dyn FnMut(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| anyhow!("destination has no parent: {}", dst.display()))?;
    fs::create_dir_all(parent)?;
    let first_err = match rename_fn(src, dst) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    let base = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("install");
    let partial = tempfile::Builder::new()
        .prefix(&format!(".{base}.partial-"))
        .tempdir_in(parent)?;
    let partial_path = partial.path().to_path_buf();
    if let Err(cerr) = copy_fn(src, &partial_path) {
        drop(partial);
        bail!("移动安装文件失败: {first_err} / {cerr}");
    }
    if let Err(rerr) = rename_fn(&partial_path, dst) {
        drop(partial);
        bail!("移动安装文件失败: {rerr}");
    }
    // Keep the renamed destination directory (disarm TempDir auto-removal).
    let _ = partial.keep();
    Ok(())
}

/// 若 `dir` 下只有一个子目录，返回该子目录路径；否则返回 `dir`。
pub(crate) fn strip_single_dir(dir: &Path) -> PathBuf {
    let Ok(entries) = fs::read_dir(dir) else {
        return dir.to_path_buf();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        items.push(entry);
        if items.len() > 1 {
            return dir.to_path_buf();
        }
    }
    if items.len() == 1 {
        if let Ok(ft) = items[0].file_type() {
            if ft.is_dir() {
                return items[0].path();
            }
        }
    }
    dir.to_path_buf()
}

pub(crate) fn dir_exists(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

pub(crate) fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub(crate) fn is_link(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn remove_link(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        fs::remove_dir(path).or_else(|_| fs::remove_file(path))
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(path)
    }
}

/// Create a directory link (symlink on Unix, NTFS junction on Windows without admin rights).
pub(crate) fn link_dir(target: &Path, link: &Path) -> Result<()> {
    #[cfg(not(windows))]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        create_windows_junction(target, link)
    }
}

#[cfg(windows)]
fn create_windows_junction(target: &Path, link: &Path) -> Result<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
        OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00a4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xa000_0003;

    fs::create_dir(link)?;
    let mut committed = false;
    let res = (|| -> Result<()> {
        let link_wide: Vec<u16> = OsStr::new(link)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                link_wide.as_ptr(),
                FILE_GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        let target_str = target.to_string_lossy();
        let substitute = if let Some(rest) = target_str.strip_prefix(r"\\") {
            format!(r"\??\UNC\{rest}")
        } else {
            format!(r"\??\{target_str}")
        };
        let sub: Vec<u16> = OsStr::new(&substitute)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let print_name: Vec<u16> = OsStr::new(target)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let total_len = 16 + 2 * (sub.len() + print_name.len());
        if total_len > 16 * 1024 {
            unsafe { CloseHandle(handle) };
            bail!("junction target exceeds Windows reparse buffer limit");
        }
        let mut data = vec![0u8; total_len];
        data[0..4].copy_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        data[4..6].copy_from_slice(&((total_len - 8) as u16).to_le_bytes());
        data[10..12].copy_from_slice(&(((sub.len() - 1) * 2) as u16).to_le_bytes());
        data[12..14].copy_from_slice(&((sub.len() * 2) as u16).to_le_bytes());
        data[14..16].copy_from_slice(&(((print_name.len() - 1) * 2) as u16).to_le_bytes());
        let mut offset = 16;
        for c in sub.into_iter().chain(print_name) {
            data[offset..offset + 2].copy_from_slice(&c.to_le_bytes());
            offset += 2;
        }
        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                data.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return Err(io::Error::last_os_error().into());
        }
        committed = true;
        Ok(())
    })();
    if !committed {
        let _ = fs::remove_dir(link);
    }
    res
}

pub(crate) fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    let source = open_root(src)?;
    fs::create_dir_all(dst)?;
    let target_root = open_root(dst)?;
    copy_dir_walk(&source, &target_root, src, Path::new(""))
}

fn copy_dir_walk(source: &Dir, target_root: &Dir, src_base: &Path, rel: &Path) -> Result<()> {
    let current = if rel.as_os_str().is_empty() {
        src_base.to_path_buf()
    } else {
        src_base.join(rel)
    };
    for entry in fs::read_dir(&current)? {
        let entry = entry?;
        let name = entry.file_name();
        let entry_rel = if rel.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel.join(&name)
        };
        let ft = entry.file_type()?;
        if ft.is_dir() {
            target_root.create_dir_all(&entry_rel)?;
            copy_dir_walk(source, target_root, src_base, &entry_rel)?;
        } else if ft.is_symlink() {
            let link = source.read_link(&entry_rel)?;
            let link_str = link
                .to_str()
                .ok_or_else(|| anyhow!("non-UTF-8 symlink target in installation"))?;
            archive_symlink(target_root, &entry_rel, link_str)?;
        } else if ft.is_file() {
            let meta = entry.metadata()?;
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode()
            };
            #[cfg(not(unix))]
            let mode = 0o644u32;
            let file = source.open(&entry_rel)?;
            write_archive_file(target_root, &entry_rel, file, mode, meta.len())?;
        } else {
            bail!("unsupported installation file: {}", entry.path().display());
        }
    }
    Ok(())
}

fn read_link_target(dest: &Path) -> PathBuf {
    let mut target = fs::read_link(dest)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| fs::canonicalize(dest).ok())
        .unwrap_or_default();
    if !target.as_os_str().is_empty() && !target.is_absolute() {
        if let Some(parent) = dest.parent() {
            target = parent.join(target);
        }
    }
    #[cfg(windows)]
    {
        let s = target.to_string_lossy();
        if let Some(rest) = s
            .strip_prefix(r"\\?\UNC\")
            .or_else(|| s.strip_prefix(r"\??\UNC\"))
        {
            target = PathBuf::from(format!(r"\\{rest}"));
        } else if let Some(rest) = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix(r"\??\")) {
            target = PathBuf::from(rest);
        }
    }
    target
}

/// Reports the real target directory of an install entry and whether vsm owns it.
pub fn install_target(dest: &Path) -> (PathBuf, bool) {
    if !is_link(dest) {
        return (dest.to_path_buf(), true);
    }
    let target = read_link_target(dest);
    let target = if target.as_os_str().is_empty() {
        dest.to_path_buf()
    } else {
        target
    };
    let version = dest.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let tool = dest
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let owned = owned_receipt(dest, &target, tool, version)
        .ok()
        .flatten()
        .is_some();
    (target, owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::test_tar_mode;
    use crate::download::tests::{write_response, TestServer};
    use crate::receipt::INSTALL_MARKER;
    use crate::registry::Registry;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use vsm_plugin::{ArtifactProvider, Checksummer};
    use zip::write::SimpleFileOptions;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn assert_no_partial_install(dst: &Path) {
        let base = dst.file_name().unwrap().to_str().unwrap();
        let prefix = format!(".{base}.partial");
        for entry in fs::read_dir(dst.parent().unwrap()).unwrap() {
            let name = entry.unwrap().file_name();
            let name_str = name.to_string_lossy();
            assert!(
                !name_str.starts_with(&prefix),
                "staging directory leaked: {name_str}"
            );
        }
    }

    fn mk_tree(root: &Path, files: &[(&str, &str)]) {
        for (rel, content) in files {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }
    }

    fn file_exists(path: &Path) -> bool {
        fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
    }

    #[test]
    fn move_into_cross_volume_is_atomic() {
        let src = tempfile::tempdir().unwrap();
        mk_tree(src.path(), &[("bin/go", "x"), ("VERSION", "1.22.0")]);
        let dst_parent = tempfile::tempdir().unwrap();
        let dst = dst_parent.path().join("go").join("1.22.0");

        let mut first = true;
        let res = move_into_with(
            src.path(),
            &dst,
            &mut |a, b| {
                if first {
                    first = false;
                    bail!("invalid cross-device link");
                }
                fs::rename(a, b).map_err(Into::into)
            },
            &mut |_a, b| {
                mk_tree(b, &[("bin/go", "x")]);
                bail!("disk full");
            },
        );
        assert!(res.is_err());
        assert!(!path_exists(&dst));
        assert_no_partial_install(&dst);
    }

    #[test]
    fn move_into_cross_volume_succeeds() {
        let src = tempfile::tempdir().unwrap();
        mk_tree(src.path(), &[("bin/go", "x"), ("VERSION", "1.22.0")]);
        let dst_parent = tempfile::tempdir().unwrap();
        let dst = dst_parent.path().join("go").join("1.22.0");

        let mut first = true;
        move_into_with(
            src.path(),
            &dst,
            &mut |a, b| {
                if first {
                    first = false;
                    bail!("invalid cross-device link");
                }
                fs::rename(a, b).map_err(Into::into)
            },
            &mut copy_dir,
        )
        .unwrap();
        assert!(file_exists(&dst.join("bin").join("go")));
        assert!(file_exists(&dst.join("VERSION")));
        assert_no_partial_install(&dst);
    }

    #[test]
    fn check_existing_removes_dangling_link() {
        let base = tempfile::tempdir().unwrap();
        let target = base.path().join("real");
        fs::create_dir_all(&target).unwrap();
        let link = base.path().join("installs").join("go").join("1.22.0");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        link_dir(&target, &link).unwrap();
        assert!(check_existing(&link).unwrap());
        fs::remove_dir_all(&target).unwrap();
        assert!(!check_existing(&link).unwrap());
        assert!(!path_exists(&link));
    }

    #[test]
    fn place_install_custom_dir_writes_marker() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("extract");
        mk_tree(&root, &[("bin/go", "x")]);
        let custom = base.path().join("sdk");
        let dest = base.path().join("installs").join("go").join("1.22.0");
        place_install(&root, &dest, Some(&custom), "go", "1.22.0").unwrap();
        let real = custom.join("go").join("1.22.0");
        assert!(file_exists(&real.join(INSTALL_MARKER)));
        let (got, owned) = install_target(&dest);
        assert!(owned);
        assert!(crate::safety::same_dir(
            canonical_path(&got).unwrap(),
            canonical_path(&real).unwrap()
        ));
    }

    #[test]
    fn place_install_refuses_foreign_dir() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("extract");
        mk_tree(&root, &[("bin/go", "x")]);
        let custom = base.path().join("sdk");
        mk_tree(&custom.join("go").join("1.22.0"), &[("mine.txt", "keep")]);
        let dest = base.path().join("installs").join("go").join("1.22.0");
        assert!(place_install(&root, &dest, Some(&custom), "go", "1.22.0").is_err());
        assert!(file_exists(
            &custom.join("go").join("1.22.0").join("mine.txt")
        ));
    }

    #[test]
    fn link_dir_with_spaces() {
        let base = tempfile::tempdir().unwrap();
        let target = base
            .path()
            .join("Program Files")
            .join("Java")
            .join("jdk 21");
        mk_tree(&target, &[("bin/java", "x")]);
        let link = base.path().join("my installs").join("java").join("21.0.1");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        link_dir(&target, &link).unwrap();
        assert!(is_link(&link));
        assert!(file_exists(&link.join("bin").join("java")));
    }

    #[test]
    fn uninstall_adopted_keeps_real_dir() {
        let base = tempfile::tempdir().unwrap();
        let real = base
            .path()
            .join("Program Files")
            .join("Java")
            .join("jdk-21");
        mk_tree(&real, &[("bin/java", "jdk"), ("release", "21")]);
        let p = Paths {
            root: base.path().join("vsm"),
            ..Default::default()
        };
        let link = p.install_dir("java", "21.0.1");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        link_dir(&real, &link).unwrap();
        Installer {
            paths: p,
            ..Default::default()
        }
        .uninstall("java", "21.0.1")
        .unwrap();
        assert!(!path_exists(&link));
        assert!(file_exists(&real.join("bin").join("java")));
        assert!(file_exists(&real.join("release")));
    }

    #[test]
    fn uninstall_custom_dir_removes_real_dir() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("extract");
        mk_tree(&root, &[("bin/go", "x")]);
        let p = Paths {
            root: base.path().join("vsm"),
            ..Default::default()
        };
        let dest = p.install_dir("go", "1.22.0");
        let custom = base.path().join("sdk");
        place_install(&root, &dest, Some(&custom), "go", "1.22.0").unwrap();
        Installer {
            paths: p,
            ..Default::default()
        }
        .uninstall("go", "1.22.0")
        .unwrap();
        assert!(!path_exists(&dest));
        assert!(!path_exists(&custom.join("go").join("1.22.0")));
    }

    #[test]
    fn uninstall_plain_dir_and_missing() {
        let root = tempfile::tempdir().unwrap();
        let p = Paths {
            root: root.path().to_path_buf(),
            ..Default::default()
        };
        let dir = p.install_dir("node", "20.11.0");
        mk_tree(&dir, &[("bin/node", "x")]);
        let installer = Installer {
            paths: p,
            ..Default::default()
        };
        installer.uninstall("node", "20.11.0").unwrap();
        assert!(!path_exists(&dir));
        assert!(installer.uninstall("node", "20.11.0").is_err());
    }

    struct PinnedTestPlugin {
        artifact: Artifact,
        calls: AtomicUsize,
    }

    impl Plugin for PinnedTestPlugin {
        fn name(&self) -> &str {
            "java"
        }
        fn list_all(&self) -> Result<Vec<String>> {
            Ok(vec!["21".into()])
        }
        fn latest_stable(&self) -> Result<String> {
            Ok("21".into())
        }
        fn download_url(&self, _: &str, _: &Target) -> Result<String> {
            bail!("mutable URL must not be fetched separately")
        }
        fn bin_paths(&self, dir: &str) -> Vec<String> {
            vec![Path::new(dir).join("bin").to_string_lossy().into_owned()]
        }
        fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
            BTreeMap::new()
        }
        fn as_checksummer(&self) -> Option<&dyn Checksummer> {
            Some(self)
        }
        fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
            Some(self)
        }
    }

    impl Checksummer for PinnedTestPlugin {
        fn checksum(&self, _: &str, _: &Target) -> Result<String> {
            bail!("digest must use same metadata snapshot")
        }
    }

    impl ArtifactProvider for PinnedTestPlugin {
        fn artifact(&self, _: &str, _: &Target) -> Result<Artifact> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.artifact.clone())
        }
    }

    #[test]
    fn installer_pins_artifact_in_one_metadata_request() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old_mirror = env::var_os("VSM_MIRROR");
        env::set_var("VSM_MIRROR", "off");

        let mut buf = io::Cursor::new(Vec::new());
        let name = if cfg!(windows) {
            "jdk/bin/java.exe"
        } else {
            "jdk/bin/java"
        };
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().unix_permissions(0o755);
            zw.start_file(name, opts).unwrap();
            zw.write_all(b"test-java-binary").unwrap();
            zw.finish().unwrap();
        }
        let data = Arc::new(buf.into_inner());
        let sum = hex::encode(Sha256::digest(&*data));
        let data_c = Arc::clone(&data);
        let server = TestServer::start(move |req, stream| {
            let hdrs = vec![("Content-Length", data_c.len().to_string())];
            if req.method == "HEAD" {
                write_response(stream, 200, &hdrs, &[]);
            } else {
                write_response(stream, 200, &hdrs, &data_c);
            }
        });
        let p = PinnedTestPlugin {
            artifact: Artifact {
                url: format!("{}/java.zip", server.url),
                sha256: sum,
                size: data.len() as i64,
                ..Default::default()
            },
            calls: AtomicUsize::new(0),
        };
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: root.path().to_path_buf(),
            ..Default::default()
        };
        Installer {
            paths: paths.clone(),
            require_checksum: true,
            pinned: None,
        }
        .install(&p, "21", "", None)
        .unwrap();
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
        let bin_name = Path::new(name).file_name().unwrap();
        assert!(paths
            .install_dir("java", "21")
            .join("bin")
            .join(bin_name)
            .exists());

        if let Some(v) = old_mirror {
            env::set_var("VSM_MIRROR", v);
        } else {
            env::remove_var("VSM_MIRROR");
        }
    }

    #[test]
    fn installer_handles_verified_raw_executable() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old_mirror = env::var_os("VSM_MIRROR");
        env::set_var("VSM_MIRROR", "off");

        let data = Arc::new(b"MZverified-native-test-binary".to_vec());
        let sum = hex::encode(Sha256::digest(&*data));
        let data_c = Arc::clone(&data);
        let server = TestServer::start(move |req, stream| {
            let hdrs = vec![("Content-Length", data_c.len().to_string())];
            if req.method == "HEAD" {
                write_response(stream, 200, &hdrs, &[]);
            } else {
                write_response(stream, 200, &hdrs, &data_c);
            }
        });
        let p = PinnedTestPlugin {
            artifact: Artifact {
                url: format!("{}/java-windows-amd64.exe", server.url),
                sha256: sum,
                size: data.len() as i64,
                format: "binary".into(),
                ..Default::default()
            },
            calls: AtomicUsize::new(0),
        };
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: root.path().to_path_buf(),
            ..Default::default()
        };
        Installer {
            paths: paths.clone(),
            require_checksum: true,
            pinned: None,
        }
        .install(&p, "21", "", None)
        .unwrap();
        let bin_name = if cfg!(windows) { "java.exe" } else { "java" };
        let actual = fs::read(paths.install_dir("java", "21").join("bin").join(bin_name)).unwrap();
        assert_eq!(actual, *data);
        check_installed_artifact(paths.install_dir("java", "21"), &p.artifact).unwrap();

        if let Some(v) = old_mirror {
            env::set_var("VSM_MIRROR", v);
        } else {
            env::remove_var("VSM_MIRROR");
        }
    }

    struct IntegrityPlugin {
        url: String,
        sum: String,
        checksum_err: Option<String>,
    }

    impl Plugin for IntegrityPlugin {
        fn name(&self) -> &str {
            "go"
        }
        fn list_all(&self) -> Result<Vec<String>> {
            Ok(vec!["1.0".into()])
        }
        fn latest_stable(&self) -> Result<String> {
            Ok("1.0".into())
        }
        fn download_url(&self, _: &str, _: &Target) -> Result<String> {
            Ok(self.url.clone())
        }
        fn bin_paths(&self, dir: &str) -> Vec<String> {
            vec![Path::new(dir).join("bin").to_string_lossy().into_owned()]
        }
        fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
            BTreeMap::new()
        }
        fn as_checksummer(&self) -> Option<&dyn Checksummer> {
            Some(self)
        }
    }

    impl Checksummer for IntegrityPlugin {
        fn checksum(&self, _: &str, _: &Target) -> Result<String> {
            if let Some(ref e) = self.checksum_err {
                bail!("{e}");
            }
            Ok(self.sum.clone())
        }
    }

    #[test]
    fn install_integrity_is_fail_closed() {
        let name = if cfg!(windows) {
            "go/bin/go.exe"
        } else {
            "go/bin/go"
        };
        let tar_dir = tempfile::tempdir().unwrap();
        let tar_path = test_tar_mode(tar_dir.path(), 0o755, &[name]);
        let data = Arc::new(fs::read(&tar_path).unwrap());
        let sum = hex::encode(Sha256::digest(&*data));

        for mode in [
            "metadata-error",
            "missing-required",
            "invalid-metadata",
            "mismatch",
            "valid",
        ] {
            let requests = Arc::new(AtomicI32::new(0));
            let req_c = Arc::clone(&requests);
            let data_c = Arc::clone(&data);
            let server = TestServer::start(move |req, stream| {
                req_c.fetch_add(1, Ordering::SeqCst);
                let hdrs = vec![("Content-Length", data_c.len().to_string())];
                if req.method == "HEAD" {
                    write_response(stream, 200, &hdrs, &[]);
                } else {
                    write_response(stream, 200, &hdrs, &data_c);
                }
            });
            let mut p = IntegrityPlugin {
                url: format!("{}/tool.tar.gz", server.url),
                sum: sum.clone(),
                checksum_err: None,
            };
            match mode {
                "metadata-error" => p.checksum_err = Some("metadata unavailable".into()),
                "missing-required" => p.sum.clear(),
                "invalid-metadata" => p.sum = "wrong".into(),
                "mismatch" => p.sum = "0".repeat(64),
                _ => {}
            }
            let root = tempfile::tempdir().unwrap();
            let paths = Paths {
                root: root.path().to_path_buf(),
                ..Default::default()
            };
            let res = Installer {
                paths: paths.clone(),
                require_checksum: true,
                pinned: None,
            }
            .install(&p, "1.0", "", None);
            assert_eq!(res.is_ok(), mode == "valid", "mode={mode} res={res:?}");
            if mode != "valid" {
                assert!(!dir_exists(&paths.install_dir("go", "1.0")));
            }
            if matches!(
                mode,
                "metadata-error" | "missing-required" | "invalid-metadata"
            ) {
                assert_eq!(requests.load(Ordering::SeqCst), 0);
            }
            if mode == "mismatch" {
                assert_eq!(fs::read_dir(paths.downloads()).unwrap().count(), 0);
            }
        }
    }

    #[test]
    fn install_location_does_not_nest_tool_directories() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let old_home = env::var_os("VSM_HOME");
        let old_mirror = env::var_os("VSM_MIRROR");
        env::set_var("VSM_HOME", home.path());
        env::set_var("VSM_MIRROR", "off");

        let data = Arc::new(b"MZportable-runtime-fixture".to_vec());
        let sum = hex::encode(Sha256::digest(&*data));
        let requests = Arc::new(AtomicI32::new(0));
        let req_c = Arc::clone(&requests);
        let data_c = Arc::clone(&data);
        let server = TestServer::start(move |req, stream| {
            req_c.fetch_add(1, Ordering::SeqCst);
            let hdrs = vec![("Content-Length", data_c.len().to_string())];
            if req.method == "HEAD" {
                write_response(stream, 200, &hdrs, &[]);
            } else {
                write_response(stream, 200, &hdrs, &data_c);
            }
        });
        let artifact = Artifact {
            url: format!("{}/runtime", server.url),
            format: "binary".into(),
            sha256: sum,
            size: data.len() as i64,
            ..Default::default()
        };

        for tool in ["go", "java"] {
            for location in ["root", "tool", "nested", "other-tool", "external"] {
                let root = tempfile::tempdir().unwrap();
                let sdk = tempfile::tempdir().unwrap();
                let ext = tempfile::tempdir().unwrap();
                let paths = Paths {
                    root: root.path().to_path_buf(),
                    installs_root: Some(sdk.path().join("sdk")),
                    ..Default::default()
                };
                let custom = match location {
                    "root" => paths.installs(),
                    "tool" => paths.tool_installs(tool),
                    "nested" => paths.tool_installs(tool).join("extra"),
                    "other-tool" => paths.tool_installs("python"),
                    "external" => ext.path().to_path_buf(),
                    _ => unreachable!(),
                };
                let p = vsm_plugin::registry::get(tool).unwrap();
                let before = requests.load(Ordering::SeqCst);
                let res = Installer {
                    paths: paths.clone(),
                    require_checksum: false,
                    pinned: Some(artifact.clone()),
                }
                .install(p.as_ref(), "1.2.3", &custom.to_string_lossy(), None);

                if location == "nested" || location == "other-tool" {
                    let err = res.unwrap_err();
                    assert!(err.to_string().contains("安装"), "{tool}/{location}: {err}");
                    assert_eq!(requests.load(Ordering::SeqCst), before);
                    assert!(!path_exists(&paths.installs()));
                    continue;
                }
                res.unwrap();
                let versions = Registry {
                    paths: paths.clone(),
                }
                .installed(tool)
                .unwrap();
                assert_eq!(versions, vec!["1.2.3"]);
                if location != "external" {
                    assert!(!is_link(&paths.install_dir(tool, "1.2.3")));
                } else {
                    assert!(is_link(&paths.install_dir(tool, "1.2.3")));
                }
            }
        }

        if let Some(v) = old_home {
            env::set_var("VSM_HOME", v);
        } else {
            env::remove_var("VSM_HOME");
        }
        if let Some(v) = old_mirror {
            env::set_var("VSM_MIRROR", v);
        } else {
            env::remove_var("VSM_MIRROR");
        }
    }

    fn legacy_nested_install(paths: &Paths, tool: &str, version: &str) -> PathBuf {
        let name = if cfg!(windows) {
            format!("{tool}.exe")
        } else {
            tool.to_owned()
        };
        let source = tempfile::tempdir().unwrap();
        let p = vsm_plugin::registry::get(tool).unwrap();
        let bin_dir = PathBuf::from(&p.bin_paths(&source.path().to_string_lossy())[0]);
        let rel = bin_dir
            .join(&name)
            .strip_prefix(source.path())
            .unwrap()
            .to_path_buf();
        mk_tree(
            source.path(),
            &[(rel.to_str().unwrap(), "existing-runtime")],
        );

        let target = paths.tool_installs(tool).join(tool).join(version);
        let dest = paths.install_dir(tool, version);
        create_receipt(source.path(), &dest, &target, tool, version).unwrap();
        move_into(source.path(), &target).unwrap();
        link_dir(&target, &dest).unwrap();
        target
    }

    #[test]
    fn legacy_nested_install_container_is_not_version_or_uninstall_target() {
        for tool in ["go", "java"] {
            let root = tempfile::tempdir().unwrap();
            let paths = Paths {
                root: root.path().to_path_buf(),
                ..Default::default()
            };
            let target = legacy_nested_install(&paths, tool, "1.2.3");
            let second = legacy_nested_install(&paths, tool, "2.0.0");
            let registry = Registry {
                paths: paths.clone(),
            };
            assert_eq!(registry.installed(tool).unwrap(), vec!["1.2.3", "2.0.0"]);
            assert!(!registry.is_installed(tool, tool));

            let installer = Installer {
                paths: paths.clone(),
                ..Default::default()
            };
            assert!(installer.uninstall(tool, tool).is_err());
            assert!(target.exists());

            installer.uninstall(tool, "1.2.3").unwrap();
            assert!(second.exists());
            assert_eq!(registry.installed(tool).unwrap(), vec!["2.0.0"]);

            installer.uninstall(tool, "2.0.0").unwrap();
            assert!(registry.installed(tool).unwrap().is_empty());
        }
    }

    #[test]
    fn local_install_location_cannot_escape_through_directory_alias() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let alias = project.path().join("external-tools");
        link_dir(outside.path(), &alias).unwrap();
        let paths = Paths {
            root: project.path().join(".vsm"),
            project_root: project.path().to_path_buf(),
            project_mode: "local".into(),
            ..Default::default()
        };
        let p = IntegrityPlugin {
            url: String::new(),
            sum: String::new(),
            checksum_err: None,
        };
        let err = Installer {
            paths,
            ..Default::default()
        }
        .install(&p, "1.2.3", &alias.to_string_lossy(), None)
        .unwrap_err();
        assert!(err.to_string().contains("项目目录外"), "got: {err}");
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn uninstall_rejects_path_traversal_and_tool_junction() {
        let root = tempfile::tempdir().unwrap();
        let p = Paths {
            root: root.path().to_path_buf(),
            ..Default::default()
        };
        p.ensure_dirs().unwrap();
        fs::create_dir_all(p.tool_installs("go")).unwrap();
        mk_tree(&p.root.join("victim"), &[("keep", "safe")]);
        let installer = Installer {
            paths: p.clone(),
            ..Default::default()
        };
        assert!(installer.uninstall("go", "../../victim").is_err());
        assert!(file_exists(&p.root.join("victim").join("keep")));
        fs::remove_dir(p.tool_installs("go")).unwrap();
        for version in ["..", "../../outside", r"..\outside", "C:", "NUL"] {
            assert!(installer.uninstall("go", version).is_err());
        }
        let outside = tempfile::tempdir().unwrap();
        mk_tree(outside.path(), &[("1.0/keep", "keep")]);
        fs::create_dir_all(p.installs()).unwrap();
        link_dir(outside.path(), &p.tool_installs("go")).unwrap();
        assert!(installer.uninstall("go", "1.0").is_err());
        assert!(file_exists(&outside.path().join("1.0").join("keep")));
    }

    #[test]
    fn forged_marker_does_not_authorize_uninstall() {
        let root = tempfile::tempdir().unwrap();
        let p = Paths {
            root: root.path().to_path_buf(),
            ..Default::default()
        };
        let target = tempfile::tempdir().unwrap();
        mk_tree(
            target.path(),
            &[(INSTALL_MARKER, "vsm\n"), ("keep", "safe")],
        );
        let dest = p.install_dir("go", "1.0");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        link_dir(target.path(), &dest).unwrap();
        Installer {
            paths: p,
            ..Default::default()
        }
        .uninstall("go", "1.0")
        .unwrap();
        assert!(file_exists(&target.path().join("keep")));
    }
}
