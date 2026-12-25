//! Tauri-independent core of the p2p-net Windows GUI (ticket 057).
//!
//! The Tauri crate is a thin shell: all path validation, HKCU-backed settings,
//! configuration-wizard policy and diagnostics live here so they can be tested
//! on Linux without `webkit2gtk`.

pub mod app;
pub mod data_dir;
pub mod diagnostics;
pub mod engine;
pub mod gui_log;
pub mod ipc_client;
pub mod network_identity;
pub mod pairing;
pub mod permission_policy;
pub mod platform;
pub mod settings;

#[cfg(test)]
pub(crate) mod testing;
