//! Port of `internal/core/download.go` (piece 5).
//!
//! 下载子系统：支持分块并行下载（HTTP Range）、进度回报、失败重试与 sha256/sha512 校验。
//! 服务器不支持 Range 或无 Content-Length 时，自动回退为单连接流式下载。

use anyhow::{anyhow, bail, Result};
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_MATCH, RANGE,
    USER_AGENT,
};
use reqwest::StatusCode;
use sha2::{Digest, Sha256, Sha512};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;
use vsm_logging::Fields;

use crate::installer::ProgressFn;
use crate::safety::validate_component;

pub(crate) const DL_ATTEMPTS: usize = 3;
pub(crate) const DL_CONNECTIONS: usize = 4;
pub(crate) const DL_MIN_PARALLEL: i64 = 8 << 20; // 小于 8MB 不分块，避免徒增连接开销
pub(crate) const DL_MAX_BYTES: i64 = 8 << 30;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadIntegrity {
    pub format: String,
    pub sha256: String,
    pub sha512: String,
    pub size: i64,
}

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("下载完整性检查失败: {0}")]
    Integrity(String),
    #[error("invalid range response")]
    InvalidRange,
    #[error("HTTP {0}")]
    Http(u16),
    #[error("download canceled")]
    Canceled,
    #[error(transparent)]
    Disk(#[from] io::Error),
}

fn is_disk_error(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<DownloadError>(),
        Some(DownloadError::Disk(_))
    )
}

pub(crate) fn retryable_download(err: &anyhow::Error) -> bool {
    if let Some(dl) = err.downcast_ref::<DownloadError>() {
        return match dl {
            DownloadError::Integrity(_)
            | DownloadError::InvalidRange
            | DownloadError::Canceled
            | DownloadError::Disk(_) => false,
            DownloadError::Http(status) => *status == 408 || *status == 429 || *status >= 500,
        };
    }
    true
}

fn emit(progress: Option<ProgressFn<'_>>, msg: &str) {
    if let Some(f) = progress {
        f(msg);
    }
}

pub fn download_candidates(
    candidates: &[String],
    dir: &Path,
    base: &str,
    progress: Option<ProgressFn<'_>>,
    integrity: &DownloadIntegrity,
) -> Result<PathBuf> {
    let mut last: Option<anyhow::Error> = None;
    for (n, candidate) in candidates.iter().enumerate() {
        if n > 0 {
            emit(
                progress,
                "镜像下载失败，回退官方原始包（保持同一版本和 SHA256）",
            );
        }
        emit(progress, &format!("下载 {candidate}"));
        match download_resolve(candidate, dir, base, progress, integrity) {
            Ok(path) => return Ok(path),
            Err(err) => {
                if is_disk_error(&err) {
                    return Err(err);
                }
                last = Some(err);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("没有可用下载源")))
}

/// 下载 url（自动跟随重定向），按内容魔数决定压缩格式扩展名，
/// 保存为 `dir/<base>-<rand><ext>`。失败自动重试。
pub fn download_resolve(
    url: &str,
    dir: &Path,
    base: &str,
    progress: Option<ProgressFn<'_>>,
    integrity: &DownloadIntegrity,
) -> Result<PathBuf> {
    let mut fields = Fields::new();
    fields.insert("url".into(), serde_json::Value::String(url.to_owned()));
    let finish = vsm_logging::start("download", "archive", fields);

    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 1..=DL_ATTEMPTS {
        if attempt > 1 {
            if let Some(ref e) = last_err {
                emit(
                    progress,
                    &format!("下载失败，第 {attempt}/{DL_ATTEMPTS} 次重试：{e}"),
                );
            }
            thread::sleep(Duration::from_secs(attempt as u64));
        }
        match download_once(url, dir, base, progress, integrity) {
            Ok(path) => {
                finish(None);
                return Ok(path);
            }
            Err(err) => {
                let mut f = Fields::new();
                f.insert("attempt".into(), serde_json::json!(attempt));
                f.insert("error".into(), serde_json::Value::String(err.to_string()));
                f.insert("url".into(), serde_json::Value::String(url.to_owned()));
                vsm_logging::record("warn", "download", "attempt.failed", f);
                let retry = retryable_download(&err);
                last_err = Some(err);
                if !retry {
                    break;
                }
            }
        }
    }
    let err = last_err
        .map(|e| {
            if is_disk_error(&e) {
                e
            } else {
                e.context("下载失败")
            }
        })
        .unwrap_or_else(|| anyhow!("下载失败"));
    finish(Some(&err));
    Err(err)
}

struct RemoveOnDrop {
    path: Option<PathBuf>,
}

impl RemoveOnDrop {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn create_partial_file(dir: &Path, base: &str) -> Result<PathBuf> {
    fs::create_dir_all(dir).map_err(DownloadError::Disk)?;
    for _ in 0..32 {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|e| anyhow!("random error: {e}"))?;
        let token = hex::encode(bytes);
        let candidate = dir.join(format!(".{base}-{token}.partial"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                drop(f);
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(DownloadError::Disk(e).into()),
        }
    }
    Err(DownloadError::Disk(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to create partial download file",
    ))
    .into())
}

pub(crate) fn download_once(
    url: &str,
    dir: &Path,
    base: &str,
    progress: Option<ProgressFn<'_>>,
    integrity: &DownloadIntegrity,
) -> Result<PathBuf> {
    if !integrity.sha256.is_empty() {
        let decoded = hex::decode(&integrity.sha256);
        if decoded.map_or(true, |d| d.len() != 32) {
            return Err(DownloadError::Integrity("invalid publisher SHA256".into()).into());
        }
    }
    if !integrity.sha512.is_empty() {
        let decoded = hex::decode(&integrity.sha512);
        if decoded.map_or(true, |d| d.len() != 64) {
            return Err(DownloadError::Integrity("invalid publisher SHA512".into()).into());
        }
    }
    if integrity.size < 0 || integrity.size > DL_MAX_BYTES {
        return Err(DownloadError::Integrity("invalid publisher size".into()).into());
    }

    vsm_netcfg::validate_url(url)?;
    validate_component(base)?;
    emit(progress, "连接下载源并探测分块支持…");
    let (final_url, mut size, accept_ranges, mut etag) = probe(url);
    if integrity.size > 0 {
        if size > 0 && size != integrity.size {
            return Err(DownloadError::Integrity(format!(
                "下载源大小 {size}，与官方 {} 不符",
                integrity.size
            ))
            .into());
        }
        size = integrity.size;
    }
    if size > DL_MAX_BYTES {
        bail!("download exceeds size limit");
    }

    let dest = create_partial_file(dir, base)?;
    let mut guard = RemoveOnDrop::new(dest.clone());

    let mut done = false;
    let strong_etag = !etag.is_empty() && !etag.starts_with("W/");
    if accept_ranges
        && size >= DL_MIN_PARALLEL
        && (strong_etag || !integrity.sha256.is_empty() || !integrity.sha512.is_empty())
    {
        if !strong_etag {
            etag.clear();
        }
        emit(
            progress,
            &format!(
                "启用 {DL_CONNECTIONS} 连接分块下载（{}）",
                human_bytes(size)
            ),
        );
        match download_parallel(&final_url, &dest, size, DL_CONNECTIONS, progress, &etag) {
            Ok(()) => done = true,
            Err(err) => {
                let mut f = Fields::new();
                f.insert("error".into(), serde_json::Value::String(err.to_string()));
                vsm_logging::record("warn", "download", "parallel.fallback", f);
                emit(progress, &format!("并行下载失败，回退单连接：{err}"));
            }
        }
    }
    if !done {
        download_stream(&final_url, &dest, size, progress)?;
    }

    if !integrity.sha256.is_empty() {
        emit(progress, "校验 sha256 …");
        verify_checksum(&dest, &integrity.sha256)?;
        emit(progress, "校验通过");
    }
    if !integrity.sha512.is_empty() {
        emit(progress, "校验 sha512 …");
        verify_sha512(&dest, &integrity.sha512)?;
        emit(progress, "校验通过");
    }

    // 用内容魔数纠正扩展名，确保 extract 用对解压器。
    let mut sniff = sniff_archive_ext(&dest);
    if integrity.format == "binary"
        && (!integrity.sha256.is_empty() || !integrity.sha512.is_empty())
    {
        if !sniff_native_binary(&dest) {
            bail!("download is not a native executable");
        }
        sniff = ".bin";
    }
    if sniff.is_empty() {
        bail!("download is not a supported archive (possible HTML/error response)");
    }

    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("invalid partial filename"))?;
    let stem = file_name
        .strip_prefix('.')
        .unwrap_or(file_name)
        .strip_suffix(".partial")
        .unwrap_or(file_name);
    let final_dest = dir.join(format!("{stem}{sniff}"));
    fs::rename(&dest, &final_dest).map_err(DownloadError::Disk)?;
    guard.disarm();
    Ok(final_dest)
}

/// 读取文件头部魔数判断压缩格式，返回 `.zip` / `.tar.gz` / `.tar.xz`；无法判断返回 `""`。
pub(crate) fn sniff_archive_ext(path: &Path) -> &'static str {
    let Ok(mut f) = File::open(path) else {
        return "";
    };
    let mut buf = [0u8; 6];
    let n = read_up_to(&mut f, &mut buf);
    let b = &buf[..n];
    if b.len() >= 2 && b[0] == 0x50 && b[1] == 0x4B {
        ".zip"
    } else if b.len() >= 2 && b[0] == 0x1F && b[1] == 0x8B {
        ".tar.gz"
    } else if b.len() >= 6 && b[..6] == [0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00] {
        ".tar.xz"
    } else {
        ""
    }
}

pub(crate) fn sniff_native_binary(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut b = [0u8; 4];
    if f.read_exact(&mut b).is_err() {
        return false;
    }
    (b[0] == b'M' && b[1] == b'Z')
        || b == [0x7f, b'E', b'L', b'F']
        || b == [0xcf, 0xfa, 0xed, 0xfe]
        || b == [0xfe, 0xed, 0xfa, 0xcf]
        || b == [0xca, 0xfe, 0xba, 0xbe]
}

fn read_up_to(r: &mut impl Read, buf: &mut [u8]) -> usize {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    total
}

fn response_content_length(resp: &vsm_netcfg::Response) -> i64 {
    resp.headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(-1)
}

fn header_str<'a>(resp: &'a vsm_netcfg::Response, name: &str) -> &'a str {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// Use a one-byte range when HEAD is missing or omits range support. Never
/// buffer a whole JDK just to discover its size or range capability.
pub(crate) fn probe(raw: &str) -> (String, i64, bool, String) {
    let mut final_url = raw.to_owned();
    let mut size: i64 = -1;
    let mut accept_ranges = false;
    let mut etag = String::new();
    let client = vsm_netcfg::client(Duration::from_secs(15));

    if let Ok(resp) = client
        .head(raw)
        .header(USER_AGENT, "vsm")
        .header(ACCEPT_ENCODING, "identity")
        .send()
    {
        if resp.status() == StatusCode::OK {
            final_url = resp.url().as_str().to_owned();
            size = response_content_length(&resp);
            etag = resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            accept_ranges = header_str(&resp, "accept-ranges").eq_ignore_ascii_case("bytes");
        }
        drop(resp);
        if accept_ranges && size > 0 {
            client.close_idle_connections();
            return (final_url, size, accept_ranges, etag);
        }
    }

    if let Ok(mut resp) = client
        .get(raw)
        .header(USER_AGENT, "vsm")
        .header(ACCEPT_ENCODING, "identity")
        .header(RANGE, "bytes=0-0")
        .send()
    {
        final_url = resp.url().as_str().to_owned();
        let status = resp.status();
        let cl = response_content_length(&resp);
        let resp_etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        if status == StatusCode::PARTIAL_CONTENT {
            let cr = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            if let Some(rest) = cr.strip_prefix("bytes 0-0/") {
                if let Ok(total) = rest.parse::<i64>() {
                    let mut body = Vec::new();
                    let read_ok = resp.by_ref().take(2).read_to_end(&mut body).is_ok();
                    if read_ok && total > 0 && body.len() == 1 && (cl < 0 || cl == 1) {
                        drop(resp);
                        client.close_idle_connections();
                        return (final_url, total, true, resp_etag);
                    }
                }
            }
        } else if status == StatusCode::OK {
            drop(resp);
            client.close_idle_connections();
            return (final_url, cl, false, resp_etag);
        }
    }

    client.close_idle_connections();
    (final_url, size, accept_ranges, etag)
}

fn download_stream(
    url: &str,
    dest: &Path,
    mut size: i64,
    progress: Option<ProgressFn<'_>>,
) -> Result<()> {
    let client = vsm_netcfg::client(Duration::from_secs(30 * 60));
    let mut resp = client
        .get(url)
        .header(USER_AGENT, "vsm")
        .header(ACCEPT_ENCODING, "identity")
        .send()?;
    let status = resp.status();
    if status != StatusCode::OK {
        client.close_idle_connections();
        return Err(DownloadError::Http(status.as_u16()).into());
    }
    let resp_cl = response_content_length(&resp);
    if size <= 0 {
        size = resp_cl;
    }
    if size > DL_MAX_BYTES || (size > 0 && resp_cl >= 0 && size != resp_cl) {
        client.close_idle_connections();
        bail!("download length changed or exceeds limit");
    }
    let mut out = File::create(dest).map_err(DownloadError::Disk)?;
    let cw = CountingWriter::new(size, "下载中", progress);
    let mut limited = resp.by_ref().take((DL_MAX_BYTES + 1) as u64);
    let mut buf = [0u8; 32 * 1024];
    let mut total_written: i64 = 0;
    loop {
        let n = match limited.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                drop(out);
                client.close_idle_connections();
                return Err(e.into());
            }
        };
        out.write_all(&buf[..n]).map_err(DownloadError::Disk)?;
        total_written += n as i64;
        cw.add(n as i64);
    }
    out.flush().map_err(DownloadError::Disk)?;
    drop(out);
    client.close_idle_connections();
    if total_written > DL_MAX_BYTES || (size >= 0 && total_written != size) {
        bail!("download size mismatch: got {total_written}, expected {size}");
    }
    cw.finish();
    Ok(())
}

struct ActiveWriters {
    count: AtomicUsize,
    mu: Mutex<()>,
    cv: Condvar,
}

impl ActiveWriters {
    fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            mu: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    fn enter(&self) -> WriterGuard<'_> {
        self.count.fetch_add(1, Ordering::SeqCst);
        WriterGuard { owner: self }
    }

    fn wait_zero(&self) {
        let mut guard = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        while self.count.load(Ordering::SeqCst) > 0 {
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct WriterGuard<'a> {
    owner: &'a ActiveWriters,
}

impl Drop for WriterGuard<'_> {
    fn drop(&mut self) {
        if self.owner.count.fetch_sub(1, Ordering::SeqCst) == 1 {
            let _guard = self.owner.mu.lock().unwrap_or_else(|e| e.into_inner());
            self.owner.cv.notify_all();
        }
    }
}

pub(crate) fn download_parallel(
    url: &str,
    dest: &Path,
    size: i64,
    conns: usize,
    progress: Option<ProgressFn<'_>>,
    etag: &str,
) -> Result<()> {
    if size <= 0 || size > DL_MAX_BYTES || conns == 0 || (conns as i64) > size {
        bail!("invalid download range layout");
    }
    let out = File::create(dest).map_err(DownloadError::Disk)?;
    out.set_len(size as u64).map_err(DownloadError::Disk)?;
    drop(out);

    let client =
        vsm_netcfg::client(Duration::from_secs(30 * 60)).with_idle_timeout(Duration::from_secs(60));
    let canceled = Arc::new(AtomicBool::new(false));
    let writers = Arc::new(ActiveWriters::new());
    let (progress_tx, progress_rx) = mpsc::channel::<String>();
    let (done_tx, done_rx) = mpsc::channel::<Result<()>>();

    let cw = Arc::new(CountingWriter::with_sender(size, "并行下载", progress_tx));
    let chunk = size / (conns as i64);

    let mut handles = Vec::with_capacity(conns);
    for i in 0..conns {
        let start = (i as i64) * chunk;
        let end = if i == conns - 1 {
            size - 1
        } else {
            start + chunk - 1
        };
        let client = client.clone();
        let url = url.to_owned();
        let dest = dest.to_path_buf();
        let etag = etag.to_owned();
        let canceled = Arc::clone(&canceled);
        let writers = Arc::clone(&writers);
        let cw = Arc::clone(&cw);
        let done_tx = done_tx.clone();
        handles.push(thread::spawn(move || {
            let res = download_chunk_with_client(
                &canceled, &writers, &client, &url, &dest, start, end, size, &cw, &etag,
            );
            if res.is_err() {
                canceled.store(true, Ordering::SeqCst);
            }
            let _ = done_tx.send(res);
        }));
    }
    drop(done_tx);

    let mut first_err: Option<anyhow::Error> = None;
    let mut completed = 0usize;
    while completed < conns {
        while let Ok(msg) = progress_rx.try_recv() {
            emit(progress, &msg);
        }
        match done_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(())) => completed += 1,
            Ok(Err(err)) => {
                canceled.store(true, Ordering::SeqCst);
                if first_err.is_none() {
                    first_err = Some(err);
                }
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    if let Some(err) = first_err {
        client.close_idle_connections();
        writers.wait_zero();
        let _ = fs::remove_file(dest);
        return Err(err);
    }

    for h in handles {
        let _ = h.join();
    }
    while let Ok(msg) = progress_rx.try_recv() {
        emit(progress, &msg);
    }
    client.close_idle_connections();
    cw.finish_to(progress);
    Ok(())
}

#[cfg(test)]
pub(crate) fn download_chunk(
    url: &str,
    dest: &Path,
    start: i64,
    end: i64,
    total: i64,
    cw: &CountingWriter<'_>,
    etag: &str,
) -> Result<()> {
    let client = vsm_netcfg::client(Duration::from_secs(30 * 60));
    let canceled = AtomicBool::new(false);
    let writers = ActiveWriters::new();
    let res = download_chunk_with_client(
        &canceled, &writers, &client, url, dest, start, end, total, cw, etag,
    );
    client.close_idle_connections();
    res
}

#[allow(clippy::too_many_arguments)]
fn download_chunk_with_client(
    canceled: &AtomicBool,
    writers: &ActiveWriters,
    client: &vsm_netcfg::Client,
    url: &str,
    dest: &Path,
    start: i64,
    end: i64,
    total: i64,
    cw: &CountingWriter<'_>,
    etag: &str,
) -> Result<()> {
    let mut offset = start;
    let mut last: Option<anyhow::Error> = None;
    for attempt in 1..=DL_ATTEMPTS {
        if canceled.load(Ordering::SeqCst) {
            return Err(DownloadError::Canceled.into());
        }
        match read_download_range(
            canceled, writers, client, url, dest, offset, end, total, cw, etag,
        ) {
            Ok(_) => return Ok(()),
            Err((n, err)) => {
                offset += n;
                let retry = offset <= end && retryable_download(&err);
                last = Some(err);
                if !retry {
                    break;
                }
                if attempt < DL_ATTEMPTS {
                    let mut f = Fields::new();
                    f.insert("offset".into(), serde_json::json!(offset));
                    f.insert("attempt".into(), serde_json::json!(attempt + 1));
                    if let Some(ref e) = last {
                        f.insert("error".into(), serde_json::Value::String(e.to_string()));
                    }
                    vsm_logging::record("warn", "download", "chunk.resume", f);
                    let delay = Duration::from_millis((attempt as u64) * 200);
                    let deadline = Instant::now() + delay;
                    while Instant::now() < deadline {
                        if canceled.load(Ordering::SeqCst) {
                            return Err(DownloadError::Canceled.into());
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
    }
    let received = offset - start;
    match last {
        Some(e) => Err(e.context(format!(
            "分块 {start}-{end} 下载失败（已接收 {received} 字节）"
        ))),
        None => bail!("分块 {start}-{end} 下载失败（已接收 {received} 字节）"),
    }
}

#[allow(clippy::too_many_arguments)]
fn read_download_range(
    canceled: &AtomicBool,
    writers: &ActiveWriters,
    client: &vsm_netcfg::Client,
    url: &str,
    dest: &Path,
    start: i64,
    end: i64,
    total: i64,
    cw: &CountingWriter<'_>,
    etag: &str,
) -> std::result::Result<i64, (i64, anyhow::Error)> {
    if canceled.load(Ordering::SeqCst) {
        return Err((0, DownloadError::Canceled.into()));
    }
    let mut req = client
        .get(url)
        .header(USER_AGENT, "vsm")
        .header(RANGE, format!("bytes={start}-{end}"))
        .header(ACCEPT_ENCODING, "identity");
    if !etag.is_empty() {
        req = req.header(IF_MATCH, etag);
    }
    let mut resp = req.send().map_err(|e| (0, e))?;
    if canceled.load(Ordering::SeqCst) {
        return Err((0, DownloadError::Canceled.into()));
    }
    let status = resp.status();
    if status != StatusCode::PARTIAL_CONTENT {
        return Err((0, DownloadError::Http(status.as_u16()).into()));
    }
    let want = end - start + 1;
    let encoding = resp
        .headers()
        .get(CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let content_range = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let resp_cl = response_content_length(&resp);
    let resp_etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let expected_cr = format!("bytes {start}-{end}/{total}");
    if content_range != expected_cr
        || (resp_cl >= 0 && resp_cl != want)
        || (!etag.is_empty() && !resp_etag.is_empty() && resp_etag != etag)
        || (!encoding.is_empty() && !encoding.eq_ignore_ascii_case("identity"))
    {
        return Err((0, DownloadError::InvalidRange.into()));
    }

    let _writer_guard = writers.enter();
    if canceled.load(Ordering::SeqCst) {
        return Err((0, DownloadError::Canceled.into()));
    }
    let mut f = OpenOptions::new()
        .write(true)
        .open(dest)
        .map_err(|e| (0, DownloadError::Disk(e).into()))?;
    f.seek(SeekFrom::Start(start as u64))
        .map_err(|e| (0, DownloadError::Disk(e).into()))?;

    let mut copied: i64 = 0;
    let mut buf = [0u8; 32 * 1024];
    while copied < want {
        if canceled.load(Ordering::SeqCst) {
            return Err((copied, DownloadError::Canceled.into()));
        }
        let rem = (want - copied) as usize;
        let to_read = rem.min(buf.len());
        match resp.read(&mut buf[..to_read]) {
            Ok(0) => {
                return Err((
                    copied,
                    io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF").into(),
                ));
            }
            Ok(n) => {
                f.write_all(&buf[..n])
                    .map_err(|e| (copied, DownloadError::Disk(e).into()))?;
                copied += n as i64;
                cw.add(n as i64);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err((copied, e.into())),
        }
    }
    f.flush()
        .map_err(|e| (copied, DownloadError::Disk(e).into()))?;
    drop(f);

    let mut extra = [0u8; 1];
    match resp.read(&mut extra) {
        Ok(0) => Ok(want),
        Ok(_) | Err(_) => Err((want, DownloadError::InvalidRange.into())),
    }
}

struct CountingState {
    n: i64,
    started: Option<Instant>,
    last: Option<Instant>,
}

pub(crate) struct CountingWriter<'a> {
    total: i64,
    label: String,
    progress: Option<ProgressFn<'a>>,
    sender: Option<mpsc::Sender<String>>,
    state: Mutex<CountingState>,
}

impl<'a> CountingWriter<'a> {
    pub(crate) fn new(total: i64, label: &str, progress: Option<ProgressFn<'a>>) -> Self {
        Self {
            total,
            label: label.to_owned(),
            progress,
            sender: None,
            state: Mutex::new(CountingState {
                n: 0,
                started: Some(Instant::now()),
                last: None,
            }),
        }
    }

    fn with_sender(total: i64, label: &str, sender: mpsc::Sender<String>) -> Self {
        Self {
            total,
            label: label.to_owned(),
            progress: None,
            sender: Some(sender),
            state: Mutex::new(CountingState {
                n: 0,
                started: Some(Instant::now()),
                last: None,
            }),
        }
    }

    fn emit_msg(&self, msg: String) {
        if let Some(ref tx) = self.sender {
            let _ = tx.send(msg);
        } else if let Some(f) = self.progress {
            f(&msg);
        }
    }

    pub(crate) fn add(&self, n: i64) {
        let msg = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.n += n;
            let now = Instant::now();
            let started = *st.started.get_or_insert(now);
            if let Some(last) = st.last {
                if now.duration_since(last) < Duration::from_millis(250)
                    && (self.total <= 0 || st.n < self.total)
                {
                    return;
                }
            }
            st.last = Some(now);
            let elapsed = now.duration_since(started).as_secs_f64().max(0.001);
            let speed = (st.n as f64 / elapsed) as i64;
            if self.total > 0 {
                let pct = ((st.n * 100) / self.total).min(100);
                format!(
                    "{} {}% ({} / {}) · {}/s",
                    self.label,
                    pct,
                    human_bytes(st.n),
                    human_bytes(self.total),
                    human_bytes(speed)
                )
            } else {
                format!(
                    "{} {} · {}/s",
                    self.label,
                    human_bytes(st.n),
                    human_bytes(speed)
                )
            }
        };
        self.emit_msg(msg);
    }

    pub(crate) fn finish(&self) {
        if self.total > 0 {
            self.emit_msg(format!("{} 完成 {}", self.label, human_bytes(self.total)));
        }
    }

    fn finish_to(&self, progress: Option<ProgressFn<'_>>) {
        if self.total > 0 {
            emit(
                progress,
                &format!("{} 完成 {}", self.label, human_bytes(self.total)),
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn total_written(&self) -> i64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).n
    }
}

pub fn human_bytes(n: i64) -> String {
    const UNIT: i64 = 1024;
    if n < UNIT {
        return format!("{n}B");
    }
    let mut div = UNIT;
    let mut exp = 0usize;
    let mut x = n / UNIT;
    while x >= UNIT {
        div *= UNIT;
        exp += 1;
        x /= UNIT;
    }
    let suffixes = ["K", "M", "G", "T", "P", "E"];
    let suffix = suffixes.get(exp).copied().unwrap_or("E");
    format!("{:.1}{}B", (n as f64) / (div as f64), suffix)
}

/// 由 URL（去掉 query/fragment）推断压缩包扩展名。
pub fn archive_ext(url: &str) -> String {
    let lower = url.to_lowercase();
    let clean = match lower.find(['?', '#']) {
        Some(i) => &lower[..i],
        None => &lower,
    };
    if clean.ends_with(".tar.gz") {
        ".tar.gz".into()
    } else if clean.ends_with(".tgz") {
        ".tgz".into()
    } else if clean.ends_with(".tar.xz") {
        ".tar.xz".into()
    } else if clean.ends_with(".zip") {
        ".zip".into()
    } else {
        match Path::new(clean).extension().and_then(|e| e.to_str()) {
            Some(ext) if !ext.is_empty() => format!(".{ext}"),
            _ => String::new(),
        }
    }
}

/// 计算文件 sha256 并与期望值（十六进制，大小写不敏感）比较。
pub fn verify_checksum(path: &Path, expected: &str) -> Result<()> {
    let decoded = hex::decode(expected);
    if decoded.map_or(true, |d| d.len() != 32) {
        bail!("invalid SHA256 metadata");
    }
    verify_digest(path, expected, Sha256::new(), 256)
}

pub fn verify_sha512(path: &Path, expected: &str) -> Result<()> {
    let decoded = hex::decode(expected);
    if decoded.map_or(true, |d| d.len() != 64) {
        bail!("invalid SHA512 metadata");
    }
    verify_digest(path, expected, Sha512::new(), 512)
}

fn verify_digest<D: Digest + io::Write>(
    path: &Path,
    expected: &str,
    mut hasher: D,
    bits: usize,
) -> Result<()> {
    let mut f = File::open(path).map_err(DownloadError::Disk)?;
    io::copy(&mut f, &mut hasher).map_err(DownloadError::Disk)?;
    let got = hex::encode(hasher.finalize());
    if !got.eq_ignore_ascii_case(expected) {
        return Err(DownloadError::Integrity(format!(
            "SHA{bits} 校验失败：期望 {expected}，实际 {got}"
        ))
        .into());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicI32;

    pub(crate) struct HttpRequest {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
    }

    impl HttpRequest {
        pub fn header(&self, name: &str) -> &str {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        }
    }

    pub(crate) struct TestServer {
        pub url: String,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl TestServer {
        pub fn start<F>(handler: F) -> Self
        where
            F: Fn(&HttpRequest, &mut TcpStream) + Send + Sync + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let handler = Arc::new(handler);
            let handle = thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let h = Arc::clone(&handler);
                            thread::spawn(move || {
                                let _ = stream.set_nonblocking(false);
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                                if let Some(req) = parse_request(&mut stream) {
                                    h(&req, &mut stream);
                                }
                            });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                url: format!("http://{addr}"),
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn parse_request(stream: &mut TcpStream) -> Option<HttpRequest> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut first = String::new();
        if reader.read_line(&mut first).ok()? == 0 {
            return None;
        }
        let mut parts = first.split_whitespace();
        let method = parts.next()?.to_owned();
        let path = parts.next()?.to_owned();
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                headers.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
        Some(HttpRequest {
            method,
            path,
            headers,
        })
    }

    pub(crate) fn write_response(
        stream: &mut TcpStream,
        status: u16,
        headers: &[(&str, String)],
        body: &[u8],
    ) {
        let reason = match status {
            200 => "OK",
            206 => "Partial Content",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            412 => "Precondition Failed",
            _ => "Error",
        };
        let mut head = format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\n");
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        if !body.is_empty() {
            let _ = stream.write_all(body);
        }
        let _ = stream.flush();
    }

    fn parse_range(hdr: &str) -> Option<(usize, usize)> {
        let rest = hdr.strip_prefix("bytes=")?;
        let (a, b) = rest.split_once('-')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    }

    #[test]
    fn archive_ext_cases() {
        let cases = [
            ("https://x/go1.22.0.windows-amd64.zip", ".zip"),
            ("https://x/node-v20.tar.gz", ".tar.gz"),
            ("https://x/a.tgz", ".tgz"),
            ("https://x/py.tar.xz", ".tar.xz"),
            ("https://x/file.zip?token=1", ".zip"),
        ];
        for (input, want) in cases {
            assert_eq!(archive_ext(input), want, "archive_ext({input:?})");
        }
    }

    #[test]
    fn human_bytes_cases() {
        let cases = [
            (512, "512B"),
            (1024, "1.0KB"),
            (1536, "1.5KB"),
            (1_048_576, "1.0MB"),
        ];
        for (input, want) in cases {
            assert_eq!(human_bytes(input), want, "human_bytes({input})");
        }
    }

    #[test]
    fn probe_uses_one_byte_range_when_head_unsupported() {
        let head = Arc::new(AtomicI32::new(0));
        let get = Arc::new(AtomicI32::new(0));
        let head_c = Arc::clone(&head);
        let get_c = Arc::clone(&get);
        let server = TestServer::start(move |req, stream| {
            if req.method == "HEAD" {
                head_c.fetch_add(1, Ordering::SeqCst);
                write_response(stream, 405, &[], &[]);
                return;
            }
            get_c.fetch_add(1, Ordering::SeqCst);
            assert_eq!(req.header("Range"), "bytes=0-0");
            write_response(
                stream,
                206,
                &[
                    ("Content-Range", "bytes 0-0/205073461".into()),
                    ("Content-Length", "1".into()),
                ],
                b"P",
            );
        });
        let (_, size, ranges, _) = probe(&server.url);
        assert_eq!(size, 205_073_461);
        assert!(ranges);
        assert_eq!(head.load(Ordering::SeqCst), 1);
        assert_eq!(get.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn parallel_uses_checksum_when_etag_is_absent() {
        let mut data = b"abcd".repeat(3 << 20);
        data[..4].copy_from_slice(b"PK\x03\x04");
        let data = Arc::new(data);
        let digest = hex::encode(Sha256::digest(&*data));
        let ranges = Arc::new(AtomicI32::new(0));
        let streams = Arc::new(AtomicI32::new(0));
        let data_c = Arc::clone(&data);
        let ranges_c = Arc::clone(&ranges);
        let streams_c = Arc::clone(&streams);
        let server = TestServer::start(move |req, stream| {
            if req.method == "HEAD" {
                write_response(
                    stream,
                    200,
                    &[
                        ("Accept-Ranges", "bytes".into()),
                        ("Content-Length", data_c.len().to_string()),
                    ],
                    &[],
                );
                return;
            }
            let range_hdr = req.header("Range");
            if range_hdr.is_empty() {
                streams_c.fetch_add(1, Ordering::SeqCst);
                write_response(
                    stream,
                    200,
                    &[
                        ("Accept-Ranges", "bytes".into()),
                        ("Content-Length", data_c.len().to_string()),
                    ],
                    &data_c,
                );
                return;
            }
            ranges_c.fetch_add(1, Ordering::SeqCst);
            let Some((start, end)) = parse_range(range_hdr) else {
                write_response(stream, 400, &[], &[]);
                return;
            };
            write_response(
                stream,
                206,
                &[
                    ("Accept-Ranges", "bytes".into()),
                    (
                        "Content-Range",
                        format!("bytes {start}-{end}/{}", data_c.len()),
                    ),
                    ("Content-Length", (end - start + 1).to_string()),
                ],
                &data_c[start..=end],
            );
        });

        let dir = tempfile::tempdir().unwrap();
        let path = download_once(
            &format!("{}/jdk.zip", server.url),
            dir.path(),
            "jdk",
            None,
            &DownloadIntegrity {
                sha256: digest,
                size: data.len() as i64,
                ..Default::default()
            },
        )
        .unwrap();
        let got = fs::read(&path).unwrap();
        assert_eq!(got, *data);
        assert_eq!(ranges.load(Ordering::SeqCst), 4);
        assert_eq!(streams.load(Ordering::SeqCst), 0);
        fs::remove_file(&path).unwrap();

        let bad = download_once(
            &format!("{}/jdk.zip", server.url),
            dir.path(),
            "bad",
            None,
            &DownloadIntegrity {
                sha256: "0".repeat(64),
                size: data.len() as i64,
                ..Default::default()
            },
        );
        assert!(bad.is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        // No strong validator and no publisher digest: keep the original safe stream fallback.
        let path = download_once(
            &format!("{}/jdk.zip", server.url),
            dir.path(),
            "unverified",
            None,
            &DownloadIntegrity::default(),
        )
        .unwrap();
        assert_eq!(streams.load(Ordering::SeqCst), 1);
        assert_eq!(ranges.load(Ordering::SeqCst), 8);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn interrupted_chunk_resumes_only_remaining_bytes() {
        let data = b"abcdefghijklmnop";
        let requested = Arc::new(Mutex::new(Vec::<String>::new()));
        let req_c = Arc::clone(&requested);
        let server = TestServer::start(move |req, stream| {
            let range = req.header("Range").to_owned();
            assert_eq!(req.header("If-Match"), "\"stable\"");
            let n = {
                let mut list = req_c.lock().unwrap();
                list.push(range.clone());
                list.len()
            };
            let (start, end) = parse_range(&range).unwrap();
            let body = if n == 1 {
                &data[..4]
            } else {
                &data[start..=end]
            };
            write_response(
                stream,
                206,
                &[
                    (
                        "Content-Range",
                        format!("bytes {start}-{end}/{}", data.len()),
                    ),
                    ("Content-Length", (end - start + 1).to_string()),
                ],
                body,
            );
        });
        let td = tempfile::tempdir().unwrap();
        let dest = td.path().join("partial");
        fs::write(&dest, vec![0u8; data.len()]).unwrap();
        let cw = CountingWriter::new(data.len() as i64, "test", None);
        download_chunk(
            &server.url,
            &dest,
            0,
            (data.len() - 1) as i64,
            data.len() as i64,
            &cw,
            "\"stable\"",
        )
        .unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
        assert_eq!(cw.total_written(), data.len() as i64);
        let list = requested.lock().unwrap();
        assert_eq!(*list, vec!["bytes=0-15", "bytes=4-15"]);
    }

    #[test]
    fn failed_chunk_cancels_other_connections() {
        let arrived = Arc::new(AtomicI32::new(0));
        let stop_siblings = Arc::new(AtomicBool::new(false));
        let arrived_c = Arc::clone(&arrived);
        let stop_c = Arc::clone(&stop_siblings);
        let server = TestServer::start(move |req, stream| {
            arrived_c.fetch_add(1, Ordering::SeqCst);
            if req.header("Range") == "bytes=0-3" {
                let deadline = Instant::now() + Duration::from_secs(2);
                while arrived_c.load(Ordering::SeqCst) < 4 && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
                write_response(stream, 412, &[], &[]);
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while !stop_c.load(Ordering::Relaxed) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
        });
        let td = tempfile::tempdir().unwrap();
        let dest = td.path().join("cancel");
        let start = Instant::now();
        let res = download_parallel(&server.url, &dest, 16, 4, None, "\"stable\"");
        stop_siblings.store(true, Ordering::Relaxed);
        assert!(res.is_err());
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(!dest.exists());
    }

    #[test]
    fn range_resume_rejects_changed_etag_and_encoding() {
        for mode in ["changed-etag", "gzip"] {
            let mode_s = mode.to_owned();
            let server = TestServer::start(move |_req, stream| {
                let mut hdrs = vec![
                    ("Content-Range", "bytes 0-3/4".into()),
                    ("Content-Length", "4".into()),
                ];
                if mode_s == "changed-etag" {
                    hdrs.push(("ETag", "\"changed\"".into()));
                } else {
                    hdrs.push(("Content-Encoding", "gzip".into()));
                }
                write_response(stream, 206, &hdrs, b"data");
            });
            let td = tempfile::tempdir().unwrap();
            let dest = td.path().join("part");
            fs::write(&dest, b"____").unwrap();
            let client = vsm_netcfg::client(Duration::from_secs(2));
            let canceled = AtomicBool::new(false);
            let writers = ActiveWriters::new();
            let cw = CountingWriter::new(4, "test", None);
            let res = read_download_range(
                &canceled,
                &writers,
                &client,
                &server.url,
                &dest,
                0,
                3,
                4,
                &cw,
                "\"stable\"",
            );
            assert!(res.is_err(), "mode {mode} accepted");
            assert_eq!(fs::read(&dest).unwrap(), b"____");
        }
    }

    #[test]
    fn mirror_failure_falls_back_with_the_same_publisher_digest() {
        let good = b"PK\x03\x04verified-publisher-package".to_vec();
        let mut bad = b"PK\x03\x04corrupted-mirror--package--".to_vec();
        bad.resize(good.len(), 0);
        let sum = hex::encode(Sha256::digest(&good));
        let mirror_calls = Arc::new(AtomicI32::new(0));
        let official_calls = Arc::new(AtomicI32::new(0));
        let good_c = Arc::new(good.clone());
        let bad_c = Arc::new(bad);
        let mc = Arc::clone(&mirror_calls);
        let oc = Arc::clone(&official_calls);
        let server = TestServer::start(move |req, stream| {
            let body = if req.path.contains("mirror") {
                if req.method == "GET" {
                    mc.fetch_add(1, Ordering::SeqCst);
                }
                &bad_c
            } else {
                if req.method == "GET" {
                    oc.fetch_add(1, Ordering::SeqCst);
                }
                &good_c
            };
            let hdrs = vec![("Content-Length", body.len().to_string())];
            if req.method == "HEAD" {
                write_response(stream, 200, &hdrs, &[]);
            } else {
                write_response(stream, 200, &hdrs, body);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let path = download_candidates(
            &[
                format!("{}/mirror.zip", server.url),
                format!("{}/official.zip", server.url),
            ],
            dir.path(),
            "java",
            None,
            &DownloadIntegrity {
                sha256: sum,
                size: good.len() as i64,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), good);
        assert_eq!(mirror_calls.load(Ordering::SeqCst), 2);
        assert_eq!(official_calls.load(Ordering::SeqCst), 2);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn download_range_validation_and_html_rejection() {
        let range_server = TestServer::start(|_req, stream| {
            write_response(stream, 200, &[("Content-Length", "4".into())], b"full");
        });
        let td = tempfile::tempdir().unwrap();
        let part = td.path().join("part");
        fs::write(&part, b"____").unwrap();
        let cw = CountingWriter::new(4, "test", None);
        assert!(download_chunk(&range_server.url, &part, 0, 3, 4, &cw, "\"v1\"").is_err());

        let html_server = TestServer::start(|req, stream| {
            let body = b"<html>error</html>";
            let hdrs = vec![("Content-Length", body.len().to_string())];
            if req.method == "HEAD" {
                write_response(stream, 200, &hdrs, &[]);
            } else {
                write_response(stream, 200, &hdrs, body);
            }
        });
        let out_dir = tempfile::tempdir().unwrap();
        let res = download_once(
            &format!("{}/fake.zip", html_server.url),
            out_dir.path(),
            "fake",
            None,
            &DownloadIntegrity::default(),
        );
        assert!(res.is_err());
    }
}
