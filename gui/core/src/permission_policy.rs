//! WebView clipboard-read permission policy (ticket 040).
//!
//! ## Root cause
//!
//! The paste-permission prompt seen on Windows is WebView2's
//! `COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ` consent dialog, raised when
//! the frontend calls `navigator.clipboard.readText()` for the "paste text"
//! action. WebView2 saves the user's answer in its profile with
//! `SavesInProfile = true`, so a single "block" is persisted per origin and
//! the `PermissionRequested` event is never raised again — pasting stays
//! locked until the profile is cleared (uninstall/reinstall). The denial
//! therefore lives at the **OS/WebView level** (WebView2 profile data
//! directory), not in `config.toml` / `reservations.toml` or frontend
//! `localStorage`.

/// Permission kinds the GUI shell may be asked to decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionKind {
    /// WebView2 clipboard-read (`navigator.clipboard.readText`).
    ClipboardRead,
    /// Any other permission request; keep the platform default behaviour.
    Other,
}

/// What the shell answers for a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionResponse {
    /// Grant without prompting; WebView2 persists this as "allowed".
    Allow,
    /// Refuse the request.
    Deny,
    /// Defer to the platform/browser default prompt.
    Default,
}

/// Decide a WebView permission request.
///
/// Clipboard read is always allowed: the app only reads the clipboard on a
/// user-initiated paste into a local field (SPEC §18.13). Allowing it here
/// means WebView2 never shows the "allow/block" prompt, so there is nothing to
/// deny and a single misclick can never lock pasting again.
pub fn permission_response(kind: PermissionKind) -> PermissionResponse {
    match kind {
        PermissionKind::ClipboardRead => PermissionResponse::Allow,
        PermissionKind::Other => PermissionResponse::Default,
    }
}

/// Result of a user-initiated clipboard-permission reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum ClipboardResetOutcome {
    /// The WebView2 profile data was cleared; the next paste re-evaluates the
    /// permission instead of reusing a persisted denial.
    Reset,
    /// The platform has no WebView permission store to reset (Linux/Android).
    Unsupported,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_read_is_allowed_without_a_prompt() {
        assert_eq!(
            permission_response(PermissionKind::ClipboardRead),
            PermissionResponse::Allow,
            "clipboard read must be auto-allowed so WebView2 never prompts \
             and can never persist a denial"
        );
    }

    #[test]
    fn other_permissions_defer_to_the_platform() {
        assert_eq!(
            permission_response(PermissionKind::Other),
            PermissionResponse::Default,
            "unrelated permission kinds must keep the platform default flow"
        );
    }

    #[test]
    fn reset_outcome_serializes_to_the_frontend_contract() {
        assert_eq!(
            serde_json::to_value(ClipboardResetOutcome::Reset).unwrap(),
            serde_json::json!("Reset"),
            "the frontend keys its recovery notice off this exact tag"
        );
        assert_eq!(
            serde_json::to_value(ClipboardResetOutcome::Unsupported).unwrap(),
            serde_json::json!("Unsupported")
        );
    }
}
