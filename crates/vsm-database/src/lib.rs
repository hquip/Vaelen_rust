//! Port of `internal/database` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

#[cfg(not(windows))]
pub mod background_unix;
#[cfg(windows)]
pub mod background_windows;
pub mod docker;
#[cfg(not(windows))]
pub mod lock_unix;
#[cfg(windows)]
pub mod lock_windows;
pub mod manager;
pub mod model;
pub mod native;
pub mod process_identity;
#[cfg(target_os = "macos")]
pub mod process_identity_darwin;
#[cfg(target_os = "linux")]
pub mod process_identity_linux;
#[cfg(windows)]
pub mod process_identity_windows;
pub mod store;
pub mod uninstall;
pub mod versions;
