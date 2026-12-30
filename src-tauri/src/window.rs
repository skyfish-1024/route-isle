use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{
    AppHandle, Emitter, Manager, Monitor, PhysicalPosition, PhysicalSize, Size, State,
    WebviewWindow,
};

pub const CAPSULE_WIN_W: f64 = 260.0;
pub const CAPSULE_WIN_H: f64 = 76.0;
pub const PANEL_WIN_W: f64 = 488.0;
pub const PANEL_WIN_H: f64 = 382.0;
pub const PANEL_SHADOW_PAD: f64 = 14.0;

static DISPLAY_RECONCILE_GEN: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapsuleState {
    pub running: bool,
    pub upload_rate: u64,
    pub download_rate: u64,
    pub theme: String,
    pub expanded: bool,
}

impl Default for CapsuleState {
    fn default() -> Self {
        Self {
            running: false,
            upload_rate: 0,
            download_rate: 0,
            theme: "dark".into(),
            expanded: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelVisibilityEvent {
    pub visible: bool,
    pub pop_up: bool,
}

pub struct WindowStateInner {
    pub capsule_insets: [f64; 4],
    pub panel_visible: bool,
    pub pop_up: bool,
    pub blur_locked: bool,
    pub dragging: bool,
    pub capsule_state: CapsuleState,
}

impl Default for WindowStateInner {
    fn default() -> Self {
        Self {
            capsule_insets: [20.0, 23.0, 20.0, 23.0],
            panel_visible: false,
            pop_up: false,
            blur_locked: false,
            dragging: false,
            capsule_state: CapsuleState::default(),
        }
    }
}

#[derive(Default)]
pub struct IslandPosition(pub Mutex<WindowStateInner>);

#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
}

#[cfg(target_os = "windows")]
fn any_mouse_button_down() -> bool {
    unsafe {
        GetAsyncKeyState(0x01) < 0 || GetAsyncKeyState(0x02) < 0 || GetAsyncKeyState(0x04) < 0
    }
}

#[cfg(any(target_os = "windows", test))]
fn point_in_capsule(
    cursor_x: f64,
    cursor_y: f64,
    pos: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    insets: [f64; 4],
    scale: f64,
    pad: f64,
) -> bool {
    let left = pos.x as f64 + insets[0] * scale - pad;
    let top = pos.y as f64 + insets[1] * scale - pad;
    let right = pos.x as f64 + size.width as f64 - insets[2] * scale + pad;
    let bottom = pos.y as f64 + size.height as f64 - insets[3] * scale + pad;

    if right <= left || bottom <= top {
        return false;
    }
    if cursor_x < left || cursor_x > right || cursor_y < top || cursor_y > bottom {
        return false;
    }

    // Match CSS `border-radius: 999px` stadium/capsule shape.
    let radius = ((bottom - top) * 0.5).min((right - left) * 0.5);
    let mid_y = (top + bottom) * 0.5;
    let nearest_x = cursor_x.clamp(left + radius, right - radius);
    let dx = cursor_x - nearest_x;
    let dy = cursor_y - mid_y;
    dx * dx + dy * dy <= radius * radius
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DisplaySnapshot {
    mon_pos: (i32, i32),
    mon_size: (u32, u32),
    work_pos: (i32, i32),
    work_size: (u32, u32),
    scale_bits: u64,
}

#[cfg(target_os = "windows")]
impl DisplaySnapshot {
    fn from_monitor(monitor: &Monitor) -> Self {
        let mon_pos = monitor.position();
        let mon_size = monitor.size();
        let work = monitor.work_area();
        Self {
            mon_pos: (mon_pos.x, mon_pos.y),
            mon_size: (mon_size.width, mon_size.height),
            work_pos: (work.position.x, work.position.y),
            work_size: (work.size.width, work.size.height),
            scale_bits: monitor.scale_factor().to_bits(),
        }
    }
}

pub fn expected_physical_size(logical_w: f64, logical_h: f64, scale: f64) -> PhysicalSize<u32> {
    let safe_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    PhysicalSize::new(
        (logical_w * safe_scale).round().max(1.0) as u32,
        (logical_h * safe_scale).round().max(1.0) as u32,
    )
}

fn resolve_window_monitor(window: &WebviewWindow) -> tauri::Result<Option<Monitor>> {
    if let Some(monitor) = window.current_monitor()? {
        return Ok(Some(monitor));
    }
    window.primary_monitor()
}

pub fn ensure_window_size(
    window: &WebviewWindow,
    logical_w: f64,
    logical_h: f64,
    scale_override: Option<f64>,
    force_webview_resync: bool,
) -> tauri::Result<bool> {
    let scale = match scale_override {
        Some(s) if s.is_finite() && s > 0.0 => s,
        _ => resolve_window_monitor(window)?
            .map(|m| m.scale_factor())
            .or_else(|| window.scale_factor().ok())
            .unwrap_or(1.0),
    };
    let target = expected_physical_size(logical_w, logical_h, scale);
    let current = window.outer_size()?;
    if current != target {
        window.set_size(Size::Physical(target))?;
        return Ok(true);
    }
    if force_webview_resync && window.is_visible().unwrap_or(false) {
        // Windows suppresses WM_SIZE when SetWindowPos keeps identical dimensions;
        // a single 1px round-trip after an actual display/DPI change forces WebView2
        // to re-sync its swapchain bounds and rasterization scale.
        let nudge = PhysicalSize::new(target.width.saturating_add(1), target.height);
        let _ = window.set_size(Size::Physical(nudge));
        window.set_size(Size::Physical(target))?;
        return Ok(true);
    }
    Ok(false)
}

pub fn reconcile_windows_for_display(
    app: &AppHandle,
    scale_hint: Option<f64>,
    force_webview_resync: bool,
) {
    let (dragging, panel_visible, insets) = {
        let state = app.state::<IslandPosition>();
        let inner = state.0.lock().expect("window state lock");
        (inner.dragging, inner.panel_visible, inner.capsule_insets)
    };
    if dragging {
        return;
    }

    let mut effective_scale = scale_hint.filter(|s| s.is_finite() && *s > 0.0);

    if let Some(capsule) = app.get_webview_window("main") {
        let scale = effective_scale.unwrap_or_else(|| {
            resolve_window_monitor(&capsule)
                .ok()
                .flatten()
                .map(|m| m.scale_factor())
                .or_else(|| capsule.scale_factor().ok())
                .unwrap_or(1.0)
        });
        effective_scale = Some(scale);
        let _ = ensure_window_size(
            &capsule,
            CAPSULE_WIN_W,
            CAPSULE_WIN_H,
            Some(scale),
            force_webview_resync,
        );
        let _ = fit_position(&capsule, insets, false);
        let _ = app.emit_to("main", "display-changed", scale);
    }

    if let Some(panel) = app.get_webview_window("panel") {
        if panel_visible {
            if let Ok(pop_up) = position_panel_near_capsule_inner(app, insets, force_webview_resync)
            {
                let state = app.state::<IslandPosition>();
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
        } else {
            let _ = ensure_window_size(&panel, PANEL_WIN_W, PANEL_WIN_H, effective_scale, false);
        }
    }
}

pub fn schedule_display_reconcile(
    app: &AppHandle,
    scale_hint: Option<f64>,
    force_webview_resync: bool,
) {
    let gen = DISPLAY_RECONCILE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let app_handle = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        if DISPLAY_RECONCILE_GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        reconcile_windows_for_display(&app_handle, scale_hint, force_webview_resync);

        // Second quiet verification pass after Windows finishes settling WM_DPICHANGED / WM_DISPLAYCHANGE.
        thread::sleep(Duration::from_millis(180));
        if DISPLAY_RECONCILE_GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        reconcile_windows_for_display(&app_handle, None, false);
    });
}

#[cfg(target_os = "windows")]
pub fn spawn_capsule_hit_test_monitor(app: AppHandle) {
    thread::spawn(move || {
        let mut last_ignore: Option<bool> = None;
        let mut last_display_snapshot: Option<DisplaySnapshot> = None;
        let mut last_display_check: Option<Instant> = None;
        loop {
            let Some(window) = app.get_webview_window("main") else {
                break;
            };

            if !window.is_visible().unwrap_or(false) {
                last_ignore = None;
                thread::sleep(Duration::from_millis(80));
                continue;
            }

            let (dragging, insets) = {
                let state = app.state::<IslandPosition>();
                let inner = state.0.lock().expect("window state lock");
                (inner.dragging, inner.capsule_insets)
            };

            let should_check_display = last_display_check
                .map(|t| t.elapsed() >= Duration::from_millis(250))
                .unwrap_or(true);
            if !dragging && should_check_display {
                last_display_check = Some(Instant::now());
                if let Ok(Some(monitor)) = resolve_window_monitor(&window) {
                    let snapshot = DisplaySnapshot::from_monitor(&monitor);
                    let scale = monitor.scale_factor();
                    let expected = expected_physical_size(CAPSULE_WIN_W, CAPSULE_WIN_H, scale);
                    let actual = window.outer_size().ok();

                    if let Some(prev) = last_display_snapshot {
                        if prev != snapshot {
                            last_display_snapshot = Some(snapshot);
                            schedule_display_reconcile(&app, Some(scale), true);
                        } else if actual != Some(expected) {
                            let _ = ensure_window_size(
                                &window,
                                CAPSULE_WIN_W,
                                CAPSULE_WIN_H,
                                Some(scale),
                                false,
                            );
                            let _ = fit_position(&window, insets, false);
                            let _ = app.emit_to("main", "display-changed", scale);
                        }
                    } else {
                        last_display_snapshot = Some(snapshot);
                        if actual != Some(expected) {
                            let _ = ensure_window_size(
                                &window,
                                CAPSULE_WIN_W,
                                CAPSULE_WIN_H,
                                Some(scale),
                                false,
                            );
                            let _ = fit_position(&window, insets, false);
                        }
                    }
                }
            }

            let mut pt = Point::default();
            let got_cursor = unsafe { GetCursorPos(&mut pt) } != 0;
            if !got_cursor {
                thread::sleep(Duration::from_millis(32));
                continue;
            }

            let mut near_window = false;
            let want_ignore = if dragging {
                false
            } else if any_mouse_button_down() {
                // Keep current click-through mode while a mouse button is held:
                // - avoids breaking pointer capture / drag start near the capsule edge;
                // - avoids stealing drags initiated in apps underneath the capsule.
                last_ignore.unwrap_or(true)
            } else if let (Ok(pos), Ok(size), Ok(scale)) = (
                window.outer_position(),
                window.outer_size(),
                window.scale_factor(),
            ) {
                let cx = pt.x as f64;
                let cy = pt.y as f64;
                let proximity = 80.0 * scale;
                let win_left = pos.x as f64 - proximity;
                let win_top = pos.y as f64 - proximity;
                let win_right = pos.x as f64 + size.width as f64 + proximity;
                let win_bottom = pos.y as f64 + size.height as f64 + proximity;

                if cx >= win_left && cx <= win_right && cy >= win_top && cy <= win_bottom {
                    near_window = true;
                    // Add slight outward hysteresis while interactive so hover padding expansion
                    // does not flicker at the capsule boundary.
                    let pad = if last_ignore == Some(false) {
                        3.0 * scale
                    } else {
                        0.0
                    };
                    !point_in_capsule(cx, cy, pos, size, insets, scale, pad)
                } else {
                    true
                }
            } else {
                false
            };

            if last_ignore != Some(want_ignore) {
                if window.set_ignore_cursor_events(want_ignore).is_ok() {
                    last_ignore = Some(want_ignore);
                }
            }

            let sleep_ms = if dragging || near_window || last_ignore == Some(false) {
                16
            } else {
                40
            };
            thread::sleep(Duration::from_millis(sleep_ms));
        }
    });
}

#[cfg(not(target_os = "windows"))]
pub fn spawn_capsule_hit_test_monitor(_app: AppHandle) {}

struct DragResetGuard {
    app: AppHandle,
}

impl Drop for DragResetGuard {
    fn drop(&mut self) {
        let state = self.app.state::<IslandPosition>();
        if let Ok(mut inner) = state.0.lock() {
            inner.dragging = false;
        };
    }
}

pub fn fit_position(window: &WebviewWindow, insets: [f64; 4], snap: bool) -> tauri::Result<()> {
    let Some(monitor) = resolve_window_monitor(window)? else {
        return Ok(());
    };
    let area = monitor.work_area();
    let position = window.outer_position()?;
    let size = window.outer_size()?;
    let scale = monitor.scale_factor();
    let threshold = if snap { (24.0 * scale).round() as i32 } else { 0 };
    let [left_inset, top_inset, right_inset, bottom_inset] =
        insets.map(|value| (value * scale).round() as i32);
    let right = area.position.x + area.size.width.saturating_sub(size.width) as i32;
    let bottom = area.position.y + area.size.height.saturating_sub(size.height) as i32;
    let align = |value: i32, first: i32, last: i32| {
        if value - first <= threshold {
            first
        } else if last - value <= threshold {
            last
        } else {
            value
        }
    };
    let left = area.position.x - left_inset;
    let top = area.position.y - top_inset;
    let right = (right + right_inset).max(left);
    let bottom = (bottom + bottom_inset).max(top);
    let mut x = align(position.x, left, right);
    let mut y = align(position.y, top, bottom);
    if snap {
        let on_vertical_edge = x == left || x == right;
        let on_horizontal_edge = y == top || y == bottom;
        let middle_x = left + (right - left) / 2;
        let middle_y = top + (bottom - top) / 2;
        if on_horizontal_edge && !on_vertical_edge && x.abs_diff(middle_x) <= threshold as u32 {
            x = middle_x;
        }
        if on_vertical_edge && !on_horizontal_edge && y.abs_diff(middle_y) <= threshold as u32 {
            y = middle_y;
        }
    }
    let target = PhysicalPosition::new(x, y);
    if target != position {
        window.set_position(target)?;
    }
    Ok(())
}

pub fn position_panel_near_capsule(app: &AppHandle, insets: [f64; 4]) -> tauri::Result<bool> {
    position_panel_near_capsule_inner(app, insets, false)
}

fn position_panel_near_capsule_inner(
    app: &AppHandle,
    insets: [f64; 4],
    force_webview_resync: bool,
) -> tauri::Result<bool> {
    let (Some(capsule), Some(panel)) = (
        app.get_webview_window("main"),
        app.get_webview_window("panel"),
    ) else {
        return Ok(false);
    };
    let Some(monitor) = resolve_window_monitor(&capsule)? else {
        return Ok(false);
    };
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let cap_pos = capsule.outer_position()?;
    let cap_size = capsule.outer_size()?;

    let [li, ti, ri, bi] = insets.map(|v| (v * scale).round() as i32);
    let pill_left = cap_pos.x + li;
    let pill_right = cap_pos.x + cap_size.width as i32 - ri;
    let pill_top = cap_pos.y + ti;
    let pill_bottom = cap_pos.y + cap_size.height as i32 - bi;
    let pill_cx = (pill_left + pill_right) / 2;

    let panel_size = expected_physical_size(PANEL_WIN_W, PANEL_WIN_H, scale);
    let pw = panel_size.width as i32;
    let ph = panel_size.height as i32;
    let pad = (PANEL_SHADOW_PAD * scale).round() as i32;

    let area_left = area.position.x;
    let area_top = area.position.y;
    let area_right = area.position.x + area.size.width as i32;
    let area_bottom = area.position.y + area.size.height as i32;

    let min_x = area_left - pad;
    let max_x = (area_right - pw + pad).max(min_x);
    let target_x = (pill_cx - pw / 2).clamp(min_x, max_x);

    let min_y = area_top - pad;
    let max_y = (area_bottom - ph + pad).max(min_y);
    let fits_downward = pill_bottom + ph - pad <= area_bottom;
    let (target_y, pop_up) = if fits_downward {
        (pill_bottom.clamp(min_y, max_y), false)
    } else {
        ((pill_top - ph).clamp(min_y, max_y), true)
    };

    let target = PhysicalPosition::new(target_x, target_y);
    if panel.outer_position().ok() != Some(target) {
        panel.set_position(target)?;
    }
    let resized = ensure_window_size(
        &panel,
        PANEL_WIN_W,
        PANEL_WIN_H,
        Some(scale),
        force_webview_resync,
    )?;
    if resized && panel.outer_position().ok() != Some(target) {
        panel.set_position(target)?;
    }
    Ok(pop_up)
}

fn are_valid_capsule_insets(insets: [f64; 4]) -> bool {
    insets.iter().all(|v| v.is_finite() && *v >= 0.0)
        && insets[0] + insets[2] <= CAPSULE_WIN_W - 20.0
        && insets[1] + insets[3] <= CAPSULE_WIN_H - 10.0
}

#[tauri::command]
pub fn sync_capsule_insets(insets: [f64; 4], saved: State<'_, IslandPosition>) {
    if are_valid_capsule_insets(insets) {
        saved.0.lock().expect("window state lock").capsule_insets = insets;
    }
}

#[tauri::command]
pub async fn drag_island(
    app: AppHandle,
    window: WebviewWindow,
    insets: [f64; 4],
    saved: State<'_, IslandPosition>,
) -> Result<(), String> {
    {
        let mut inner = saved.0.lock().expect("window state lock");
        inner.capsule_insets = insets;
        inner.dragging = true;
    }
    let drag_guard = DragResetGuard { app: app.clone() };
    let _ = window.set_ignore_cursor_events(false);
    window.start_dragging().map_err(|error| error.to_string())?;
    #[cfg(target_os = "windows")]
    tauri::async_runtime::spawn_blocking(move || {
        let _drag_guard = drag_guard;
        let primary_button = if unsafe { GetSystemMetrics(23) } == 0 {
            1
        } else {
            2
        };
        while unsafe { GetAsyncKeyState(primary_button) } < 0 {
            thread::sleep(Duration::from_millis(16));
        }
        thread::sleep(Duration::from_millis(40));
        let _ = ensure_window_size(&window, CAPSULE_WIN_W, CAPSULE_WIN_H, None, false);
        fit_position(&window, insets, true).map_err(|error| error.to_string())?;
        let state = app.state::<IslandPosition>();
        let panel_visible = state.0.lock().expect("window state lock").panel_visible;
        if panel_visible {
            let pop_up =
                position_panel_near_capsule(&app, insets).map_err(|error| error.to_string())?;
            let mut inner = state.0.lock().expect("window state lock");
            inner.pop_up = pop_up;
            let _ = app.emit(
                "panel-visibility",
                PanelVisibilityEvent {
                    visible: true,
                    pop_up,
                },
            );
        }
        Ok::<(), String>(())
    })
    .await
    .map_err(|error| error.to_string())??;
    #[cfg(not(target_os = "windows"))]
    drop(drag_guard);
    Ok(())
}

pub fn toggle_panel_visibility(
    app: &AppHandle,
    insets: Option<[f64; 4]>,
) -> tauri::Result<bool> {
    let saved = app.state::<IslandPosition>();
    let (next_visible, current_insets, prev_pop_up) = {
        let mut inner = saved.0.lock().expect("window state lock");
        if let Some(i) = insets {
            inner.capsule_insets = i;
        }
        inner.panel_visible = !inner.panel_visible;
        inner.capsule_state.expanded = inner.panel_visible;
        (inner.panel_visible, inner.capsule_insets, inner.pop_up)
    };

    let pop_up = if next_visible {
        if let Some(capsule) = app.get_webview_window("main") {
            let _ = ensure_window_size(&capsule, CAPSULE_WIN_W, CAPSULE_WIN_H, None, false);
            let _ = capsule.show();
        }
        emit_capsule_visibility(app, true);
        let up = position_panel_near_capsule(app, current_insets)?;
        if let Some(panel) = app.get_webview_window("panel") {
            let _ = panel.show();
            let _ = panel.set_focus();
        }
        up
    } else {
        prev_pop_up
    };

    {
        let mut inner = saved.0.lock().expect("window state lock");
        inner.pop_up = pop_up;
    }

    let _ = app.emit(
        "panel-visibility",
        PanelVisibilityEvent {
            visible: next_visible,
            pop_up,
        },
    );
    Ok(next_visible)
}

pub fn collapse_panel(app: &AppHandle, immediate_hide: bool) {
    let pop_up = {
        let state = app.state::<IslandPosition>();
        let mut inner = state.0.lock().expect("window state lock");
        if !inner.panel_visible {
            return;
        }
        inner.panel_visible = false;
        inner.capsule_state.expanded = false;
        inner.pop_up
    };
    let _ = app.emit(
        "panel-visibility",
        PanelVisibilityEvent {
            visible: false,
            pop_up,
        },
    );
    if immediate_hide {
        if let Some(panel) = app.get_webview_window("panel") {
            let _ = panel.hide();
        }
    }
}

#[tauri::command]
pub fn toggle_panel(app: AppHandle, insets: Option<[f64; 4]>) -> Result<bool, String> {
    toggle_panel_visibility(&app, insets).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn hide_panel(app: AppHandle, saved: State<'_, IslandPosition>) -> Result<(), String> {
    let still_hidden = !saved.0.lock().expect("window state lock").panel_visible;
    if still_hidden {
        if let Some(panel) = app.get_webview_window("panel") {
            let _ = panel.hide();
        }
    }
    Ok(())
}

#[tauri::command]
pub fn close_panel(app: AppHandle) {
    if !is_panel_blur_locked(&app) {
        collapse_panel(&app, false);
    }
}

pub fn emit_capsule_visibility(app: &AppHandle, visible: bool) {
    let _ = app.emit_to("panel", "capsule-visibility", visible);
    if visible {
        let payload = app
            .state::<IslandPosition>()
            .0
            .lock()
            .expect("window state lock")
            .capsule_state
            .clone();
        let _ = app.emit_to("main", "capsule-state", &payload);
    }
}

#[tauri::command]
pub fn sync_capsule_state(
    app: AppHandle,
    running: bool,
    upload_rate: u64,
    download_rate: u64,
    theme: String,
    saved: State<'_, IslandPosition>,
) {
    let payload = {
        let mut inner = saved.0.lock().expect("window state lock");
        inner.capsule_state.running = running;
        inner.capsule_state.upload_rate = upload_rate;
        inner.capsule_state.download_rate = download_rate;
        inner.capsule_state.theme = theme;
        inner.capsule_state.clone()
    };
    let main_visible = app
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(true);
    if main_visible {
        let _ = app.emit_to("main", "capsule-state", &payload);
    }
}

#[tauri::command]
pub fn get_window_state(saved: State<'_, IslandPosition>) -> (CapsuleState, PanelVisibilityEvent) {
    let inner = saved.0.lock().expect("window state lock");
    (
        inner.capsule_state.clone(),
        PanelVisibilityEvent {
            visible: inner.panel_visible,
            pop_up: inner.pop_up,
        },
    )
}

pub fn is_panel_blur_locked(app: &AppHandle) -> bool {
    app.state::<IslandPosition>()
        .0
        .lock()
        .expect("window state lock")
        .blur_locked
}

#[tauri::command]
pub fn set_panel_blur_lock(saved: State<'_, IslandPosition>, locked: bool) {
    saved.0.lock().expect("window state lock").blur_locked = locked;
}

#[cfg(test)]
mod tests {
    use super::{
        are_valid_capsule_insets, expected_physical_size, point_in_capsule, CAPSULE_WIN_H,
        CAPSULE_WIN_W, PANEL_WIN_H, PANEL_WIN_W,
    };
    use tauri::{PhysicalPosition, PhysicalSize};

    #[test]
    fn capsule_insets_reject_degenerate_bounds() {
        assert!(are_valid_capsule_insets([20.0, 23.0, 20.0, 23.0]));
        assert!(!are_valid_capsule_insets([0.0, 0.0, 260.0, 76.0]));
        assert!(!are_valid_capsule_insets([-1.0, 23.0, 20.0, 23.0]));
        assert!(!are_valid_capsule_insets([f64::NAN, 23.0, 20.0, 23.0]));
    }

    #[test]
    fn expected_physical_size_handles_fractional_and_invalid_scales() {
        assert_eq!(
            expected_physical_size(CAPSULE_WIN_W, CAPSULE_WIN_H, 1.25),
            PhysicalSize::new(325, 95)
        );
        assert_eq!(
            expected_physical_size(PANEL_WIN_W, PANEL_WIN_H, 1.5),
            PhysicalSize::new(732, 573)
        );
        assert_eq!(
            expected_physical_size(CAPSULE_WIN_W, CAPSULE_WIN_H, 0.0),
            PhysicalSize::new(260, 76)
        );
        assert_eq!(
            expected_physical_size(PANEL_WIN_W, PANEL_WIN_H, f64::NAN),
            PhysicalSize::new(488, 382)
        );
    }

    #[test]
    fn capsule_hit_test_matches_stadium_geometry() {
        let pos = PhysicalPosition::new(100, -23);
        let size = PhysicalSize::new(260, 76);
        let insets = [20.0, 23.0, 20.0, 23.0];

        // Pill spans x: [120, 340], y: [0, 30], radius = 15.
        assert!(point_in_capsule(230.0, 15.0, pos, size, insets, 1.0, 0.0));
        assert!(point_in_capsule(230.0, 0.0, pos, size, insets, 1.0, 0.0));
        assert!(point_in_capsule(120.0, 15.0, pos, size, insets, 1.0, 0.0));

        // Shadow margins outside the pill must be transparent (outside).
        assert!(!point_in_capsule(230.0, 31.0, pos, size, insets, 1.0, 0.0));
        assert!(!point_in_capsule(119.0, 15.0, pos, size, insets, 1.0, 0.0));

        // Bounding-box corner outside the rounded cap must be outside.
        assert!(!point_in_capsule(121.0, 1.0, pos, size, insets, 1.0, 0.0));

        // Hysteresis pad expands the interactive area outward.
        assert!(point_in_capsule(230.0, 32.0, pos, size, insets, 1.0, 3.0));
    }

    #[test]
    fn capsule_hit_test_respects_dpi_scale_and_negative_monitor_coords() {
        let pos = PhysicalPosition::new(-520, 0);
        let size = PhysicalSize::new(520, 152);
        let insets = [20.0, 23.0, 20.0, 23.0];

        // At 2.0x scale: pill spans x: [-480, -40], y: [46, 106].
        assert!(point_in_capsule(-260.0, 76.0, pos, size, insets, 2.0, 0.0));
        assert!(!point_in_capsule(-260.0, 45.0, pos, size, insets, 2.0, 0.0));
        assert!(!point_in_capsule(-260.0, 107.0, pos, size, insets, 2.0, 0.0));
    }
}
