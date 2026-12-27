use libc::{c_int, freeifaddrs, getifaddrs, if_data, ifaddrs, AF_LINK, IFF_LOOPBACK, IFF_RUNNING, IFF_UP};
use std::ffi::CStr;
use std::ptr;
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct NetworkSample {
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
    pub primary_interface: String,
}

pub struct NetworkMonitor {
    prev_rx: u64,
    prev_tx: u64,
    prev_time: Instant,
    initialized: bool,
}

impl NetworkMonitor {
    pub fn new() -> Self {
        let (rx, tx, _) = read_link_counters();
        Self {
            prev_rx: rx,
            prev_tx: tx,
            prev_time: Instant::now(),
            initialized: true,
        }
    }

    pub fn sample(&mut self) -> NetworkSample {
        let now = Instant::now();
        let (rx, tx, iface) = read_link_counters();
        let elapsed = now.duration_since(self.prev_time).as_secs_f64();

        let (rx_rate, tx_rate) = if self.initialized && elapsed >= 0.05 {
            let drx = rx.saturating_sub(self.prev_rx) as f64;
            let dtx = tx.saturating_sub(self.prev_tx) as f64;
            self.prev_rx = rx;
            self.prev_tx = tx;
            self.prev_time = now;
            (drx / elapsed, dtx / elapsed)
        } else {
            self.prev_rx = rx;
            self.prev_tx = tx;
            self.prev_time = now;
            self.initialized = true;
            (0.0, 0.0)
        };

        NetworkSample {
            rx_bytes_per_sec: rx_rate,
            tx_bytes_per_sec: tx_rate,
            total_rx_bytes: rx,
            total_tx_bytes: tx,
            primary_interface: iface,
        }
    }
}

fn read_link_counters() -> (u64, u64, String) {
    let mut total_rx: u64 = 0;
    let mut total_tx: u64 = 0;
    let mut best_iface = String::from("en0");
    let mut best_traffic: u64 = 0;

    unsafe {
        let mut addrs: *mut ifaddrs = ptr::null_mut();
        if getifaddrs(&mut addrs) != 0 || addrs.is_null() {
            return (0, 0, best_iface);
        }

        let mut cur = addrs;
        while !cur.is_null() {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as c_int;
            let is_up = (flags & IFF_UP) != 0 && (flags & IFF_RUNNING) != 0;
            let is_loopback = (flags & IFF_LOOPBACK) != 0;

            if is_up && !is_loopback && !ifa.ifa_addr.is_null() && !ifa.ifa_data.is_null() {
                if (*ifa.ifa_addr).sa_family as c_int == AF_LINK {
                    if !ifa.ifa_name.is_null() {
                        let name_c = CStr::from_ptr(ifa.ifa_name);
                        let name = name_c.to_string_lossy();
                        // Count physical network interfaces (en*, pdp_ip*) while avoiding awdl/llw/utun double-counting
                        if name.starts_with("en") || name.starts_with("pdp_ip") {
                            let data = &*(ifa.ifa_data as *const if_data);
                            let ib = data.ifi_ibytes as u64;
                            let ob = data.ifi_obytes as u64;
                            total_rx = total_rx.wrapping_add(ib);
                            total_tx = total_tx.wrapping_add(ob);
                            let sum = ib.saturating_add(ob);
                            if sum >= best_traffic {
                                best_traffic = sum;
                                best_iface = name.into_owned();
                            }
                        }
                    }
                }
            }
            cur = ifa.ifa_next;
        }

        freeifaddrs(addrs);
    }

    (total_rx, total_tx, best_iface)
}
