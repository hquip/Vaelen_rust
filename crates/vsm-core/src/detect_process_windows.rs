//! Port of `internal/core/detect_process_windows.go` (piece 6).

use anyhow::{bail, Result};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

/// Builds the command that runs `bin` with its version probe arguments. Batch
/// launchers run through `cmd.exe` with an exact command line so that legal
/// path characters are never re-parsed as shell syntax.
pub(crate) fn version_probe_command(
    bin: &str,
    args: &[String],
    batch_flag: &str,
) -> Result<Command> {
    let ext = Path::new(bin)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if ext != "cmd" && ext != "bat" {
        let mut cmd = Command::new(bin);
        cmd.args(args);
        return Ok(cmd);
    }
    if bin.contains(['%', '"', '\r', '\n', '\0']) {
        bail!("批处理版本探测不支持该路径，请选择安装目录以读取元数据");
    }
    let shell = Path::new(&crate::detect::getenv("SystemRoot"))
        .join("System32")
        .join("cmd.exe");
    let mut cmd = Command::new(shell);
    cmd.raw_arg(format!(r#"/d /v:off /s /c ""{bin}" {batch_flag}""#));
    Ok(cmd)
}
