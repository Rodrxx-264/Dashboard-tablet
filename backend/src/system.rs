//! Lectura nativa de recursos del sistema en macOS.
//!
//! No lanza procesos externos: usa Mach, sysctl, libproc y statfs. Solo se
//! muestrea cuando la tablet pide datos (página de sistema visible).

#![allow(deprecated)]

use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::util::now_ms;

const PROC_ALL_PIDS: u32 = 1;
const IF_NAME_LEN: usize = 16;
const MAX_PROCS: usize = 18;
const MIN_SAMPLE_MS: u64 = 650;

#[derive(Default)]
pub struct SysMonitor {
    last_at: u64,
    cached: Option<Value>,
    prev_cpu: Option<Vec<[u64; 4]>>,
    prev_proc: HashMap<i32, u64>,
    prev_proc_at: u64,
    prev_net: Option<(u64, u64)>,
    prev_net_at: u64,
    ncpu: usize,
}

struct MemInfo {
    total: u64,
    used: u64,
    free: u64,
    app: u64,
    wired: u64,
    compressed: u64,
    cached: u64,
    swap_total: u64,
    swap_used: u64,
}

impl SysMonitor {
    pub fn new() -> Self {
        Self {
            ncpu: cpu_count(),
            ..Default::default()
        }
    }

    pub fn sample(&mut self) -> Value {
        let now = now_ms();

        // Varias pestañas pueden pedir datos; no repetimos el muestreo.
        if let Some(cached) = &self.cached {
            if now.saturating_sub(self.last_at) < MIN_SAMPLE_MS {
                return cached.clone();
            }
        }

        let (cpu_total, core_pcts, _total_delta) = self.sample_cpu();
        let memory = memory_info();
        let (net_rx, net_tx, rx_rate, tx_rate) = self.sample_net(now);
        let procs = self.sample_procs(now);
        let disk = disk_info();
        let load = load_average();
        let uptime = uptime_secs();
        let hostname = hostname();

        let value = json!({
            "hostname": hostname,
            "uptime": uptime,
            "cpu": {
                "total": round1(cpu_total),
                "cores": core_pcts.iter().map(|value| round1(*value)).collect::<Vec<f64>>(),
                "load": load,
                "count": self.ncpu,
            },
            "mem": {
                "total": memory.total,
                "used": memory.used,
                "free": memory.free,
                "app": memory.app,
                "wired": memory.wired,
                "compressed": memory.compressed,
                "cached": memory.cached,
                "swapTotal": memory.swap_total,
                "swapUsed": memory.swap_used,
            },
            "net": {
                "rxRate": rx_rate,
                "txRate": tx_rate,
                "rxTotal": net_rx,
                "txTotal": net_tx,
            },
            "disk": disk,
            "procs": procs,
            "serverTime": now,
        });

        self.cached = Some(value.clone());
        self.last_at = now;
        value
    }

    fn sample_cpu(&mut self) -> (f64, Vec<f64>, u64) {
        let current = match cpu_ticks() {
            Some(ticks) => ticks,
            None => return (0.0, vec![], 0),
        };

        let mut total_pct = 0.0;
        let mut cores = Vec::with_capacity(current.len());
        let mut total_delta = 0u64;

        if let Some(previous) = &self.prev_cpu {
            if previous.len() == current.len() {
                let mut busy_all = 0u64;
                let mut total_all = 0u64;

                for (prev, cur) in previous.iter().zip(current.iter()) {
                    let mut busy = 0u64;
                    let mut total = 0u64;

                    for state in 0..4 {
                        let delta = cur[state].saturating_sub(prev[state]);
                        total += delta;
                        if state != libc::CPU_STATE_IDLE as usize {
                            busy += delta;
                        }
                    }

                    busy_all += busy;
                    total_all += total;
                    cores.push(if total > 0 {
                        busy as f64 * 100.0 / total as f64
                    } else {
                        0.0
                    });
                }

                total_delta = total_all;
                total_pct = if total_all > 0 {
                    busy_all as f64 * 100.0 / total_all as f64
                } else {
                    0.0
                };
            }
        }

        if cores.is_empty() {
            cores = vec![0.0; current.len()];
        }

        self.ncpu = cores.len().max(1);
        self.prev_cpu = Some(current);
        (total_pct.clamp(0.0, 100.0), cores, total_delta)
    }

    fn sample_net(&mut self, now: u64) -> (u64, u64, u64, u64) {
        let (rx, tx) = match net_totals() {
            Some(totals) => totals,
            None => {
                self.prev_net = None;
                return (0, 0, 0, 0);
            }
        };

        let mut rx_rate = 0u64;
        let mut tx_rate = 0u64;

        if let Some((prev_rx, prev_tx)) = self.prev_net {
            let elapsed = now.saturating_sub(self.prev_net_at);
            if elapsed > 0 {
                rx_rate = rx.saturating_sub(prev_rx).saturating_mul(1000) / elapsed;
                tx_rate = tx.saturating_sub(prev_tx).saturating_mul(1000) / elapsed;
            }
        }

        self.prev_net = Some((rx, tx));
        self.prev_net_at = now;
        (rx, tx, rx_rate, tx_rate)
    }

    fn sample_procs(&mut self, now: u64) -> Vec<Value> {
        let ncpu = self.ncpu.max(1) as u64;
        let elapsed = now.saturating_sub(self.prev_proc_at);
        let mut pids = vec![0i32; 8192];

        let bytes = unsafe {
            libc::proc_listpids(
                PROC_ALL_PIDS,
                0,
                pids.as_mut_ptr() as *mut c_void,
                (pids.len() * std::mem::size_of::<i32>()) as c_int,
            )
        };
        if bytes <= 0 {
            return Vec::new();
        }

        let count = ((bytes as usize) / std::mem::size_of::<i32>()).min(pids.len());
        let info_size = std::mem::size_of::<libc::proc_taskinfo>() as c_int;
        let mut current = HashMap::with_capacity(count);
        let mut rows: Vec<(String, f64, u64)> = Vec::with_capacity(count);

        for &pid in &pids[..count] {
            if pid <= 0 {
                continue;
            }

            let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
            let got = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTASKINFO,
                    0,
                    &mut info as *mut _ as *mut c_void,
                    info_size,
                )
            };
            if got != info_size {
                continue;
            }

            let ticks = info
                .pti_total_user
                .saturating_add(info.pti_total_system);
            current.insert(pid, ticks);

            // pti_total_user/system vienen en nanosegundos. 100 % = un núcleo.
            let delta = ticks.saturating_sub(*self.prev_proc.get(&pid).unwrap_or(&ticks));
            let pct = if elapsed > 0 {
                (delta as f64 / (elapsed as f64 * 1_000_000.0) * 100.0)
                    .min(100.0 * ncpu as f64)
            } else {
                0.0
            };

            let mut name_buffer = [0 as c_char; 128];
            let name_len = unsafe {
                libc::proc_name(
                    pid,
                    name_buffer.as_mut_ptr() as *mut c_void,
                    name_buffer.len() as u32,
                )
            };
            let name = if name_len > 0 {
                unsafe { CStr::from_ptr(name_buffer.as_ptr()) }
                    .to_string_lossy()
                    .into_owned()
            } else {
                format!("pid {}", pid)
            };

            rows.push((name, pct, info.pti_resident_size));
        }

        self.prev_proc = current;
        self.prev_proc_at = now;
        rows.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.2.cmp(&a.2))
        });
        rows.truncate(MAX_PROCS);

        rows.into_iter()
            .map(|(name, cpu, mem)| json!({ "name": name, "cpu": round1(cpu), "mem": mem }))
            .collect()
    }
}

fn cpu_count() -> usize {
    sysctl_u64(b"hw.logicalcpu\0").unwrap_or(1).max(1) as usize
}

fn cpu_ticks() -> Option<Vec<[u64; 4]>> {
    unsafe {
        let mut count: libc::natural_t = 0;
        let mut info: libc::processor_info_array_t = std::ptr::null_mut();
        let mut info_count: libc::mach_msg_type_number_t = 0;

        let result = libc::host_processor_info(
            libc::mach_host_self(),
            libc::PROCESSOR_CPU_LOAD_INFO,
            &mut count,
            &mut info,
            &mut info_count,
        );

        if result != 0 || info.is_null() || count == 0 {
            return None;
        }

        let per_core = libc::CPU_STATE_MAX as usize;
        let mut cores = Vec::with_capacity(count as usize);

        for index in 0..count as usize {
            let base = index * per_core;
            if base + per_core > info_count as usize {
                break;
            }

            let mut values = [0u64; 4];
            for state in 0..per_core {
                values[state] = *info.add(base + state) as u32 as u64;
            }
            cores.push(values);
        }

        libc::vm_deallocate(
            libc::mach_task_self(),
            info as libc::vm_address_t,
            (info_count as usize * std::mem::size_of::<libc::integer_t>()) as libc::vm_size_t,
        );

        if cores.is_empty() {
            None
        } else {
            Some(cores)
        }
    }
}

fn memory_info() -> MemInfo {
    let total = sysctl_u64(b"hw.memsize\0").unwrap_or(0);
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(0) as u64;

    let mut app = 0u64;
    let mut wired = 0u64;
    let mut compressed = 0u64;
    let mut cached = 0u64;

    unsafe {
        let mut stats: libc::vm_statistics64 = std::mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;

        let result = libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            &mut stats as *mut libc::vm_statistics64 as libc::host_info64_t,
            &mut count,
        );

        if result == 0 {
            let internal = stats.internal_page_count as u64;
            let purgeable = stats.purgeable_count as u64;
            app = internal.saturating_sub(purgeable) * page;
            wired = stats.wire_count as u64 * page;
            compressed = stats.compressor_page_count as u64 * page;
            cached = stats.external_page_count as u64 * page;
        }
    }

    let used = app
        .saturating_add(wired)
        .saturating_add(compressed)
        .min(total);
    let free = total.saturating_sub(used);
    let (swap_total, swap_used) = swap_usage();

    MemInfo {
        total,
        used,
        free,
        app,
        wired,
        compressed,
        cached,
        swap_total,
        swap_used,
    }
}

fn net_totals() -> Option<(u64, u64)> {
    unsafe {
        let mut mib: [c_int; 6] = [
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            0,
            libc::NET_RT_IFLIST2,
            0,
        ];
        let mut length: usize = 0;

        if libc::sysctl(
            mib.as_mut_ptr(),
            6,
            std::ptr::null_mut(),
            &mut length,
            std::ptr::null_mut(),
            0,
        ) != 0
            || length == 0
        {
            return None;
        }

        let mut buffer = vec![0u8; length];
        if libc::sysctl(
            mib.as_mut_ptr(),
            6,
            buffer.as_mut_ptr() as *mut c_void,
            &mut length,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }

        let header_size = std::mem::size_of::<libc::if_msghdr>();
        let mut offset = 0usize;
        let mut en_rx = 0u64;
        let mut en_tx = 0u64;
        let mut all_rx = 0u64;
        let mut all_tx = 0u64;

        while offset + header_size <= length {
            let header = std::ptr::read_unaligned(
                buffer.as_ptr().add(offset) as *const libc::if_msghdr,
            );
            let message_len = header.ifm_msglen as usize;

            if message_len < 4 || offset + message_len > length {
                break;
            }

            if header.ifm_type as c_int == libc::RTM_IFINFO2 {
                let message = std::ptr::read_unaligned(
                    buffer.as_ptr().add(offset) as *const libc::if_msghdr2,
                );

                if message.ifm_flags & libc::IFF_LOOPBACK == 0 {
                    let rx = message.ifm_data.ifi_ibytes;
                    let tx = message.ifm_data.ifi_obytes;
                    all_rx += rx;
                    all_tx += tx;

                    let mut name = [0 as c_char; IF_NAME_LEN];
                    if libc::if_indextoname(
                        message.ifm_index as u32,
                        name.as_mut_ptr(),
                    ) != std::ptr::null_mut()
                    {
                        let name = CStr::from_ptr(name.as_ptr()).to_string_lossy();
                        if name.starts_with("en") {
                            en_rx += rx;
                            en_tx += tx;
                        }
                    }
                }
            }

            offset += message_len;
        }

        // En Macs con Wi-Fi/Ethernet, en* es lo relevante. Si no hay ninguna
        // interfaz en*, usamos el total de todas las no-loopback.
        if en_rx + en_tx > 0 {
            Some((en_rx, en_tx))
        } else {
            Some((all_rx, all_tx))
        }
    }
}

fn disk_info() -> Value {
    unsafe {
        let mut stats: libc::statfs = std::mem::zeroed();
        if libc::statfs(b"/\0".as_ptr() as *const c_char, &mut stats) == 0 {
            let block = stats.f_bsize as u64;
            let total = stats.f_blocks.saturating_mul(block);
            let free = stats.f_bavail.saturating_mul(block);
            let used = total.saturating_sub(free);
            return json!({
                "total": total,
                "used": used,
                "free": free,
                "mount": "/"
            });
        }
    }

    json!({ "total": 0, "used": 0, "free": 0, "mount": "/" })
}

fn load_average() -> Vec<f64> {
    let mut loads = [0f64; 3];
    let count = unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) };
    if count > 0 {
        loads.iter().map(|value| round2(*value)).collect()
    } else {
        vec![0.0, 0.0, 0.0]
    }
}

fn uptime_secs() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);

    let boot = unsafe {
        let mut value: libc::timeval = std::mem::zeroed();
        let mut length = std::mem::size_of::<libc::timeval>();
        let result = libc::sysctlbyname(
            b"kern.boottime\0".as_ptr() as *const c_char,
            &mut value as *mut _ as *mut c_void,
            &mut length,
            std::ptr::null_mut(),
            0,
        );
        if result == 0 && value.tv_sec > 0 {
            value.tv_sec as u64
        } else {
            0
        }
    };

    if boot > 0 {
        now.saturating_sub(boot)
    } else {
        0
    }
}

fn hostname() -> String {
    let mut buffer = [0 as c_char; 256];
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr(), buffer.len()) };
    if result == 0 {
        unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    } else {
        String::new()
    }
}

fn swap_usage() -> (u64, u64) {
    unsafe {
        let mut value: libc::xsw_usage = std::mem::zeroed();
        let mut length = std::mem::size_of::<libc::xsw_usage>();
        let result = libc::sysctlbyname(
            b"vm.swapusage\0".as_ptr() as *const c_char,
            &mut value as *mut _ as *mut c_void,
            &mut length,
            std::ptr::null_mut(),
            0,
        );
        if result == 0 {
            (value.xsu_total, value.xsu_used)
        } else {
            (0, 0)
        }
    }
}

fn sysctl_u64(name: &[u8]) -> Option<u64> {
    let mut value = 0u64;
    let mut length = std::mem::size_of::<u64>();

    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr() as *const c_char,
            &mut value as *mut _ as *mut c_void,
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };

    if result == 0 && length > 0 {
        Some(value)
    } else {
        None
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}
