//! Re-export of the shared GUI <-> engine frame layer (SPEC §18.3.2).
//!
//! The wire types and framing helpers live in `net_core::ipc` so the privileged
//! engine and the Tauri GUI use exactly one definition. This module keeps the
//! engine's existing `crate::protocol::*` import paths stable.

pub use net_core::ipc::*;
