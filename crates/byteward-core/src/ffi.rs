use libc::c_char;
use std::ptr;

pub const BW_SENSOR_DISK: u32 = 1 << 0;
pub const BW_SENSOR_CPU: u32 = 1 << 1;
pub const BW_SENSOR_MEMORY: u32 = 1 << 2;
pub const BW_SENSOR_GPU: u32 = 1 << 3;
pub const BW_SENSOR_THERMAL: u32 = 1 << 4;
pub const BW_SENSOR_FAN: u32 = 1 << 5;
pub const BW_SENSOR_NETWORK: u32 = 1 << 6;
pub const BW_SENSOR_ALL: u32 = 0x7F;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BWFanReading {
    pub name: [c_char; 32],
    pub current_rpm: i32,
    pub min_rpm: i32,
    pub max_rpm: i32,
    pub load_percent: f32,
}

impl Default for BWFanReading {
    fn default() -> Self {
        Self {
            name: [0; 32],
            current_rpm: 0,
            min_rpm: 0,
            max_rpm: 0,
            load_percent: 0.0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BWTelemetrySnapshot {
    pub timestamp_ms: u64,
    pub active_flags: u32,

    pub disk_total_bytes: u64,
    pub disk_used_bytes: u64,
    pub disk_avail_bytes: u64,
    pub disk_usage_percent: f32,
    pub disk_read_bytes_per_sec: f64,
    pub disk_write_bytes_per_sec: f64,

    pub cpu_total_percent: f32,
    pub cpu_user_percent: f32,
    pub cpu_system_percent: f32,
    pub cpu_efficiency_cluster_percent: f32,
    pub cpu_performance_cluster_percent: f32,
    pub cpu_core_count: u32,
    pub cpu_perf_core_count: u32,
    pub cpu_eff_core_count: u32,
    pub cpu_core_usages: [f32; 32],
    pub load_avg_1m: f64,
    pub load_avg_5m: f64,
    pub load_avg_15m: f64,

    pub mem_total_bytes: u64,
    pub mem_used_bytes: u64,
    pub mem_app_bytes: u64,
    pub mem_wired_bytes: u64,
    pub mem_compressed_bytes: u64,
    pub mem_cached_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub mem_usage_percent: f32,
    pub mem_pressure_level: u32,

    pub gpu_available: bool,
    pub gpu_device_percent: f32,
    pub gpu_renderer_percent: f32,
    pub gpu_tiler_percent: f32,
    pub gpu_in_use_memory_bytes: u64,
    pub gpu_alloc_memory_bytes: u64,

    pub thermal_available: bool,
    pub cpu_temp_celsius: f32,
    pub gpu_temp_celsius: f32,
    pub soc_max_temp_celsius: f32,
    pub thermal_pressure_state: u32,

    pub fan_count: u32,
    pub fans: [BWFanReading; 4],

    pub net_rx_bytes_per_sec: f64,
    pub net_tx_bytes_per_sec: f64,
    pub net_total_rx_bytes: u64,
    pub net_total_tx_bytes: u64,
    pub net_primary_interface: [c_char; 16],
}

impl Default for BWTelemetrySnapshot {
    fn default() -> Self {
        Self {
            timestamp_ms: 0,
            active_flags: 0,
            disk_total_bytes: 0,
            disk_used_bytes: 0,
            disk_avail_bytes: 0,
            disk_usage_percent: 0.0,
            disk_read_bytes_per_sec: 0.0,
            disk_write_bytes_per_sec: 0.0,
            cpu_total_percent: 0.0,
            cpu_user_percent: 0.0,
            cpu_system_percent: 0.0,
            cpu_efficiency_cluster_percent: 0.0,
            cpu_performance_cluster_percent: 0.0,
            cpu_core_count: 0,
            cpu_perf_core_count: 0,
            cpu_eff_core_count: 0,
            cpu_core_usages: [0.0; 32],
            load_avg_1m: 0.0,
            load_avg_5m: 0.0,
            load_avg_15m: 0.0,
            mem_total_bytes: 0,
            mem_used_bytes: 0,
            mem_app_bytes: 0,
            mem_wired_bytes: 0,
            mem_compressed_bytes: 0,
            mem_cached_bytes: 0,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
            mem_usage_percent: 0.0,
            mem_pressure_level: 1,
            gpu_available: false,
            gpu_device_percent: 0.0,
            gpu_renderer_percent: 0.0,
            gpu_tiler_percent: 0.0,
            gpu_in_use_memory_bytes: 0,
            gpu_alloc_memory_bytes: 0,
            thermal_available: false,
            cpu_temp_celsius: 0.0,
            gpu_temp_celsius: 0.0,
            soc_max_temp_celsius: 0.0,
            thermal_pressure_state: 0,
            fan_count: 0,
            fans: [BWFanReading::default(); 4],
            net_rx_bytes_per_sec: 0.0,
            net_tx_bytes_per_sec: 0.0,
            net_total_rx_bytes: 0,
            net_total_tx_bytes: 0,
            net_primary_interface: [0; 16],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BWScanProgress {
    pub is_scanning: bool,
    pub is_completed: bool,
    pub was_cancelled: bool,
    pub scanned_files: u64,
    pub scanned_dirs: u64,
    pub scanned_bytes: u64,
    pub elapsed_ms: u64,
    pub root_node_id: u32,
    pub current_path: [c_char; 256],
}

#[repr(C)]
pub struct BWStringBuffer {
    pub ptr: *mut c_char,
    pub len: usize,
}

impl BWStringBuffer {
    pub fn empty() -> Self {
        Self {
            ptr: ptr::null_mut(),
            len: 0,
        }
    }

    pub fn from_string(mut s: String) -> Self {
        s.shrink_to_fit();
        let len = s.len();
        let ptr = s.as_mut_ptr() as *mut c_char;
        std::mem::forget(s);
        Self { ptr, len }
    }
}
