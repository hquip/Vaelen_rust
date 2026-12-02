//! Port of `internal/core` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

pub mod activation_diagnostics;
pub mod activation_status;
pub mod activator;
pub mod adopt;
pub mod archive;
pub mod cmd_activation_check;
pub mod cmd_profile;
pub mod command_setup;
pub mod constraints;
pub mod detect;
pub mod detect_conda;
pub mod detect_go;
pub mod detect_maven;
pub mod detect_path;
#[cfg(not(windows))]
pub mod detect_process_unix;
#[cfg(windows)]
pub mod detect_process_windows;
pub mod download;
pub mod env_state;
pub mod environment;
pub mod install_location;
pub mod install_root;
pub mod installer;
#[cfg(not(windows))]
pub mod link_other;
#[cfg(windows)]
pub mod link_windows;
pub mod lockfile;
pub mod paths;
pub mod powershell_profile;
pub mod project;
pub mod project_command;
pub mod project_docker;
pub mod project_python;
pub mod project_run;
pub mod python_environment;
pub mod receipt;
pub mod registry;
pub mod resolution_scan;
pub mod resolver;
pub mod resolver_files;
pub mod safety;
pub mod shellenv;
pub mod shellenv_fish;
pub mod shim_identity;
#[cfg(not(windows))]
pub mod sysproc_other;
#[cfg(windows)]
pub mod sysproc_windows;
pub mod tasks;
#[cfg(not(windows))]
pub mod terminal_other;
#[cfg(windows)]
pub mod terminal_windows;
pub mod version_unavailable;
pub mod versions;
pub mod workspace;
pub mod workspace_import;

pub use activator::Activator;
pub use detect::SystemVersion;
pub use environment::EnvironmentPlan;
pub use installer::{Installer, ProgressFn};
pub use lockfile::{LockedTool, ToolchainLock};
pub use paths::{Paths, DIR_NAME};
pub use project::Project;
pub use registry::Registry;
pub use resolver::{Resolution, Resolver};
