//! Platform-dispatched L3 TUN entry point (ticket 052, SPEC §18.5.5).
//!
//! `net_core::tun` keeps the same public names on every platform it supports.
//! Linux uses the kernel `/dev/net/tun` implementation in `linux.rs`; Windows
//! uses the Wintun backend in `windows.rs` (ticket 054). No shared abstraction
//! is invented here: the re-exports are the platform entry, so Linux behavior
//! is unchanged.
//!
//! [`wintun_policy`] is compiled everywhere on purpose: it contains only pure
//! Windows policy data (GUID/route/hash decisions) so it can be unit-tested on
//! Linux and in CI without a driver, elevation or Win32 calls.

pub mod wintun_policy;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
