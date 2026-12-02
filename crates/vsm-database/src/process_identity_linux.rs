//! Port of `internal/database/process_identity_linux.go` (piece 9).

use anyhow::{bail, Result};
use std::{fs, io};

pub(crate) fn process_identity(pid: i64) -> Result<String> {
    let data = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(data) => data,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(err) => return Err(err.into()),
    };
    let Some(end) = data.rfind(')') else {
        bail!("无法读取数据库进程状态");
    };
    let fields: Vec<&str> = data[end + 1..].split_whitespace().collect();
    if fields.len() < 20 {
        bail!("进程状态不完整");
    }
    if fields[0] == "Z" || fields[0] == "X" {
        return Ok(String::new());
    }
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    Ok(format!("{}:{}", boot.trim(), fields[19]))
}
