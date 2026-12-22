use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};
use nvml_wrapper::Nvml;
use tracing::info;

/// Thin wrapper around NVML (ships with the NVIDIA driver; loaded dynamically at runtime).
/// If no NVIDIA driver/GPU is present, `GpuMonitor::new()` returns `None` and GPU sensors are
/// simply not registered in Home Assistant.
pub struct GpuMonitor {
    nvml: Nvml,
    name: String,
}

#[derive(Debug, Clone, Default)]
pub struct GpuStats {
    pub temp_c: Option<f32>,
    pub util_pct: Option<f32>,
    pub mem_used_gb: Option<f32>,
    pub mem_total_gb: Option<f32>,
    pub mem_pct: Option<f32>,
    pub power_w: Option<f32>,
    pub fan_pct: Option<f32>,
    pub clock_mhz: Option<f32>,
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

impl GpuMonitor {
    pub fn new() -> Option<Self> {
        let nvml = Nvml::init().ok()?;
        let name = {
            let dev = nvml.device_by_index(0).ok()?;
            dev.name().unwrap_or_else(|_| "NVIDIA GPU".to_string())
        };
        info!("NVML initialised; monitoring GPU 0: {name}");
        Some(Self { nvml, name })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn read(&self) -> GpuStats {
        let mut stats = GpuStats::default();
        let Ok(dev) = self.nvml.device_by_index(0) else {
            return stats;
        };

        stats.temp_c = dev
            .temperature(TemperatureSensor::Gpu)
            .ok()
            .map(|v| v as f32);
        stats.util_pct = dev.utilization_rates().ok().map(|u| u.gpu as f32);

        if let Ok(mem) = dev.memory_info() {
            let total = mem.total.max(1) as f64;
            stats.mem_used_gb = Some(round2((mem.used as f64 / GIB) as f32));
            stats.mem_total_gb = Some(round2((mem.total as f64 / GIB) as f32));
            stats.mem_pct = Some(round1((mem.used as f64 / total * 100.0) as f32));
        }

        // NVML reports milliwatts.
        stats.power_w = dev
            .power_usage()
            .ok()
            .map(|mw| round1(mw as f32 / 1000.0));
        stats.fan_pct = dev.fan_speed(0).ok().map(|v| v as f32);
        stats.clock_mhz = dev.clock_info(Clock::Graphics).ok().map(|v| v as f32);
        stats
    }
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}
