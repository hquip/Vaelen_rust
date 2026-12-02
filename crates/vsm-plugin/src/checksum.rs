//! Port of `internal/plugin/checksum.go` (piece 3).

use anyhow::{anyhow, bail, Result};
use reqwest::{StatusCode, Url};
use serde::de::DeserializeOwned;
use std::{io::Read, time::Duration};

use crate::{
    util::{metadata_response, path_escape, path_unescape, GhRelease, MAX_METADATA_BYTES},
    Plugin, Target,
};

pub fn checksum_for(
    plugin: &dyn Plugin,
    version: &str,
    target: &Target,
    download_url: &str,
) -> Result<String> {
    let key = format!("{version}/{}/{}", target.os, target.arch);
    if let Some(sum) = plugin
        .manifest()
        .and_then(|m| m.checksums.get(&key))
        .filter(|sum| !sum.is_empty())
    {
        return Ok(sum.clone());
    }
    if let Some(checksummer) = plugin.as_checksummer() {
        return checksummer.checksum(version, target);
    }
    let url = Url::parse(download_url)?;
    let path = path_unescape(url.path());
    let parts: Vec<_> = path.trim_matches('/').split('/').collect();
    if url.host_str() != Some("github.com")
        || parts.len() < 6
        || parts[2..4] != ["releases", "download"]
    {
        return Ok(String::new());
    }
    let api = format!(
        "https://api.github.com/repos/{}/{}/releases/tags/{}",
        parts[0],
        parts[1],
        path_escape(parts[4])
    );
    let release: GhRelease = fetch_json_official(&api)?;
    release
        .assets
        .into_iter()
        .find(|asset| Some(&asset.name.as_str()) == parts.last())
        .map(|asset| {
            let digest = asset.digest.unwrap_or_default();
            digest.strip_prefix("sha256:").unwrap_or(&digest).into()
        })
        .ok_or_else(|| anyhow!("checksum metadata does not contain the requested release asset"))
}

pub(crate) fn fetch_official(raw: &str) -> Result<Vec<u8>> {
    let response = metadata_response(raw, Duration::from_secs(120))?;
    if response.status != StatusCode::OK {
        bail!(
            "official checksum metadata: HTTP {}",
            response.status.as_u16()
        );
    }
    let mut data = Vec::new();
    response
        .body
        .take((MAX_METADATA_BYTES + 1) as u64)
        .read_to_end(&mut data)?;
    if data.len() > MAX_METADATA_BYTES {
        bail!("checksum metadata exceeds limit");
    }
    Ok(data)
}

pub(crate) fn fetch_json_official<T: DeserializeOwned>(raw: &str) -> Result<T> {
    Ok(serde_json::from_slice(&fetch_official(raw)?)?)
}

pub(crate) fn checksum_line(text: &str, filename: &str) -> Result<String> {
    for line in text.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() == 2 && fields[1].strip_prefix('*').unwrap_or(fields[1]) == filename {
            return Ok(fields[0].into());
        }
    }
    bail!("official checksum metadata has no entry for {filename}")
}

pub(crate) fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|digit| digit.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checksum_selects_exact_artifact() {
        let sum = "a".repeat(64);
        let text = format!(
            "{}  node-v1-linux-arm64.tar.gz\n{sum} *node-v1-linux-x64.tar.gz\n",
            "b".repeat(64)
        );
        assert_eq!(
            checksum_line(&text, "node-v1-linux-x64.tar.gz").unwrap(),
            sum
        );
        assert!(checksum_line(&text, "node-v1-linux-x64.tar.gz.evil").is_err());
    }
}
