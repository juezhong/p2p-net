//! Reset the WebView clipboard-read permission decision (ticket 040).
//!
//! The recovery path is the WebView-level counterpart of the always-allow
//! policy wired in [`crate::run`]'s `on_permission_request`: that handler
//! stops NEW denials from being persisted, while this command clears a denial
//! that an older build already saved in the WebView2 profile.
//!
//! Narrow reset: member notes (个人备注) are stored in `localStorage`, so the
//! old `ClearBrowsingData(ALL_PROFILE)` approach wiped user data. Instead this
//! command uses the WebView2 permission-setting API: it lists the non-default
//! permission settings and resets every clipboard-read entry to
//! `COREWEBVIEW2_PERMISSION_STATE_DEFAULT`, which erases only the saved
//! decision for that origin/kind and restores the default behavior for the
//! next paste. When the runtime predates that API (below 1.0.1661.34) it
//! reports `Unsupported` without wiping anything.

use std::time::Duration;

use net_core::error::UiError;
use p2p_net_gui_core::permission_policy::ClipboardResetOutcome;

/// Reset the persisted WebView2 clipboard-read permission entry so a
/// previously denied paste can be re-requested without reinstalling.
#[cfg(not(windows))]
pub fn reset_clipboard_permission(
    _app: &tauri::AppHandle,
) -> Result<ClipboardResetOutcome, UiError> {
    Ok(ClipboardResetOutcome::Unsupported)
}

/// Windows: reset the non-default clipboard-read permission settings.
#[cfg(windows)]
pub fn reset_clipboard_permission(
    app: &tauri::AppHandle,
) -> Result<ClipboardResetOutcome, UiError> {
    use std::sync::mpsc;

    use tauri::Manager;
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    use webview2_com::{
        GetNonDefaultPermissionSettingsCompletedHandler, SetPermissionStateCompletedHandler,
    };
    use windows_core::Interface;

    let window = app
        .get_webview_window("main")
        .ok_or_else(|| UiError::new("gui.webview_missing", "gui", "找不到主窗口", None))?;

    let (tx, rx) = mpsc::channel::<Result<ClipboardResetOutcome, UiError>>();
    window
        .with_webview(move |webview| {
            // SAFETY: `with_webview` runs this closure on the UI thread, which
            // is where WebView2 COM calls are required to happen.
            let profile = unsafe {
                let controller = webview.controller();
                let Ok(core) = controller.CoreWebView2() else {
                    let _ = tx.send(Err(reset_failed("无法读取 WebView2 核心".to_string())));
                    return;
                };
                let Ok(profile) = core
                    .cast::<ICoreWebView2_13>()
                    .and_then(|core| core.Profile())
                else {
                    let _ = tx.send(Ok(ClipboardResetOutcome::Unsupported));
                    return;
                };
                let Ok(profile4) = profile.cast::<ICoreWebView2Profile4>() else {
                    let _ = tx.send(Ok(ClipboardResetOutcome::Unsupported));
                    return;
                };
                profile4
            };
            let profile_for_cb = profile.clone();
            let tx_list = tx.clone();
            let started = unsafe {
                profile_for_cb.GetNonDefaultPermissionSettings(
                    &GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(
                        move |list_result, view| {
                            let view = match (list_result, view) {
                                (Ok(()), Some(view)) => view,
                                (Err(error), _) => {
                                    let _ = tx_list.send(Err(reset_failed(format!(
                                        "列举粘贴权限失败: {error:?}"
                                    ))));
                                    return Ok(());
                                }
                                (Ok(()), None) => {
                                    let _ = tx_list.send(Ok(ClipboardResetOutcome::Reset));
                                    return Ok(());
                                }
                            };
                            match reset_clipboard_entries(&profile, &view, &tx_list) {
                                // SetPermissionState started: its completion
                                // handler is the authoritative result.
                                Ok(true) => {}
                                // Nothing needed resetting.
                                Ok(false) => {
                                    let _ = tx_list.send(Ok(ClipboardResetOutcome::Reset));
                                }
                                Err(error) => {
                                    let _ = tx_list.send(Err(error));
                                }
                            }
                            Ok(())
                        },
                    )),
                )
            };
            if let Err(error) = started {
                let _ = tx.send(Err(reset_failed(format!("列举粘贴权限失败: {error:?}"))));
            }
        })
        .map_err(|error| reset_failed(error.to_string()))?;

    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(reset_failed("重置粘贴权限超时".to_string())),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(reset_failed("主窗口已关闭".to_string())),
    }
}

/// Set every non-default clipboard-read permission entry back to DEFAULT.
///
/// Runs on the WebView2 UI thread and returns whether at least one async
/// `SetPermissionState` was started (its completion handler reports the final
/// outcome). Only the permission entry is touched; `localStorage` (member
/// notes) is never cleared.
#[cfg(windows)]
fn reset_clipboard_entries(
    profile: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Profile4,
    view: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2PermissionSettingCollectionView,
    tx: &std::sync::mpsc::Sender<Result<ClipboardResetOutcome, UiError>>,
) -> Result<bool, UiError> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ, COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
    };
    use webview2_com::SetPermissionStateCompletedHandler;
    use windows_core::HSTRING;

    let mut count = 0u32;
    unsafe { view.Count(&mut count) }
        .map_err(|error| reset_failed(format!("读取粘贴权限数量失败: {error:?}")))?;
    let mut started = false;
    for index in 0..count {
        let setting = match unsafe { view.GetValueAtIndex(index) } {
            Ok(setting) => setting,
            Err(_) => continue,
        };
        let mut kind = COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ;
        if unsafe { setting.PermissionKind(&mut kind) }.is_err()
            || kind != COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ
        {
            continue;
        }
        let mut state = COREWEBVIEW2_PERMISSION_STATE_DEFAULT;
        if unsafe { setting.PermissionState(&mut state) }.is_err()
            || state == COREWEBVIEW2_PERMISSION_STATE_DEFAULT
        {
            continue;
        }
        let mut origin_ptr = windows_core::PWSTR::null();
        if unsafe { setting.PermissionOrigin(&mut origin_ptr) }.is_err() || origin_ptr.is_null() {
            continue;
        }
        // `take_pwstr` frees the CoTaskMem string the COM call allocated.
        let origin = webview2_com::take_pwstr(origin_ptr);
        if origin.is_empty() {
            continue;
        }
        // HSTRING implements `Param<PCWSTR>`, so it can be passed by reference
        // and frees itself after the call.
        let origin_w = HSTRING::from(origin.as_str());
        let tx_done = tx.clone();
        let result = unsafe {
            profile.SetPermissionState(
                kind,
                &origin_w,
                COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
                &SetPermissionStateCompletedHandler::create(Box::new(move |result| {
                    let _ = tx_done.send(match result {
                        Ok(()) => Ok(ClipboardResetOutcome::Reset),
                        Err(error) => Err(reset_failed(format!("清除粘贴权限失败: {error:?}"))),
                    });
                    Ok(())
                })),
            )
        };
        if let Err(error) = result {
            return Err(reset_failed(format!("清除粘贴权限失败: {error:?}")));
        }
        started = true;
    }
    Ok(started)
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
