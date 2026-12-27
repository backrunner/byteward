use crate::telemetry::gpu::{IOIteratorNext, IOObjectRelease, IOServiceGetMatchingServices, IOServiceMatching};
use libc::{c_char, c_int, c_uint, c_void, size_t};
use std::collections::HashMap;

const KERNEL_INDEX_SMC: u32 = 2;
const SMC_CMD_READ_BYTES: u8 = 5;
const SMC_CMD_READ_INDEX: u8 = 8;
const SMC_CMD_READ_KEYINFO: u8 = 9;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    static mach_task_self_: c_uint;
    fn IOServiceOpen(
        service: c_uint,
        owning_task: c_uint,
        conn_type: u32,
        connect: *mut c_uint,
    ) -> c_int;
    fn IOServiceClose(connect: c_uint) -> c_int;
    fn IOConnectCallStructMethod(
        connection: c_uint,
        selector: u32,
        input_struct: *const c_void,
        input_struct_cnt: size_t,
        output_struct: *mut c_void,
        output_struct_cnt: *mut size_t,
    ) -> c_int;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmcVersion {
    major: u8,
    minor: u8,
    build: u8,
    reserved: u8,
    release: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmcPLimitData {
    version: u16,
    length: u16,
    cpu_p_limit: u32,
    gpu_p_limit: u32,
    mem_p_limit: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmcKeyInfoData {
    data_size: u32,
    data_type: u32,
    data_attributes: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SmcKeyData {
    key: u32,
    vers: SmcVersion,
    p_limit_data: SmcPLimitData,
    key_info: SmcKeyInfoData,
    result: u8,
    status: u8,
    data8: u8,
    data32: u32,
    bytes: [u8; 32],
}

impl Default for SmcKeyData {
    fn default() -> Self {
        Self {
            key: 0,
            vers: SmcVersion::default(),
            p_limit_data: SmcPLimitData::default(),
            key_info: SmcKeyInfoData::default(),
            result: 0,
            status: 0,
            data8: 0,
            data32: 0,
            bytes: [0u8; 32],
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FanReading {
    pub name: String,
    pub current_rpm: i32,
    pub min_rpm: i32,
    pub max_rpm: i32,
    pub load_percent: f32,
}

#[derive(Clone, Debug, Default)]
pub struct ThermalFanSample {
    pub thermal_available: bool,
    pub cpu_temp_c: f32,
    pub gpu_temp_c: f32,
    pub soc_max_temp_c: f32,
    pub thermal_pressure_state: u32,
    pub fans: Vec<FanReading>,
}

pub struct SmcThermalMonitor {
    conn: c_uint,
    key_info_cache: HashMap<u32, (u32, u32)>,
    cpu_temp_keys: Vec<u32>,
    gpu_temp_keys: Vec<u32>,
    ambient_temp_keys: Vec<u32>,
    fan_count: usize,
}

impl SmcThermalMonitor {
    pub fn new() -> Self {
        let conn = open_apple_smc();
        let mut monitor = Self {
            conn,
            key_info_cache: HashMap::with_capacity(64),
            cpu_temp_keys: Vec::new(),
            gpu_temp_keys: Vec::new(),
            ambient_temp_keys: Vec::new(),
            fan_count: 0,
        };
        if conn != 0 {
            monitor.discover_sensors();
        }
        monitor
    }

    fn discover_sensors(&mut self) {
        // Discover fan count via "FNum"
        if let Some(fnum) = self.read_numeric(fourcc(*b"FNum")) {
            let n = (fnum.round() as isize).clamp(0, 4) as usize;
            self.fan_count = n;
        }
        if self.fan_count == 0 {
            // Double check F0Ac directly in case FNum wasn't populated
            if self.read_numeric(fourcc(*b"F0Ac")).is_some() {
                self.fan_count = if self.read_numeric(fourcc(*b"F1Ac")).is_some() { 2 } else { 1 };
            }
        }

        // Fast dynamic SMC temperature key discovery across M1/M2/M3/M4/M5 & Intel Macs!
        // First read "#KEY" total count if available; otherwise test well-known prefixes.
        let total_keys = self
            .read_u32_be(fourcc(*b"#KEY"))
            .unwrap_or(0)
            .min(4096);

        if total_keys > 0 {
            for idx in 0..total_keys {
                let Some(key) = self.read_key_at_index(idx) else {
                    continue;
                };
                let bytes = key.to_be_bytes();
                if bytes[0] != b'T' {
                    continue;
                }
                // Classify temperature keys by second letter:
                // Tp*, Tc*, Te*, Tf* -> CPU / Performance / Efficiency die cores
                // Tg* -> GPU die clusters
                // Tm*, Ts*, TW*, TB* -> Memory / SoC / Palm / Battery / Airflow
                let second = bytes[1];
                let bucket = match second {
                    b'p' | b'c' | b'C' | b'e' | b'f' => 0,
                    b'g' | b'G' => 1,
                    b'm' | b'M' | b's' | b'W' | b'a' => 2,
                    _ => continue,
                };
                if let Some(val) = self.read_numeric(key) {
                    if (22.0..=95.0).contains(&val) {
                        match bucket {
                            0 if self.cpu_temp_keys.len() < 12 => self.cpu_temp_keys.push(key),
                            1 if self.gpu_temp_keys.len() < 8 => self.gpu_temp_keys.push(key),
                            2 if self.ambient_temp_keys.len() < 6 => self.ambient_temp_keys.push(key),
                            _ => {}
                        }
                    }
                }
            }
        }

        // Fallback list of known Apple Silicon & Intel keys if #KEY enumeration yielded empty
        if self.cpu_temp_keys.is_empty() {
            for k in [
                *b"Tp09", *b"Tp0T", *b"Tp01", *b"Tp05", *b"Tp0D", *b"Te05", *b"Tf04", *b"TC0P",
                *b"TC0E", *b"TC0F",
            ] {
                let key = fourcc(k);
                if let Some(v) = self.read_numeric(key) {
                    if (15.0..=118.0).contains(&v) {
                        self.cpu_temp_keys.push(key);
                    }
                }
            }
        }
        if self.gpu_temp_keys.is_empty() {
            for k in [*b"Tg05", *b"Tg0D", *b"Tg0P", *b"Tg0f", *b"Tg0j", *b"TG0P", *b"TG0D"] {
                let key = fourcc(k);
                if let Some(v) = self.read_numeric(key) {
                    if (15.0..=118.0).contains(&v) {
                        self.gpu_temp_keys.push(key);
                    }
                }
            }
        }
    }

    pub fn sample(&mut self, sample_thermal: bool, sample_fans: bool) -> ThermalFanSample {
        let mut out = ThermalFanSample::default();
        if self.conn == 0 {
            return out;
        }

        if sample_thermal {
            let mut cpu_sum = 0.0f32;
            let mut cpu_cnt = 0usize;
            let mut max_temp = 0.0f32;

            let cpu_keys = self.cpu_temp_keys.clone();
            for key in cpu_keys {
                if let Some(t) = self.read_numeric(key) {
                    if (15.0..=125.0).contains(&t) {
                        cpu_sum += t;
                        cpu_cnt += 1;
                        max_temp = max_temp.max(t);
                    }
                }
            }

            let mut gpu_sum = 0.0f32;
            let mut gpu_cnt = 0usize;
            let gpu_keys = self.gpu_temp_keys.clone();
            for key in gpu_keys {
                if let Some(t) = self.read_numeric(key) {
                    if (15.0..=125.0).contains(&t) {
                        gpu_sum += t;
                        gpu_cnt += 1;
                        max_temp = max_temp.max(t);
                    }
                }
            }

            if cpu_cnt == 0 && gpu_cnt == 0 {
                let amb_keys = self.ambient_temp_keys.clone();
                for key in amb_keys {
                    if let Some(t) = self.read_numeric(key) {
                        if (15.0..=125.0).contains(&t) {
                            cpu_sum += t;
                            cpu_cnt += 1;
                            max_temp = max_temp.max(t);
                        }
                    }
                }
            }

            if cpu_cnt > 0 || gpu_cnt > 0 {
                out.thermal_available = true;
                out.cpu_temp_c = if cpu_cnt > 0 {
                    cpu_sum / (cpu_cnt as f32)
                } else {
                    gpu_sum / (gpu_cnt as f32)
                };
                out.gpu_temp_c = if gpu_cnt > 0 {
                    gpu_sum / (gpu_cnt as f32)
                } else {
                    out.cpu_temp_c
                };
                out.soc_max_temp_c = max_temp;
                out.thermal_pressure_state = if max_temp >= 98.0 {
                    3
                } else if max_temp >= 86.0 {
                    2
                } else if max_temp >= 72.0 {
                    1
                } else {
                    0
                };
            }
        }

        if sample_fans && self.fan_count > 0 {
            for idx in 0..self.fan_count.min(4) {
                let digit = b'0' + (idx as u8);
                let ac_key = fourcc([b'F', digit, b'A', b'c']);
                let mn_key = fourcc([b'F', digit, b'M', b'n']);
                let mx_key = fourcc([b'F', digit, b'M', b'x']);

                let current = self.read_numeric(ac_key).unwrap_or(0.0).round().max(0.0) as i32;
                let min_rpm = self.read_numeric(mn_key).unwrap_or(1000.0).round().max(0.0) as i32;
                let max_rpm = self.read_numeric(mx_key).unwrap_or(6500.0).round().max(1.0) as i32;

                let load = if current <= 50 {
                    0.0
                } else if max_rpm > min_rpm {
                    (((current - min_rpm).max(0) as f32 / (max_rpm - min_rpm) as f32) * 100.0)
                        .clamp(0.0, 100.0)
                } else {
                    ((current as f32 / max_rpm as f32) * 100.0).clamp(0.0, 100.0)
                };

                let name = if self.fan_count == 1 {
                    "System Fan".to_string()
                } else if idx == 0 {
                    "Left Fan".to_string()
                } else if idx == 1 {
                    "Right Fan".to_string()
                } else {
                    format!("Fan {}", idx + 1)
                };

                out.fans.push(FanReading {
                    name,
                    current_rpm: current,
                    min_rpm,
                    max_rpm,
                    load_percent: load,
                });
            }
        }

        out
    }

    fn call_smc(&self, input: &SmcKeyData) -> Option<SmcKeyData> {
        unsafe {
            let mut output = SmcKeyData::default();
            let mut out_size: size_t = std::mem::size_of::<SmcKeyData>();
            let kr = IOConnectCallStructMethod(
                self.conn,
                KERNEL_INDEX_SMC,
                input as *const SmcKeyData as *const c_void,
                std::mem::size_of::<SmcKeyData>(),
                &mut output as *mut SmcKeyData as *mut c_void,
                &mut out_size,
            );
            if kr == 0 && output.result == 0 {
                Some(output)
            } else {
                None
            }
        }
    }

    fn read_key_at_index(&self, index: u32) -> Option<u32> {
        let mut req = SmcKeyData::default();
        req.data8 = SMC_CMD_READ_INDEX;
        req.data32 = index;
        let resp = self.call_smc(&req)?;
        if resp.key != 0 { Some(resp.key) } else { None }
    }

    fn get_key_info(&mut self, key: u32) -> Option<(u32, u32)> {
        if let Some(&cached) = self.key_info_cache.get(&key) {
            return Some(cached);
        }
        let mut req = SmcKeyData::default();
        req.key = key;
        req.data8 = SMC_CMD_READ_KEYINFO;
        let resp = self.call_smc(&req)?;
        if resp.key_info.data_size == 0 || resp.key_info.data_size > 32 {
            return None;
        }
        let info = (resp.key_info.data_size, resp.key_info.data_type);
        self.key_info_cache.insert(key, info);
        Some(info)
    }

    fn read_raw(&mut self, key: u32) -> Option<(u32, u32, [u8; 32])> {
        let (data_size, data_type) = self.get_key_info(key)?;
        let mut req = SmcKeyData::default();
        req.key = key;
        req.key_info.data_size = data_size;
        req.data8 = SMC_CMD_READ_BYTES;
        let resp = self.call_smc(&req)?;
        Some((data_size, data_type, resp.bytes))
    }

    fn read_u32_be(&mut self, key: u32) -> Option<u32> {
        let (size, _, bytes) = self.read_raw(key)?;
        if size >= 4 {
            Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        } else {
            None
        }
    }

    fn read_numeric(&mut self, key: u32) -> Option<f32> {
        let (size, dtype, b) = self.read_raw(key)?;
        let flt = fourcc(*b"flt ");
        let sp78 = fourcc(*b"sp78");
        let fpe2 = fourcc(*b"fpe2");
        let ui8_t = fourcc(*b"ui8 ");
        let ui16_t = fourcc(*b"ui16");
        let ui32_t = fourcc(*b"ui32");
        let ioft = fourcc(*b"ioft");

        if dtype == flt && size == 4 {
            let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if v.is_finite() { Some(v) } else { None }
        } else if dtype == sp78 && size >= 2 {
            let raw = ((b[0] as i8 as i16) << 8) | (b[1] as i16);
            Some(raw as f32 / 256.0)
        } else if dtype == fpe2 && size >= 2 {
            let raw = ((b[0] as u16) << 8) | (b[1] as u16);
            Some(raw as f32 / 4.0)
        } else if dtype == ioft && size >= 8 {
            // Unsigned 48.16 fixed-point in little-endian
            let raw = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            Some(raw as f32 / 65536.0)
        } else if dtype == ui8_t && size >= 1 {
            Some(b[0] as f32)
        } else if dtype == ui16_t && size >= 2 {
            Some(u16::from_be_bytes([b[0], b[1]]) as f32)
        } else if dtype == ui32_t && size >= 4 {
            Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32)
        } else {
            None
        }
    }
}

impl Drop for SmcThermalMonitor {
    fn drop(&mut self) {
        if self.conn != 0 {
            unsafe {
                let _ = IOServiceClose(self.conn);
            }
            self.conn = 0;
        }
    }
}

const fn fourcc(bytes: [u8; 4]) -> u32 {
    u32::from_be_bytes(bytes)
}

fn open_apple_smc() -> c_uint {
    unsafe {
        let matching = IOServiceMatching(b"AppleSMC\0".as_ptr() as *const c_char);
        if matching.is_null() {
            return 0;
        }
        let mut iter: c_uint = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 || iter == 0 {
            return 0;
        }
        let service = IOIteratorNext(iter);
        IOObjectRelease(iter);
        if service == 0 {
            return 0;
        }
        let mut conn: c_uint = 0;
        let kr = IOServiceOpen(service, mach_task_self_, 0, &mut conn);
        IOObjectRelease(service);
        if kr == 0 { conn } else { 0 }
    }
}
