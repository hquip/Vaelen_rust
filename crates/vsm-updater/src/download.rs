//! Port of `internal/updater/download.go` (piece 10).

use crate::{progress::Operation, updater::API, Asset, Client, Context, Info, Progress};
use anyhow::{anyhow, bail, ensure, Result};
use reqwest::{header, StatusCode};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    ops::Range,
    path::Path,
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub(crate) struct DownloadConfig {
    pub idle: Duration,
    pub parallel_from: usize,
    pub connections: usize,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(15),
            parallel_from: 8 << 20,
            connections: 4,
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ResponseError {
    #[error("下载源未正确支持分块")]
    Range,
    #[error("更新包响应无效: {0}")]
    Invalid(&'static str),
}

struct Transfer<'a> {
    client: &'a Client,
    context: &'a Context,
    op: &'a Operation,
    asset: &'a Asset,
    mirrors: &'a [String],
    resolved: Option<(String, &'static str)>,
    started: Instant,
    connections: usize,
    progress: Mutex<(u64, Instant)>,
}

impl Transfer<'_> {
    fn report(
        &self,
        stage: &'static str,
        delta: i64,
        attempt: usize,
        source: &'static str,
        force: bool,
    ) {
        let mut progress = self.progress.lock().unwrap();
        let (previous, last) = *progress;
        progress.0 = previous.saturating_add_signed(delta);
        if force
            || previous == 0
            || last.elapsed() >= Duration::from_millis(150)
            || progress.0 == self.asset.size
        {
            progress.1 = Instant::now();
            self.client.report(
                self.op,
                Progress {
                    stage,
                    asset: self.asset.name.clone(),
                    downloaded: progress.0,
                    total: self.asset.size,
                    bytes_per_second: progress.0 as f64
                        / self.started.elapsed().as_secs_f64().max(0.001),
                    attempt,
                    source,
                    connections: self.connections,
                    ..Progress::default()
                },
            );
        }
    }

    fn route(&self, attempt: usize) -> (String, &'static str) {
        let official = || (self.asset.url.clone(), "github");
        let api = || (format!("{API}/assets/{}", self.asset.id), "github-api");
        if !self.mirrors.is_empty() {
            if let Some(resolved) = self.resolved.as_ref().filter(|_| attempt == 1) {
                return resolved.clone();
            }
            if let Some(url) = self.mirrors.get(attempt - 1) {
                return (url.clone(), "cn-mirror");
            }
            return if self.asset.id > 0 { api() } else { official() };
        }
        if attempt % 2 == 0 && self.asset.id > 0 {
            return api();
        }
        self.resolved
            .as_ref()
            .map_or_else(official, |(url, _)| (url.clone(), "github-cdn"))
    }

    fn fetch(
        &self,
        data: &mut [u8],
        range: Range<usize>,
        ranged: bool,
        allow_full: bool,
    ) -> Result<(bool, String, &'static str)> {
        let mut pos = range.start;
        let mut end = range.end;
        let mut last = anyhow!("unexpected EOF");
        for attempt in 1..=3 {
            let remaining = self.context.remaining()?;
            let (url, source) = self.route(attempt);
            self.report(
                if attempt == 1 {
                    "connecting"
                } else {
                    "retrying"
                },
                0,
                attempt,
                source,
                true,
            );
            let mut request = self.client.request(&self.client.http, &url);
            if remaining < self.client.config.idle {
                request = request.timeout(remaining);
            }
            if source == "github-api" {
                request = request.header(header::ACCEPT, "application/octet-stream");
            }
            if ranged || pos > range.start {
                request = request.header(header::RANGE, format!("bytes={pos}-{}", end - 1));
            }
            let result = (|| {
                let mut response = request.send()?;
                let whole = match response.status() {
                    StatusCode::OK if allow_full => {
                        if pos > 0 {
                            self.report("downloading", -(pos as i64), attempt, source, true);
                        }
                        pos = 0;
                        end = self.asset.size as usize;
                        true
                    }
                    StatusCode::OK => return Err(ResponseError::Range.into()),
                    StatusCode::PARTIAL_CONTENT => {
                        let expected = format!("bytes {pos}-{}/{}", end - 1, self.asset.size);
                        if response
                            .headers()
                            .get(header::CONTENT_RANGE)
                            .and_then(|v| v.to_str().ok())
                            != Some(expected.as_str())
                        {
                            return Err(ResponseError::Range.into());
                        }
                        false
                    }
                    other => bail!("GitHub 下载返回 HTTP {}", other.as_u16()),
                };
                if response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|value| value.to_ascii_lowercase().contains("application/json"))
                {
                    return Err(ResponseError::Invalid("官方接口返回了元数据而非安装包").into());
                }
                if response
                    .content_length()
                    .is_some_and(|len| len != (end - pos) as u64)
                {
                    return Err(ResponseError::Invalid("响应长度与所请求区间不符").into());
                }

                self.report("downloading", 0, attempt, source, true);
                while pos < end {
                    self.context.remaining()?;
                    let read_end = end.min(pos + (32 << 10));
                    let n = response.read(&mut data[pos - range.start..read_end - range.start])?;
                    if n == 0 {
                        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
                    }
                    pos += n;
                    self.report("downloading", n as i64, attempt, source, false);
                }
                let mut extra = [0];
                if response.read(&mut extra)? != 0 {
                    return Err(ResponseError::Invalid("更新包响应超出区间").into());
                }
                self.context.remaining()?;
                Ok((
                    whole || (range.start == 0 && end == self.asset.size as usize),
                    response.url().to_string(),
                    source,
                ))
            })();
            match result {
                Ok(ok) => return Ok(ok),
                Err(err) => {
                    self.context.remaining()?;
                    if err.is::<ResponseError>() && source != "cn-mirror" {
                        return Err(err);
                    }
                    vsm_logging::record(
                        "warn",
                        "updater",
                        "download.retry",
                        [
                            ("asset".into(), json!(self.asset.name)),
                            ("attempt".into(), json!(attempt)),
                            ("source".into(), json!(source)),
                            ("retained_bytes".into(), json!(pos - range.start)),
                        ]
                        .into(),
                    );
                    last = err;
                    // If framing failed after all bytes arrived, retry the same range.
                    if pos == end {
                        self.report(
                            "downloading",
                            -((pos - range.start) as i64),
                            attempt,
                            source,
                            true,
                        );
                        pos = range.start;
                        end = range.end;
                    }
                }
            }
        }
        Err(last.context("更新包下载失败（3 次，检查代理或网络）"))
    }
}

impl Client {
    #[cfg(test)]
    pub(crate) fn download(
        &self,
        ctx: &Context,
        op: &mut Operation,
        info: &Info,
        name: &str,
        dest: &Path,
    ) -> Result<()> {
        let asset = self.resolve_asset(ctx, info, name)?;
        self.download_resolved(ctx, op, info, &asset, dest)
    }

    pub(crate) fn download_resolved(
        &self,
        ctx: &Context,
        op: &mut Operation,
        info: &Info,
        asset: &Asset,
        dest: &Path,
    ) -> Result<()> {
        let name = asset.name.as_str();
        let want = self.checksum(ctx, info, asset)?;
        self.stage(op, "routing");
        let network = (self.network_policy)(asset);
        op.network = network.source;
        vsm_logging::record(
            "info",
            "updater",
            "download.route",
            [
                ("asset".into(), json!(name)),
                ("network".into(), json!(op.network)),
                ("domestic_sources".into(), json!(network.mirrors.len())),
            ]
            .into(),
        );
        let mut data = self.download_asset(ctx, op, asset, &network.mirrors)?;
        let verify = || {
            self.report(
                op,
                Progress {
                    stage: "verifying",
                    downloaded: asset.size,
                    ..Progress::default()
                },
            )
        };
        verify();
        let mut hash = sha256(&data);
        if hash != want && !network.mirrors.is_empty() {
            vsm_logging::record(
                "warn",
                "updater",
                "download.mirror.rejected",
                [
                    ("asset".into(), json!(name)),
                    ("reason".into(), json!("SHA256")),
                ]
                .into(),
            );
            self.stage(op, "official-fallback");
            data = self.download_asset(ctx, op, asset, &[])?;
            verify();
            hash = sha256(&data);
        }
        ensure!(hash == want, "{name} SHA256 校验失败，旧程序未更改");
        ctx.remaining()?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o755);
        }
        options.open(dest)?.write_all(&data)?;
        Ok(())
    }

    fn checksum(&self, ctx: &Context, info: &Info, asset: &Asset) -> Result<String> {
        if !asset.digest.is_empty() {
            return digest_value(&asset.digest);
        }
        let sidecar = format!("{}.sha256", asset.name);
        let name = if info.assets.iter().any(|entry| entry.name == sidecar) {
            sidecar.as_str()
        } else {
            "SHA256SUMS"
        };
        let manifest = info.asset(name)?;
        let data = self.get(ctx, &manifest.url, 64 << 10)?;
        if !manifest.digest.is_empty() {
            ensure!(
                sha256(&data) == digest_value(&manifest.digest)?,
                "{name} 校验失败"
            );
        }
        let text = String::from_utf8_lossy(&data);
        let mut matching = text.lines().filter_map(|line| {
            let mut fields = line.split_whitespace();
            let hash = fields.next()?;
            let file = fields.next()?;
            (fields.next().is_none() && file.strip_prefix('*').unwrap_or(file) == asset.name)
                .then_some(hash)
        });
        let hash = matching
            .next()
            .ok_or_else(|| anyhow!("发布方未提供 {} 的 SHA256；停止更新", asset.name))?;
        ensure!(matching.next().is_none(), "重复校验记录");
        digest_value(&format!("sha256:{hash}"))
    }

    fn download_asset(
        &self,
        ctx: &Context,
        op: &Operation,
        asset: &Asset,
        mirrors: &[String],
    ) -> Result<Vec<u8>> {
        ctx.remaining()?;
        let size = asset.size as usize;
        let mut data = vec![0; size];
        let mut transfer = Transfer {
            client: self,
            context: ctx,
            op,
            asset,
            mirrors,
            resolved: None,
            started: Instant::now(),
            connections: 1,
            progress: Mutex::new((0, Instant::now())),
        };
        if size < self.config.parallel_from || size < 2 || self.config.connections == 1 {
            transfer.fetch(&mut data, 0..size, false, true)?;
            return Ok(data);
        }
        let (whole, resolved, source) = transfer.fetch(&mut data, 0..1, true, true)?;
        if whole {
            return Ok(data);
        }
        transfer.resolved = Some((resolved, source));
        let count = self.config.connections.min(size - 1);
        transfer.connections = count;
        transfer.report("parallel", 0, 1, "github", true);
        let transfer_ref = &transfer;
        let result = thread::scope(|scope| {
            let mut workers = Vec::with_capacity(count);
            let mut remaining_data = &mut data[1..];
            for i in 0..count {
                let start = 1 + i * (size - 1) / count;
                let end = 1 + (i + 1) * (size - 1) / count;
                let (chunk, rest) = remaining_data.split_at_mut(end - start);
                remaining_data = rest;
                workers
                    .push(scope.spawn(move || transfer_ref.fetch(chunk, start..end, true, false)));
            }
            let mut errors = workers
                .into_iter()
                .filter_map(|worker| worker.join().unwrap().err())
                .collect::<Vec<_>>();
            if errors.iter().any(|err| {
                matches!(
                    err.downcast_ref::<ResponseError>(),
                    Some(ResponseError::Range)
                )
            }) {
                Ok(true)
            } else if let Some(err) = errors.pop() {
                Err(err)
            } else {
                Ok(false)
            }
        })?;
        if result {
            transfer.connections = 1;
            let received = transfer.progress.get_mut().unwrap().0;
            vsm_logging::record(
                "warn",
                "updater",
                "download.range.fallback",
                [("asset".into(), json!(asset.name))].into(),
            );
            transfer.report("fallback", -(received as i64), 1, "github", true);
            transfer.fetch(&mut data, 0..size, false, true)?;
        }
        Ok(data)
    }
}

fn digest_value(value: &str) -> Result<String> {
    let sum = value
        .strip_prefix("sha256:")
        .ok_or_else(|| anyhow!("缺少 SHA256 摘要"))?;
    ensure!(
        sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()),
        "无效 SHA256 摘要"
    );
    Ok(sum.to_ascii_lowercase())
}

pub(crate) fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
