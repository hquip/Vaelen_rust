//! Port of `internal/cli/update_progress.go` (piece 11).

use std::{
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};
use vsm_updater::Progress;

use crate::extra::human_size;

pub(crate) fn update_progress_printer(
    out: impl Write + Send + 'static,
) -> impl Fn(Progress) + Send + Sync {
    let state = Mutex::new((out, None));
    move |p| {
        let Ok(mut state) = state.lock() else {
            return;
        };
        let key = (p.stage, p.asset.clone(), p.attempt);
        if let Some((last, time)) = &state.1 {
            if *last == key
                && Instant::now().duration_since(*time) < Duration::from_secs(1)
                && p.downloaded < p.total
            {
                return;
            }
        }
        state.1 = Some((key, Instant::now()));
        let out = &mut state.0;
        let asset = &p.asset;
        let route = route_label(&p);
        let _ = match p.stage {
            "checking" => writeln!(out, "正在检查官方 GitHub Release…"),
            "routing" => writeln!(out, "检测本机代理；没有可用代理时尝试国内下载源…"),
            "official-fallback" => writeln!(out, "国内源 SHA256 校验失败，回退官方文件…"),
            "connecting" => writeln!(
                out,
                "连接更新源: {asset} {route} （连续 15 秒无数据将重试）"
            ),
            "retrying" => writeln!(
                out,
                "重试 {asset} · 第 {}/3 次 · 已收 {} · {route}",
                p.attempt,
                human_size(p.downloaded)
            ),
            "parallel" => writeln!(out, "启用 {} 连接分块下载: {asset}", p.connections),
            "fallback" => writeln!(out, "源站未正确支持分块，改为单连接: {asset}"),
            "downloading" => {
                let percent = if p.overall_total == 0 {
                    0.0
                } else {
                    (100.0 * p.overall_downloaded as f64 / p.overall_total as f64).min(100.0)
                };
                writeln!(
                    out,
                    "下载 {asset} · {percent:.1}% · {}/{} · {}/s · 第 {} 次尝试 · {route}",
                    human_size(p.overall_downloaded),
                    human_size(p.overall_total),
                    human_size(p.bytes_per_second as u64),
                    p.attempt
                )
            }
            "verifying" => writeln!(out, "校验 SHA256: {asset}"),
            "extracting" => writeln!(out, "正在解压 macOS 应用…"),
            "validating" => writeln!(out, "验证程序版本、平台或签名: {asset}"),
            "replacing" => writeln!(out, "正在备份并替换程序…"),
            _ => Ok(()),
        };
    }
}

fn route_label(p: &Progress) -> String {
    let network = match p.network.as_str() {
        "local-proxy" => "本机代理",
        "configured-proxy" => "已配置代理",
        "environment-proxy" => "环境变量代理",
        "direct" => "直连",
        _ => "",
    };
    let source = match p.source {
        "cn-mirror" => "国内下载源",
        "github" => "GitHub 官方下载",
        "github-api" => "GitHub 官方接口",
        "github-cdn" => "GitHub 官方 CDN",
        _ => "",
    };
    [network, source]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn update_progress_separates_download_from_validation() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let print = update_progress_printer(Buffer(buffer.clone()));
        print(Progress {
            stage: "downloading",
            asset: "vsm.exe".into(),
            downloaded: 1024,
            total: 2048,
            overall_downloaded: 1024,
            overall_total: 2048,
            bytes_per_second: 512.0,
            attempt: 2,
            ..Default::default()
        });
        for stage in ["verifying", "validating", "replacing"] {
            print(Progress {
                stage,
                asset: "vsm.exe".into(),
                ..Default::default()
            });
        }
        let bytes = buffer.lock().unwrap();
        let output = std::str::from_utf8(&bytes).unwrap();
        for expected in [
            "50.0%",
            "512B/s",
            "第 2 次尝试",
            "校验 SHA256",
            "验证程序版本",
            "备份并替换",
        ] {
            assert!(output.contains(expected), "{output}");
        }
    }
}
