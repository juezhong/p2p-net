//! `net-core` is the UI-independent business core of p2p-net: configuration,
//! domain types, error model and the packet-link seams.

pub mod actor;
pub mod address;
pub mod config;
pub mod config_init;
pub mod config_path;
pub mod config_stage;
pub mod config_store;
pub mod control;
pub mod credential;
pub mod domain;
pub mod engine;
pub mod error;
pub mod introduction;
pub mod io;
#[cfg(any(test, feature = "test-util"))]
pub mod io_mock;
pub mod link;
pub mod mock_link;
pub mod packet;
pub mod pairing;
pub mod redact;
pub mod reservation;
pub mod roster;
pub mod sdk_link;
pub mod sys;
#[cfg(target_os = "linux")]
pub mod tun;
pub(crate) mod util;
