//! Platform boundaries for the privileged engine.
//!
//! The named pipe, mutex, token and GUI process APIs exist only on Windows;
//! the shared framing/session code is compiled everywhere and tested on Linux.

#[cfg(windows)]
pub mod windows;
