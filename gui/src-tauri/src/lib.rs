//! p2p-net Windows GUI (tickets 057/058).
//!
//! The Tauri shell is intentionally thin: path validation, settings,
//! configuration writes, the engine state machine, preflight and the pipe
//! client live in `p2p-net-gui-core`, where they are unit-tested on Linux.
//! This crate supplies the OS launcher, the window lifecycle and Tauri commands.

mod clipboard_permission;
mod commands;
mod engine_runtime;

use std::path::PathBuf;
use std::sync::Arc;

use p2p_net_gui_core::app::{self, AppService};
use p2p_net_gui_core::data_dir::RealDataDirFs;
use p2p_net_gui_core::engine::CloseAction;
use p2p_net_gui_core::gui_log::GuiLog;
use p2p_net_gui_core::settings::system_settings;
use serde::Serialize;
use tauri::{Emitter, Manager, WindowEvent};

use crate::engine_runtime::EngineRuntime;

/// Payload of `close-confirm-requested`; the frontend renders the dialog.
#[derive(Clone, Serialize)]
struct CloseConfirm {
    kind: &'static str,
    title: String,
    message: String,
}

fn close_confirm(action: CloseAction) -> Option<CloseConfirm> {
    match action {
        CloseAction::ConfirmStopEngine => Some(CloseConfirm {
            kind: "engine",
            title: "停止网络并退出？".into(),
            message: "将断开所有成员、删除虚拟网卡与路由。".into(),
        }),
        CloseAction::ConfirmEngineError => Some(CloseConfirm {
            kind: "engine_error",
            title: "引擎错误，仍要退出？".into(),
            message: "虚拟网卡或路由可能残留；下次启动会按限定范围清理。".into(),
        }),
        CloseAction::ConfirmDiscardWizard => Some(CloseConfirm {
            kind: "wizard",
            title: "丢弃未提交的输入并退出？".into(),
            message: "配置向导中的输入尚未提交，退出后无法恢复。".into(),
        }),
        CloseAction::IgnoreDuringUac | CloseAction::ExitDirectly => None,
    }
}

/// Build the engine runtime from the executable location.
fn build_runtime() -> Arc<EngineRuntime> {
    let executable = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let install = app::install_dir_for_executable(&executable);
    let service = AppService::for_executable(
        system_settings(),
        Arc::new(RealDataDirFs),
        &executable,
        env!("CARGO_PKG_VERSION"),
    );
    let log = GuiLog::open(&install.join("logs")).ok();
    Arc::new(EngineRuntime::system(Arc::new(service), log, executable))
}

/// Run the GUI.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Must be the first plugin: a second launch only focuses the window and
        // never starts or attaches to an engine (SPEC §18.2.3).
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        // Ticket 040: always grant WebView2 clipboard-read so the "allow/block"
        // consent dialog never appears and a single "block" cannot be persisted
        // (WebView2 would otherwise reuse the saved denial and stop re-asking).
        // The policy itself lives in `p2p-net-gui-core::permission_policy`.
        .on_permission_request(|_webview, kind| {
            use p2p_net_gui_core::permission_policy::{
                permission_response, PermissionKind as PolicyKind, PermissionResponse,
            };
            use tauri::webview::{PermissionKind, PermissionResponse as TauriResponse};
            let policy_kind = match kind {
                PermissionKind::ClipboardRead => PolicyKind::ClipboardRead,
                _ => PolicyKind::Other,
            };
            match permission_response(policy_kind) {
                PermissionResponse::Allow => TauriResponse::Allow,
                PermissionResponse::Deny => TauriResponse::Deny,
                PermissionResponse::Default => TauriResponse::Default,
            }
        })
        .manage(commands::AppState::new(build_runtime()))
        .invoke_handler(tauri::generate_handler![
            commands::get_app_state,
            commands::validate_data_dir,
            commands::confirm_data_dir,
            commands::create_network,
            commands::preview_join,
            commands::save_settings,
            commands::join_network,
            commands::set_local_display_name,
            commands::create_network_identity,
            commands::rename_network_identity,
            commands::list_network_identities,
            commands::delete_config,
            commands::get_diagnostics,
            commands::recover_session,
            commands::export_diagnostics,
            commands::clear_reservations,
            commands::reset_clipboard_permission,
            commands::start_network,
            commands::stop_network,
            commands::dismiss_engine_notice,
            commands::set_wizard_dirty,
            commands::refresh_engine_status,
            commands::reserve_member,
            commands::ack_member_receipt,
            commands::review_member_receipt,
            commands::create_member_invite,
            commands::join_member_invite,
            commands::submit_member_reply,
            commands::cancel_member_pairing,
            commands::cancel_member_reservation,
            commands::disconnect_peer,
            commands::disconnect_all_peers,
            commands::confirm_close,
            commands::quit_app,
        ])
        .on_window_event(|window, event| {
            // Windows WebView2 can drop focus when the window is restored from
            // a minimized state: clicks stop landing in form fields and the
            // field loses focus again a moment later. Re-assert the webview
            // focus whenever the window regains focus (ticket 39). The
            // frontend keeps the last-focused field across re-renders and on
            // `visibilitychange`, so this only restores the OS-level focus.
            #[cfg(target_os = "windows")]
            if let WindowEvent::Focused(true) = event {
                if let Some(webview) = window.get_webview("main") {
                    let _ = webview.set_focus();
                }
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<commands::AppState>();
                let action = state.engine().close_action(state.is_wizard_dirty());
                match action {
                    CloseAction::ExitDirectly => {}
                    CloseAction::IgnoreDuringUac => {
                        // The UAC prompt is system-modal; ignore in-app close
                        // until it resolves (SPEC §18.2.4).
                        api.prevent_close();
                        let _ = window.emit("close-ignored", ());
                    }
                    other => {
                        api.prevent_close();
                        if let Some(payload) = close_confirm(other) {
                            let _ = window.emit(engine_runtime::CLOSE_CONFIRM_REQUESTED, payload);
                        }
                    }
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running the p2p-net GUI");
}
