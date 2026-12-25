//! `net-core` is the UI-independent business core of p2p-net: configuration,
//! domain types, error model and the packet-link seams.

pub mod actor;
pub mod address;
pub mod assisted;
pub mod config;
pub mod config_init;
/// Unix-only configuration path resolution (`XDG`/`sudo` caller). Windows
/// clients receive an absolute data directory instead (SPEC §18.6.2).
#[cfg(unix)]
pub mod config_path;
pub mod config_stage;
pub mod config_store;
pub mod connection_intent;
/// Local Unix control socket. Double-gated: never compiled for Windows and
/// only compiled when a Unix frontend (`net-cli`) enables `control-socket`
/// (ticket 052, SPEC §18.4.1).
#[cfg(all(unix, feature = "control-socket"))]
pub mod control;
pub mod credential;
pub mod domain;
/// Embedded engine facade shared by the Windows engine and GUI (SPEC §18.4).
pub mod embedded;
pub mod engine;
pub mod error;
pub(crate) mod event;
pub mod introduction;
pub mod io;
#[cfg(any(test, feature = "test-util"))]
pub mod io_mock;
/// GUI <-> engine named-pipe frames, shared by the engine and the Tauri GUI
/// (SPEC §18.3.2). Platform-neutral so framing is tested on Linux.
pub mod ipc;
pub mod link;
pub mod log_limit;
pub mod member_identity;
pub mod mock_link;
pub mod network_identity;
pub mod packet;
pub mod pairing;
pub mod redact;
pub mod reservation;
pub mod roster;
pub mod sdk_link;
pub mod sys;
#[cfg(any(target_os = "linux", windows))]
pub mod tun;
pub(crate) mod util;
