//! Platform-dispatched L3 TUN entry point (ticket 052, SPEC §18.5.5).
//!
//! `net_core::tun` keeps the same public names on every platform it supports.
//! Linux uses the kernel `/dev/net/tun` implementation in `linux.rs`; Windows
//! currently exposes a compile-only placeholder in `windows.rs` that ticket 054
//! replaces with the Wintun backend. No shared abstraction is invented here:
//! the re-exports are the platform entry, so Linux behavior is unchanged.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
