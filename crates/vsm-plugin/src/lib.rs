//! Port of `internal/plugin` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

pub mod aptos;
pub mod bun;
pub mod checksum;
pub mod deno;
pub mod dotnet;
pub mod github_backend;
pub mod golang;
pub mod host_guides;
pub mod java;
pub mod java_mirror;
pub mod java_zulu;
pub mod language_sources;
pub mod manifest;
pub mod maven;
pub mod mirror;
pub mod node;
pub mod official_sdks;
pub mod plugin;
pub mod python;
pub mod registry;
pub mod sdk_metadata;
pub mod support;
pub mod util;
pub mod zig;
pub mod zig_artifact;

#[cfg(test)]
mod fixtures;

pub use manifest::{Manifest, ManifestSource};
pub use plugin::{
    go_arch, go_os, Artifact, ArtifactProvider, Checksummer, InstallPreparer, Plugin, Target,
};
pub use support::ToolSupport;
