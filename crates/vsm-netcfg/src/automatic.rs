//! Port of `internal/netcfg/automatic.go` (piece 1). `Route` is a cross-crate contract.

use crate::proxy::{normalize, proxy_setting, resource_url, validate_target};
use anyhow::Result;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use url::Url;

#[cfg(target_os = "macos")]
use crate::automatic_darwin::system_proxy_candidates;
#[cfg(not(any(windows, target_os = "macos")))]
use crate::automatic_other::system_proxy_candidates;
#[cfg(windows)]
use crate::automatic_windows::system_proxy_candidates;

/// Network route chosen for a URL: an optional proxy and where it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy: String,
    pub source: String,
}

pub(crate) type ProxyCandidate = (String, &'static str);
type Selection = (Option<String>, &'static str);

static AUTOMATIC_CACHE: Mutex<Option<(Instant, Selection)>> = Mutex::new(None);

pub(crate) fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || parse_ip(host).is_some_and(|ip| ip.is_loopback())
}

fn parse_ip(host: &str) -> Option<IpAddr> {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .ok()
        .map(|ip| ip.to_canonical())
}

pub(crate) fn has_userinfo(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn probe_local_proxy(raw: &str, deadline: Instant, cancelled: &AtomicBool) -> Option<String> {
    let normalized = normalize(raw).ok()?;
    let url = Url::parse(&normalized).ok()?;
    let host = url.host_str()?;
    let authority = normalized
        .split_once("://")?
        .1
        .split(['/', '?', '#'])
        .next()?;
    if !is_loopback(host)
        || authority.contains('@')
        || !matches!(url.scheme(), "http" | "socks5" | "socks5h")
    {
        return None;
    }
    let (_, port) = authority.rsplit_once(':')?;
    let (raw_host, _) = authority.rsplit_once(':')?;
    if !is_loopback(raw_host) {
        return None;
    }
    let port = port.parse().ok()?;
    let deadline = deadline.min(Instant::now() + Duration::from_millis(1200));
    let remaining = deadline.checked_duration_since(Instant::now())?;
    if remaining.is_zero() || cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let ips = match parse_ip(host) {
        Some(ip) => vec![ip],
        None => vec![Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()],
    };
    let stream = ips.into_iter().find_map(|ip| {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        TcpStream::connect_timeout(
            &SocketAddr::new(ip, port),
            remaining.min(Duration::from_millis(200)),
        )
        .ok()
    })?;
    let remaining = deadline.checked_duration_since(Instant::now())?;
    stream.set_write_timeout(Some(remaining)).ok()?;
    stream
        .set_read_timeout(Some(remaining.min(Duration::from_millis(100))))
        .ok()?;
    let mut stream = Probe {
        stream,
        deadline,
        cancelled,
    };
    match url.scheme() {
        "http" => {
            stream
                .write_all(
                    b"CONNECT api.github.com:443 HTTP/1.1\r\nHost: api.github.com:443\r\n\r\n",
                )
                .ok()?;
            let mut reader = BufReader::new(stream.take(8192));
            let mut line = String::new();
            reader.read_line(&mut line).ok()?;
            let mut status = line.split_ascii_whitespace();
            if !status.next()?.starts_with("HTTP/") || status.next()? != "200" {
                return None;
            }
            loop {
                line.clear();
                if reader.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                if matches!(line.as_str(), "\r\n" | "\n") {
                    break;
                }
                line.split_once(':')?;
            }
        }
        _ => {
            stream.write_all(&[5, 1, 0]).ok()?;
            let mut response = [0_u8; 2];
            stream.read_exact(&mut response).ok()?;
            if response != [5, 0] {
                return None;
            }
            let mut request = vec![5, 1, 0, 3, 14];
            request.extend_from_slice(b"api.github.com");
            request.extend_from_slice(&443_u16.to_be_bytes());
            stream.write_all(&request).ok()?;
            let mut response = [0; 4];
            stream.read_exact(&mut response).ok()?;
            if response[..2] != [5, 0] {
                return None;
            }
            let size = match response[3] {
                1 => 4,
                4 => 16,
                3 => {
                    let mut size = [0];
                    stream.read_exact(&mut size).ok()?;
                    usize::from(size[0])
                }
                _ => return None,
            };
            stream.read_exact(&mut [0; 257][..size + 2]).ok()?;
        }
    }
    Some(normalized)
}

struct Probe<'a> {
    stream: TcpStream,
    deadline: Instant,
    cancelled: &'a AtomicBool,
}

impl Read for Probe<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while Instant::now() < self.deadline && !self.cancelled.load(Ordering::Relaxed) {
            match self.stream.read(buffer) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) => {}
                outcome => return outcome,
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}

impl Write for Probe<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn discover_local_proxy(
    deadline: Instant,
    system: &[ProxyCandidate],
    common: Vec<ProxyCandidate>,
) -> Selection {
    let cancelled = Arc::new(AtomicBool::new(false));
    for (address, source) in system {
        if let Some(proxy) = probe_local_proxy(address, deadline, &cancelled) {
            return (Some(proxy), source);
        }
        if Instant::now() >= deadline {
            return (None, "direct");
        }
    }
    let (tx, rx) = mpsc::channel();
    for (address, source) in common {
        let tx = tx.clone();
        let cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            if let Some(proxy) = probe_local_proxy(&address, deadline, &cancelled) {
                let _ = tx.send((Some(proxy), source));
            }
        });
    }
    drop(tx);
    let result = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or((None, "direct"));
    cancelled.store(true, Ordering::Relaxed);
    result
}

fn automatic_proxy(request_deadline: Option<Instant>) -> Selection {
    let mut cache = AUTOMATIC_CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let now = Instant::now();
    if let Some((until, proxy)) = &*cache {
        if *until > now {
            return proxy.clone();
        }
    }
    let common = [
        ("http", [7897, 7890, 10809, 20171, 8080]),
        ("socks5", [1080, 10808, 7891, 7897, 7890]),
    ]
    .into_iter()
    .flat_map(|(scheme, ports)| {
        ports
            .into_iter()
            .map(move |port| (format!("{scheme}://127.0.0.1:{port}"), "local-proxy"))
    })
    .collect();
    let deadline = now + Duration::from_millis(1800);
    let deadline = request_deadline.map_or(deadline, |limit| deadline.min(limit));
    let result = discover_local_proxy(deadline, &system_proxy_candidates(), common);
    let now = Instant::now();
    if request_deadline.is_none_or(|limit| now < limit) {
        *cache = Some((now + Duration::from_secs(5), result.clone()));
    }
    result
}

fn first_env(keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| env::var(key).ok())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn no_proxy(target: &Url) -> bool {
    let Some(host) = target.host_str() else {
        return false;
    };
    if is_loopback(host) {
        return true;
    }
    let host_ip = parse_ip(host);
    let bypass = first_env(&["NO_PROXY", "no_proxy"]).to_ascii_lowercase();
    bypass.split(',').map(str::trim).any(|mut entry| {
        if entry == "*" {
            return true;
        }
        if entry
            .parse::<IpNet>()
            .ok()
            .is_some_and(|network| host_ip.is_some_and(|ip| network.contains(&ip)))
        {
            return true;
        }
        if let Some((name, port)) = entry.rsplit_once(':') {
            if !name.contains(':') || (name.starts_with('[') && name.ends_with(']')) {
                if !target
                    .port_or_known_default()
                    .is_some_and(|target_port| target_port.to_string() == port)
                {
                    return false;
                }
                entry = name;
            }
        }
        if let Some(entry_ip) = parse_ip(entry) {
            return host_ip == Some(entry_ip);
        }
        let subdomains = entry.starts_with('.') || entry.starts_with("*.");
        let name = entry.strip_prefix('*').unwrap_or(entry);
        let name = name.strip_prefix('.').unwrap_or(name);
        !name.is_empty()
            && ((!subdomains && host.eq_ignore_ascii_case(name))
                || host
                    .to_ascii_lowercase()
                    .strip_suffix(name)
                    .is_some_and(|prefix| prefix.ends_with('.')))
    })
}

pub(crate) fn resolve_proxy(target: &Url, deadline: Option<Instant>) -> Result<Selection> {
    validate_target(target)?;
    if let Ok(stored) = normalize(&proxy_setting()) {
        if stored == "off" {
            return Ok((None, "direct"));
        }
        if !stored.is_empty() {
            return Ok((Some(stored), "configured-proxy"));
        }
    }
    if no_proxy(target) {
        return Ok((None, "direct"));
    }
    let keys = if target.scheme() == "http" {
        ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
    } else {
        ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
    };
    let env = first_env(&keys);
    if !env.is_empty() {
        let proxy = normalize(&env)?;
        if proxy == "off" {
            return Ok((None, "direct"));
        }
        if !proxy.is_empty() {
            return Ok((Some(proxy), "environment-proxy"));
        }
        return Ok((None, "direct"));
    }
    Ok(automatic_proxy(deadline))
}

pub fn route_for_url(raw: &str) -> Result<Route> {
    let target = resource_url(raw)?;
    let (proxy, source) = resolve_proxy(&target, None)?;
    let proxy = proxy.map_or_else(String::new, |proxy| {
        let (scheme, rest) = proxy.split_once("://").unwrap();
        let authority = rest.split(['/', '?', '#']).next().unwrap();
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        format!("{scheme}://{host}")
    });
    Ok(Route {
        proxy,
        source: source.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{proxy::Client, test_env::TestEnv};
    use std::{
        net::{Shutdown, TcpListener},
        sync::{atomic::AtomicUsize, OnceLock},
    };

    #[test]
    fn no_proxy_matches_ipv6_literals_by_address_and_port() {
        let _env = TestEnv::new();
        let target = Url::parse("https://[2001:db8::1]/payload").unwrap();
        for (entry, bypasses) in [
            ("2001:db8::1", true),
            ("[2001:db8::1]", true),
            ("2001:0DB8:0:0:0:0:0:1", true),
            ("[2001:0db8:0:0:0:0:0:1]:443", true),
            ("[2001:db8::1]:8443", false),
            ("2001:db8::2", false),
            ("2001:db8::/32", true),
        ] {
            env::set_var("NO_PROXY", entry);
            assert_eq!(no_proxy(&target), bypasses, "{entry}");
        }
        env::set_var("NO_PROXY", "[2001:db8::1]:8443");
        let target = Url::parse("https://[2001:db8::1]:8443/payload").unwrap();
        assert!(no_proxy(&target));
    }

    fn listener() -> TcpListener {
        TcpListener::bind("127.0.0.1:0").unwrap()
    }

    fn request_headers(mut stream: impl Read) -> String {
        let mut request = Vec::new();
        let mut byte = [0];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        String::from_utf8(request).unwrap()
    }

    fn http_probe_server(
        status: &str,
        requests: usize,
    ) -> (String, thread::JoinHandle<()>, Arc<AtomicUsize>) {
        let server = listener();
        let url = format!("http://{}", server.local_addr().unwrap());
        let probes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&probes);
        let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
        let thread = thread::spawn(move || {
            for _ in 0..requests {
                let (mut socket, _) = server.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let request = request_headers(&mut socket);
                assert!(request.starts_with("CONNECT api.github.com:443 HTTP/1.1\r\n"));
                assert!(request.contains("\r\nHost: api.github.com:443\r\n"));
                count.fetch_add(1, Ordering::Relaxed);
                socket.write_all(response.as_bytes()).unwrap();
            }
        });
        (url, thread, probes)
    }

    #[test]
    #[ignore = "uses loopback TCP sockets"]
    fn discover_local_proxy_requires_protocol_and_prefers_system() {
        let (good, good_thread, probes) = http_probe_server("200 Connection established", 2);
        let (bad, bad_thread, _) = http_probe_server("405 Method Not Allowed", 2);
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = discover_local_proxy(
            deadline,
            &[(bad.clone(), "invalid"), (good.clone(), "system")],
            vec![(good.clone(), "common")],
        );
        assert_eq!(result, (Some(good.clone()), "system"));
        assert_eq!(probes.load(Ordering::Relaxed), 1);
        let result = discover_local_proxy(deadline, &[], vec![(good.clone(), "common")]);
        assert_eq!(result, (Some(good), "common"));
        let cancelled = AtomicBool::new(false);
        assert!(probe_local_proxy("http://remote.example:7897", deadline, &cancelled).is_none());
        assert!(probe_local_proxy(&bad, deadline, &cancelled).is_none());
        good_thread.join().unwrap();
        bad_thread.join().unwrap();
    }

    #[test]
    #[ignore = "uses loopback TCP sockets"]
    fn discover_socks_proxy_and_cancellation() {
        let server = listener();
        let address = server.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut greeting = [0; 3];
            socket.read_exact(&mut greeting).unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            socket.write_all(&[5, 0]).unwrap();
            let mut request = [0; 5];
            socket.read_exact(&mut request).unwrap();
            assert_eq!(request, [5, 1, 0, 3, 14]);
            let mut target = [0; 16];
            socket.read_exact(&mut target).unwrap();
            assert_eq!(&target[..14], b"api.github.com");
            assert_eq!(&target[14..], &443_u16.to_be_bytes());
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 1, 187])
                .unwrap();
        });
        let url = format!("socks5://{address}");
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            probe_local_proxy(&url, Instant::now() + Duration::from_secs(2), &cancelled),
            Some(url)
        );
        handle.join().unwrap();
        cancelled.store(true, Ordering::Relaxed);
        let start = Instant::now();
        assert!(probe_local_proxy(
            "http://127.0.0.1:1",
            start + Duration::from_secs(2),
            &cancelled
        )
        .is_none());
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    #[ignore = "uses loopback TCP sockets"]
    fn automatic_proxy_carries_real_https_request_and_respects_overrides() {
        use rcgen::{generate_simple_self_signed, CertifiedKey};
        use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig, ServerConnection, StreamOwned};

        let _env = TestEnv::new();
        static CERT: OnceLock<Vec<u8>> = OnceLock::new();
        let CertifiedKey { cert, key_pair } =
            generate_simple_self_signed(vec!["download.example.test".into()]).unwrap();
        CERT.set(cert.der().to_vec()).unwrap();
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivatePkcs8KeyDer::from(key_pair.serialize_der()).into(),
            )
            .unwrap();
        let origin = listener();
        let origin_addr = origin.local_addr().unwrap();
        let origin = thread::spawn(move || {
            let (socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let conn = ServerConnection::new(Arc::new(config)).unwrap();
            let mut tls = StreamOwned::new(conn, socket);
            assert!(request_headers(&mut tls).starts_with("GET /payload HTTP/1.1\r\n"));
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 19\r\nConnection: close\r\n\r\nverified proxy path").unwrap();
            tls.conn.send_close_notify();
            tls.flush().unwrap();
        });
        let proxy = listener();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let proxy = thread::spawn(move || {
            let (mut downstream, _) = proxy.accept().unwrap();
            downstream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = request_headers(&mut downstream);
            assert!(request.starts_with("CONNECT download.example.test:443 HTTP/1.1\r\n"));
            let mut upstream = TcpStream::connect(origin_addr).unwrap();
            downstream
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .unwrap();
            let mut client_input = downstream.try_clone().unwrap();
            let mut server_output = upstream.try_clone().unwrap();
            let copy = thread::spawn(move || {
                let _ = io::copy(&mut client_input, &mut server_output);
                let _ = server_output.shutdown(Shutdown::Write);
            });
            let _ = io::copy(&mut upstream, &mut downstream);
            let _ = downstream.shutdown(Shutdown::Both);
            copy.join().unwrap();
        });
        *AUTOMATIC_CACHE.lock().unwrap() = Some((
            Instant::now() + Duration::from_secs(60),
            (Some(proxy_url.clone()), "local-proxy"),
        ));
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                *AUTOMATIC_CACHE.lock().unwrap() = None;
            }
        }
        let _reset = Reset;
        let client = Client::new(Duration::from_secs(3), false, |builder| {
            builder
                .add_root_certificate(reqwest::Certificate::from_der(CERT.get().unwrap()).unwrap())
        });
        let url = "https://download.example.test/payload";
        let response = client.get(url).send().unwrap();
        assert_eq!(response.text().unwrap(), "verified proxy path");
        origin.join().unwrap();
        proxy.join().unwrap();
        for (setting, environment, bypass, want) in [
            ("", "", "", proxy_url.as_str()),
            ("off", "", "", ""),
            (
                "http://explicit.example:8080",
                "",
                "",
                "http://explicit.example:8080",
            ),
            (
                "",
                "socks5://environment.example:1080",
                "",
                "socks5://environment.example:1080",
            ),
            ("", "", "*.example.test", ""),
            ("", "", "example.test:80", proxy_url.as_str()),
            ("", "", "example.test:443", ""),
            (
                "http://user:pass@explicit.example:8080",
                "",
                "",
                "http://explicit.example:8080",
            ),
        ] {
            env::set_var("VSM_PROXY", setting);
            env::set_var("HTTPS_PROXY", environment);
            env::set_var("NO_PROXY", bypass);
            assert_eq!(route_for_url(url).unwrap().proxy, want);
        }
    }
}
