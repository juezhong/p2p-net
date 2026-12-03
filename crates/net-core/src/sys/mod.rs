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

/// NUL-terminated UTF-16 for Win32 `...W` APIs.
///
/// Lives here so the core, the engine and the GUI do not each re-implement the
/// same `encode_utf16().chain(once(0))` sequence.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Lowercase hexadecimal encoding (UUIDs, instance ids, hash display).
pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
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
    fn wide_appends_exactly_one_nul() {
        assert_eq!(wide("p2p"), vec![b'p' as u16, b'2' as u16, b'p' as u16, 0]);
        assert_eq!(wide(""), vec![0]);
        // Non-BMP characters encode as a surrogate pair.
        assert_eq!(wide("😀"), vec![0xd83d, 0xde00, 0]);
    }

    #[test]
    fn hex_lower_is_lowercase_and_padded() {
        assert_eq!(hex_lower(&[]), "");
        assert_eq!(hex_lower(&[0x00, 0x0f, 0xe5, 0xda]), "000fe5da");
    }
}
