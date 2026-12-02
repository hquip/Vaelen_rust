//! Port of `internal/netcfg` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

pub mod automatic;
#[cfg(target_os = "macos")]
pub mod automatic_darwin;
#[cfg(not(any(windows, target_os = "macos")))]
pub mod automatic_other;
#[cfg(windows)]
pub mod automatic_windows;
pub mod logging;
pub mod proxy;

pub use automatic::Route;
