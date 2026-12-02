//! Port of `internal/database` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

#[cfg(not(windows))]
pub mod background_unix;
#[cfg(windows)]
pub mod background_windows;
pub mod context;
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

#[cfg(test)]
mod integration_test;
#[cfg(test)]
mod test_support;

#[cfg(not(windows))]
pub(crate) use background_unix as background;
#[cfg(windows)]
pub(crate) use background_windows as background;
#[cfg(not(windows))]
pub(crate) use lock_unix as lock;
#[cfg(windows)]
pub(crate) use lock_windows as lock;

pub use context::Context;
pub use lock::DatabaseLock;
pub use manager::Manager;
pub use model::{engines, Connection, Engine, Instance, Request, Status, Version, ENGINES};
pub use uninstall::{guard_uninstall, UninstallGuard};
