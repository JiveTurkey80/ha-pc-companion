use crate::audio;
use crate::gpu::GpuMonitor;
use serde::Serialize;
use std::time::Instant;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, Networks, RefreshKind, System};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, MAX_PATH};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySnapshot {
    pub active: bool,
    pub session_locked: bool,
    pub mic_in_use: bool,
    pub webcam_in_use: bool,
    pub idle_secs: u64,
    pub active_window: String,
    pub active_process: String,
    pub cpu_usage_pct: f32,
    pub memory_usage_pct: f32,
    pub memory_used_gb: f32,
    pub memory_total_gb: f32,
    pub disk_c_free_pct: f32,
    pub disk_c_free_gb: f32,
    pub uptime_secs: u64,
    pub net_down_mbps: f32,
    pub net_up_mbps: f32,
    pub gpu_temp_c: Option<f32>,
    pub gpu_util_pct: Option<f32>,
    pub gpu_mem_used_gb: Option<f32>,
    pub gpu_mem_total_gb: Option<f32>,
    pub gpu_mem_pct: Option<f32>,
    pub gpu_power_w: Option<f32>,
    pub gpu_fan_pct: Option<f32>,
    pub gpu_clock_mhz: Option<f32>,
    pub volume_pct: Option<f32>,
    pub muted: Option<bool>,
    pub audio_output: String,
    pub audio_outputs: Vec<String>,
}

pub struct SensorCollector {
    sys: System,
    disks: Disks,
    networks: Networks,
    last_net_refresh: Instant,
    gpu: Option<GpuMonitor>,
    idle_threshold_secs: u64,
}

impl SensorCollector {
    pub fn new(idle_threshold_secs: u64) -> Self {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
                .with_memory(MemoryRefreshKind::nothing().with_ram()),
        );
        // Prime CPU delta so the first real reading is accurate.
        sys.refresh_cpu_usage();
        let disks = Disks::new_with_refreshed_list();
        let networks = Networks::new_with_refreshed_list();
        Self {
            sys,
            disks,
            networks,
            last_net_refresh: Instant::now(),
            gpu: GpuMonitor::new(),
            idle_threshold_secs,
        }
    }

    /// Name of the monitored NVIDIA GPU, if NVML is available.
    pub fn gpu_name(&self) -> Option<String> {
        self.gpu.as_ref().map(|g| g.name().to_string())
    }

    /// Network throughput in Mbit/s (down, up) since the previous call.
    fn network_rates(&mut self) -> (f32, f32) {
        self.networks.refresh(true);
        let elapsed = self.last_net_refresh.elapsed().as_secs_f64().max(0.001);
        self.last_net_refresh = Instant::now();
        let (mut rx, mut tx) = (0u64, 0u64);
        for (name, data) in self.networks.iter() {
            if name.to_ascii_lowercase().contains("loopback") {
                continue;
            }
            rx += data.received();
            tx += data.transmitted();
        }
        let to_mbps = |bytes: u64| round2((bytes as f64 * 8.0 / 1_000_000.0 / elapsed) as f32);
        (to_mbps(rx), to_mbps(tx))
    }

    pub fn collect(&mut self) -> TelemetrySnapshot {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.disks.refresh(true);

        let cpu_usage_pct = round1(self.sys.global_cpu_usage());
        let total_mem = self.sys.total_memory().max(1);
        let used_mem = self.sys.used_memory();
        let memory_usage_pct = round1((used_mem as f64 / total_mem as f64 * 100.0) as f32);
        let memory_used_gb = round2(used_mem as f32 / (1024.0 * 1024.0 * 1024.0));
        let memory_total_gb = round2(total_mem as f32 / (1024.0 * 1024.0 * 1024.0));

        let (disk_c_free_pct, disk_c_free_gb) = self.system_disk_stats();
        let uptime_secs = System::uptime();

        let idle_secs = get_idle_seconds();
        let (active_window, active_process) = get_foreground_window_info();
        let session_locked = is_session_locked(&active_process);
        let active = !session_locked && idle_secs < self.idle_threshold_secs;

        let mic_in_use = is_capability_in_use("microphone");
        let webcam_in_use = is_capability_in_use("webcam");

        let (net_down_mbps, net_up_mbps) = self.network_rates();
        let gpu = self.gpu.as_ref().map(|g| g.read()).unwrap_or_default();
        let audio = audio::read_state();

        TelemetrySnapshot {
            active,
            session_locked,
            mic_in_use,
            webcam_in_use,
            idle_secs,
            active_window: if session_locked {
                "Locked".to_string()
            } else {
                truncate_chars(&active_window, 250)
            },
            active_process: if session_locked {
                "LockApp".to_string()
            } else {
                active_process
            },
            cpu_usage_pct,
            memory_usage_pct,
            memory_used_gb,
            memory_total_gb,
            disk_c_free_pct,
            disk_c_free_gb,
            uptime_secs,
            net_down_mbps,
            net_up_mbps,
            gpu_temp_c: gpu.temp_c,
            gpu_util_pct: gpu.util_pct,
            gpu_mem_used_gb: gpu.mem_used_gb,
            gpu_mem_total_gb: gpu.mem_total_gb,
            gpu_mem_pct: gpu.mem_pct,
            gpu_power_w: gpu.power_w,
            gpu_fan_pct: gpu.fan_pct,
            gpu_clock_mhz: gpu.clock_mhz,
            volume_pct: audio.volume_pct,
            muted: audio.muted,
            audio_output: audio.output,
            audio_outputs: audio.outputs,
        }
    }

    fn system_disk_stats(&self) -> (f32, f32) {
        let disk = self
            .disks
            .list()
            .iter()
            .find(|d| {
                d.mount_point()
                    .to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("C:")
            })
            .or_else(|| self.disks.list().first());

        if let Some(d) = disk {
            let total = d.total_space().max(1);
            let avail = d.available_space();
            let pct = round1((avail as f64 / total as f64 * 100.0) as f32);
            let gb = round1(avail as f32 / (1024.0 * 1024.0 * 1024.0));
            (pct, gb)
        } else {
            (0.0, 0.0)
        }
    }
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn get_idle_seconds() -> u64 {
    unsafe {
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut info).as_bool() {
            let now = GetTickCount();
            let elapsed_ms = now.wrapping_sub(info.dwTime);
            (elapsed_ms / 1000) as u64
        } else {
            0
        }
    }
}

fn get_foreground_window_info() -> (String, String) {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return ("None".to_string(), "None".to_string());
        }

        let len = GetWindowTextLengthW(hwnd);
        let title = if len > 0 {
            let mut buf = vec![0u16; (len + 1) as usize];
            let copied = GetWindowTextW(hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..copied as usize])
        } else {
            String::new()
        };

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let proc_name = if pid != 0 {
            get_process_name(pid).unwrap_or_else(|| "Unknown".to_string())
        } else {
            "Unknown".to_string()
        };

        let display_title = if title.trim().is_empty() {
            proc_name.clone()
        } else {
            title
        };
        (display_title, proc_name)
    }
}

fn get_process_name(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; MAX_PATH as usize];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || size == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        std::path::Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
    }
}

fn is_session_locked(active_process: &str) -> bool {
    if active_process.eq_ignore_ascii_case("LockApp.exe")
        || active_process.eq_ignore_ascii_case("LogonUI.exe")
    {
        return true;
    }
    // When the secure Winlogon desktop is active, OpenInputDesktop fails with access denied.
    unsafe {
        const DESKTOP_SWITCHDESKTOP: u32 = 0x0100;
        match OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_SWITCHDESKTOP),
        ) {
            Ok(hdesk) => {
                let _ = CloseDesktop(hdesk);
                false
            }
            Err(_) => true,
        }
    }
}

/// Checks Windows CapabilityAccessManager registry keys to see if any app currently holds
/// the microphone or webcam open (`LastUsedTimeStart > 0 && LastUsedTimeStop == 0`).
fn is_capability_in_use(capability: &str) -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let base_path = format!(
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\{}",
        capability
    );
    let Ok(base) = hkcu.open_subkey(&base_path) else {
        return false;
    };

    if has_active_usage_in_key(&base) {
        return true;
    }
    if let Ok(non_packaged) = base.open_subkey("NonPackaged") {
        if has_active_usage_in_key(&non_packaged) {
            return true;
        }
    }
    false
}

fn has_active_usage_in_key(parent: &RegKey) -> bool {
    for subkey_name in parent.enum_keys().flatten() {
        if subkey_name.eq_ignore_ascii_case("NonPackaged") {
            continue;
        }
        if let Ok(sub) = parent.open_subkey(&subkey_name) {
            let start: u64 = sub.get_value("LastUsedTimeStart").unwrap_or(0);
            let stop: u64 = sub.get_value("LastUsedTimeStop").unwrap_or(0);
            if start > 0 && stop == 0 {
                return true;
            }
        }
    }
    false
}
