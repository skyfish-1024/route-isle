use crate::{
    models::{atomic_write, data_dir},
    proxy::is_ui_preview_mode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};
use tauri::AppHandle;

const MAX_CONNECTION_LOG_FILES: usize = 30;
const MAX_CONNECTION_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_TOTAL_CONNECTION_LOGS_BYTES: u64 = 50 * 1024 * 1024;
const MAX_SESSION_LOG_ENTRIES: usize = 500;
const MAX_APP_LOG_BYTES: u64 = 2 * 1024 * 1024;

static LOG_WRITE_LOCK: Mutex<()> = Mutex::new(());
static APP_LOG_LOCK: Mutex<()> = Mutex::new(());

fn default_log_count() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionLogEntry {
    pub timestamp: u64,
    pub host: String,
    pub rule: String,
    pub exit: String,
    pub failed: bool,
    pub reason: String,
    #[serde(default = "default_log_count")]
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLogEntry {
    pub started_at: u64,
    pub ended_at: u64,
    pub upload: u64,
    pub download: u64,
    #[serde(default)]
    pub by_exit: Value,
    #[serde(default)]
    pub by_rule: Value,
    #[serde(default)]
    pub by_pair: Value,
}

#[cfg(target_os = "windows")]
mod win_time {
    #[repr(C)]
    #[derive(Default)]
    pub struct SystemTimeWin {
        pub year: u16,
        pub month: u16,
        pub day_of_week: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub milliseconds: u16,
    }

    #[repr(C)]
    #[derive(Default)]
    struct FileTimeWin {
        low_date_time: u32,
        high_date_time: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        fn FileTimeToLocalFileTime(
            lp_file_time: *const FileTimeWin,
            lp_local_file_time: *mut FileTimeWin,
        ) -> i32;
        fn FileTimeToSystemTime(
            lp_file_time: *const FileTimeWin,
            lp_system_time: *mut SystemTimeWin,
        ) -> i32;
    }

    fn format_system_time(st: &SystemTimeWin) -> (String, String) {
        let date = format!("{:04}-{:02}-{:02}", st.year, st.month, st.day);
        let time = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            st.year, st.month, st.day, st.hour, st.minute, st.second, st.milliseconds
        );
        (date, time)
    }

    pub fn local_now() -> (String, String) {
        let mut st = SystemTimeWin::default();
        unsafe {
            GetLocalTime(&mut st);
        }
        format_system_time(&st)
    }

    pub fn local_from_unix_millis(ts_ms: u64) -> (String, String) {
        if ts_ms == 0 {
            return local_now();
        }
        // Windows FILETIME epoch is 1601-01-01 (11644473600s before 1970-01-01), in 100ns ticks.
        const EPOCH_DIFF_MS: u64 = 11_644_473_600_000;
        let Some(ticks) = ts_ms.checked_add(EPOCH_DIFF_MS).and_then(|v| v.checked_mul(10_000))
        else {
            return local_now();
        };
        let utc_ft = FileTimeWin {
            low_date_time: (ticks & 0xFFFF_FFFF) as u32,
            high_date_time: (ticks >> 32) as u32,
        };
        let mut local_ft = FileTimeWin::default();
        let mut st = SystemTimeWin::default();
        unsafe {
            if FileTimeToLocalFileTime(&utc_ft, &mut local_ft) != 0
                && FileTimeToSystemTime(&local_ft, &mut st) != 0
            {
                return format_system_time(&st);
            }
        }
        local_now()
    }
}

#[cfg(target_os = "windows")]
fn local_date_and_time() -> (String, String) {
    win_time::local_now()
}

#[cfg(target_os = "windows")]
fn local_date_and_time_from_millis(ts_ms: u64) -> (String, String) {
    win_time::local_from_unix_millis(ts_ms)
}

#[cfg(not(target_os = "windows"))]
fn local_date_and_time() -> (String, String) {
    ("current".into(), String::new())
}

#[cfg(not(target_os = "windows"))]
fn local_date_and_time_from_millis(_ts_ms: u64) -> (String, String) {
    ("current".into(), String::new())
}

fn logs_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = data_dir(app).join("logs");
    fs::create_dir_all(&dir).map_err(|e| format!("创建日志目录失败：{e}"))?;
    Ok(dir)
}

fn rotate_file_if_oversized(path: &Path, backup_path: &Path, max_bytes: u64) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() < max_bytes {
        return;
    }
    let _ = fs::remove_file(backup_path);
    let _ = fs::rename(path, backup_path);
}

pub fn log_app(app: &AppHandle, level: &str, message: &str) {
    if is_ui_preview_mode() {
        return;
    }
    let Ok(_guard) = APP_LOG_LOCK.lock() else {
        return;
    };
    let Ok(dir) = logs_dir(app) else {
        return;
    };
    let path = dir.join("app.log");
    let backup = dir.join("app.log.1");
    rotate_file_if_oversized(&path, &backup, MAX_APP_LOG_BYTES);

    let (_, now) = local_date_and_time();
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{now}] [{level}] {message}");
    }
}

fn prune_connection_logs(dir: &Path, max_files: usize, max_total_bytes: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(String, PathBuf, u64)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?.to_string();
            if !(name.starts_with("connections-") && name.ends_with(".jsonl")) {
                return None;
            }
            let size = e.metadata().ok()?.len();
            Some((name, path, size))
        })
        .collect();

    // Sort oldest-first; for the same date, `.prev.jsonl` sorts after `.jsonl` alphabetically,
    // so place `.prev.jsonl` BEFORE `.jsonl` to prune rotated backups first.
    files.sort_by(|a, b| {
        let a_base = a.0.trim_end_matches(".prev.jsonl").trim_end_matches(".jsonl");
        let b_base = b.0.trim_end_matches(".prev.jsonl").trim_end_matches(".jsonl");
        let a_is_prev = a.0.ends_with(".prev.jsonl");
        let b_is_prev = b.0.ends_with(".prev.jsonl");
        a_base.cmp(b_base).then_with(|| b_is_prev.cmp(&a_is_prev))
    });

    let mut total_bytes: u64 = files.iter().map(|(_, _, size)| *size).sum();
    let mut remaining = files.len();

    for (_, path, size) in files {
        if remaining <= max_files && total_bytes <= max_total_bytes {
            break;
        }
        // Always keep at least the single newest file.
        if remaining <= 1 {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            remaining = remaining.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(size);
        }
    }
}

#[tauri::command]
pub async fn append_connection_logs(
    app: AppHandle,
    entries: Vec<ConnectionLogEntry>,
) -> Result<(), String> {
    if is_ui_preview_mode() || entries.is_empty() {
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = LOG_WRITE_LOCK.lock().expect("log write lock");
        let dir = logs_dir(&app)?;
        let (date, _) = local_date_and_time();
        let file_path = dir.join(format!("connections-{date}.jsonl"));
        let prev_path = dir.join(format!("connections-{date}.prev.jsonl"));
        let existed = file_path.exists();
        rotate_file_if_oversized(&file_path, &prev_path, MAX_CONNECTION_LOG_FILE_BYTES);
        let rotated_or_new = !existed || !file_path.exists();

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file_path)
            .map_err(|e| format!("打开连接日志文件失败：{e}"))?;
        let mut writer = BufWriter::new(file);

        for entry in entries {
            let (_, local_time) = local_date_and_time_from_millis(entry.timestamp);
            let mut line = serde_json::json!({
                "timestamp": entry.timestamp,
                "localTime": local_time,
                "host": entry.host,
                "rule": entry.rule,
                "exit": entry.exit,
                "failed": entry.failed,
                "reason": entry.reason,
            });
            if entry.count > 1 {
                if let Some(obj) = line.as_object_mut() {
                    obj.insert("count".into(), Value::from(entry.count));
                }
            }
            serde_json::to_writer(&mut writer, &line).map_err(|e| e.to_string())?;
            writer.write_all(b"\n").map_err(|e| e.to_string())?;
        }
        writer.flush().map_err(|e| e.to_string())?;

        if rotated_or_new {
            prune_connection_logs(&dir, MAX_CONNECTION_LOG_FILES, MAX_TOTAL_CONNECTION_LOGS_BYTES);
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn upsert_session_value(lines: &mut Vec<Value>, new_entry: Value, started_at: u64, max_entries: usize) {
    if let Some(existing) = lines
        .iter_mut()
        .rev()
        .find(|item| item.get("startedAt").and_then(Value::as_u64) == Some(started_at))
    {
        *existing = new_entry;
    } else {
        lines.push(new_entry);
    }
    if lines.len() > max_entries {
        let drain_count = lines.len() - max_entries;
        lines.drain(..drain_count);
    }
}

#[tauri::command]
pub async fn append_session_log(app: AppHandle, session: SessionLogEntry) -> Result<(), String> {
    if is_ui_preview_mode() {
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = LOG_WRITE_LOCK.lock().expect("log write lock");
        let dir = logs_dir(&app)?;
        let (_, local_now) = local_date_and_time_from_millis(session.ended_at);
        let file_path = dir.join("sessions.jsonl");

        let mut existing_lines: Vec<Value> = fs::read_to_string(&file_path)
            .ok()
            .map(|raw| {
                raw.lines()
                    .filter_map(|line| {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            None
                        } else {
                            serde_json::from_str::<Value>(trimmed).ok()
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let new_entry = serde_json::json!({
            "endedLocalTime": local_now,
            "startedAt": session.started_at,
            "endedAt": session.ended_at,
            "upload": session.upload,
            "download": session.download,
            "byExit": session.by_exit,
            "byRule": session.by_rule,
            "byPair": session.by_pair,
        });

        upsert_session_value(
            &mut existing_lines,
            new_entry,
            session.started_at,
            MAX_SESSION_LOG_ENTRIES,
        );

        let mut out = String::new();
        for item in &existing_lines {
            let line = serde_json::to_string(item).map_err(|e| e.to_string())?;
            out.push_str(&line);
            out.push('\n');
        }
        atomic_write(&file_path, out.as_bytes())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn load_session_logs(app: AppHandle) -> Result<Vec<SessionLogEntry>, String> {
    if is_ui_preview_mode() {
        return Ok(Vec::new());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = LOG_WRITE_LOCK.lock().expect("log write lock");
        let file_path = data_dir(&app).join("logs").join("sessions.jsonl");
        let Ok(raw) = fs::read_to_string(&file_path) else {
            return Ok(Vec::new());
        };
        let mut sessions = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<SessionLogEntry>(trimmed) {
                sessions.push(entry);
            }
        }
        sessions.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        Ok(sessions)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogStats {
    pub file_count: usize,
    pub total_bytes: u64,
}

fn collect_log_stats(dir: &Path) -> LogStats {
    let Ok(entries) = fs::read_dir(dir) else {
        return LogStats {
            file_count: 0,
            total_bytes: 0,
        };
    };
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            file_count += 1;
            if let Ok(meta) = entry.metadata() {
                total_bytes += meta.len();
            }
        }
    }
    LogStats {
        file_count,
        total_bytes,
    }
}

#[tauri::command]
pub async fn get_log_stats(app: AppHandle) -> Result<LogStats, String> {
    if is_ui_preview_mode() {
        return Ok(LogStats {
            file_count: 0,
            total_bytes: 0,
        });
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = LOG_WRITE_LOCK.lock().expect("log write lock");
        let dir = data_dir(&app).join("logs");
        Ok(collect_log_stats(&dir))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn clear_logs(app: AppHandle) -> Result<LogStats, String> {
    if is_ui_preview_mode() {
        return Ok(LogStats {
            file_count: 0,
            total_bytes: 0,
        });
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = LOG_WRITE_LOCK.lock().expect("log write lock");
        let _app_guard = APP_LOG_LOCK.lock().expect("app log lock");
        let dir = data_dir(&app).join("logs");
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let _ = fs::remove_file(path);
                }
            }
        }
        Ok(collect_log_stats(&dir))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn read_connection_logs_from_dir(
    dir: &Path,
    dates: &[String],
    start_ms: Option<u64>,
    end_ms: Option<u64>,
    limit: usize,
) -> Vec<ConnectionLogEntry> {
    let mut entries = Vec::new();
    for date in dates {
        if !date.chars().all(|c| c.is_ascii_digit() || c == '-') || date.len() > 16 {
            continue;
        }
        for file_name in [
            format!("connections-{date}.prev.jsonl"),
            format!("connections-{date}.jsonl"),
        ] {
            let Ok(raw) = fs::read_to_string(dir.join(file_name)) else {
                continue;
            };
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(entry) = serde_json::from_str::<ConnectionLogEntry>(trimmed) else {
                    continue;
                };
                if let Some(s) = start_ms {
                    if entry.timestamp < s {
                        continue;
                    }
                }
                if let Some(e) = end_ms {
                    if entry.timestamp > e {
                        continue;
                    }
                }
                entries.push(entry);
            }
        }
    }
    if entries.len() > limit {
        let drop_n = entries.len() - limit;
        entries.drain(..drop_n);
    }
    entries
}

#[tauri::command]
pub async fn load_connection_logs(
    app: AppHandle,
    date: Option<String>,
    start_ms: Option<u64>,
    end_ms: Option<u64>,
    limit: Option<usize>,
) -> Result<Vec<ConnectionLogEntry>, String> {
    if is_ui_preview_mode() {
        return Ok(Vec::new());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = LOG_WRITE_LOCK.lock().expect("log write lock");
        let dir = data_dir(&app).join("logs");
        let max_items = limit.unwrap_or(400).clamp(1, 1000);
        let mut dates: Vec<String> = Vec::new();
        if let Some(d) = date.filter(|s| !s.trim().is_empty()) {
            dates.push(d.trim().to_string());
        } else if let Some(s) = start_ms {
            let e = end_ms.unwrap_or(s).max(s);
            let mut cursor = s;
            let day_ms: u64 = 86_400_000;
            for _ in 0..4 {
                let (d, _) = local_date_and_time_from_millis(cursor);
                if !dates.contains(&d) {
                    dates.push(d);
                }
                if cursor >= e {
                    break;
                }
                cursor = cursor.saturating_add(day_ms).min(e);
            }
        } else {
            let (today, _) = local_date_and_time();
            dates.push(today);
        }
        Ok(read_connection_logs_from_dir(
            &dir, &dates, start_ms, end_ms, max_items,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn open_logs_dir(app: AppHandle) -> Result<(), String> {
    if is_ui_preview_mode() {
        return Err("当前为隔离预览模式，不打开正式日志目录".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let dir = logs_dir(&app)?;
        #[cfg(target_os = "windows")]
        {
            Command::new("explorer.exe")
                .arg(&dir)
                .spawn()
                .map_err(|e| format!("无法打开日志目录：{e}"))?;
        }
        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg(&dir)
                .spawn()
                .map_err(|e| format!("无法打开日志目录：{e}"))?;
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Command::new("xdg-open")
                .arg(&dir)
                .spawn()
                .map_err(|e| format!("无法打开日志目录：{e}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::{prune_connection_logs, read_connection_logs_from_dir, upsert_session_value};
    use serde_json::json;
    use std::fs;

    #[test]
    fn read_connection_logs_filters_time_range_and_respects_limit() {
        let dir = std::env::temp_dir().join(format!("routeisle-log-read-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(
            dir.join("connections-2026-01-02.prev.jsonl"),
            concat!(
                "{\"timestamp\":1000,\"host\":\"a.test\",\"rule\":\"R\",\"exit\":\"E\",\"failed\":false,\"reason\":\"\"}\n",
                "{\"timestamp\":2000,\"host\":\"b.test\",\"rule\":\"R\",\"exit\":\"E\",\"failed\":false,\"reason\":\"\",\"count\":3}\n"
            ),
        )
        .unwrap();
        fs::write(
            dir.join("connections-2026-01-02.jsonl"),
            concat!(
                "{\"timestamp\":3000,\"host\":\"c.test\",\"rule\":\"R\",\"exit\":\"E\",\"failed\":true,\"reason\":\"超时\"}\n",
                "{\"timestamp\":4000,\"host\":\"d.test\",\"rule\":\"R\",\"exit\":\"E\",\"failed\":false,\"reason\":\"\"}\n"
            ),
        )
        .unwrap();

        let items = read_connection_logs_from_dir(
            &dir,
            &["2026-01-02".into()],
            Some(1500),
            Some(3500),
            10,
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].host, "b.test");
        assert_eq!(items[0].count, 3);
        assert_eq!(items[1].host, "c.test");

        let capped = read_connection_logs_from_dir(&dir, &["2026-01-02".into()], None, None, 2);
        assert_eq!(capped.len(), 2);
        assert_eq!(capped[0].host, "c.test");
        assert_eq!(capped[1].host, "d.test");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_session_replaces_matching_started_at_and_caps_len() {
        let mut items = vec![
            json!({ "startedAt": 100, "upload": 1 }),
            json!({ "startedAt": 200, "upload": 2 }),
        ];
        upsert_session_value(&mut items, json!({ "startedAt": 200, "upload": 20 }), 200, 3);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1]["upload"], 20);

        upsert_session_value(&mut items, json!({ "startedAt": 300, "upload": 3 }), 300, 2);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["startedAt"], 200);
        assert_eq!(items[1]["startedAt"], 300);
    }

    #[test]
    fn prune_connection_logs_enforces_count_and_total_bytes() {
        let dir = std::env::temp_dir().join(format!("routeisle-log-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("connections-2026-01-01.jsonl"), vec![b'a'; 100]).unwrap();
        fs::write(dir.join("connections-2026-01-02.prev.jsonl"), vec![b'b'; 100]).unwrap();
        fs::write(dir.join("connections-2026-01-02.jsonl"), vec![b'c'; 100]).unwrap();
        fs::write(dir.join("sessions.jsonl"), b"{}\n").unwrap();

        prune_connection_logs(&dir, 10, 150);

        assert!(!dir.join("connections-2026-01-01.jsonl").exists());
        assert!(!dir.join("connections-2026-01-02.prev.jsonl").exists());
        assert!(dir.join("connections-2026-01-02.jsonl").exists());
        assert!(dir.join("sessions.jsonl").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
