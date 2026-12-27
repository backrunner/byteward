use libc::{c_char, c_int, c_uint, c_void, integer_t, mach_msg_type_number_t, mach_port_t, natural_t, size_t, vm_address_t, vm_size_t};
use std::ffi::CStr;
use std::ptr;

const PROCESSOR_CPU_LOAD_INFO: c_int = 2;
const CPU_STATE_USER: usize = 0;
const CPU_STATE_SYSTEM: usize = 1;
const CPU_STATE_IDLE: usize = 2;
const CPU_STATE_NICE: usize = 3;
const CPU_STATE_MAX: usize = 4;

extern "C" {
    fn mach_host_self() -> mach_port_t;
    static mach_task_self_: c_uint;
    fn host_processor_info(
        host: mach_port_t,
        flavor: c_int,
        out_processor_count: *mut natural_t,
        out_processor_info: *mut *mut integer_t,
        out_processor_info_cnt: *mut mach_msg_type_number_t,
    ) -> c_int;
    fn vm_deallocate(target_task: c_uint, address: vm_address_t, size: vm_size_t) -> c_int;
}

#[derive(Clone, Debug)]
pub struct CpuTopology {
    pub brand: String,
    pub total_cores: u32,
    pub cluster0_cores: u32,
    pub cluster0_name: String,
    pub cluster1_cores: u32,
    pub cluster1_name: String,
}

#[derive(Clone, Debug, Default)]
pub struct CpuSample {
    pub total_percent: f32,
    pub user_percent: f32,
    pub system_percent: f32,
    pub cluster0_percent: f32,
    pub cluster1_percent: f32,
    pub core_count: u32,
    pub perf_core_count: u32,
    pub eff_core_count: u32,
    pub core_usages: [f32; 32],
    pub load_avg: [f64; 3],
}

pub struct CpuMonitor {
    pub topology: CpuTopology,
    prev_ticks: Vec<[u64; CPU_STATE_MAX]>,
}

impl CpuMonitor {
    pub fn new() -> Self {
        let brand = sysctl_string(b"machdep.cpu.brand_string\0")
            .unwrap_or_else(|| "Apple Silicon".to_string());
        let total_cores = sysctl_u32(b"hw.ncpu\0").unwrap_or(8);
        let c0_cores = sysctl_u32(b"hw.perflevel0.logicalcpu\0").unwrap_or(total_cores);
        let c0_name = sysctl_string(b"hw.perflevel0.name\0")
            .unwrap_or_else(|| "Performance".to_string());
        let c1_cores = sysctl_u32(b"hw.perflevel1.logicalcpu\0").unwrap_or(0);
        let c1_name = sysctl_string(b"hw.perflevel1.name\0")
            .unwrap_or_else(|| "Efficiency".to_string());

        let topology = CpuTopology {
            brand,
            total_cores,
            cluster0_cores: c0_cores,
            cluster0_name: c0_name,
            cluster1_cores: c1_cores,
            cluster1_name: c1_name,
        };

        let mut monitor = Self {
            topology,
            prev_ticks: Vec::new(),
        };
        // Prime initial ticks baseline so the very next poll produces real deltas.
        if let Some(ticks) = read_raw_cpu_ticks() {
            monitor.prev_ticks = ticks;
        }
        monitor
    }

    pub fn sample(&mut self) -> CpuSample {
        let mut out = CpuSample {
            core_count: self.topology.total_cores,
            perf_core_count: self.topology.cluster0_cores,
            eff_core_count: self.topology.cluster1_cores,
            ..Default::default()
        };

        let mut loads = [0.0f64; 3];
        unsafe {
            if libc::getloadavg(loads.as_mut_ptr(), 3) == 3 {
                out.load_avg = loads;
            }
        }

        let Some(curr_ticks) = read_raw_cpu_ticks() else {
            return out;
        };

        if self.prev_ticks.len() != curr_ticks.len() {
            self.prev_ticks = curr_ticks;
            return out;
        }

        let mut sum_user = 0u64;
        let mut sum_sys = 0u64;
        let mut sum_total = 0u64;

        let mut c0_active = 0u64;
        let mut c0_total = 0u64;
        let mut c1_active = 0u64;
        let mut c1_total = 0u64;

        let c0_limit = self.topology.cluster0_cores as usize;

        for (idx, (prev, curr)) in self.prev_ticks.iter().zip(curr_ticks.iter()).enumerate() {
            let d_user = curr[CPU_STATE_USER].saturating_sub(prev[CPU_STATE_USER]);
            let d_nice = curr[CPU_STATE_NICE].saturating_sub(prev[CPU_STATE_NICE]);
            let d_sys = curr[CPU_STATE_SYSTEM].saturating_sub(prev[CPU_STATE_SYSTEM]);
            let d_idle = curr[CPU_STATE_IDLE].saturating_sub(prev[CPU_STATE_IDLE]);

            let active = d_user + d_nice + d_sys;
            let total = active + d_idle;

            let pct = if total > 0 {
                ((active as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
            } else {
                0.0
            };

            if idx < out.core_usages.len() {
                out.core_usages[idx] = pct;
            }

            sum_user += d_user + d_nice;
            sum_sys += d_sys;
            sum_total += total;

            // Note: on Apple Silicon macOS, perflevel0 vs perflevel1 core ordering can place
            // efficiency cores first or perflevel0 first depending on chip family; grouping by
            // cluster size gives responsive dual-cluster telemetry.
            if idx < c0_limit {
                c0_active += active;
                c0_total += total;
            } else {
                c1_active += active;
                c1_total += total;
            }
        }

        if sum_total > 0 {
            out.user_percent = ((sum_user as f64 / sum_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
            out.system_percent = ((sum_sys as f64 / sum_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
            out.total_percent = (out.user_percent + out.system_percent).clamp(0.0, 100.0);
        }
        if c0_total > 0 {
            out.cluster0_percent = ((c0_active as f64 / c0_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
        }
        if c1_total > 0 {
            out.cluster1_percent = ((c1_active as f64 / c1_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
        } else {
            out.cluster1_percent = out.cluster0_percent;
        }

        self.prev_ticks = curr_ticks;
        out
    }
}

fn read_raw_cpu_ticks() -> Option<Vec<[u64; CPU_STATE_MAX]>> {
    unsafe {
        let mut num_cpus: natural_t = 0;
        let mut cpu_info: *mut integer_t = ptr::null_mut();
        let mut num_cpu_info: mach_msg_type_number_t = 0;

        let kr = host_processor_info(
            mach_host_self(),
            PROCESSOR_CPU_LOAD_INFO,
            &mut num_cpus,
            &mut cpu_info,
            &mut num_cpu_info,
        );
        if kr != 0 || cpu_info.is_null() || num_cpus == 0 {
            return None;
        }

        let count = num_cpus as usize;
        let mut result = Vec::with_capacity(count);
        for i in 0..count {
            let base = i * CPU_STATE_MAX;
            let user = (*cpu_info.add(base + CPU_STATE_USER)).max(0) as u64;
            let sys = (*cpu_info.add(base + CPU_STATE_SYSTEM)).max(0) as u64;
            let idle = (*cpu_info.add(base + CPU_STATE_IDLE)).max(0) as u64;
            let nice = (*cpu_info.add(base + CPU_STATE_NICE)).max(0) as u64;
            result.push([user, sys, idle, nice]);
        }

        let dealloc_bytes = (num_cpu_info as usize) * std::mem::size_of::<integer_t>();
        let _ = vm_deallocate(mach_task_self_, cpu_info as vm_address_t, dealloc_bytes as vm_size_t);

        Some(result)
    }
}

pub fn sysctl_u32(name_nul: &[u8]) -> Option<u32> {
    unsafe {
        let mut val: u32 = 0;
        let mut size: size_t = std::mem::size_of::<u32>();
        let rc = libc::sysctlbyname(
            name_nul.as_ptr() as *const c_char,
            &mut val as *mut u32 as *mut c_void,
            &mut size,
            ptr::null_mut(),
            0,
        );
        if rc == 0 { Some(val) } else { None }
    }
}

pub fn sysctl_u64(name_nul: &[u8]) -> Option<u64> {
    unsafe {
        let mut val: u64 = 0;
        let mut size: size_t = std::mem::size_of::<u64>();
        let rc = libc::sysctlbyname(
            name_nul.as_ptr() as *const c_char,
            &mut val as *mut u64 as *mut c_void,
            &mut size,
            ptr::null_mut(),
            0,
        );
        if rc == 0 { Some(val) } else { None }
    }
}

pub fn sysctl_string(name_nul: &[u8]) -> Option<String> {
    unsafe {
        let mut size: size_t = 0;
        if libc::sysctlbyname(
            name_nul.as_ptr() as *const c_char,
            ptr::null_mut(),
            &mut size,
            ptr::null_mut(),
            0,
        ) != 0
            || size == 0
        {
            return None;
        }
        let mut buf = vec![0u8; size];
        if libc::sysctlbyname(
            name_nul.as_ptr() as *const c_char,
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
            ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        let cstr = CStr::from_bytes_until_nul(&buf).ok()?;
        Some(cstr.to_string_lossy().trim().to_string())
    }
}
