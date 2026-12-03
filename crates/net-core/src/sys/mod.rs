//! Small platform helpers shared by the core and its frontends.
//!
//! Keeping these in one place avoids each crate re-implementing the same OS
//! call. The Unix and Windows bodies live in `unix.rs`/`windows.rs`; everything
//! that is genuinely platform-neutral (display-name sanitization) stays here.
//!
//! Ticket 052 split the Unix-only helpers out so `net-core` builds for Windows
//! without `geteuid`, `/proc` or Unix file modes on the compile path.

/// Maximum number of characters kept from a display name (ticket 039).
///
/// Display names are never identities: the limit only keeps `peers`/`status`
/// readable and bounds a value learned from a peer.
pub const MAX_DISPLAY_NAME_CHARS: usize = 64;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::fill_os_random;
#[cfg(unix)]
pub use unix::{effective_uid, local_hostname};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::fill_os_random;
#[cfg(windows)]
pub use windows::local_hostname;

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
}
