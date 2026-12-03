//! p2p-net Windows GUI (ticket 057).
//!
//! The Tauri shell is intentionally thin: path validation, settings,
//! configuration writes and diagnostics live in `p2p-net-gui-core`, where they
//! are unit-tested on Linux. Ticket 057 does not start the engine.

mod commands;

use p2p_net_gui_core::app::AppService;
use p2p_net_gui_core::data_dir::RealDataDirFs;
use p2p_net_gui_core::settings::system_settings;
use std::sync::Arc;
use tauri::{Emitter, Manager, WindowEvent};

/// Build the application service from the executable location.
fn build_service() -> AppService {
    let executable = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("."));
    AppService::for_executable(
        system_settings(),
        Arc::new(RealDataDirFs),
        &executable,
        env!("CARGO_PKG_VERSION"),
    )
}

/// Run the GUI.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Must be the first plugin: a second launch only focuses the window.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(commands::AppState::new(build_service()))
        .invoke_handler(tauri::generate_handler![
            commands::get_app_state,
            commands::validate_data_dir,
            commands::confirm_data_dir,
            commands::create_network,
            commands::join_network,
            commands::rename_peer,
            commands::set_local_display_name,
            commands::delete_config,
            commands::get_diagnostics,
            commands::set_wizard_dirty,
            commands::confirm_close,
            commands::quit_app,
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<commands::AppState>();
                if state.is_wizard_dirty() {
                    // Stopped/unconfigured windows close directly (SPEC
                    // §18.2.4); only unsubmitted wizard input needs a second
                    // confirmation, which the frontend renders.
                    api.prevent_close();
                    let _ = window.emit("close-confirm-requested", ());
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running the p2p-net GUI");
}
