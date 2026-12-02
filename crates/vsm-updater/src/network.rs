//! Port of `internal/updater/network.go` (piece 10).

use crate::Asset;
use vsm_plugin::mirror::{custom_mirrors, mirror_mode, validate_mirror};

pub(crate) struct DownloadNetwork {
    pub source: String,
    pub mirrors: Vec<String>,
}

pub(crate) fn automatic_download_network(asset: &Asset) -> DownloadNetwork {
    let route = vsm_netcfg::route_for_url(&asset.url).ok();
    let mode = mirror_mode();
    let custom = if mode == "off" || route.as_ref().is_some_and(|r| !r.proxy.is_empty()) {
        None
    } else {
        custom_mirrors()
            .ok()
            .and_then(|mut values| values.remove("github"))
            .filter(|base| validate_mirror("github", base).is_ok())
    };
    download_network(asset, route.as_ref(), &mode, custom.as_deref())
}

pub(crate) fn download_network(
    asset: &Asset,
    route: Option<&vsm_netcfg::Route>,
    mode: &str,
    custom: Option<&str>,
) -> DownloadNetwork {
    if let Some(route) = route.filter(|r| !r.proxy.is_empty()) {
        return DownloadNetwork {
            source: route.source.clone(),
            mirrors: Vec::new(),
        };
    }
    let mirrors = if mode == "off" {
        Vec::new()
    } else {
        custom
            .into_iter()
            .chain(
                ["https://ghfast.top", "https://gh-proxy.com"]
                    .into_iter()
                    .filter(|_| mode != "custom"),
            )
            .take(2)
            .map(|base| format!("{}/{}", base.trim_end_matches('/'), asset.url))
            .collect()
    };
    DownloadNetwork {
        source: "direct".into(),
        mirrors,
    }
}
