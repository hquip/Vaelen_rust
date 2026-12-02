//! Port of `internal/netcfg/automatic_windows.go` (piece 1).

use crate::automatic::ProxyCandidate;
use windows_sys::Win32::{
    Foundation::GlobalFree,
    Networking::WinHttp::{
        WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
    },
};

pub(crate) fn system_proxy_candidates() -> Vec<ProxyCandidate> {
    let mut config = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    // WinHTTP returns NUL-terminated strings allocated with GlobalAlloc.
    unsafe {
        let ok = WinHttpGetIEProxyConfigForCurrentUser(&mut config);
        let result = if ok != 0 && !config.lpszProxy.is_null() {
            let length = (0..32768)
                .find(|offset| *config.lpszProxy.add(*offset) == 0)
                .unwrap_or(32768);
            let address =
                String::from_utf16_lossy(std::slice::from_raw_parts(config.lpszProxy, length));
            parse_system_proxy_list(&address)
        } else {
            Vec::new()
        };
        for pointer in [
            config.lpszAutoConfigUrl,
            config.lpszProxy,
            config.lpszProxyBypass,
        ] {
            if !pointer.is_null() {
                GlobalFree(pointer.cast());
            }
        }
        result
    }
}

fn parse_system_proxy_list(raw: &str) -> Vec<ProxyCandidate> {
    let mut result = Vec::new();
    for protocol in ["https", "http", "socks", ""] {
        for field in raw.split(';').map(str::trim) {
            let (key, address) = field.split_once('=').unwrap_or(("", field));
            if !key.eq_ignore_ascii_case(protocol) || address.is_empty() {
                continue;
            }
            let address = if address.contains("://") {
                address.to_owned()
            } else {
                let scheme = if protocol == "socks" {
                    "socks5"
                } else {
                    "http"
                };
                format!("{scheme}://{address}")
            };
            result.push((address, "local-proxy"));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_system_proxy_parsing() {
        let got =
            parse_system_proxy_list("http=127.0.0.1:7890;https=127.0.0.1:7897;socks=[::1]:1080");
        assert_eq!(
            got,
            [
                ("http://127.0.0.1:7897".into(), "local-proxy"),
                ("http://127.0.0.1:7890".into(), "local-proxy"),
                ("socks5://[::1]:1080".into(), "local-proxy"),
            ]
        );
        assert_eq!(
            parse_system_proxy_list("127.0.0.1:7897"),
            [("http://127.0.0.1:7897".into(), "local-proxy")]
        );
    }
}
