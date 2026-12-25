//! Reset the WebView clipboard-read permission decision (ticket 040).
//!
//! The recovery path is the WebView-level counterpart of the always-allow
//! policy wired in [`crate::run`]'s `on_permission_request`: that handler
//! stops NEW denials from being persisted, while this command clears a denial
//! that an older build already saved in the WebView2 profile. Clearing the
//! profile restores first-run behaviour, so the next paste raises the
//! permission event again and the always-allow handler grants it without a
//! prompt.

use net_core::error::UiError;
use p2p_net_gui_core::permission_policy::ClipboardResetOutcome;

/// Clear the persisted WebView2 permission data so a previously denied paste
/// can be re-requested without reinstalling.
#[cfg(not(windows))]
pub fn reset_clipboard_permission(
    _app: &tauri::AppHandle,
) -> Result<ClipboardResetOutcome, UiError> {
    Ok(ClipboardResetOutcome::Unsupported)
}

/// Windows: clear the WebView2 profile data (origin-agnostic) so the saved
/// clipboard-read denial is discarded.
#[cfg(windows)]
pub fn reset_clipboard_permission(
    app: &tauri::AppHandle,
) -> Result<ClipboardResetOutcome, UiError> {
    use std::sync::mpsc;
    use std::time::Duration;

    use tauri::Manager;
    use webview2_com::ClearBrowsingDataCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Profile2, ICoreWebView2_13, COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_PROFILE,
    };

    let window = app
        .get_webview_window("main")
        .ok_or_else(|| UiError::new("gui.webview_missing", "gui", "找不到主窗口", None))?;

    // `with_webview` dispatches the closure onto the UI thread and returns
    // immediately, so the dispatch result is reported back over a channel.
    let (tx, rx) = mpsc::channel();
    window
        .with_webview(move |webview| {
            // SAFETY: `with_webview` runs this closure on the UI thread, which
            // is where WebView2 COM calls are required to happen.
            let dispatched = unsafe {
                webview
                    .controller()
                    .CoreWebView2()?
                    .cast::<ICoreWebView2_13>()?
                    .Profile()?
                    .cast::<ICoreWebView2Profile2>()?
                    .ClearBrowsingData(
                        COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_PROFILE,
                        &ClearBrowsingDataCompletedHandler::create(Box::new(|_| Ok(()))),
                    )
            };
            let _ = tx.send(dispatched);
        })
        .map_err(|error| reset_failed(error.to_string()))?;

    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(ClipboardResetOutcome::Reset),
        Ok(Err(error)) => Err(reset_failed(format!("WebView2 清除失败: {error:?}"))),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(reset_failed("重置粘贴权限超时".to_string())),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(reset_failed("主窗口已关闭".to_string())),
    }
}

#[cfg(windows)]
fn reset_failed(detail: String) -> UiError {
    UiError::new(
        "gui.webview_reset_failed",
        "gui",
        "重置粘贴权限失败",
        Some(detail),
    )
}
