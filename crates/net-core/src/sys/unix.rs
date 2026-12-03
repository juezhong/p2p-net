//! Unix platform helpers (ticket 052).

use std::io::Read;

use super::sanitize_display_name;

/// Effective user id of the current process.
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and does not access Rust memory.
    unsafe { libc::geteuid() }
}

/// Read this host's OS hostname for display only (ticket 039).
///
/// Linux exposes the hostname as a single line in
/// `/proc/sys/kernel/hostname`. The value is trimmed, must be non-empty and
/// free of control characters, and is capped at
/// [`MAX_DISPLAY_NAME_CHARS`](super::MAX_DISPLAY_NAME_CHARS). An unreadable or
/// invalid value yields `None`; no fallback identity is invented.
pub fn local_hostname() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    sanitize_display_name(&raw)
}

/// Fill `bytes` from the OS CSPRNG via `/dev/urandom`.
pub(crate) fn fill_os_random(bytes: &mut [u8]) -> std::io::Result<()> {
    std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_hostname_is_sanitized_proc_contents() {
        let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .expect("Linux exposes /proc/sys/kernel/hostname");
        assert_eq!(local_hostname(), sanitize_display_name(&raw));
    }

    #[test]
    fn random_bytes_are_drawn_from_the_os() {
        let mut first = [0u8; 16];
        let mut second = [0u8; 16];
        fill_os_random(&mut first).expect("OS randomness");
        fill_os_random(&mut second).expect("OS randomness");
        assert_ne!(first, second, "two OS draws must not repeat");
    }
}
