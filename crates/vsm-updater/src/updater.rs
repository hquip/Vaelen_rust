//! Port of `internal/updater/updater.go` (piece 10).

use crate::{
    network::{automatic_download_network, DownloadNetwork},
    progress::Operation,
    Progress,
};
use anyhow::{anyhow, ensure, Result as Fallible};
use reqwest::{header, Method, StatusCode};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::{
    cmp::Ordering,
    collections::HashSet,
    io::Read,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc,
    },
    time::{Duration, Instant},
};
use url::Url;

use crate::lock::acquire_update_lock;
#[cfg(not(windows))]
use crate::process_other::hide_console;
#[cfg(windows)]
use crate::process_windows::hide_console;
use anyhow::{bail, Context as _};
use object::{Architecture, BinaryFormat, Object, ObjectKind};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Seek},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    thread,
};
use tempfile::Builder;
use vsm_plugin::Target;

#[cfg(target_os = "macos")]
#[path = "updater_macos.rs"]
mod macos;

const REPOSITORY: &str = "https://github.com/hquip/Vaelen_rust";
pub(crate) const API: &str = "https://api.github.com/repos/hquip/Vaelen_rust/releases";
const UPDATE_TIMEOUT: Duration = Duration::from_secs(600);
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
const ASSET_LIMIT: u64 = 256 << 20;

#[derive(Debug, thiserror::Error)]
#[error("GitHub 请求失败: HTTP {0}（检查代理、网络或 API 限流）")]
struct ApiRateLimited(u16);

fn empty_if_null<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Asset {
    #[serde(default, skip_serializing_if = "zero")]
    pub id: u64,
    pub name: String,
    #[serde(rename = "browser_download_url")]
    pub url: String,
    pub size: u64,
    #[serde(default, deserialize_with = "empty_if_null")]
    pub digest: String,
}

fn zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Info {
    pub current: String,
    pub latest: String,
    pub available: bool,
    pub url: String,
    pub notes: String,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Result {
    pub version: String,
    pub updated: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<PathBuf>,
    pub restart_required: bool,
}

/// Cancellation and deadline shared between a check and its update.
#[derive(Clone)]
pub struct Context {
    deadline: Instant,
    canceled: Arc<AtomicBool>,
}

impl Default for Context {
    fn default() -> Self {
        Self::with_timeout(UPDATE_TIMEOUT)
    }
}

impl Context {
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            deadline: Instant::now() + timeout,
            canceled: Arc::default(),
        }
    }

    pub fn cancel(&self) {
        self.canceled.store(true, AtomicOrdering::Relaxed);
    }

    pub(crate) fn remaining(&self) -> Fallible<Duration> {
        ensure!(
            !self.canceled.load(AtomicOrdering::Relaxed),
            "context canceled"
        );
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| anyhow!("context deadline exceeded"))
    }
}

#[derive(Clone)]
pub struct Client {
    pub(crate) http: vsm_netcfg::Client,
    metadata_direct: vsm_netcfg::Client,
    pub(crate) progress: Option<Arc<dyn Fn(Progress) + Send + Sync>>,
    pub(crate) network_policy: fn(&Asset) -> DownloadNetwork,
    pub(crate) config: crate::download::DownloadConfig,
    #[cfg(test)]
    pub(crate) fixture: Option<String>,
    #[cfg(test)]
    pub(crate) metadata_proxy: Option<bool>,
}

impl Default for Client {
    fn default() -> Self {
        let config = crate::download::DownloadConfig::default();
        Self {
            http: vsm_netcfg::transport().with_idle_timeout(config.idle),
            metadata_direct: vsm_netcfg::direct_client(METADATA_TIMEOUT),
            progress: None,
            network_policy: automatic_download_network,
            config,
            #[cfg(test)]
            fixture: None,
            #[cfg(test)]
            metadata_proxy: None,
        }
    }
}

pub fn new() -> Client {
    Client::new()
}

impl Client {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check(&self, ctx: &Context, current: &str, version: &str) -> Fallible<Info> {
        self.stage(&Operation::default(), "checking");
        let finish = vsm_logging::start(
            "updater",
            "check",
            [
                ("current".into(), json!(current)),
                ("requested".into(), json!(version)),
            ]
            .into(),
        );
        let result = self.check_release(ctx, current, version);
        finish(result.as_ref().err());
        result
    }

    fn check_release(&self, ctx: &Context, current: &str, version: &str) -> Fallible<Info> {
        let endpoint = if version.is_empty() {
            format!("{API}/latest")
        } else {
            ensure!(
                stable_version(version),
                "更新版本必须为稳定版本号，例如 v1.0.5"
            );
            format!("{API}/tags/v{}", without_v(version))
        };
        #[derive(Deserialize)]
        struct Release {
            tag_name: String,
            #[serde(default)]
            draft: bool,
            #[serde(default)]
            prerelease: bool,
            #[serde(default, deserialize_with = "empty_if_null")]
            body: String,
            #[serde(default)]
            assets: Vec<Asset>,
        }
        let data = match self.get(ctx, &endpoint, 4 << 20) {
            Ok(data) => data,
            Err(err) => {
                let Some(rate_limited) = err.downcast_ref::<ApiRateLimited>() else {
                    return Err(err);
                };
                vsm_logging::record(
                    "info",
                    "updater",
                    "metadata.web.fallback",
                    [("status".into(), json!(rate_limited.0))].into(),
                );
                return self.check_release_web(ctx, current, version);
            }
        };
        let release: Release = serde_json::from_slice(&data)
            .map_err(|err| anyhow!("GitHub Release 元数据无效: {err}"))?;
        ensure!(
            !release.draft && !release.prerelease && stable_version(&release.tag_name),
            "仅支持已发布的稳定版本"
        );
        ensure!(
            version.is_empty() || without_v(version) == without_v(&release.tag_name),
            "GitHub 返回了其它版本"
        );
        ensure!(!release.assets.is_empty(), "该版本没有可更新的安装包");
        Ok(Info {
            current: current.into(),
            latest: format!("v{}", without_v(&release.tag_name)),
            available: newer(&release.tag_name, current),
            url: format!("{REPOSITORY}/releases/tag/{}", release.tag_name),
            notes: release.body,
            assets: release.assets,
        })
    }

    fn check_release_web(&self, ctx: &Context, current: &str, version: &str) -> Fallible<Info> {
        let tag = if version.is_empty() {
            self.latest_tag_from_web(ctx)?
        } else {
            format!("v{}", without_v(version))
        };
        let sums_url = format!("{REPOSITORY}/releases/download/{tag}/SHA256SUMS");
        let data = self.get(ctx, &sums_url, 64 << 10)?;
        let assets = parse_checksum_manifest(&tag, &data)?;
        ensure!(!assets.is_empty(), "该版本没有可更新的安装包");
        Ok(Info {
            current: current.into(),
            latest: tag.clone(),
            available: newer(&tag, current),
            url: format!("{REPOSITORY}/releases/tag/{tag}"),
            notes: String::new(),
            assets,
        })
    }

    fn latest_tag_from_web(&self, ctx: &Context) -> Fallible<String> {
        let repo = Url::parse(REPOSITORY)?;
        let raw = format!("{REPOSITORY}/releases/latest");
        let prefix = format!("{}/releases/tag/", repo.path().trim_end_matches('/'));
        let mut last = anyhow!("unexpected EOF");
        for _ in 0..3 {
            let timeout = ctx.remaining()?.min(METADATA_TIMEOUT);
            let response = match self
                .request_method(&self.http, Method::HEAD, &raw)
                .timeout(timeout)
                .send()
            {
                Ok(response) => response,
                Err(err) => {
                    last = err;
                    continue;
                }
            };
            ensure!(
                response.status() == StatusCode::OK,
                "GitHub 请求失败: HTTP {}（检查代理或网络）",
                response.status().as_u16()
            );
            #[cfg(not(test))]
            ensure!(
                response.url().host_str() == repo.host_str(),
                "GitHub 重定向到了非官方地址"
            );
            let path = response.url().path().trim_end_matches('/');
            let tag = path
                .strip_prefix(&prefix)
                .ok_or_else(|| anyhow!("GitHub 未返回最新发布版本"))?;
            ensure!(
                !tag.contains('/') && stable_version(tag),
                "仅支持已发布的稳定版本"
            );
            return Ok(format!("v{}", without_v(tag)));
        }
        Err(last.context("获取 GitHub 最新版本失败（3 次）"))
    }

    fn probe_asset_size(&self, ctx: &Context, raw: &str) -> Fallible<u64> {
        let mut last = anyhow!("unexpected EOF");
        for _ in 0..3 {
            let timeout = ctx.remaining()?.min(METADATA_TIMEOUT);
            let response = match self
                .request_method(&self.http, Method::HEAD, raw)
                .timeout(timeout)
                .send()
            {
                Ok(response) => response,
                Err(err) => {
                    last = err;
                    continue;
                }
            };
            ensure!(
                response.status() == StatusCode::OK,
                "GitHub 请求失败: HTTP {}（检查代理或网络）",
                response.status().as_u16()
            );
            return response
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(|| anyhow!("GitHub 未返回更新包大小"));
        }
        Err(last.context("获取 GitHub 更新包大小失败（3 次）"))
    }

    pub(crate) fn resolve_asset(&self, ctx: &Context, info: &Info, name: &str) -> Fallible<Asset> {
        let mut asset = info.asset_entry(name)?.clone();
        if asset.size == 0 {
            asset.size = self.probe_asset_size(ctx, &asset.url)?;
        }
        ensure!(
            (1..=ASSET_LIMIT).contains(&asset.size),
            "更新资源来源或大小无效: {name}"
        );
        Ok(asset)
    }

    pub(crate) fn request(
        &self,
        client: &vsm_netcfg::Client,
        raw: &str,
    ) -> vsm_netcfg::RequestBuilder {
        self.request_method(client, Method::GET, raw)
    }

    fn request_method(
        &self,
        client: &vsm_netcfg::Client,
        method: Method,
        raw: &str,
    ) -> vsm_netcfg::RequestBuilder {
        #[cfg(test)]
        let fixture_url = self.fixture.as_ref().map(|fixture| {
            let url = Url::parse(raw).unwrap();
            format!("{fixture}{}", url.path())
        });
        #[cfg(test)]
        let raw = fixture_url.as_deref().unwrap_or(raw);
        client
            .request(method, raw)
            .header(header::USER_AGENT, "vsm-updater")
            .header(header::ACCEPT_ENCODING, "identity")
    }

    fn metadata_uses_proxy(&self, raw: &str) -> bool {
        #[cfg(test)]
        if let Some(proxy) = self.metadata_proxy {
            return proxy;
        }
        vsm_netcfg::route_for_url(raw).is_ok_and(|route| !route.proxy.is_empty())
    }

    pub(crate) fn get(&self, ctx: &Context, raw: &str, limit: u64) -> Fallible<Vec<u8>> {
        let api = Url::parse(raw)?.host_str() == Some("api.github.com");
        let mut last = anyhow!("unexpected EOF");
        for _ in 0..3 {
            let timeout = ctx.remaining()?.min(METADATA_TIMEOUT);
            let mut api_rate_limited = None;
            let response = self.request(&self.http, raw).timeout(timeout).send();
            let response = match response {
                Ok(response)
                    if api
                        && matches!(
                            response.status(),
                            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
                        )
                        && self.metadata_uses_proxy(raw) =>
                {
                    api_rate_limited = Some(response.status().as_u16());
                    drop(response);
                    vsm_logging::record(
                        "info",
                        "updater",
                        "metadata.direct.fallback",
                        [("reason".into(), json!("proxy API rate limit"))].into(),
                    );
                    self.request(&self.metadata_direct, raw)
                        .timeout(ctx.remaining()?.min(METADATA_TIMEOUT))
                        .send()
                }
                other => other,
            };
            let response = match response {
                Ok(response) => response,
                Err(err) => {
                    if let Some(status) = api_rate_limited {
                        return Err(ApiRateLimited(status).into());
                    }
                    last = err;
                    continue;
                }
            };
            if api
                && matches!(
                    response.status(),
                    StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
                )
            {
                return Err(ApiRateLimited(response.status().as_u16()).into());
            }
            ensure!(
                response.status() == StatusCode::OK,
                "GitHub 请求失败: HTTP {}（检查代理、网络或 API 限流）",
                response.status().as_u16()
            );
            let length = response.content_length();
            let mut data = Vec::new();
            let read = response.take(limit + 1).read_to_end(&mut data);
            ctx.remaining()?;
            ensure!(data.len() as u64 <= limit, "更新资源超过大小上限");
            match read {
                Ok(_) if length.is_none_or(|len| len == data.len() as u64) => return Ok(data),
                Ok(_) => last = anyhow!("unexpected EOF"),
                Err(err) => last = err.into(),
            }
        }
        Err(last.context("读取 GitHub 更新资源失败（3 次）"))
    }
}

impl Info {
    pub(crate) fn asset_entry(&self, name: &str) -> Fallible<&Asset> {
        let mut matches = self.assets.iter().filter(|asset| asset.name == name);
        let asset = matches
            .next()
            .ok_or_else(|| anyhow!("此版本没有 {name}；请到 {} 下载对应程序", self.url))?;
        ensure!(matches.next().is_none(), "重复更新资源 {name}");
        let mut expected = Url::parse(REPOSITORY)?;
        expected
            .path_segments_mut()
            .unwrap()
            .extend(["releases", "download", &self.latest, name]);
        ensure!(
            asset.url == expected.as_str(),
            "更新资源来源或大小无效: {name}"
        );
        Ok(asset)
    }

    pub fn asset(&self, name: &str) -> Fallible<&Asset> {
        let asset = self.asset_entry(name)?;
        ensure!(
            (1..=ASSET_LIMIT).contains(&asset.size),
            "更新资源来源或大小无效: {name}"
        );
        Ok(asset)
    }
}

fn parse_checksum_manifest(tag: &str, data: &[u8]) -> Fallible<Vec<Asset>> {
    let text = String::from_utf8_lossy(data);
    let mut assets = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split_whitespace();
        let hash = fields
            .next()
            .ok_or_else(|| anyhow!("SHA256SUMS 格式无效"))?;
        let file = fields
            .next()
            .ok_or_else(|| anyhow!("SHA256SUMS 格式无效"))?;
        ensure!(fields.next().is_none(), "SHA256SUMS 格式无效");
        ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "无效 SHA256 摘要"
        );
        let name = file.strip_prefix('*').unwrap_or(file);
        ensure!(
            !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != "..",
            "SHA256SUMS 包含无效文件名"
        );
        ensure!(seen.insert(name.to_owned()), "重复更新资源 {name}");
        let mut url = Url::parse(REPOSITORY)?;
        url.path_segments_mut()
            .unwrap()
            .extend(["releases", "download", tag, name]);
        assets.push(Asset {
            id: 0,
            name: name.to_owned(),
            url: url.into(),
            size: 0,
            digest: format!("sha256:{}", hash.to_ascii_lowercase()),
        });
    }
    Ok(assets)
}

fn without_v(s: &str) -> &str {
    s.strip_prefix('v').unwrap_or(s)
}

fn decimal(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn stable_version(s: &str) -> bool {
    let mut parts = without_v(s).split('.');
    (0..3).all(|_| parts.next().is_some_and(decimal)) && parts.next().is_none()
}

fn newer(stable: &str, current: &str) -> bool {
    let current = without_v(current).split('+').next().unwrap_or_default();
    let (base, mut prerelease) = current
        .split_once('-')
        .map_or((current, false), |(base, _)| (base, true));
    let mut old: Vec<_> = base.split('.').collect();
    if !prerelease {
        let last = old.last_mut().unwrap();
        let end = last.bytes().take_while(u8::is_ascii_digit).count();
        prerelease = end < last.len();
        *last = &last[..end];
    }
    let target: Vec<_> = without_v(stable).split('.').collect();
    for n in 0..target.len().max(old.len()) {
        let a = target.get(n).copied().unwrap_or("").trim_start_matches('0');
        let b = old.get(n).copied().unwrap_or("").trim_start_matches('0');
        match a.len().cmp(&b.len()).then_with(|| a.cmp(b)) {
            Ordering::Greater => return true,
            Ordering::Less => return false,
            Ordering::Equal => {}
        }
    }
    prerelease
}

pub fn cli_asset() -> String {
    let target = Target::current();
    format!(
        "vsm-{}-{}{}",
        target.os,
        target.arch,
        std::env::consts::EXE_SUFFIX
    )
}

pub fn gui_asset() -> Fallible<String> {
    let target = Target::current();
    match target.os.as_str() {
        "darwin" => Ok("vsm-gui-macos-universal.zip".into()),
        "windows" | "linux" if target.arch == "amd64" => Ok(format!(
            "vsm-gui-{}-amd64{}",
            target.os,
            std::env::consts::EXE_SUFFIX
        )),
        "windows" | "linux" => bail!("此平台尚无原生 GUI 更新包"),
        _ => bail!("不支持的 GUI 平台"),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Component {
    Cli,
    Gui,
}

impl Client {
    /// Stage and validate all components before replacing the installed files.
    pub fn apply(
        &self,
        ctx: &Context,
        info: &Info,
        executable: &Path,
        with_gui: bool,
    ) -> Fallible<Result> {
        self.apply_update(ctx, info, executable, with_gui, None)
    }

    /// Update a GUI executable even if it has been renamed by the user.
    pub fn apply_gui(&self, ctx: &Context, info: &Info, executable: &Path) -> Fallible<Result> {
        self.apply_update(ctx, info, executable, true, Some(Component::Gui))
    }

    fn apply_update(
        &self,
        ctx: &Context,
        info: &Info,
        executable: &Path,
        with_gui: bool,
        component: Option<Component>,
    ) -> Fallible<Result> {
        let finish = vsm_logging::start(
            "updater",
            "apply",
            [
                ("version".into(), json!(info.latest)),
                ("gui".into(), json!(with_gui)),
            ]
            .into(),
        );
        let mut op = Operation::default();
        let result = (|| {
            ensure!(
                stable_version(&info.latest) && newer(&info.latest, &info.current),
                "目标版本不比当前版本新，拒绝降级或重复替换"
            );
            ctx.remaining()?;
            let exe = fs::canonicalize(executable)?;
            #[cfg(target_os = "macos")]
            {
                if let Some(bundle) = macos::mac_bundle(&exe) {
                    let asset = self.resolve_asset(ctx, info, "vsm-gui-macos-universal.zip")?;
                    op.asset.clone_from(&asset.name);
                    op.size = asset.size;
                    op.total = asset.size;
                    op.file_index = 1;
                    op.file_count = 1;
                    return self.apply_bundle(ctx, &mut op, info, &asset, bundle);
                }
                ensure!(!with_gui, "macOS GUI 使用完整 VSM.app 更新；请在应用中检查更新，独立 CLI 可运行 vsm update");
            }
            let parent = exe.parent().context("程序没有父目录")?;
            let stage = Builder::new()
                .prefix(".vsm-update-")
                .tempdir_in(parent)
                .context("程序目录不可写（请更新可写位置的副本）")?;
            let _lock = acquire_update_lock(parent).context("已有更新任务或目录不可写")?;
            let cli_name = format!("vsm{}", std::env::consts::EXE_SUFFIX);
            let gui_name = format!("vsm-gui{}", std::env::consts::EXE_SUFFIX);
            let is_gui = matches!(component, Some(Component::Gui))
                || exe
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("vsm-gui"));
            let plans = if is_gui {
                #[cfg(target_os = "macos")]
                bail!("macOS GUI 使用完整 VSM.app 更新；请在应用中检查更新，独立 CLI 可运行 vsm update");
                #[cfg(not(target_os = "macos"))]
                {
                    let cli = parent.join(&cli_name);
                    vec![
                        (exe.clone(), gui_asset()?, Component::Gui),
                        (cli, cli_asset(), Component::Cli),
                    ]
                }
            } else {
                let mut plans = vec![(exe.clone(), cli_asset(), Component::Cli)];
                if with_gui {
                    let asset = gui_asset()?;
                    plans.push((
                        adjacent_gui(parent, &gui_name, &asset),
                        asset,
                        Component::Gui,
                    ));
                }
                plans
            };

            let mut resolved = Vec::with_capacity(plans.len());
            for (target, name, component) in plans {
                let asset = self.resolve_asset(ctx, info, &name)?;
                op.total += asset.size;
                resolved.push((target, asset, component));
            }
            op.file_count = resolved.len();
            let mut items = Vec::with_capacity(resolved.len());
            for (index, (target, asset, component)) in resolved.into_iter().enumerate() {
                op.asset.clone_from(&asset.name);
                op.size = asset.size;
                op.file_index = index + 1;
                let staged = stage
                    .path()
                    .join(format!("new-{index}{}", std::env::consts::EXE_SUFFIX));
                self.download_resolved(ctx, &mut op, info, &asset, &staged)?;
                self.report(
                    &op,
                    Progress {
                        stage: "validating",
                        downloaded: op.size,
                        ..Progress::default()
                    },
                );
                validate_binary(ctx, &staged, component, &info.latest)?;
                op.completed += op.size;
                items.push(Replacement { target, staged });
            }
            ctx.remaining()?;
            self.stage(&op, "replacing");
            ctx.remaining()?;
            replace_files(&info.latest, stage.path(), &items)
        })();
        finish(result.as_ref().err());
        self.stage(&op, if result.is_ok() { "done" } else { "failed" });
        result
    }
}

pub(crate) struct Replacement {
    pub target: PathBuf,
    pub staged: PathBuf,
}

pub(crate) fn adjacent_gui(parent: &Path, canonical: &str, asset: &str) -> PathBuf {
    [canonical, asset]
        .into_iter()
        .map(|name| parent.join(name))
        .find(|entry| fs::symlink_metadata(entry).is_ok())
        .unwrap_or_else(|| parent.join(canonical))
}

fn regular_target(target: &Path) -> Fallible<bool> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => bail!("更新目标必须是普通文件: {}", target.display()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

pub(crate) fn replace_files(
    version: &str,
    stage: &Path,
    items: &[Replacement],
) -> Fallible<Result> {
    for item in items {
        regular_target(&item.target)?;
    }
    let mut completed = Vec::with_capacity(items.len());
    let mut updated = Vec::with_capacity(items.len());
    let stage_name = stage
        .file_name()
        .context("暂存目录没有名称")?
        .to_string_lossy();
    let install = (|| {
        for (index, item) in items.iter().enumerate() {
            let mut backup = None;
            if regular_target(&item.target)? {
                let mut name = item
                    .target
                    .file_name()
                    .context("更新目标没有文件名")?
                    .to_os_string();
                name.push(format!(".old-{stage_name}-{index}"));
                let path = item.target.with_file_name(name);
                ensure!(!path.exists(), "旧程序备份已存在: {}", path.display());
                fs::rename(&item.target, &path)
                    .with_context(|| format!("无法备份旧程序 {}", item.target.display()))?;
                backup = Some(path);
            }
            completed.push((&item.target, backup));
            fs::rename(&item.staged, &item.target).context("替换程序失败")?;
            updated.push(item.target.clone());
        }
        Ok(())
    })();
    if let Err(mut cause) = install {
        for (target, backup) in completed.into_iter().rev() {
            if let Err(err) = fs::remove_file(target) {
                if err.kind() != io::ErrorKind::NotFound {
                    cause = cause.context(format!("回滚删除失败 {}: {err}", target.display()));
                }
            }
            if let Some(backup) = backup {
                if let Err(err) = fs::rename(&backup, target) {
                    cause = cause.context(format!("旧文件保留在 {}: {err}", backup.display()));
                }
            }
        }
        return Err(cause);
    }
    let backups = completed
        .into_iter()
        .filter_map(|(_, backup)| backup)
        .filter(|path| fs::remove_file(path).is_err())
        .collect();
    Ok(Result {
        version: version.into(),
        updated,
        backups,
        restart_required: true,
    })
}

pub(crate) fn validate_binary(
    ctx: &Context,
    file: &Path,
    component: Component,
    version: &str,
) -> Fallible<()> {
    let data = fs::read(file)?;
    let binary =
        object::File::parse(data.as_slice()).context("下载的程序不是有效 Rust 可执行文件")?;
    ensure!(
        binary.kind() == ObjectKind::Executable
            || (binary.format() == BinaryFormat::Elf
                && binary.kind() == ObjectKind::Dynamic
                && binary.entry() != 0),
        "下载的程序不是有效 Rust 可执行文件"
    );
    let format_matches = matches!(
        (vsm_plugin::go_os(), binary.format()),
        ("linux", BinaryFormat::Elf)
            | ("darwin", BinaryFormat::MachO)
            | ("windows", BinaryFormat::Pe)
    );
    let arch_matches = matches!(
        (vsm_plugin::go_arch(), binary.architecture()),
        ("amd64", Architecture::X86_64)
            | ("arm64", Architecture::Aarch64)
            | ("386", Architecture::I386)
    );
    ensure!(
        format_matches && arch_matches,
        "下载的程序平台不匹配: {:?}/{:?}",
        binary.format(),
        binary.architecture()
    );
    if matches!(component, Component::Cli) {
        verify_cli_version(ctx, file, version)?;
    }
    Ok(())
}

fn verify_cli_version(ctx: &Context, file: &Path, version: &str) -> Fallible<()> {
    let (status, output) = command_output(
        ctx,
        file,
        &["version".as_ref()],
        Duration::from_secs(5),
        false,
    )
    .context("新版 CLI 版本验证失败")?;
    ensure!(
        status.success() && output.trim() == format!("vsm {version}"),
        "新版 CLI 版本验证失败: {status}（输出 {:.200}）",
        output
    );
    Ok(())
}

fn command_output(
    ctx: &Context,
    file: &Path,
    args: &[&OsStr],
    timeout: Duration,
    combined: bool,
) -> Fallible<(ExitStatus, String)> {
    let timeout = Instant::now() + ctx.remaining()?.min(timeout);
    let mut output = tempfile::tempfile()?;
    let stderr = if combined {
        Stdio::from(output.try_clone()?)
    } else {
        Stdio::null()
    };
    let mut command = Command::new(file);
    hide_console(&mut command);
    let mut child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(stderr)
        .spawn()?;
    let status = loop {
        let check = ctx.remaining().and_then(|_| {
            ensure!(Instant::now() < timeout, "context deadline exceeded");
            Ok(child.try_wait()?)
        });
        match check {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        }
    };
    output.rewind()?;
    let mut data = Vec::new();
    output.take(4096).read_to_end(&mut data)?;
    Ok((status, String::from_utf8_lossy(&data).into_owned()))
}
