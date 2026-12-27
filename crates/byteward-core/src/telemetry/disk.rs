use crate::telemetry::gpu::{
    cf_dict_get_i64, cf_dict_get_subdict, CFDictionaryRef, CFRelease, IOIteratorNext,
    IOObjectRelease, IORegistryEntryCreateCFProperties, IOServiceGetMatchingServices,
    IOServiceMatching,
};
use libc::{c_char, c_uint, statfs};
use serde::Serialize;
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs;
use std::mem::MaybeUninit;
use std::ptr;
use std::time::Instant;

#[derive(Clone, Debug, Serialize)]
pub struct VolumeInfo {
    pub name: String,
    pub mount_point: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
    pub usage_percent: f32,
    pub is_internal: bool,
}

#[derive(Clone, Debug, Default)]
pub struct DiskSample {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
    pub usage_percent: f32,
    pub read_bytes_per_sec: f64,
    pub write_bytes_per_sec: f64,
}

pub struct DiskMonitor {
    prev_read: u64,
    prev_write: u64,
    prev_time: Instant,
}

impl DiskMonitor {
    pub fn new() -> Self {
        let (r, w) = read_block_storage_counters();
        Self {
            prev_read: r,
            prev_write: w,
            prev_time: Instant::now(),
        }
    }

    pub fn sample(&mut self) -> DiskSample {
        let mut out = DiskSample::default();
        if let Some(root) = stat_volume("/") {
            out.total_bytes = root.total_bytes;
            out.used_bytes = root.used_bytes;
            out.avail_bytes = root.avail_bytes;
            out.usage_percent = root.usage_percent;
        }

        let now = Instant::now();
        let (r, w) = read_block_storage_counters();
        let elapsed = now.duration_since(self.prev_time).as_secs_f64();
        if elapsed >= 0.05 {
            out.read_bytes_per_sec = (r.saturating_sub(self.prev_read) as f64) / elapsed;
            out.write_bytes_per_sec = (w.saturating_sub(self.prev_write) as f64) / elapsed;
            self.prev_read = r;
            self.prev_write = w;
            self.prev_time = now;
        }
        out
    }
}

pub fn list_mounted_volumes() -> Vec<VolumeInfo> {
    let mut volumes = Vec::new();
    let mut seen_fsids = HashSet::new();

    if let Some((mut root_vol, fsid)) = stat_volume_with_id("/") {
        root_vol.name = "Macintosh HD".to_string();
        root_vol.is_internal = true;
        seen_fsids.insert(fsid);
        volumes.push(root_vol);
    }

    if let Ok(entries) = fs::read_dir("/Volumes") {
        for entry in entries.flatten() {
            let vname = entry.file_name().to_string_lossy().to_string();
            if matches!(
                vname.as_str(),
                "Recovery" | "Preboot" | "VM" | "Update" | "xarts" | "iSCPreboot" | "Hardware"
            ) {
                continue;
            }
            let path = entry.path();
            if let Ok(meta) = fs::symlink_metadata(&path) {
                if meta.file_type().is_symlink() {
                    continue; // Skip Macintosh HD -> / symlink
                }
            }
            let path_str = path.to_string_lossy().to_string();
            if let Some((mut vol, fsid)) = stat_volume_with_id(&path_str) {
                if seen_fsids.insert(fsid) && vol.total_bytes > 0 {
                    vol.name = vname;
                    volumes.push(vol);
                }
            }
        }
    }

    volumes
}

pub fn stat_volume(mount_point: &str) -> Option<VolumeInfo> {
    stat_volume_with_id(mount_point).map(|(v, _)| v)
}

fn stat_volume_with_id(mount_point: &str) -> Option<(VolumeInfo, i32)> {
    let c_path = CString::new(mount_point).ok()?;
    unsafe {
        let mut st = MaybeUninit::<statfs>::zeroed();
        if statfs(c_path.as_ptr(), st.as_mut_ptr()) != 0 {
            return None;
        }
        let st = st.assume_init();
        let bsize = st.f_bsize as u64;
        let total = st.f_blocks.saturating_mul(bsize);
        let avail = st.f_bavail.saturating_mul(bsize);
        let used = total.saturating_sub(avail);
        let pct = if total > 0 {
            ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
        };

        let fs_type = CStr::from_ptr(st.f_fstypename.as_ptr())
            .to_string_lossy()
            .to_uppercase();

        let fsid_arr: [i32; 2] = std::mem::transmute(st.f_fsid);
        let fsid = fsid_arr[0];
        Some((
            VolumeInfo {
                name: mount_point.to_string(),
                mount_point: mount_point.to_string(),
                fs_type,
                total_bytes: total,
                used_bytes: used,
                avail_bytes: avail,
                usage_percent: pct,
                is_internal: mount_point == "/",
            },
            fsid,
        ))
    }
}

fn read_block_storage_counters() -> (u64, u64) {
    let mut read_bytes: u64 = 0;
    let mut write_bytes: u64 = 0;

    unsafe {
        let matching = IOServiceMatching(b"IOBlockStorageDriver\0".as_ptr() as *const c_char);
        if matching.is_null() {
            return (0, 0);
        }
        let mut iter: c_uint = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 || iter == 0 {
            return (0, 0);
        }

        loop {
            let entry = IOIteratorNext(iter);
            if entry == 0 {
                break;
            }
            let mut props: CFDictionaryRef = ptr::null();
            if IORegistryEntryCreateCFProperties(entry, &mut props, ptr::null(), 0) == 0 && !props.is_null() {
                if let Some(stats) = cf_dict_get_subdict(props, b"Statistics\0") {
                    if let Some(r) = cf_dict_get_i64(stats, b"Bytes (Read)\0") {
                        if r > 0 {
                            read_bytes = read_bytes.saturating_add(r as u64);
                        }
                    }
                    if let Some(w) = cf_dict_get_i64(stats, b"Bytes (Write)\0") {
                        if w > 0 {
                            write_bytes = write_bytes.saturating_add(w as u64);
                        }
                    }
                }
                CFRelease(props);
            }
            IOObjectRelease(entry);
        }
        IOObjectRelease(iter);
    }

    (read_bytes, write_bytes)
}
