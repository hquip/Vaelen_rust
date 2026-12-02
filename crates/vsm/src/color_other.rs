//! Port of `internal/cli/color_other.go` (piece 11).

pub(crate) fn terminal_color() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}
