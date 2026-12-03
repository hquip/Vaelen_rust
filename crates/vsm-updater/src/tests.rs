use crate::{
    download::{sha256, DownloadConfig},
    lock::acquire_update_lock,
    network::{download_network, DownloadNetwork},
    progress::Operation,
    updater::{adjacent_gui, cli_asset, replace_files, Replacement},
    Asset, Client, Context, Info, Progress,
};
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, Condvar, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::{tempdir, TempDir};

const REPOSITORY: &str = "https://github.com/hquip/Vaelen_rust";
const VERSION: &str = "v1.0.5";
const FIXTURE_IDLE: Duration = Duration::from_secs(2);

fn asset(name: String, data: &[u8]) -> Asset {
    Asset {
        url: format!("{REPOSITORY}/releases/download/{VERSION}/{name}"),
        name,
        size: data.len() as u64,
        digest: format!("sha256:{}", sha256(data)),
        id: 0,
    }
}

fn info(data: &[u8]) -> Info {
    Info {
        current: "v1.0.4".into(),
        latest: VERSION.into(),
        available: true,
        url: format!("{REPOSITORY}/releases/tag/{VERSION}"),
        notes: String::new(),
        assets: vec![asset(cli_asset(), data)],
    }
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

impl Request {
    fn range(&self) -> (usize, usize) {
        let (start, end) = self.headers["range"]
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        (start.parse().unwrap(), end.parse().unwrap())
    }
}

struct Server {
    addr: SocketAddr,
    url: String,
    server: Option<thread::JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
}

impl Server {
    fn new(handler: impl Fn(Request, TcpStream) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let handler = Arc::new(handler);
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            loop {
                let (stream, _) = listener.accept().unwrap();
                if stop.load(SeqCst) {
                    break;
                }
                let handler = handler.clone();
                requests.push(thread::spawn(move || {
                    stream.set_nodelay(true).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap().to_string();
                    let path = parts.next().unwrap().to_string();
                    let mut headers = HashMap::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                            break;
                        }
                        if let Some((name, value)) = line.split_once(':') {
                            headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                        }
                    }
                    handler(
                        Request {
                            method,
                            path,
                            headers,
                        },
                        reader.into_inner(),
                    );
                }));
            }
            for request in requests {
                request.join().unwrap();
            }
        });
        Self {
            addr,
            url,
            server: Some(server),
            stopping,
        }
    }

    fn client(&self, idle: Duration, parallel_from: usize) -> Client {
        let mut client = Client::new();
        client.fixture = Some(self.url.clone());
        client.http = vsm_netcfg::direct_client(Duration::ZERO).with_idle_timeout(idle);
        client.network_policy = |_| DownloadNetwork {
            source: "direct".into(),
            mirrors: Vec::new(),
        };
        client.metadata_proxy = Some(false);
        client.config = DownloadConfig {
            idle,
            parallel_from,
            connections: 4,
        };
        client
    }

    fn standard_client(&self) -> Client {
        self.client(FIXTURE_IDLE, 8 << 20)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopping.store(true, SeqCst);
        let _ = TcpStream::connect(self.addr);
        let joined = self.server.take().unwrap().join();
        if !thread::panicking() {
            joined.unwrap();
        }
    }
}

fn send(stream: &mut TcpStream, status: u16, length: usize, headers: &str, data: &[u8]) {
    let mut response = format!(
        "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n"
    ).into_bytes();
    response.extend_from_slice(data);
    let _ = stream.write_all(&response);
}

fn stall_until_disconnected(mut stream: TcpStream) {
    match stream.read(&mut [0]) {
        Ok(0) => {}
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
            ) => {}
        result => panic!("expected client to disconnect from stalled response, got {result:?}"),
    }
}

fn ok(stream: &mut TcpStream, data: &[u8]) {
    send(stream, 200, data.len(), "", data);
}

fn partial(stream: &mut TcpStream, start: usize, end: usize, total: usize, data: &[u8]) {
    send(
        stream,
        206,
        end - start + 1,
        &format!("Content-Range: bytes {start}-{end}/{total}\r\n"),
        data,
    );
}

fn download(client: &Client, ctx: &Context, info: &Info, dest: &Path) -> anyhow::Result<()> {
    client.download(ctx, &mut Operation::default(), info, &cli_asset(), dest)
}

fn verified(client: &Client, info: &Info, expected: &[u8]) {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("verified");
    download(client, &Context::default(), info, &dest).unwrap();
    assert_eq!(fs::read(dest).unwrap(), expected);
}

fn release_server(data: &'static [u8], info: &Info) -> Server {
    let metadata = json!({"tag_name": VERSION, "body": null, "assets": info.assets}).to_string();
    Server::new(move |request, mut stream| {
        if request.path.contains("/download/") {
            ok(&mut stream, data);
        } else {
            assert!(request.path.ends_with("/latest") || request.path.ends_with("/tags/v1.0.5"));
            ok(&mut stream, metadata.as_bytes());
        }
    })
}

#[test]
fn update_source_and_version_boundaries() {
    let server = release_server(b"payload", &info(b"payload"));
    let client = server.standard_client();
    let ctx = Context::default();
    let mut info = client.check(&ctx, "v1.0.4", "").unwrap();
    assert!(info.available);
    assert_eq!(info.latest, VERSION);
    assert!(client.check(&ctx, "v1.0.5-rc.1", "").unwrap().available);
    assert!(!client.check(&ctx, "v01.0.5+local", "").unwrap().available);
    let original = info.assets[0].url.clone();
    for source in [
        "https://evil.example/file".into(),
        original.replace("v1.0.5", "v1.0.4"),
    ] {
        info.assets[0].url = source;
        assert!(info.asset(&cli_asset()).is_err());
    }
    for version in ["../v1", "v1.0.5-rc.1", "latest"] {
        assert!(client.check(&ctx, "v1.0.4", version).is_err());
    }
    info.current = "v1.0.6".into();
    assert!(client
        .apply(&ctx, &info, Path::new("unused"), false)
        .unwrap_err()
        .to_string()
        .contains("拒绝降级"));
}

#[test]
fn adjacent_gui_finds_unrenamed_release_download() {
    let dir = tempdir().unwrap();
    let asset = "vsm-gui-windows-amd64.exe";
    let download = dir.path().join(asset);
    fs::write(&download, "old").unwrap();
    assert_eq!(adjacent_gui(dir.path(), "vsm-gui.exe", asset), download);
    let canonical = dir.path().join("vsm-gui.exe");
    fs::write(&canonical, "canonical").unwrap();
    assert_eq!(adjacent_gui(dir.path(), "vsm-gui.exe", asset), canonical);
}

#[test]
fn checksum_manifest_fallback() {
    let data = b"verified payload";
    let manifest = format!("{} *{}\n", sha256(data), cli_asset());
    for name in ["SHA256SUMS".into(), format!("{}.sha256", cli_asset())] {
        let mut info = info(data);
        info.assets[0].digest.clear();
        info.assets.push(asset(name, manifest.as_bytes()));
        let body = manifest.clone();
        let manifest_path = info.assets[1].name.clone();
        let server = Server::new(move |request, mut stream| {
            ok(
                &mut stream,
                if request.path.ends_with(&manifest_path) {
                    body.as_bytes()
                } else {
                    data
                },
            );
        });
        let client = server.standard_client();
        verified(&client, &info, data);
        let dir = tempdir().unwrap();
        let dest = dir.path().join("unverified");
        info.assets[1].digest = format!("sha256:{}", "0".repeat(64));
        assert!(download(&client, &Context::default(), &info, &dest).is_err());
        assert!(!dest.exists());
    }
}

fn release_cli() -> &'static Path {
    static BUILD: OnceLock<(TempDir, PathBuf)> = OnceLock::new();
    &BUILD
        .get_or_init(|| {
            let dir = tempdir().unwrap();
            let source = dir.path().join("main.rs");
            let binary = dir
                .path()
                .join(format!("release{}", std::env::consts::EXE_SUFFIX));
            fs::write(
                &source,
                format!(
                    r#"fn main() {{
            if std::env::args().nth(1).as_deref() == Some("version") {{
                println!("vsm {VERSION}");
            }} else {{
                std::process::exit(1);
            }}
        }}"#
                ),
            )
            .unwrap();
            let status = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg(source)
                .arg("-o")
                .arg(&binary)
                .status()
                .unwrap();
            assert!(status.success());
            (dir, binary)
        })
        .1
}

fn release_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| fs::read(release_cli()).unwrap())
}

#[test]
fn update_verifies_before_replacing_and_rolls_back() {
    let data = release_bytes();
    let info = info(data);
    let server = release_server(data, &info);
    let client = server.standard_client();
    let ctx = Context::default();
    let dir = tempdir().unwrap();
    let target = dir
        .path()
        .join(format!("vsm{}", std::env::consts::EXE_SUFFIX));
    fs::write(&target, b"old").unwrap();
    let mut bad = info.clone();
    bad.assets[0].digest = format!("sha256:{}", "0".repeat(64));
    assert!(client.apply(&ctx, &bad, &target, false).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"old");
    let result = client.apply(&ctx, &info, &target, false).unwrap();
    assert_eq!(result.updated, [target.canonicalize().unwrap()]);
    assert!(result.restart_required);
    assert_eq!(fs::read(&target).unwrap(), data);
    drop(acquire_update_lock(dir.path()).unwrap());

    let stage = dir.path().join(".vsm-update-owned");
    fs::create_dir(&stage).unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    let first_new = stage.join("new");
    fs::write(&first, "first-old").unwrap();
    fs::write(&second, "second-old").unwrap();
    fs::write(&first_new, "new").unwrap();
    assert!(replace_files(
        VERSION,
        &stage,
        &[
            Replacement {
                target: first.clone(),
                staged: first_new
            },
            Replacement {
                target: second.clone(),
                staged: stage.join("missing")
            },
        ]
    )
    .is_err());
    assert_eq!(fs::read(first).unwrap(), b"first-old");
    assert_eq!(fs::read(second).unwrap(), b"second-old");
}

#[test]
fn install_matching_cli_leaves_unrelated_old_copy_untouched() {
    let data = release_bytes();
    let server = release_server(data, &info(data));
    let dir = tempdir().unwrap();
    let canonical = dir
        .path()
        .join(format!("vsm{}", std::env::consts::EXE_SUFFIX));
    fs::write(&canonical, b"old CLI").unwrap();
    let installed = server
        .standard_client()
        .install_cli(&Context::default(), VERSION, dir.path())
        .unwrap();
    assert_eq!(installed, dir.path().join(cli_asset()));
    assert_eq!(fs::read(installed).unwrap(), data);
    assert_eq!(fs::read(canonical).unwrap(), b"old CLI");
}

#[test]
fn running_executable_can_be_replaced() {
    const CHILD: &str = "VSM_TEST_REPLACE_STAGE";
    if let Some(stage) = std::env::var_os(CHILD) {
        let stage = PathBuf::from(stage);
        let target = std::env::current_exe().unwrap();
        let staged = stage.join("new");
        fs::copy(&target, &staged).unwrap();
        let result = replace_files(VERSION, &stage, &[Replacement { target, staged }]).unwrap();
        assert_eq!(result.updated.len(), 1);
        return;
    }
    let dir = tempdir().unwrap();
    let copy = dir
        .path()
        .join(format!("running-test{}", std::env::consts::EXE_SUFFIX));
    fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    let stage = dir.path().join(".vsm-update-running");
    fs::create_dir(&stage).unwrap();
    let out = Command::new(&copy)
        .args(["--exact", "tests::running_executable_can_be_replaced"])
        .env(CHILD, &stage)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(copy.is_file());
}

#[test]
fn update_lock_recovers_old_file_and_prevents_concurrent_writers() {
    let dir = tempdir().unwrap();
    let old = dir.path().join(".vsm-update.lock");
    fs::write(&old, []).unwrap();
    let lock = acquire_update_lock(dir.path()).unwrap();
    assert!(acquire_update_lock(dir.path()).is_err());
    drop(lock);
    drop(acquire_update_lock(dir.path()).unwrap());
    assert!(old.is_file());
}

#[test]
fn update_lock_releases_after_process_death() {
    const CHILD: &str = "VSM_TEST_UPDATE_LOCK_CHILD";
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        let _lock = acquire_update_lock(&dir).unwrap();
        fs::write(dir.join("ready"), []).unwrap();
        loop {
            thread::park();
        }
    }
    let dir = tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::update_lock_releases_after_process_death"])
        .env(CHILD, dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !dir.path().join("ready").exists() && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(10));
    }
    let locked = acquire_update_lock(dir.path()).is_err();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(locked, "child process never acquired the update lock");
    drop(acquire_update_lock(dir.path()).unwrap());
}

#[cfg(target_os = "macos")]
#[test]
fn mac_os_whole_bundle_update() {
    let dir = tempdir().unwrap();
    let app = dir.path().join("VSM.app");
    let macos = app.join("Contents/MacOS");
    fs::create_dir_all(&macos).unwrap();
    let cli = macos.join("vsm");
    fs::copy(release_cli(), &cli).unwrap();
    fs::copy(release_cli(), macos.join("vsm-gui")).unwrap();
    fs::write(app.join("Contents/Info.plist"), r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleExecutable</key><string>vsm-gui</string><key>CFBundleIdentifier</key><string>io.github.hquip.vsm</string><key>CFBundlePackageType</key><string>APPL</string></dict></plist>"#).unwrap();
    for target in [&cli, &app] {
        assert!(Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(target)
            .status()
            .unwrap()
            .success());
    }
    let archive = dir.path().join("update.zip");
    assert!(Command::new("/usr/bin/ditto")
        .args(["-c", "-k", "--keepParent"])
        .arg(&app)
        .arg(&archive)
        .status()
        .unwrap()
        .success());
    let data = fs::read(archive).unwrap();
    let mut info = info(&data);
    info.assets = vec![asset("vsm-gui-macos-universal.zip".into(), &data)];
    let server = Server::new(move |_, mut stream| ok(&mut stream, &data));
    let current_app = dir.path().join("installed/VSM.app");
    let exe = current_app.join("Contents/MacOS/vsm-gui");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, b"old").unwrap();
    let result = server
        .standard_client()
        .apply(&Context::default(), &info, &exe, true)
        .unwrap();
    assert_eq!(result.updated, [current_app.canonicalize().unwrap()]);
    assert_eq!(result.backups.len(), 1);
    assert_eq!(
        fs::read(result.backups[0].join("Contents/MacOS/vsm-gui")).unwrap(),
        b"old"
    );
    let output = Command::new(current_app.join("Contents/MacOS/vsm"))
        .arg("version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "vsm v1.0.5");
}

fn capture(client: Client) -> (Client, Arc<Mutex<Vec<Progress>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let progress = seen.clone();
    (
        client.with_progress(move |p| progress.lock().unwrap().push(p)),
        seen,
    )
}

#[test]
fn streaming_progress_arrives_before_download_finishes() {
    let data = b"streaming payload";
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let server = Server::new(move |_, mut stream| {
        send(&mut stream, 200, data.len(), "", &data[..4]);
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        let _ = stream.write_all(&data[4..]);
    });
    let (tx, rx) = mpsc::channel();
    let client = server
        .client(Duration::from_secs(5), usize::MAX)
        .with_progress(move |p| {
            let _ = tx.send(p);
        });
    let dir = tempdir().unwrap();
    let dest = dir.path().join("verified");
    thread::scope(|scope| {
        let dest = &dest;
        let task = scope.spawn(move || download(&client, &Context::default(), &info(data), dest));
        let progress = (0..10)
            .find_map(|_| {
                rx.recv_timeout(Duration::from_secs(3))
                    .ok()
                    .filter(|p| p.stage == "downloading" && p.downloaded > 0)
            })
            .unwrap();
        assert!(!dest.exists());
        assert!(progress.downloaded < data.len() as u64);
        assert_eq!(progress.total, data.len() as u64);
        assert!(progress.bytes_per_second.is_finite() && progress.bytes_per_second > 0.0);
        release.send(()).unwrap();
        task.join().unwrap().unwrap();
    });
    assert!(rx
        .try_iter()
        .any(|p| p.stage == "verifying" && p.downloaded == data.len() as u64));
    assert_eq!(fs::read(dest).unwrap(), data);
}

#[test]
fn retry_progress_resets_bytes_and_reports_attempt() {
    let data = [42; 512];
    let count = AtomicUsize::new(0);
    let (ack, observed) = mpsc::channel();
    let observed = Mutex::new(observed);
    let server = Server::new(move |request, mut stream| {
        if count.fetch_add(1, SeqCst) == 0 {
            send(&mut stream, 200, data.len(), "", &[9; 100]);
            observed.lock().unwrap().recv_timeout(FIXTURE_IDLE).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
        } else {
            assert_eq!(request.headers["range"], "bytes=100-511");
            ok(&mut stream, &data);
        }
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let progress = seen.clone();
    let client = server.standard_client().with_progress(move |p| {
        if p.attempt == 1 && p.stage == "downloading" && p.downloaded > 0 {
            ack.send(()).unwrap();
        }
        progress.lock().unwrap().push(p);
    });
    verified(&client, &info(&data), &data);
    let seen = seen.lock().unwrap();
    for downloaded in [0, data.len() as u64] {
        assert!(
            seen.iter()
                .any(|p| p.stage == "downloading" && p.attempt == 2 && p.downloaded == downloaded),
            "missing {downloaded} bytes on attempt 2: {seen:?}"
        );
    }
}

#[test]
fn progress_cannot_turn_checksum_failure_into_success() {
    let data = b"damaged";
    let mut info = info(data);
    info.assets[0].digest = format!("sha256:{}", "0".repeat(64));
    let server = release_server(data, &info);
    let (client, seen) = capture(server.standard_client());
    let dir = tempdir().unwrap();
    let target = dir.path().join("vsm");
    fs::write(&target, "old-program").unwrap();
    assert!(client
        .apply(&Context::default(), &info, &target, false)
        .is_err());
    assert_eq!(fs::read(target).unwrap(), b"old-program");
    let seen = seen.lock().unwrap();
    assert!(!seen.iter().any(|p| matches!(p.stage, "done" | "replacing")));
    assert_eq!(seen.last().unwrap().stage, "failed");
}

#[test]
fn progress_respects_cancellation() {
    let data = b"canceled";
    let server = release_server(data, &info(data));
    let ctx = Context::default();
    let token = ctx.clone();
    let client = server.standard_client().with_progress(move |p| {
        if p.downloaded > 0 {
            token.cancel();
        }
    });
    let dir = tempdir().unwrap();
    let dest = dir.path().join("canceled");
    assert_eq!(
        download(&client, &ctx, &info(data), &dest)
            .unwrap_err()
            .to_string(),
        "context canceled"
    );
    assert!(!dest.exists());
}

#[test]
fn aggregate_progress_and_completion() {
    let (client, seen) = capture(Client::new());
    let op = Operation {
        file_index: 2,
        file_count: 2,
        asset: "GUI".into(),
        size: 200,
        completed: 100,
        total: 300,
        ..Operation::default()
    };
    client.report(
        &op,
        Progress {
            stage: "downloading",
            downloaded: 50,
            ..Progress::default()
        },
    );
    client.stage(&op, "done");
    let seen = seen.lock().unwrap();
    assert_eq!(
        (
            seen[0].overall_downloaded,
            seen[0].overall_total,
            seen[0].file_index,
            seen[0].file_count
        ),
        (150, 300, 2, 2)
    );
    assert_eq!(seen[1].overall_downloaded, 300);
}

#[test]
fn automatic_network_policy_prefers_proxy_and_honors_mirror_off() {
    let asset = asset(cli_asset(), b"payload");
    let custom = "https://mirror.example";
    let route = vsm_netcfg::Route {
        proxy: "http://localhost:8080".into(),
        source: "environment".into(),
    };
    let proxy = download_network(&asset, Some(&route), "auto", Some(custom));
    assert_eq!(proxy.source, route.source);
    assert!(proxy.mirrors.is_empty());
    assert!(download_network(&asset, None, "off", Some(custom))
        .mirrors
        .is_empty());
    assert_eq!(
        download_network(&asset, None, "custom", Some(custom)).mirrors,
        [format!("{custom}/{}", asset.url)]
    );
    assert_eq!(
        download_network(&asset, None, "auto", Some(custom))
            .mirrors
            .len(),
        2
    );
}

#[test]
fn official_metadata_can_bypass_rate_limited_proxy_without_mirroring() {
    let info = info(b"release");
    let body = json!({"tag_name": VERSION, "assets": info.assets}).to_string();
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let server = Server::new(move |request, mut stream| {
        assert!(request.path.ends_with("/latest"));
        if count.fetch_add(1, SeqCst) == 0 {
            send(&mut stream, 429, 0, "", b"");
        } else {
            ok(&mut stream, body.as_bytes());
        }
    });
    let mut client = server.standard_client();
    client.metadata_proxy = Some(true);
    client.network_policy = |_| panic!("metadata must not be mirrored");
    assert_eq!(
        client
            .check(&Context::default(), "v1.0.4", "")
            .unwrap()
            .latest,
        VERSION
    );
    assert_eq!(requests.load(SeqCst), 2);
}

#[test]
fn download_mirror_fallback_preserves_official_checksum() {
    for mode in ["good", "bad-hash", "html", "unavailable", "all-corrupt"] {
        let data = b"verified-official-release";
        let mirror = Arc::new(AtomicUsize::new(0));
        let official = Arc::new(AtomicUsize::new(0));
        let (m, o) = (mirror.clone(), official.clone());
        let server = Server::new(move |request, mut stream| {
            if request.path.starts_with("/mirror/") {
                m.fetch_add(1, SeqCst);
                match mode {
                    "bad-hash" | "all-corrupt" => ok(&mut stream, &[b'x'; 25]),
                    "html" => ok(&mut stream, b"<html>"),
                    "unavailable" => send(&mut stream, 502, 0, "", b""),
                    _ => ok(&mut stream, data),
                }
            } else {
                o.fetch_add(1, SeqCst);
                ok(
                    &mut stream,
                    if mode == "all-corrupt" {
                        &[b'x'; 25]
                    } else {
                        data
                    },
                );
            }
        });
        let mut client = server.standard_client();
        client.network_policy = |_| DownloadNetwork {
            source: "direct".into(),
            mirrors: vec!["https://mirror.example/mirror/release".into()],
        };
        let (client, seen) = capture(client);
        let dir = tempdir().unwrap();
        let dest = dir.path().join("verified");
        let result = download(&client, &Context::default(), &info(data), &dest);
        if mode == "all-corrupt" {
            assert!(result.unwrap_err().to_string().contains("SHA256"));
            assert!(!dest.exists());
        } else {
            result.unwrap();
            assert_eq!(fs::read(dest).unwrap(), data);
        }
        assert_eq!(mirror.load(SeqCst), 1);
        assert_eq!(official.load(SeqCst), usize::from(mode != "good"));
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|p| p.stage == "official-fallback"),
            matches!(mode, "bad-hash" | "all-corrupt")
        );
    }
}

#[test]
fn update_download_switches_official_route_on_no_response() {
    let data = b"release";
    let mut info = info(data);
    info.assets[0].id = 123;
    let direct = Arc::new(AtomicUsize::new(0));
    let count = direct.clone();
    let server = Server::new(move |request, mut stream| {
        if request.path.ends_with("/assets/123") {
            assert_eq!(request.headers["accept"], "application/octet-stream");
            ok(&mut stream, data);
        } else {
            count.fetch_add(1, SeqCst);
            stall_until_disconnected(stream);
        }
    });
    verified(&server.standard_client(), &info, data);
    assert_eq!(direct.load(SeqCst), 1);
}

#[test]
fn update_download_body_stall_resumes_through_official_api() {
    let data = [42; 512];
    let mut info = info(&data);
    info.assets[0].id = 123;
    let server = Server::new(move |request, mut stream| {
        if request.path.ends_with("/assets/123") {
            assert_eq!(request.range(), (100, 511));
            partial(&mut stream, 100, 511, data.len(), &data[100..]);
        } else {
            send(&mut stream, 200, data.len(), "", &data[..100]);
            stall_until_disconnected(stream);
        }
    });
    verified(&server.standard_client(), &info, &data);
}

#[test]
fn update_download_resumes_after_dropped_body() {
    let data = [59; 9000];
    let count = AtomicUsize::new(0);
    let server = Server::new(move |request, mut stream| {
        if count.fetch_add(1, SeqCst) == 0 {
            send(&mut stream, 200, data.len(), "", &data[..100]);
        } else {
            assert_eq!(request.range(), (100, data.len() - 1));
            partial(&mut stream, 100, data.len() - 1, data.len(), &data[100..]);
        }
    });
    verified(&server.standard_client(), &info(&data), &data);
}

#[test]
fn update_download_parallel_retains_completed_chunks() {
    let data = [61; 1025];
    let seen = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let active = seen.clone();
    let server = Server::new(move |request, mut stream| {
        let (start, end) = request.range();
        if start > 0 {
            let (ranges, ready) = &*active;
            let mut ranges = ranges.lock().unwrap();
            ranges.push((start, end));
            if ranges.len() == 4 {
                ready.notify_all();
            }
            let (ranges, _) = ready
                .wait_timeout_while(ranges, Duration::from_secs(2), |r| r.len() < 4)
                .unwrap();
            assert!(ranges.len() >= 4);
        }
        let read_end = if start == 1 { 38 } else { end + 1 };
        partial(&mut stream, start, end, data.len(), &data[start..read_end]);
    });
    let (client, progress) = capture(server.client(Duration::from_secs(3), 1024));
    verified(&client, &info(&data), &data);
    let ranges = seen.0.lock().unwrap();
    assert_eq!(ranges.len(), 5);
    assert!(ranges.contains(&(38, 256)));
    assert!(progress
        .lock()
        .unwrap()
        .iter()
        .any(|p| p.stage == "parallel" && p.connections == 4));
}

#[test]
fn update_download_range_fallback_does_not_mix_partial_bodies() {
    let data = [27; 1025];
    let full = Arc::new(AtomicUsize::new(0));
    let count = full.clone();
    let server = Server::new(move |request, mut stream| {
        match request.headers.get("range").map(String::as_str) {
            Some("bytes=0-0") => partial(&mut stream, 0, 0, data.len(), &[0]),
            Some(_) => ok(&mut stream, &[0; 1025]),
            None => {
                count.fetch_add(1, SeqCst);
                ok(&mut stream, &data);
            }
        }
    });
    verified(
        &server.client(Duration::from_secs(2), 1024),
        &info(&data),
        &data,
    );
    assert_eq!(full.load(SeqCst), 1);
}

#[test]
fn update_download_bad_range_and_hash_cannot_write_destination() {
    let data = [54; 1025];
    for mode in ["range", "hash", "extra", "cancel"] {
        let server = Server::new(move |request, mut stream| {
            let (start, end) = request.range();
            let mut body = data[start..=end].to_vec();
            if mode == "hash" {
                body[0] ^= 0xff;
            }
            if mode == "extra" {
                body.push(42);
            }
            send(
                &mut stream,
                206,
                body.len(),
                &format!(
                    "Content-Range: bytes {start}-{end}/{}\r\n",
                    data.len() + usize::from(mode == "range")
                ),
                &body,
            );
        });
        let mut client = server.client(Duration::from_secs(2), 1024);
        let ctx = Context::default();
        if mode == "cancel" {
            let token = ctx.clone();
            client = client.with_progress(move |p| {
                if p.downloaded > 0 {
                    token.cancel();
                }
            });
        }
        let dir = tempdir().unwrap();
        let dest = dir.path().join("untouched");
        assert!(
            download(&client, &ctx, &info(&data), &dest).is_err(),
            "{mode}"
        );
        assert!(!dest.exists());
    }
}

#[test]
fn update_download_reuses_resolved_cdn_after_stalled_route() {
    let data = [55; 1025];
    let mut info = info(&data);
    info.assets[0].id = 123;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let calls = requests.clone();
    let server = Server::new(move |request, mut stream| {
        calls.lock().unwrap().push(request.path.clone());
        if request.path == "/cdn" {
            let (start, end) = request.range();
            partial(&mut stream, start, end, data.len(), &data[start..=end]);
        } else if request.path.ends_with("/assets/123") {
            send(&mut stream, 302, 0, "Location: /cdn\r\n", b"");
        } else {
            stall_until_disconnected(stream);
        }
    });
    verified(&server.client(FIXTURE_IDLE, 1024), &info, &data);
    let calls = requests.lock().unwrap();
    assert_eq!(calls.len(), 7, "unexpected requests: {calls:?}");
    assert_eq!(calls.iter().filter(|p| p.as_str() == "/cdn").count(), 5);
}

#[test]
fn update_succeeds_when_github_api_rate_limits() {
    let data = release_bytes();
    let asset_name = cli_asset();
    let sums = format!("{}  {asset_name}\n", sha256(data));
    for status in [403u16, 429u16] {
        let latest_heads = Arc::new(AtomicUsize::new(0));
        let asset_heads = Arc::new(AtomicUsize::new(0));
        let (lh, ah) = (latest_heads.clone(), asset_heads.clone());
        let sums_body = sums.clone();
        let asset_path = format!("/hquip/Vaelen_rust/releases/download/{VERSION}/{asset_name}");
        let sums_path = format!("/hquip/Vaelen_rust/releases/download/{VERSION}/SHA256SUMS");
        let server = Server::new(move |request, mut stream| {
            if request.path.starts_with("/repos/") {
                send(&mut stream, status, 0, "", b"");
            } else if request.path == "/hquip/Vaelen_rust/releases/latest" {
                assert_eq!(request.method, "HEAD");
                lh.fetch_add(1, SeqCst);
                send(
                    &mut stream,
                    302,
                    0,
                    &format!("Location: /hquip/Vaelen_rust/releases/tag/{VERSION}\r\n"),
                    b"",
                );
            } else if request.path == format!("/hquip/Vaelen_rust/releases/tag/{VERSION}") {
                assert_eq!(request.method, "HEAD");
                send(&mut stream, 200, 0, "", b"");
            } else if request.path == sums_path {
                assert_eq!(request.method, "GET");
                ok(&mut stream, sums_body.as_bytes());
            } else if request.path == asset_path {
                if request.method == "HEAD" {
                    ah.fetch_add(1, SeqCst);
                    send(&mut stream, 200, data.len(), "", b"");
                } else {
                    assert_eq!(request.method, "GET");
                    ok(&mut stream, data);
                }
            } else {
                panic!("unexpected request: {} {}", request.method, request.path);
            }
        });
        let client = server.standard_client();
        let ctx = Context::default();

        let checked = client.check(&ctx, "v1.0.4", "").unwrap();
        assert_eq!(checked.latest, VERSION);
        assert!(checked.available);
        assert_eq!(checked.url, format!("{REPOSITORY}/releases/tag/{VERSION}"));
        assert_eq!(latest_heads.load(SeqCst), 1);
        assert_eq!(asset_heads.load(SeqCst), 0);

        let dir = tempdir().unwrap();
        let target = dir
            .path()
            .join(format!("vsm{}", std::env::consts::EXE_SUFFIX));
        fs::write(&target, b"old").unwrap();
        let result = client.apply(&ctx, &checked, &target, false).unwrap();
        assert_eq!(result.version, VERSION);
        assert_eq!(result.updated, [target.canonicalize().unwrap()]);
        assert_eq!(fs::read(&target).unwrap(), data);
        assert_eq!(asset_heads.load(SeqCst), 1);

        let pinned = client.check(&ctx, "v1.0.4", VERSION).unwrap();
        assert_eq!(pinned.latest, VERSION);
        assert_eq!(latest_heads.load(SeqCst), 1);
    }
}

#[test]
fn update_web_fallback_runs_when_proxy_and_direct_api_both_rate_limit() {
    let data = b"payload";
    let sums = format!("{}  {}\n", sha256(data), cli_asset());
    let api_calls = Arc::new(AtomicUsize::new(0));
    let calls = api_calls.clone();
    let server = Server::new(move |request, mut stream| {
        if request.path.starts_with("/repos/") {
            calls.fetch_add(1, SeqCst);
            send(&mut stream, 403, 0, "", b"");
        } else if request.path == "/hquip/Vaelen_rust/releases/latest" {
            send(
                &mut stream,
                302,
                0,
                &format!("Location: /hquip/Vaelen_rust/releases/tag/{VERSION}\r\n"),
                b"",
            );
        } else if request.path == format!("/hquip/Vaelen_rust/releases/tag/{VERSION}") {
            send(&mut stream, 200, 0, "", b"");
        } else if request.path
            == format!("/hquip/Vaelen_rust/releases/download/{VERSION}/SHA256SUMS")
        {
            ok(&mut stream, sums.as_bytes());
        } else {
            panic!("unexpected request: {} {}", request.method, request.path);
        }
    });
    let mut client = server.standard_client();
    client.metadata_proxy = Some(true);
    let checked = client.check(&Context::default(), "v1.0.4", "").unwrap();
    assert_eq!(checked.latest, VERSION);
    assert!(checked.available);
    assert_eq!(api_calls.load(SeqCst), 2);
}

#[test]
fn update_web_fallback_rejects_prerelease_redirect_and_bad_checksum() {
    let server = Server::new(move |request, mut stream| {
        if request.path.starts_with("/repos/") {
            send(&mut stream, 403, 0, "", b"");
        } else if request.path == "/hquip/Vaelen_rust/releases/latest" {
            send(
                &mut stream,
                302,
                0,
                "Location: /hquip/Vaelen_rust/releases/tag/v1.0.5-rc.1\r\n",
                b"",
            );
        } else {
            send(&mut stream, 200, 0, "", b"");
        }
    });
    assert!(server
        .standard_client()
        .check(&Context::default(), "v1.0.4", "")
        .is_err());

    let data = release_bytes();
    let asset_name = cli_asset();
    let bad_sums = format!("{}  {asset_name}\n", "0".repeat(64));
    let asset_path = format!("/hquip/Vaelen_rust/releases/download/{VERSION}/{asset_name}");
    let sums_path = format!("/hquip/Vaelen_rust/releases/download/{VERSION}/SHA256SUMS");
    let server = Server::new(move |request, mut stream| {
        if request.path.starts_with("/repos/") {
            send(&mut stream, 403, 0, "", b"");
        } else if request.path == "/hquip/Vaelen_rust/releases/latest" {
            send(
                &mut stream,
                302,
                0,
                &format!("Location: /hquip/Vaelen_rust/releases/tag/{VERSION}\r\n"),
                b"",
            );
        } else if request.path == format!("/hquip/Vaelen_rust/releases/tag/{VERSION}") {
            send(&mut stream, 200, 0, "", b"");
        } else if request.path == sums_path {
            ok(&mut stream, bad_sums.as_bytes());
        } else if request.path == asset_path {
            if request.method == "HEAD" {
                send(&mut stream, 200, data.len(), "", b"");
            } else {
                ok(&mut stream, data);
            }
        } else {
            panic!("unexpected request: {} {}", request.method, request.path);
        }
    });
    let client = server.standard_client();
    let ctx = Context::default();
    let checked = client.check(&ctx, "v1.0.4", "").unwrap();
    let dir = tempdir().unwrap();
    let target = dir
        .path()
        .join(format!("vsm{}", std::env::consts::EXE_SUFFIX));
    fs::write(&target, b"old").unwrap();
    assert!(client
        .apply(&ctx, &checked, &target, false)
        .unwrap_err()
        .to_string()
        .contains("SHA256"));
    assert_eq!(fs::read(&target).unwrap(), b"old");
}
