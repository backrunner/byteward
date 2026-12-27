pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod memory;
pub mod network;
pub mod smc_thermal;

use crate::ffi::{BWFanReading, BWTelemetrySnapshot, BW_SENSOR_CPU, BW_SENSOR_DISK, BW_SENSOR_FAN, BW_SENSOR_GPU, BW_SENSOR_MEMORY, BW_SENSOR_NETWORK, BW_SENSOR_THERMAL};
use cpu::{sysctl_string, CpuMonitor};
use disk::{list_mounted_volumes, DiskMonitor, VolumeInfo};
use gpu::GpuMonitor;
use memory::MemoryMonitor;
use network::NetworkMonitor;
use serde::Serialize;
use smc_thermal::SmcThermalMonitor;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize)]
pub struct SystemHardwareInfo {
    pub hostname: String,
    pub os_version: String,
    pub cpu_brand: String,
    pub cpu_total_cores: u32,
    pub cpu_cluster0_name: String,
    pub cpu_cluster0_cores: u32,
    pub cpu_cluster1_name: String,
    pub cpu_cluster1_cores: u32,
    pub gpu_model: String,
    pub memory_total_bytes: u64,
    pub volumes: Vec<VolumeInfo>,
}

pub struct TelemetryCollector {
    pub cpu: CpuMonitor,
    pub memory: MemoryMonitor,
    pub gpu: GpuMonitor,
    pub smc: SmcThermalMonitor,
    pub network: NetworkMonitor,
    pub disk: DiskMonitor,
}

impl TelemetryCollector {
    pub fn new() -> Self {
        Self {
            cpu: CpuMonitor::new(),
            memory: MemoryMonitor::new(),
            gpu: GpuMonitor::new(),
            smc: SmcThermalMonitor::new(),
            network: NetworkMonitor::new(),
            disk: DiskMonitor::new(),
        }
    }

    pub fn system_info(&self) -> SystemHardwareInfo {
        let hostname = sysctl_string(b"kern.hostname\0").unwrap_or_else(|| "Mac".to_string());
        let os_ver = sysctl_string(b"kern.osproductversion\0").unwrap_or_else(|| "macOS".to_string());
        SystemHardwareInfo {
            hostname,
            os_version: format!("macOS {}", os_ver),
            cpu_brand: self.cpu.topology.brand.clone(),
            cpu_total_cores: self.cpu.topology.total_cores,
            cpu_cluster0_name: self.cpu.topology.cluster0_name.clone(),
            cpu_cluster0_cores: self.cpu.topology.cluster0_cores,
            cpu_cluster1_name: self.cpu.topology.cluster1_name.clone(),
            cpu_cluster1_cores: self.cpu.topology.cluster1_cores,
            gpu_model: self.gpu.model_name.clone(),
            memory_total_bytes: self.memory.total_bytes,
            volumes: list_mounted_volumes(),
        }
    }

    pub fn poll(&mut self, flags: u32) -> BWTelemetrySnapshot {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let mut snap = BWTelemetrySnapshot {
            timestamp_ms: now_ms,
            active_flags: flags,
            ..Default::default()
        };

        if (flags & BW_SENSOR_DISK) != 0 {
            let d = self.disk.sample();
            snap.disk_total_bytes = d.total_bytes;
            snap.disk_used_bytes = d.used_bytes;
            snap.disk_avail_bytes = d.avail_bytes;
            snap.disk_usage_percent = d.usage_percent;
            snap.disk_read_bytes_per_sec = d.read_bytes_per_sec;
            snap.disk_write_bytes_per_sec = d.write_bytes_per_sec;
        }

        if (flags & BW_SENSOR_CPU) != 0 {
            let c = self.cpu.sample();
            snap.cpu_total_percent = c.total_percent;
            snap.cpu_user_percent = c.user_percent;
            snap.cpu_system_percent = c.system_percent;
            snap.cpu_performance_cluster_percent = c.cluster0_percent;
            snap.cpu_efficiency_cluster_percent = c.cluster1_percent;
            snap.cpu_core_count = c.core_count;
            snap.cpu_perf_core_count = c.perf_core_count;
            snap.cpu_eff_core_count = c.eff_core_count;
            snap.cpu_core_usages = c.core_usages;
            snap.load_avg_1m = c.load_avg[0];
            snap.load_avg_5m = c.load_avg[1];
            snap.load_avg_15m = c.load_avg[2];
        }

        if (flags & BW_SENSOR_MEMORY) != 0 {
            let m = self.memory.sample();
            snap.mem_total_bytes = m.total_bytes;
            snap.mem_used_bytes = m.used_bytes;
            snap.mem_app_bytes = m.app_bytes;
            snap.mem_wired_bytes = m.wired_bytes;
            snap.mem_compressed_bytes = m.compressed_bytes;
            snap.mem_cached_bytes = m.cached_bytes;
            snap.swap_total_bytes = m.swap_total_bytes;
            snap.swap_used_bytes = m.swap_used_bytes;
            snap.mem_usage_percent = m.usage_percent;
            snap.mem_pressure_level = m.pressure_level;
        }

        if (flags & BW_SENSOR_GPU) != 0 {
            let g = self.gpu.sample();
            snap.gpu_available = g.available;
            snap.gpu_device_percent = g.device_percent;
            snap.gpu_renderer_percent = g.renderer_percent;
            snap.gpu_tiler_percent = g.tiler_percent;
            snap.gpu_in_use_memory_bytes = g.in_use_memory_bytes;
            snap.gpu_alloc_memory_bytes = g.alloc_memory_bytes;
        }

        let want_thermal = (flags & BW_SENSOR_THERMAL) != 0;
        let want_fan = (flags & BW_SENSOR_FAN) != 0;
        if want_thermal || want_fan {
            let tf = self.smc.sample(want_thermal, want_fan);
            snap.thermal_available = tf.thermal_available;
            snap.cpu_temp_celsius = tf.cpu_temp_c;
            snap.gpu_temp_celsius = tf.gpu_temp_c;
            snap.soc_max_temp_celsius = tf.soc_max_temp_c;
            snap.thermal_pressure_state = tf.thermal_pressure_state;

            snap.fan_count = (tf.fans.len().min(4)) as u32;
            for (i, fan) in tf.fans.iter().take(4).enumerate() {
                let mut f = BWFanReading::default();
                copy_c_str(&fan.name, &mut f.name);
                f.current_rpm = fan.current_rpm;
                f.min_rpm = fan.min_rpm;
                f.max_rpm = fan.max_rpm;
                f.load_percent = fan.load_percent;
                snap.fans[i] = f;
            }
        }

        if (flags & BW_SENSOR_NETWORK) != 0 {
            let n = self.network.sample();
            snap.net_rx_bytes_per_sec = n.rx_bytes_per_sec;
            snap.net_tx_bytes_per_sec = n.tx_bytes_per_sec;
            snap.net_total_rx_bytes = n.total_rx_bytes;
            snap.net_total_tx_bytes = n.total_tx_bytes;
            copy_c_str(&n.primary_interface, &mut snap.net_primary_interface);
        }

        snap
    }
}

pub fn copy_c_str<const N: usize>(src: &str, dst: &mut [libc::c_char; N]) {
    let bytes = src.as_bytes();
    let max_copy = bytes.len().min(N.saturating_sub(1));
    for i in 0..max_copy {
        dst[i] = bytes[i] as libc::c_char;
    }
    if N > 0 {
        dst[max_copy] = 0;
    }
}
