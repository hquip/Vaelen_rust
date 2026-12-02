//! Port of `internal/database/process_identity_darwin.go` (piece 9).

use anyhow::Result;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) fn process_identity(pid: i64) -> Result<String> {
    let mut child = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("ps timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output()?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
        Some(1) => Ok(String::new()),
        _ => anyhow::bail!("ps: {}", out.status),
    }
}
