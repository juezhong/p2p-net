//! p2p-net Windows GUI (tickets 057/058).
//!
//! The Tauri shell is intentionally thin: path validation, settings,
//! configuration writes, the engine state machine, preflight and the pipe
//! client live in `p2p-net-gui-core`, where they are unit-tested on Linux.
//! This crate supplies the OS launcher, the window lifecycle and Tauri commands.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod android_runtime;
mod commands;
#[cfg(not(target_os = "android"))]
mod engine_runtime;

use std::path::PathBuf;
use std::sync::Arc;

use p2p_net_gui_core::app::AppService;
use p2p_net_gui_core::data_dir::RealDataDirFs;
use p2p_net_gui_core::engine::CloseAction;
use p2p_net_gui_core::gui_log::GuiLog;
use p2p_net_gui_core::runtime::{GuiRuntime, RuntimeEvents};
#[cfg(not(target_os = "android"))]
use p2p_net_gui_core::settings::system_settings;
use serde::Serialize;
use tauri::{Emitter, Manager, WindowEvent};

#[cfg(not(target_os = "android"))]
use crate::engine_runtime::{EngineRuntime, TauriEvents};

/// Emitted when a close request needs a confirmation dialog.
const CLOSE_CONFIRM_REQUESTED: &str = "close-confirm-requested";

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

/// Build the Windows engine runtime from the executable location.
#[cfg(not(target_os = "android"))]
fn build_runtime(events: Arc<dyn RuntimeEvents>) -> Arc<dyn GuiRuntime> {
    let executable = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let install = p2p_net_gui_core::app::install_dir_for_executable(&executable);
    let service = AppService::for_executable(
        system_settings(),
        Arc::new(RealDataDirFs),
        &executable,
        env!("CARGO_PKG_VERSION"),
    );
    let log = GuiLog::open(&install.join("logs")).ok();
    Arc::new(EngineRuntime::system(
        Arc::new(service),
        log,
        executable,
        events,
    ))
}

/// Build the Android shell runtime: configuration only until ticket 069.
///
/// The app-private `filesDir` is fixed (SPEC §19.6), so the data-directory
/// page never appears and the existing wizard persists the same
/// `config.toml`/`reservations.toml` schema as Linux and Windows.
#[cfg(target_os = "android")]
fn build_android_runtime(app: &tauri::App, events: Arc<dyn RuntimeEvents>) -> Arc<dyn GuiRuntime> {
    use net_core::embedded::FileConfigApi;
    use p2p_net_gui_core::settings::FilesSettings;

    // Tauri's Android `app_local_data_dir` resolves to `Context.getDataDir()`
    // (`/data/user/0/<package>`), not `Context.getFilesDir()`. The VpnService
    // passes `filesDir` to the engine, so both sides must use `<dataDir>/files`.
    let data_dir = app
        .path()
        .app_local_data_dir()
        .map(|dir| dir.join("files"))
        .unwrap_or_else(|_| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&data_dir);
    let service = Arc::new(
        AppService::new(
            Arc::new(FilesSettings::new(data_dir.clone())),
            Arc::new(RealDataDirFs),
            Arc::new(FileConfigApi::new()),
            data_dir.clone(),
            data_dir.join("logs"),
            env!("CARGO_PKG_VERSION"),
        )
        .with_fixed_data_dir(data_dir.clone()),
    );
    let log = GuiLog::open(&data_dir.join("logs")).ok();
    let runtime = match android::runtime_handle() {
        Some(runtime) => runtime,
        None => android::install_runtime(Arc::new(android_runtime::AndroidRuntime::new(
            service,
            Arc::clone(&events),
            log,
        ))),
    };
    // A rebuilt WebView has a new AppHandle; retarget events at it.
    runtime.set_events(events);
    runtime
}

/// Run the GUI.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Single-instance is a desktop concern; the crate has no `init` on Android
    // (SPEC §19.8). Android's Activity `launchMode="singleTask"` covers it.
    #[cfg(not(target_os = "android"))]
    let builder =
        tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }));
    #[cfg(target_os = "android")]
    let builder = tauri::Builder::default();

    builder
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // The command layer only sees `Arc<dyn GuiRuntime>` (ticket 065).
            #[cfg(target_os = "android")]
            let runtime = {
                let events: Arc<dyn RuntimeEvents> =
                    Arc::new(android::AndroidEvents::new(app.handle().clone()));
                build_android_runtime(app, events)
            };
            #[cfg(not(target_os = "android"))]
            let runtime = {
                let events: Arc<dyn RuntimeEvents> =
                    Arc::new(TauriEvents::new(app.handle().clone()));
                build_runtime(events)
            };
            app.manage(commands::AppState::new(runtime));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_app_state,
            commands::validate_data_dir,
            commands::confirm_data_dir,
            commands::create_network,
            commands::join_network,
            commands::set_local_display_name,
            commands::delete_config,
            commands::get_diagnostics,
            commands::recover_session,
            commands::export_diagnostics,
            commands::share_diagnostics,
            commands::get_platform,
            commands::get_local_network_status,
            commands::clear_reservations,
            commands::start_network,
            commands::stop_network,
            commands::dismiss_engine_notice,
            commands::set_wizard_dirty,
            commands::refresh_engine_status,
            commands::reserve_member,
            commands::ack_member_receipt,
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
                            let _ = window.emit(CLOSE_CONFIRM_REQUESTED, payload);
                        }
                    }
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building the p2p-net GUI")
        .run(|_handle, event| {
            // The foreground service outlives the Activity: swiping the task
            // away must not tear down the tunnel (SPEC §19.4). Programmatic
            // exits (`app.exit`, `code: Some`) are allowed through so the
            // in-app "退出" action finishes the Activity.
            #[cfg(target_os = "android")]
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
            }
            #[cfg(not(target_os = "android"))]
            let _ = event;
        });
}
