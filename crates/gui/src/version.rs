//! The version: Cargo's, set once for all crates in the workspace's
//! Cargo.toml. Shown at the bottom of the settings card and in the file
//! properties of platzwart.exe (see build.rs).

/// This build's version, like `0.1.0`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
