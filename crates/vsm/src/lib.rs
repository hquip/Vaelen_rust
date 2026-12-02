//! Port of `internal/cli` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

pub mod app;
pub mod color;
#[cfg(not(windows))]
pub mod color_other;
#[cfg(windows)]
pub mod color_windows;
pub mod command_setup;
pub mod commands;
pub mod context;
pub mod database;
pub mod extra;
pub mod help;
pub mod lock;
pub mod logs;
pub mod mcp;
pub mod project;
pub mod project_run;
pub mod shell;
pub mod tasks;
pub mod tools;
pub mod update;
pub mod update_progress;

pub use app::run;
