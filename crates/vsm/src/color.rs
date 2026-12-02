//! Port of `internal/cli/color.go` (piece 11).

pub(crate) fn colorize(color: &str, text: &str) -> String {
    if std::env::var_os("NO_COLOR").is_some()
        || std::env::var("TERM").as_deref() == Ok("dumb")
        || (std::env::var("FORCE_COLOR").as_deref() != Ok("1") && !terminal_color())
    {
        return text.to_owned();
    }
    format!("\x1b[{color}m{text}\x1b[0m")
}

#[cfg(not(windows))]
use crate::color_other::terminal_color;
#[cfg(windows)]
use crate::color_windows::terminal_color;
