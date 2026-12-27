use libc::{c_char, c_int, c_uint, c_void};
use std::ffi::CStr;
use std::ptr;

pub type CFTypeRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFNumberRef = *const c_void;
pub type CFAllocatorRef = *const c_void;

pub const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
pub const K_CF_NUMBER_SINT64_TYPE: c_int = 4;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    pub fn IOServiceMatching(name: *const c_char) -> CFDictionaryRef;
    pub fn IOServiceGetMatchingServices(
        main_port: c_uint,
        matching: CFDictionaryRef,
        existing: *mut c_uint,
    ) -> c_int;
    pub fn IOIteratorNext(iterator: c_uint) -> c_uint;
    pub fn IOObjectRelease(object: c_uint) -> c_int;
    pub fn IORegistryEntryCreateCFProperties(
        entry: c_uint,
        properties: *mut CFDictionaryRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> c_int;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    pub fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> bool;
    pub fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    pub fn CFNumberGetValue(number: CFNumberRef, the_type: c_int, value_ptr: *mut c_void) -> bool;
    pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
    pub fn CFDictionaryGetTypeID() -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFNumberGetTypeID() -> usize;
    pub fn CFRelease(cf: CFTypeRef);
}

#[derive(Clone, Debug, Default)]
pub struct GpuSample {
    pub available: bool,
    pub model_name: String,
    pub device_percent: f32,
    pub renderer_percent: f32,
    pub tiler_percent: f32,
    pub in_use_memory_bytes: u64,
    pub alloc_memory_bytes: u64,
}

pub struct GpuMonitor {
    pub model_name: String,
}

impl GpuMonitor {
    pub fn new() -> Self {
        let initial = sample_gpu_once(true);
        let model_name = if initial.model_name.is_empty() {
            "Apple Integrated GPU".to_string()
        } else {
            initial.model_name
        };
        Self { model_name }
    }

    pub fn sample(&self) -> GpuSample {
        let mut s = sample_gpu_once(false);
        if s.model_name.is_empty() {
            s.model_name = self.model_name.clone();
        }
        s
    }
}

fn sample_gpu_once(fetch_model: bool) -> GpuSample {
    let mut out = GpuSample::default();
    unsafe {
        let matching = IOServiceMatching(b"IOAccelerator\0".as_ptr() as *const c_char);
        if matching.is_null() {
            return out;
        }
        let mut iter: c_uint = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 || iter == 0 {
            return out;
        }

        loop {
            let entry = IOIteratorNext(iter);
            if entry == 0 {
                break;
            }
            let mut props: CFDictionaryRef = ptr::null();
            if IORegistryEntryCreateCFProperties(entry, &mut props, ptr::null(), 0) == 0 && !props.is_null() {
                if fetch_model && out.model_name.is_empty() {
                    if let Some(model) = cf_dict_get_string(props, b"model\0") {
                        out.model_name = model;
                    }
                }
                if let Some(perf_dict) = cf_dict_get_subdict(props, b"PerformanceStatistics\0") {
                    out.available = true;
                    if let Some(dev) = cf_dict_get_i64(perf_dict, b"Device Utilization %\0")
                        .or_else(|| cf_dict_get_i64(perf_dict, b"GPU Core Utilization\0"))
                    {
                        let pct = if dev > 100 { (dev as f64 / 10_000_000.0) as f32 } else { dev as f32 };
                        out.device_percent = out.device_percent.max(pct.clamp(0.0, 100.0));
                    }
                    if let Some(ren) = cf_dict_get_i64(perf_dict, b"Renderer Utilization %\0") {
                        out.renderer_percent = out.renderer_percent.max((ren as f32).clamp(0.0, 100.0));
                    }
                    if let Some(til) = cf_dict_get_i64(perf_dict, b"Tiler Utilization %\0") {
                        out.tiler_percent = out.tiler_percent.max((til as f32).clamp(0.0, 100.0));
                    }
                    if let Some(in_use) = cf_dict_get_i64(perf_dict, b"In use system memory\0")
                        .or_else(|| cf_dict_get_i64(perf_dict, b"vramUsedBytes\0"))
                    {
                        if in_use > 0 {
                            out.in_use_memory_bytes = out.in_use_memory_bytes.saturating_add(in_use as u64);
                        }
                    }
                    if let Some(alloc) = cf_dict_get_i64(perf_dict, b"Alloc system memory\0") {
                        if alloc > 0 {
                            out.alloc_memory_bytes = out.alloc_memory_bytes.saturating_add(alloc as u64);
                        }
                    }
                }
                CFRelease(props);
            }
            IOObjectRelease(entry);
        }
        IOObjectRelease(iter);
    }
    out
}

pub unsafe fn cf_dict_get_subdict(dict: CFDictionaryRef, key_nul: &[u8]) -> Option<CFDictionaryRef> {
    let key = CFStringCreateWithCString(
        ptr::null(),
        key_nul.as_ptr() as *const c_char,
        K_CF_STRING_ENCODING_UTF8,
    );
    if key.is_null() {
        return None;
    }
    let val = CFDictionaryGetValue(dict, key);
    CFRelease(key);
    if !val.is_null() && CFGetTypeID(val) == CFDictionaryGetTypeID() {
        Some(val)
    } else {
        None
    }
}

pub unsafe fn cf_dict_get_i64(dict: CFDictionaryRef, key_nul: &[u8]) -> Option<i64> {
    let key = CFStringCreateWithCString(
        ptr::null(),
        key_nul.as_ptr() as *const c_char,
        K_CF_STRING_ENCODING_UTF8,
    );
    if key.is_null() {
        return None;
    }
    let val = CFDictionaryGetValue(dict, key);
    CFRelease(key);
    if !val.is_null() && CFGetTypeID(val) == CFNumberGetTypeID() {
        let mut out: i64 = 0;
        if CFNumberGetValue(val, K_CF_NUMBER_SINT64_TYPE, &mut out as *mut i64 as *mut c_void) {
            return Some(out);
        }
    }
    None
}

pub unsafe fn cf_dict_get_string(dict: CFDictionaryRef, key_nul: &[u8]) -> Option<String> {
    let key = CFStringCreateWithCString(
        ptr::null(),
        key_nul.as_ptr() as *const c_char,
        K_CF_STRING_ENCODING_UTF8,
    );
    if key.is_null() {
        return None;
    }
    let val = CFDictionaryGetValue(dict, key);
    CFRelease(key);
    if !val.is_null() && CFGetTypeID(val) == CFStringGetTypeID() {
        let mut buf = [0u8; 256];
        if CFStringGetCString(
            val,
            buf.as_mut_ptr() as *mut c_char,
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        ) {
            if let Ok(s) = CStr::from_bytes_until_nul(&buf) {
                return Some(s.to_string_lossy().trim().to_string());
            }
        }
    }
    None
}
