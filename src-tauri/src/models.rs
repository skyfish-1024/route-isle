use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::hash_map::RandomState,
    fs,
    hash::{BuildHasher, Hasher},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager};

#[cfg(target_os = "windows")]
pub const CREATE_NO_WINDOW: u32 = 0x08000000;

pub const PROXY_PORT: u16 = 17890;
pub const CONTROLLER_PORT: u16 = 17891;
pub const CONTROLLER_SECRET: &str = "routeisle-local-secret";

static TMP_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "windows")]
#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(
        h_algorithm: *mut std::ffi::c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn MoveFileExW(
        lp_existing_file_name: *const u16,
        lp_new_file_name: *const u16,
        dw_flags: u32,
    ) -> i32;
}

pub fn generate_controller_secret() -> String {
    let mut bytes = [0u8; 16];
    #[cfg(target_os = "windows")]
    let filled = {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        status == 0
    };
    #[cfg(not(target_os = "windows"))]
    let filled = false;
    if !filled {
        let mut h1 = RandomState::new().build_hasher();
        h1.write_u64(now_millis());
        h1.write_u32(std::process::id());
        let mut h2 = RandomState::new().build_hasher();
        h2.write_u64(TMP_WRITE_SEQ.fetch_add(1, Ordering::Relaxed));
        h2.write_u64(h1.finish());
        bytes[..8].copy_from_slice(&h1.finish().to_le_bytes());
        bytes[8..].copy_from_slice(&h2.finish().to_le_bytes());
    }
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn atomic_write(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let seq = TMP_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(content)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.to_string());
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
        const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
        let src: Vec<u16> = tmp_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let ok = unsafe {
            MoveFileExW(
                src.as_ptr(),
                dst.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let _ = fs::remove_file(&tmp_path);
        Err(err.to_string())
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.to_string());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuleGroup {
    pub id: String,
    pub name: String,
    pub domains: String,
    pub target: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upstream {
    pub id: String,
    pub name: String,
    pub protocol: String,
    #[serde(default)]
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wireguard_conf: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControllerInfo {
    pub host: String,
    pub port: u16,
    pub secret: String,
}

impl Default for ControllerInfo {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: CONTROLLER_PORT,
            secret: CONTROLLER_SECRET.into(),
        }
    }
}

fn default_cn_fallback() -> String {
    "wlan".into()
}

fn default_bypass_domains() -> String {
    "localhost\n*.localhost\nlocalhost.*\nlocalhost.v.qq.com\nlocalhost.weixin.qq.com\n*.local\n*.lan".into()
}

fn default_cn_dns() -> String {
    "223.5.5.5\n119.29.29.29".into()
}

fn default_overseas_dns() -> String {
    "https://dns.google/dns-query".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulesPayload {
    pub groups: Vec<RuleGroup>,
    pub upstreams: Vec<Upstream>,
    pub fallback: String,
    #[serde(default = "default_cn_fallback")]
    pub cn_fallback: String,
    #[serde(default = "default_bypass_domains")]
    pub bypass_domains: String,
    #[serde(default = "default_cn_dns")]
    pub cn_dns: String,
    #[serde(default = "default_overseas_dns")]
    pub overseas_dns: String,
    #[serde(default = "default_enabled")]
    pub system_proxy_enabled: bool,
    #[serde(default)]
    pub tun_enabled: bool,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub controller: ControllerInfo,
}

impl Default for RulesPayload {
    fn default() -> Self {
        Self {
            groups: vec![
                RuleGroup {
                    id: "system".into(),
                    name: "内网服务".into(),
                    domains: "intranet.example.com\nlocalhost\n*.localhost\nlocalhost.*".into(),
                    target: "system".into(),
                    enabled: true,
                },
                RuleGroup {
                    id: "direct".into(),
                    name: "WLAN 直连".into(),
                    domains: "*.direct.example.com\n*.ippure.com\nipv6.icanhazip.com\napi.ipify.org".into(),
                    target: "wlan".into(),
                    enabled: true,
                },
                RuleGroup {
                    id: "video".into(),
                    name: "国内视频".into(),
                    domains: "*.bilibili.com\n*.bilivideo.com\n*.bilivideo.cn\n*.hdslb.com\n*.biliapi.net\n*.biliapi.com\n*.acgvideo.com\n*.szbdyd.com\n*.iqiyi.com\n*.iqiyipic.com\n*.qy.net\n*.qiyipic.com\n*.71.am\nv.qq.com\n*.video.qq.com\n*.gtimg.com\n*.gtimg.cn\n*.qpic.cn\n*.smtcdns.com\n*.smtcdns.net\n*.youku.com\n*.ykimg.com\n*.tudou.com\n*.cibntv.net\n*.douyin.com\n*.douyinvod.com\n*.douyinpic.com\n*.ixigua.com\n*.bytevcloudcdn.com\n*.pstatp.com\n*.kuaishou.com\n*.kwai.com\n*.yximgs.com\n*.mgtv.com\n*.hunantv.com\n*.hitv.com\n*.yangshipin.cn\n*.cctv.com\n*.cctvpic.com\n*.miguvideo.com\n*.tv.sohu.com\n*.douyu.com\n*.douyucdn.cn\n*.huya.com\n*.msstatic.com".into(),
                    target: "wlan".into(),
                    enabled: true,
                },
            ],
            upstreams: vec![Upstream {
                id: "local-proxy".into(),
                name: "本地代理".into(),
                protocol: "http".into(),
                address: "127.0.0.1:7890".into(),
                wireguard_conf: None,
            }],
            fallback: "local-proxy".into(),
            cn_fallback: "wlan".into(),
            bypass_domains: default_bypass_domains(),
            cn_dns: default_cn_dns(),
            overseas_dns: default_overseas_dns(),
            system_proxy_enabled: true,
            tun_enabled: false,
            running: false,
            auto_start: false,
            controller: ControllerInfo::default(),
        }
    }
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn split_domains(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in text.split(|c: char| c.is_whitespace() || c == ',') {
        let trimmed = part.trim().trim_start_matches('.').to_lowercase();
        if !trimmed.is_empty() && !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    out
}

pub fn is_dev_workspace(path: &Path) -> bool {
    path.join("package.json").exists() && path.join("src-tauri").exists()
}

pub fn project_root(app: &AppHandle) -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if is_dev_workspace(&cwd) {
            return cwd;
        }
        if let Some(parent) = cwd.parent() {
            if is_dev_workspace(parent) {
                return parent.to_path_buf();
            }
        }
    }
    if let Ok(res) = app.path().resource_dir() {
        if res.exists() {
            return res;
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn data_dir(app: &AppHandle) -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if is_dev_workspace(&cwd) {
            return cwd;
        }
        if let Some(parent) = cwd.parent() {
            if is_dev_workspace(parent) {
                return parent.to_path_buf();
            }
        }
    }
    if let Ok(cfg_dir) = app.path().app_config_dir() {
        if fs::create_dir_all(&cfg_dir).is_ok() {
            return cfg_dir;
        }
    }
    project_root(app)
}

pub fn rules_file_path(app: &AppHandle) -> PathBuf {
    let dir = data_dir(app);
    let target = dir.join("proxy-rules.json");
    if !target.exists() {
        let legacy = project_root(app).join("proxy-rules.json");
        if legacy != target && legacy.exists() {
            let _ = fs::copy(&legacy, &target);
        }
    }
    target
}

pub fn resolve_core_path(app: &AppHandle) -> Result<PathBuf, String> {
    let root = project_root(app);
    let rules_path = rules_file_path(app);
    if let Ok(raw) = fs::read_to_string(&rules_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(core_str) = val.get("Core").and_then(Value::as_str) {
                let candidate = PathBuf::from(core_str);
                if candidate.exists() {
                    return Ok(candidate);
                }
            }
        }
    }
    let mut candidates = vec![root.join("ApexCore.exe")];
    if let Ok(res_dir) = app.path().resource_dir() {
        candidates.push(res_dir.join("ApexCore.exe"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ApexCore.exe"));
        }
    }
    for candidate in candidates {
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("未找到 ApexCore.exe 内核文件".into())
}

pub fn resolve_geoip_path(app: &AppHandle) -> Option<PathBuf> {
    let root = project_root(app);
    let mut candidates = vec![
        data_dir(app).join("Country.mmdb"),
        root.join("Country.mmdb"),
    ];
    if let Ok(res_dir) = app.path().resource_dir() {
        candidates.push(res_dir.join("Country.mmdb"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("Country.mmdb"));
        }
    }
    candidates.into_iter().find(|p| p.exists())
}

pub fn load_rules_from_disk(app: &AppHandle) -> RulesPayload {
    let path = rules_file_path(app);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(mut payload) = serde_json::from_str::<RulesPayload>(&raw) {
            if !payload.groups.is_empty() {
                if let Some(id) = payload.fallback.strip_prefix("smart:") {
                    payload.fallback = id.to_string();
                    payload.cn_fallback = "wlan".into();
                }
                payload.controller = ControllerInfo::default();
                return payload;
            }
        }
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            let mut payload = RulesPayload::default();
            if let Some(sys) = val.get("SystemRoute").and_then(Value::as_array) {
                let domains: Vec<String> = sys
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
                if let Some(g) = payload.groups.iter_mut().find(|g| g.id == "system") {
                    g.domains = domains.join("\n");
                }
            }
            if let Some(dir) = val.get("PhysicalDirect").and_then(Value::as_array) {
                let domains: Vec<String> = dir
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
                if let Some(g) = payload.groups.iter_mut().find(|g| g.id == "direct") {
                    g.domains = domains.join("\n");
                }
            }
            return payload;
        }
    }
    RulesPayload::default()
}

pub fn save_rules_to_disk(app: &AppHandle, rules: &RulesPayload) -> Result<(), String> {
    let path = rules_file_path(app);
    let mut map: Map<String, Value> = if let Ok(raw) = fs::read_to_string(&path) {
        serde_json::from_str(&raw).unwrap_or_default()
    } else {
        Map::new()
    };

    let mut system_route = Vec::new();
    let mut physical_direct = Vec::new();
    for group in &rules.groups {
        if !group.enabled {
            continue;
        }
        for domain in split_domains(&group.domains) {
            if group.target == "system" && !system_route.contains(&domain) {
                system_route.push(domain);
            } else if group.target == "wlan" && !physical_direct.contains(&domain) {
                physical_direct.push(domain);
            }
        }
    }

    map.insert("SystemRoute".into(), json!(system_route));
    map.insert("PhysicalDirect".into(), json!(physical_direct));
    map.insert(
        "groups".into(),
        serde_json::to_value(&rules.groups).map_err(|e| e.to_string())?,
    );
    map.insert(
        "upstreams".into(),
        serde_json::to_value(&rules.upstreams).map_err(|e| e.to_string())?,
    );
    map.insert("fallback".into(), json!(rules.fallback));
    map.insert("cnFallback".into(), json!(rules.cn_fallback));
    map.insert("bypassDomains".into(), json!(rules.bypass_domains));
    map.insert("cnDns".into(), json!(rules.cn_dns));
    map.insert("overseasDns".into(), json!(rules.overseas_dns));
    map.insert("systemProxyEnabled".into(), json!(rules.system_proxy_enabled));
    map.insert("tunEnabled".into(), json!(rules.tun_enabled));

    let serialized = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
    atomic_write(&path, serialized.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{atomic_write, generate_controller_secret};
    use std::fs;

    #[test]
    fn generated_controller_secrets_are_hex_and_unique() {
        let a = generate_controller_secret();
        let b = generate_controller_secret();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn atomic_write_creates_and_replaces_file() {
        let path = std::env::temp_dir().join(format!(
            "routeisle-atomic-test-{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        atomic_write(&path, b"{\"v\":1}").expect("first atomic write");
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"v\":1}");
        atomic_write(&path, b"{\"v\":2}").expect("replace atomic write");
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"v\":2}");
        let _ = fs::remove_file(&path);
    }
}
