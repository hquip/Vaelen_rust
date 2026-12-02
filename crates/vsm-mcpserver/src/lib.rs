//! Port of `internal/mcpserver` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

#[cfg(not(windows))]
pub mod process_unix;
#[cfg(windows)]
pub mod process_windows;
pub mod server;
