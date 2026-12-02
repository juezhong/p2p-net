//! Small platform helpers shared by the core and its frontends.
//!
//! Keeping these in one place avoids each crate re-implementing the same
//! `libc` call (for example `geteuid` for runtime/config path selection).

/// Effective user id of the current process.
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and does not access Rust memory.
    unsafe { libc::geteuid() }
}
