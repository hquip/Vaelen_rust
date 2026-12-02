//! Port of `internal/core/detect_go.go` (piece 6).

use anyhow::{anyhow, Result};
use regex::Regex;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use crate::detect::{environ, run_probe_output};

static GO_VERSION_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^go(\d+\.\d+(?:\.\d+)?(?:(?:beta|rc)\d+)?(?:[-+.][A-Za-z0-9]+)*)$").unwrap()
});
static GO_VERSION_PLATFORM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]+/[a-z0-9]+$").unwrap());

pub(crate) fn go_toolchain_version(text: &str) -> String {
    text.split_whitespace()
        .next()
        .and_then(|field| GO_VERSION_TOKEN.captures(field))
        .map(|m| m[1].to_owned())
        .unwrap_or_default()
}

/// Reads the toolchain version embedded in the `go` binary's build info, and
/// only falls back to running `go version` when that is unavailable.
pub(crate) fn probe_go_version(bin: &str) -> Result<String> {
    if let Some((go_version, main_path)) = read_build_info(Path::new(bin)) {
        if main_path == "cmd/go" {
            let version = go_toolchain_version(&go_version);
            if !version.is_empty() {
                return Ok(version);
            }
        }
    }
    probe_go_version_command(bin)
}

pub(crate) fn probe_go_version_command(bin: &str) -> Result<String> {
    let mut cmd = Command::new(bin);
    cmd.arg("version")
        .env_clear()
        .envs(go_probe_env(&environ()));
    #[cfg(test)]
    if let Some(dir) = crate::detect::test_dir() {
        cmd.current_dir(dir);
    }
    vsm_mcpserver::configure_process(&mut cmd);
    let (output, error, timed_out) = run_probe_output(cmd, Duration::from_secs(4));
    if timed_out {
        return Err(anyhow!("Go 版本探测超时"));
    }
    if let Some(err) = error {
        return Err(anyhow!("go version 执行失败: {err}"));
    }
    parse_go_version_output(&String::from_utf8_lossy(&output))
}

pub(crate) fn parse_go_version_output(output: &str) -> Result<String> {
    let text = output.trim();
    let fields: Vec<&str> = text.split_whitespace().collect();
    if text.contains(['\r', '\n'])
        || fields.len() < 4
        || fields[0] != "go"
        || fields[1] != "version"
        || !GO_VERSION_PLATFORM.is_match(fields[fields.len() - 1])
    {
        return Err(anyhow!("go version 未返回有效版本信息"));
    }
    let version = go_toolchain_version(fields[2]);
    if !version.is_empty() {
        return Ok(version);
    }
    let mut shown = fields[2].to_owned();
    if let Some((end, _)) = shown.char_indices().nth(256) {
        shown.truncate(end);
    }
    Err(anyhow!("无法识别 Go 版本: {shown}"))
}

pub(crate) fn go_probe_env(original: &[(String, String)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = original
        .iter()
        .filter(|(k, _)| {
            !matches!(
                k.to_uppercase().as_str(),
                "GOROOT" | "GOTOOLCHAIN" | "GOENV" | "GOWORK" | "GOFLAGS"
            )
        })
        .cloned()
        .collect();
    for (k, v) in [
        ("GOTOOLCHAIN", "local"),
        ("GOENV", "off"),
        ("GOWORK", "off"),
    ] {
        env.push((k.into(), v.into()));
    }
    env
}

const BUILD_INFO_MAGIC: &[u8] = b"\xff Go buildinf:";
const MAX_BINARY_SIZE: u64 = 1 << 30;

/// Minimal port of Go's `debug/buildinfo` for Go 1.18+ binaries: returns the
/// toolchain version and main package path.
fn read_build_info(bin: &Path) -> Option<(String, String)> {
    use object::{Object, ObjectSection};
    if std::fs::metadata(bin).ok()?.len() > MAX_BINARY_SIZE {
        return None;
    }
    let data = std::fs::read(bin).ok()?;
    let file = object::File::parse(&*data).ok()?;
    let section = [".go.buildinfo", "__go_buildinfo", ".data"]
        .iter()
        .find_map(|name| file.section_by_name(name))?;
    parse_build_info(section.data().ok()?)
}

/// Parses the build info blob (Go 1.18+ inline-string format). The module
/// record is unframed at byte offsets before any text decoding.
pub(crate) fn parse_build_info(data: &[u8]) -> Option<(String, String)> {
    let start = (0..data.len().saturating_sub(32))
        .step_by(16)
        .find(|&i| data[i..].starts_with(BUILD_INFO_MAGIC))?;
    let header = &data[start..];
    const FLAGS_VERSION_INL: u8 = 0x2;
    if header[15] & FLAGS_VERSION_INL == 0 {
        return None;
    }
    let mut rest = &header[32..];
    let version = read_varint_bytes(&mut rest)?;
    let mut module = read_varint_bytes(&mut rest)?;
    if module.len() >= 33 && module[module.len() - 17] == b'\n' {
        module = &module[16..module.len() - 16];
    }
    let module = String::from_utf8_lossy(module);
    let path = module
        .lines()
        .find_map(|line| line.strip_prefix("path\t"))
        .unwrap_or_default()
        .to_owned();
    Some((String::from_utf8_lossy(version).into_owned(), path))
}

fn read_varint_bytes<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (mut value, mut shift, mut used) = (0u64, 0u32, 0usize);
    loop {
        let byte = *data.get(used)?;
        used += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    let len = usize::try_from(value).ok()?;
    let text = data.get(used..used.checked_add(len)?)?;
    *data = &data[used + len..];
    Some(text)
}
