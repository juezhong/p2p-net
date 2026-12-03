//! Small platform helpers shared by the core and its frontends.
//!
//! Keeping these in one place avoids each crate re-implementing the same
//! `libc` call (for example `geteuid` for runtime/config path selection).

/// Maximum number of characters kept from a display name (ticket 039).
///
/// Display names are never identities: the limit only keeps `peers`/`status`
/// readable and bounds a value learned from a peer.
pub const MAX_DISPLAY_NAME_CHARS: usize = 64;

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
/// [`MAX_DISPLAY_NAME_CHARS`]. An unreadable or invalid value yields `None`;
/// no fallback identity is invented.
pub fn local_hostname() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    sanitize_display_name(&raw)
}

/// Trim and validate a display name.
///
/// Returns `None` for empty/whitespace-only text or text containing control
/// characters, and truncates to [`MAX_DISPLAY_NAME_CHARS`] characters.
pub fn sanitize_display_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.chars().take(MAX_DISPLAY_NAME_CHARS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_trims_and_keeps_a_normal_hostname() {
        assert_eq!(
            sanitize_display_name("  fedora-vm\n"),
            Some("fedora-vm".to_string())
        );
    }

    #[test]
    fn sanitize_rejects_empty_and_control_characters() {
        assert_eq!(sanitize_display_name(""), None);
        assert_eq!(sanitize_display_name("   \t\n"), None);
        assert_eq!(sanitize_display_name("bad\nname"), None);
        assert_eq!(sanitize_display_name("bad\0name"), None);
    }

    #[test]
    fn sanitize_caps_the_length() {
        let long = "a".repeat(MAX_DISPLAY_NAME_CHARS + 20);
        assert_eq!(
            sanitize_display_name(&long),
            Some("a".repeat(MAX_DISPLAY_NAME_CHARS))
        );
    }

    #[test]
    fn local_hostname_is_sanitized_proc_contents() {
        let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .expect("Linux exposes /proc/sys/kernel/hostname");
        assert_eq!(local_hostname(), sanitize_display_name(&raw));
    }
}
