//! `net-core` is the UI-independent business core of p2p-net: configuration,
//! domain types, error model and the packet-link seams.

pub mod config;
pub mod domain;
pub mod error;
pub mod io;
pub mod link;
#[cfg(target_os = "linux")]
pub mod tun;
