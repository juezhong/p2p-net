//! Windows TUN placeholder (ticket 052).
//!
//! The v0.2 Windows backend is Wintun and lands in ticket 054 together with
//! address/MTU/route management (SPEC §18.5). Until then this module exists so
//! `net-core` compiles for `x86_64-pc-windows-msvc` and fails loudly if a
//! caller actually tries to open a device. It intentionally does not pretend
//! to be a working TUN device, and it does not link the Unix-only `tun` crate.

use crate::config::NetworkConfig;
use crate::error::{NetError, TunError};

/// Error text shared by the placeholder entry points.
const NOT_IMPLEMENTED: &str = "Windows TUN backend is not implemented yet; ticket 054 adds Wintun";

/// Validate the configuration, then report that the Windows TUN backend has
/// not landed. This mirrors the Linux `preflight`'s config check so callers
/// still get ordinary configuration errors first.
pub fn preflight(config: &NetworkConfig) -> Result<(), NetError> {
    config.validate()?;
    Err(NetError::Tun(TunError::Io(NOT_IMPLEMENTED.to_string())))
}

/// Compile-only placeholder for the Wintun-backed device.
///
/// It cannot be constructed: [`TunDevice::open`] always fails until ticket 054.
pub struct TunDevice {
    name: String,
    mtu: u16,
}

impl TunDevice {
    /// Always fails: the Windows backend arrives in ticket 054.
    pub fn open(config: &NetworkConfig) -> Result<Self, NetError> {
        preflight(config)?;
        unreachable!("preflight never succeeds on the Windows placeholder")
    }

    /// Interface name (unreachable until ticket 054).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Configured MTU in bytes (unreachable until ticket 054).
    pub fn mtu(&self) -> u16 {
        self.mtu
    }
}
