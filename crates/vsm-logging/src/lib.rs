//! Port of `internal/logging` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod lock_unix;
#[cfg(windows)]
pub mod lock_windows;
pub mod logging;
pub mod redact;
pub mod time;

pub use logging::{
    default, error_message, level, new_operation_id, record, start, valid_filter, Entry, Fields,
    File, LogMessage, Snapshot, Store, MAX_TAIL,
};
pub use redact::redact;
pub use time::local_time;
