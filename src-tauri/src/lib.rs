pub mod config;
pub mod logger;
pub mod models;
pub mod net_win;
pub mod proxy;
pub mod sysproxy;
pub mod tray;
pub mod window;

use logger::{
    append_connection_logs, append_session_log, clear_logs, get_log_stats, load_connection_logs,
    load_session_logs, open_logs_dir,
};

use proxy::{
    get_geoip_status, list_network_interfaces, load_rules, refresh_geoip_db, restart_proxy,
    save_rules, scan_system_upstreams, start_proxy, stop_proxy, stop_proxy_internal, ProxyManager,
};
use tauri::{Emitter, Manager, PhysicalPosition, WindowEvent};
use std::{thread, time::Duration};
use window::{
    close_panel, collapse_panel, drag_island, ensure_window_size, get_window_state, hide_panel,
    is_panel_blur_locked, position_panel_near_capsule, schedule_display_reconcile,
    set_panel_blur_lock, spawn_capsule_hit_test_monitor, sync_capsule_insets, sync_capsule_state,
    toggle_panel, IslandPosition, PanelVisibilityEvent, CAPSULE_WIN_H, CAPSULE_WIN_W,
};

pub fn run() {
    #[cfg(target_os = "windows")]
    if std::env::var_os("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").is_none() {
        std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", "--no-proxy-server");
    }
    #[cfg(target_os = "windows")]
    if proxy::is_ui_preview_mode() && std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_none() {
        std::env::set_var(
            "WEBVIEW2_USER_DATA_FOLDER",
            std::env::temp_dir().join("routeisle-ui-preview-webview2"),
        );
    }
    proxy::init_from_args();
    if !proxy::acquire_single_instance_lock() {
        return;
    }
    tauri::Builder::default()
        .manage(IslandPosition::default())
        .manage(ProxyManager::default())
        .setup(|app| {
            tray::create_tray(app.handle())?;
            proxy::spawn_wake_listener(app.handle().clone());
            proxy::cleanup_stale_run_dirs(app.handle().clone());
            if let Some(window) = app.get_webview_window("main") {
                if let Some(monitor) = window.primary_monitor()? {
                    let scale = monitor.scale_factor();
                    let _ = ensure_window_size(&window, CAPSULE_WIN_W, CAPSULE_WIN_H, Some(scale), false);
                    let width = window.outer_size()?.width;
                    let x = monitor.position().x
                        + monitor.size().width.saturating_sub(width) as i32 / 2;
                    let top_offset = if proxy::is_ui_preview_mode() { 64.0 } else { 2.0 };
                    let y =
                        monitor.position().y + (top_offset * scale).round() as i32;
                    window.set_position(PhysicalPosition::new(x, y))?;
                }
            }
            spawn_capsule_hit_test_monitor(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            let app = window.app_handle();
            match (window.label(), event) {
                ("main", WindowEvent::Moved(_)) => {
                    let state = app.state::<IslandPosition>();
                    let (visible, insets) = {
                        let inner = state.0.lock().expect("window state lock");
                        (inner.panel_visible, inner.capsule_insets)
                    };
                    if visible {
                        if let Ok(pop_up) = position_panel_near_capsule(app, insets) {
                            let mut inner = state.0.lock().expect("window state lock");
                            if inner.pop_up != pop_up {
                                inner.pop_up = pop_up;
                                let _ = app.emit(
                                    "panel-visibility",
                                    PanelVisibilityEvent {
                                        visible: true,
                                        pop_up,
                                    },
                                );
                            }
                        }
                    }
                }
                ("main", WindowEvent::ScaleFactorChanged { scale_factor, .. }) => {
                    schedule_display_reconcile(app, Some(*scale_factor), true);
                }
                ("panel", WindowEvent::ScaleFactorChanged { .. }) => {
                    schedule_display_reconcile(app, None, true);
                }
                ("panel", WindowEvent::CloseRequested { api, .. }) => {
                    api.prevent_close();
                    collapse_panel(app, true);
                }
                ("panel", WindowEvent::Focused(false)) => {
                    if is_panel_blur_locked(app) {
                        return;
                    }
                    let app_handle = app.clone();
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(80));
                        if is_panel_blur_locked(&app_handle) {
                            return;
                        }
                        let main_focused = app_handle
                            .get_webview_window("main")
                            .and_then(|w| w.is_focused().ok())
                            .unwrap_or(false);
                        let panel_focused = app_handle
                            .get_webview_window("panel")
                            .and_then(|w| w.is_focused().ok())
                            .unwrap_or(false);
                        if !main_focused && !panel_focused {
                            collapse_panel(&app_handle, false);
                        }
                    });
                }
                ("main", WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed) => {
                    let state = app.state::<ProxyManager>();
                    stop_proxy_internal(app, &state);
                    app.exit(0);
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            drag_island,
            sync_capsule_insets,
            toggle_panel,
            close_panel,
            hide_panel,
            sync_capsule_state,
            get_window_state,
            set_panel_blur_lock,
            load_rules,
            save_rules,
            start_proxy,
            stop_proxy,
            restart_proxy,
            get_geoip_status,
            list_network_interfaces,
            scan_system_upstreams,
            refresh_geoip_db,
            append_connection_logs,
            append_session_log,
            load_connection_logs,
            load_session_logs,
            get_log_stats,
            clear_logs,
            open_logs_dir,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Split Proxy Island");
}
