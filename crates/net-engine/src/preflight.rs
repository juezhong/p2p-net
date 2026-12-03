//! Post-UAC filesystem preflight (ticket 055, SPEC §18.3.3 step 4).
//!
//! The GUI checks the same directories before UAC; the engine repeats the
//! check after elevation because the elevated token may still lack write
//! access to a user-owned directory. Failure is reported as a `fatal` frame
//! and exit code 11.

use std::io;
use std::path::Path;

/// Whether the current token can create files in `path`.
///
/// On Windows this opens the directory for write access without changing it;
/// on Unix it inspects the permission bits (the engine only runs this check
/// in production on Windows).
pub fn directory_is_writable(path: &Path) -> io::Result<bool> {
    platform_directory_is_writable(path)
}

#[cfg(windows)]
fn platform_directory_is_writable(path: &Path) -> io::Result<bool> {
    crate::platform::windows::directory_is_writable(path)
}

#[cfg(not(windows))]
fn platform_directory_is_writable(path: &Path) -> io::Result<bool> {
    let metadata = std::fs::metadata(path)?;
    Ok(metadata.is_dir() && !metadata.permissions().readonly())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir() -> std::path::PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-engine-preflight-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn an_existing_directory_is_writable() {
        let dir = temp_dir();
        assert!(directory_is_writable(&dir).expect("probe"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_directory_is_an_error() {
        let missing = std::env::temp_dir().join(format!(
            "p2p-net-engine-preflight-missing-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&missing).ok();
        assert!(directory_is_writable(&missing).is_err());
    }
}
