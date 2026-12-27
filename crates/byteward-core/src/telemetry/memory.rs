use crate::telemetry::cpu::{sysctl_u32, sysctl_u64};
use libc::{c_char, c_int, c_void, integer_t, mach_msg_type_number_t, mach_port_t, size_t, vm_size_t};
use std::ptr;

const HOST_VM_INFO64: c_int = 4;

extern "C" {
    fn mach_host_self() -> mach_port_t;
    fn host_page_size(host: mach_port_t, out_page_size: *mut vm_size_t) -> c_int;
    fn host_statistics64(
        host: mach_port_t,
        flavor: c_int,
        host_info_out: *mut integer_t,
        host_info_out_cnt: *mut mach_msg_type_number_t,
    ) -> c_int;
}

#[repr(C)]
#[derive(Default)]
struct VmStatistics64 {
    free_count: u32,
    active_count: u32,
    inactive_count: u32,
    wire_count: u32,
    zero_fill_count: u64,
    reactivations: u64,
    pageins: u64,
    pageouts: u64,
    faults: u64,
    cow_faults: u64,
    lookups: u64,
    hits: u64,
    purges: u64,
    purgeable_count: u32,
    speculative_count: u32,
    decompressions: u64,
    compressions: u64,
    swapins: u64,
    swapouts: u64,
    compressor_page_count: u32,
    throttled_count: u32,
    external_page_count: u32,
    internal_page_count: u32,
    total_uncompressed_pages_in_compressor: u64,
}

#[repr(C)]
#[derive(Default)]
struct XswUsage {
    xsu_total: u64,
    xsu_avail: u64,
    xsu_used: u64,
    xsu_pagesize: u32,
    xsu_encrypted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MemorySample {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub app_bytes: u64,
    pub wired_bytes: u64,
    pub compressed_bytes: u64,
    pub cached_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub usage_percent: f32,
    pub pressure_level: u32,
}

pub struct MemoryMonitor {
    pub total_bytes: u64,
    page_size: u64,
}

impl MemoryMonitor {
    pub fn new() -> Self {
        let total_bytes = sysctl_u64(b"hw.memsize\0").unwrap_or(16 * 1024 * 1024 * 1024);
        let mut ps: vm_size_t = 16384;
        unsafe {
            let _ = host_page_size(mach_host_self(), &mut ps);
        }
        Self {
            total_bytes,
            page_size: (ps as u64).max(4096),
        }
    }

    pub fn sample(&self) -> MemorySample {
        let mut out = MemorySample {
            total_bytes: self.total_bytes,
            pressure_level: sysctl_u32(b"kern.memorystatus_vm_pressure_level\0").unwrap_or(1),
            ..Default::default()
        };

        unsafe {
            let mut stats = VmStatistics64::default();
            let mut count =
                (std::mem::size_of::<VmStatistics64>() / std::mem::size_of::<integer_t>()) as mach_msg_type_number_t;
            let kr = host_statistics64(
                mach_host_self(),
                HOST_VM_INFO64,
                &mut stats as *mut VmStatistics64 as *mut integer_t,
                &mut count,
            );
            if kr == 0 {
                let ps = self.page_size;
                let app_pages = (stats.internal_page_count as u64).saturating_sub(stats.purgeable_count as u64);
                out.app_bytes = app_pages.saturating_mul(ps);
                out.wired_bytes = (stats.wire_count as u64).saturating_mul(ps);
                out.compressed_bytes = (stats.compressor_page_count as u64).saturating_mul(ps);
                out.cached_bytes =
                    ((stats.external_page_count as u64) + (stats.purgeable_count as u64)).saturating_mul(ps);

                let computed_used = out
                    .app_bytes
                    .saturating_add(out.wired_bytes)
                    .saturating_add(out.compressed_bytes);
                out.used_bytes = computed_used.min(self.total_bytes);
                if self.total_bytes > 0 {
                    out.usage_percent =
                        ((out.used_bytes as f64 / self.total_bytes as f64) * 100.0).clamp(0.0, 100.0) as f32;
                }
            }

            let mut swap = XswUsage::default();
            let mut swap_size: size_t = std::mem::size_of::<XswUsage>();
            if libc::sysctlbyname(
                b"vm.swapusage\0".as_ptr() as *const c_char,
                &mut swap as *mut XswUsage as *mut c_void,
                &mut swap_size,
                ptr::null_mut(),
                0,
            ) == 0
            {
                out.swap_total_bytes = swap.xsu_total;
                out.swap_used_bytes = swap.xsu_used;
            }
        }

        out
    }
}
