//! Port of `internal/updater` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

pub mod cli;
pub mod download;
pub mod lock;
#[cfg(not(windows))]
pub mod lock_unix;
#[cfg(windows)]
pub mod lock_windows;
pub mod network;
#[cfg(not(windows))]
pub mod process_other;
#[cfg(windows)]
pub mod process_windows;
pub mod progress;
pub mod updater;

pub use progress::Progress;
pub use updater::{new, Asset, Client, Context, Info, Result};

#[cfg(test)]
mod tests;
