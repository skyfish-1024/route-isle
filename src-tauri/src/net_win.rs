use crate::models::{CONTROLLER_PORT, PROXY_PORT};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedProxy {
    pub name: String,
    pub protocol: String,
    pub address: String,
    pub process_name: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemUpstreamScan {
    pub proxies: Vec<DetectedProxy>,
    pub interfaces: Vec<String>,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use std::{collections::HashSet, path::Path};

    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const TCP_TABLE_OWNER_PID_LISTENER: u32 = 3;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    const COMMON_PROXY_PORTS: &[u16] = &[
        7890, 7891, 7897, 1080, 1081, 10800, 10808, 10809, 2080, 2081, 8080, 8888, 8889, 9090,
        10810, 10811,
    ];
    const SOCKS_PORTS: &[u16] = &[1080, 1081, 10800, 10808, 2080, 10810];
    const PROXY_PROC_KEYWORDS: &[&str] = &[
        "apexcore",
        "clash",
        "mihomo",
        "v2ray",
        "xray",
        "sing-box",
        "hysteria",
        "trojan",
        "ss-local",
        "shadowsocks",
        "naive",
        "nekoray",
        "nekobox",
        "flclash",
        "verge",
        "privoxy",
    ];

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibTcpRowOwnerPid {
        dw_state: u32,
        dw_local_addr: u32,
        dw_local_port: u32,
        dw_remote_addr: u32,
        dw_remote_port: u32,
        dw_owning_pid: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibTcp6RowOwnerPid {
        uc_local_addr: [u8; 16],
        dw_local_scope_id: u32,
        dw_local_port: u32,
        uc_remote_addr: [u8; 16],
        dw_remote_scope_id: u32,
        dw_remote_port: u32,
        dw_state: u32,
        dw_owning_pid: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibIpForwardRow {
        dw_forward_dest: u32,
        dw_forward_mask: u32,
        dw_forward_policy: u32,
        dw_forward_next_hop: u32,
        dw_forward_if_index: u32,
        dw_forward_type: u32,
        dw_forward_proto: u32,
        dw_forward_age: u32,
        dw_forward_next_hop_as: u32,
        dw_forward_metric1: u32,
        dw_forward_metric2: u32,
        dw_forward_metric3: u32,
        dw_forward_metric4: u32,
        dw_forward_metric5: u32,
    }

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(
            p_tcp_table: *mut u8,
            pdw_size: *mut u32,
            b_order: i32,
            ul_af: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
        fn GetIpForwardTable(p_ip_forward_table: *mut u8, pdw_size: *mut u32, b_order: i32)
            -> u32;
        fn ConvertInterfaceIndexToLuid(interface_index: u32, interface_luid: *mut u64) -> u32;
        fn ConvertInterfaceLuidToAlias(
            interface_luid: *const u64,
            interface_alias: *mut u16,
            length: usize,
        ) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        fn QueryFullProcessImageNameW(
            h_process: isize,
            dw_flags: u32,
            lp_exe_name: *mut u16,
            lpdw_size: *mut u32,
        ) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    fn process_exe_name(pid: u32) -> Option<String> {
        if pid == 0 {
            return None;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle == 0 {
                return None;
            }
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
            let _ = CloseHandle(handle);
            if ok == 0 || len == 0 {
                return None;
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            Path::new(&full)
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
        }
    }

    fn collect_listeners_for_af(af: u32, found: &mut Vec<(u16, u32)>) {
        let mut size: u32 = 0;
        unsafe {
            let res = GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                0,
                af,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            );
            if res != ERROR_INSUFFICIENT_BUFFER || size < 4 {
                return;
            }
            let mut buf = vec![0u8; size as usize];
            if GetExtendedTcpTable(
                buf.as_mut_ptr(),
                &mut size,
                0,
                af,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            ) != 0
            {
                return;
            }
            let count = u32::from_ne_bytes(buf[0..4].try_into().unwrap_or([0; 4])) as usize;
            let data = &buf[4..];
            if af == AF_INET {
                let row_size = std::mem::size_of::<MibTcpRowOwnerPid>();
                for i in 0..count {
                    if (i + 1) * row_size > data.len() {
                        break;
                    }
                    let row = std::ptr::read_unaligned(
                        data.as_ptr().add(i * row_size) as *const MibTcpRowOwnerPid
                    );
                    let port = u16::from_be((row.dw_local_port & 0xFFFF) as u16);
                    found.push((port, row.dw_owning_pid));
                }
            } else if af == AF_INET6 {
                let row_size = std::mem::size_of::<MibTcp6RowOwnerPid>();
                for i in 0..count {
                    if (i + 1) * row_size > data.len() {
                        break;
                    }
                    let row = std::ptr::read_unaligned(
                        data.as_ptr().add(i * row_size) as *const MibTcp6RowOwnerPid
                    );
                    let port = u16::from_be((row.dw_local_port & 0xFFFF) as u16);
                    found.push((port, row.dw_owning_pid));
                }
            }
        }
    }

    fn collect_all_listeners() -> Vec<(u16, u32)> {
        let mut raw = Vec::new();
        collect_listeners_for_af(AF_INET, &mut raw);
        collect_listeners_for_af(AF_INET6, &mut raw);
        raw
    }

    fn interface_alias(if_index: u32) -> Option<String> {
        unsafe {
            let mut luid: u64 = 0;
            if ConvertInterfaceIndexToLuid(if_index, &mut luid) != 0 {
                return None;
            }
            let mut alias = [0u16; 257];
            if ConvertInterfaceLuidToAlias(&luid, alias.as_mut_ptr(), alias.len()) != 0 {
                return None;
            }
            let end = alias.iter().position(|&c| c == 0).unwrap_or(alias.len());
            let name = String::from_utf16_lossy(&alias[..end]).trim().to_string();
            if name.is_empty() {
                None
            } else {
                Some(name)
            }
        }
    }

    fn read_ip_forward_rows() -> Vec<MibIpForwardRow> {
        let mut size: u32 = 0;
        let mut rows = Vec::new();
        unsafe {
            let res = GetIpForwardTable(std::ptr::null_mut(), &mut size, 1);
            if res != ERROR_INSUFFICIENT_BUFFER || size < 4 {
                return rows;
            }
            let mut buf = vec![0u8; size as usize];
            if GetIpForwardTable(buf.as_mut_ptr(), &mut size, 1) != 0 {
                return rows;
            }
            let count = u32::from_ne_bytes(buf[0..4].try_into().unwrap_or([0; 4])) as usize;
            let data = &buf[4..];
            let row_size = std::mem::size_of::<MibIpForwardRow>();
            for i in 0..count {
                if (i + 1) * row_size > data.len() {
                    break;
                }
                rows.push(std::ptr::read_unaligned(
                    data.as_ptr().add(i * row_size) as *const MibIpForwardRow
                ));
            }
        }
        rows
    }

    fn is_virtual_adapter_name(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        [
            "routeisle",
            "wintun",
            "tailscale",
            "clash",
            "mihomo",
            "vethernet",
            "loopback",
            "vmware",
            "virtualbox",
            "tap-",
            "zerotier",
            "hyper-v",
            "wsl",
            "wireguard",
        ]
        .iter()
        .any(|kw| lower.contains(kw))
    }

    fn is_proxy_process(exe: &str) -> bool {
        let lower = exe.to_ascii_lowercase();
        PROXY_PROC_KEYWORDS.iter().any(|kw| lower.contains(kw))
    }

    fn friendly_name_from_exe(exe: &str, port: u16) -> String {
        let stem = exe
            .strip_suffix(".exe")
            .or_else(|| exe.strip_suffix(".EXE"))
            .unwrap_or(exe)
            .trim();
        if stem.is_empty() {
            format!("本地代理 :{port}")
        } else {
            stem.to_string()
        }
    }

    pub fn find_local_port_process_names(ports: &[u16]) -> Vec<String> {
        if ports.is_empty() {
            return Vec::new();
        }
        let target_ports: HashSet<u16> = ports.iter().copied().collect();
        let mut pids = HashSet::new();
        for (port, pid) in collect_all_listeners() {
            if target_ports.contains(&port) {
                pids.insert(pid);
            }
        }
        let mut names = Vec::new();
        let mut seen_lower = HashSet::new();
        for pid in pids {
            if let Some(exe) = process_exe_name(pid) {
                let lower = exe.to_ascii_lowercase();
                if seen_lower.insert(lower) {
                    names.push(exe);
                }
            }
        }
        names
    }

    pub fn detect_physical_interface() -> String {
        let mut candidates: Vec<(u32, u32)> = read_ip_forward_rows()
            .into_iter()
            .filter(|row| row.dw_forward_dest == 0 && row.dw_forward_mask == 0)
            .map(|row| (row.dw_forward_metric1, row.dw_forward_if_index))
            .collect();
        candidates.sort_by_key(|(metric, _)| *metric);
        for (_, if_index) in candidates {
            if let Some(name) = interface_alias(if_index) {
                if !is_virtual_adapter_name(&name) {
                    return name;
                }
            }
        }
        "WLAN".into()
    }

    pub fn list_network_interfaces() -> Vec<String> {
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        for row in read_ip_forward_rows() {
            let Some(name) = interface_alias(row.dw_forward_if_index) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let is_noise_vm = [
                "loopback",
                "routeisle",
                "vethernet",
                "hyper-v",
                "wsl",
                "vmware",
                "virtualbox",
                "docker",
            ]
            .iter()
            .any(|kw| lower.contains(kw));
            if !is_noise_vm && seen.insert(lower) {
                names.push(name);
            }
        }
        names.sort_by_key(|name| {
            let lower = name.to_ascii_lowercase();
            let is_wg = lower.contains("wireguard") || lower.starts_with("wg");
            (!is_wg, lower)
        });
        names
    }

    pub fn scan_proxies() -> Vec<DetectedProxy> {
        let self_pid = std::process::id();
        let mut seen_ports = HashSet::new();
        let mut proxies = Vec::new();

        for (port, pid) in collect_all_listeners() {
            if port == 0 || port == PROXY_PORT || port == CONTROLLER_PORT || pid == self_pid {
                continue;
            }
            let exe = process_exe_name(pid).unwrap_or_default();
            let known_port = COMMON_PROXY_PORTS.contains(&port);
            let known_proc = !exe.is_empty() && is_proxy_process(&exe);
            if !known_port && !known_proc {
                continue;
            }
            if !seen_ports.insert(port) {
                continue;
            }
            let protocol = if SOCKS_PORTS.contains(&port) {
                "socks5"
            } else {
                "http"
            };
            proxies.push(DetectedProxy {
                name: friendly_name_from_exe(&exe, port),
                protocol: protocol.to_string(),
                address: format!("127.0.0.1:{port}"),
                process_name: exe,
                port,
            });
        }

        proxies.sort_by_key(|p| {
            let is_known_proc = !p.process_name.is_empty() && is_proxy_process(&p.process_name);
            (!is_known_proc, p.port)
        });
        proxies
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::*;

    pub fn find_local_port_process_names(_ports: &[u16]) -> Vec<String> {
        Vec::new()
    }
    pub fn detect_physical_interface() -> String {
        "WLAN".into()
    }
    pub fn list_network_interfaces() -> Vec<String> {
        Vec::new()
    }
    pub fn scan_proxies() -> Vec<DetectedProxy> {
        Vec::new()
    }
}

pub fn find_local_port_process_names(ports: &[u16]) -> Vec<String> {
    imp::find_local_port_process_names(ports)
}

pub fn detect_physical_interface() -> String {
    imp::detect_physical_interface()
}

pub fn list_network_interfaces() -> Vec<String> {
    imp::list_network_interfaces()
}

pub fn scan_system_upstreams() -> SystemUpstreamScan {
    SystemUpstreamScan {
        proxies: imp::scan_proxies(),
        interfaces: imp::list_network_interfaces(),
    }
}
