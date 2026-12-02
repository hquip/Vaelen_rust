//! Port of `internal/netcfg/automatic_darwin.go` (piece 1).

use crate::automatic::ProxyCandidate;
use std::{
    collections::HashMap,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) fn system_proxy_candidates() -> Vec<ProxyCandidate> {
    let Ok(mut child) = Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .stdout(Stdio::piped())
        .spawn()
    else {
        return Vec::new();
    };
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
        }
    }
    let Ok(output) = child.wait_with_output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let output = String::from_utf8_lossy(&output.stdout);
    let values: HashMap<_, _> = output
        .lines()
        .filter_map(|line| line.split_once(" : "))
        .map(|(key, value)| (key.trim(), value.trim()))
        .collect();
    ["HTTPS", "HTTP", "SOCKS"]
        .iter()
        .filter_map(|protocol| {
            if *values.get(format!("{protocol}Enable").as_str())? != "1" {
                return None;
            }
            let host = values.get(format!("{protocol}Proxy").as_str())?;
            let port = values.get(format!("{protocol}Port").as_str())?;
            let host = if host.contains(':') {
                format!("[{host}]")
            } else {
                (*host).to_owned()
            };
            let scheme = if *protocol == "SOCKS" {
                "socks5"
            } else {
                "http"
            };
            Some((format!("{scheme}://{host}:{port}"), "local-proxy"))
        })
        .collect()
}
