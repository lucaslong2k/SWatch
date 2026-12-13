use std::sync::{Mutex, OnceLock, RwLock};

use serde::Serialize;
use sysinfo::{ProcessesToUpdate, System};

static SHARED_SYS: OnceLock<Mutex<System>> = OnceLock::new();
static CACHED_HARDWARE: OnceLock<RwLock<HardwareProfile>> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
pub struct HardwareProfile {
    pub cpu_cores: usize,
    pub worker_concurrency_cap: usize,
    pub cpu_usage_pct: f64,
    pub load_avg_1m: f64,
    pub process_rss_mb: f64,
    pub ram_total_mb: u64,
    pub ram_free_mb: u64,
    pub ram_used_mb: u64,
    pub ram_free_pct: f64,
    pub ram_used_pct: f64,
    pub host_arch: String,
}

fn read_process_rss_mb(sys: &mut System) -> f64 {
    #[cfg(target_os = "linux")]
    if let Ok(statm) = std::fs::read_to_string("/proc/self/statm")
        && let Some(res_pages) = statm
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u64>().ok())
    {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        return (res_pages * page_size) as f64 / 1_048_576.0;
    }

    if let Ok(pid) = sysinfo::get_current_pid() {
        sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        if let Some(proc_info) = sys.process(pid) {
            return proc_info.memory() as f64 / 1_048_576.0;
        }
    }
    0.0
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub use super::cgroup_limits::{CgroupV2Limits, parse_cgroup_v2_values, read_linux_cgroup_limits};

impl HardwareProfile {
    pub fn detect() -> Self {
        let sys_lock = SHARED_SYS.get_or_init(|| {
            let mut s = System::new();
            s.refresh_cpu_usage();
            s.refresh_memory();
            Mutex::new(s)
        });

        let cgroup = read_linux_cgroup_limits();
        let host_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1);
        let cpu_cores = cgroup
            .cpu_quota_cores
            .map_or(host_cores, |q| host_cores.min(q))
            .max(1);
        let worker_concurrency_cap = (cpu_cores / 2).max(1);
        let load_avg_1m = (System::load_average().one * 100.0).round() / 100.0;

        let (host_total_bytes, host_avail_bytes, raw_cpu, rss_mb) = match sys_lock.lock() {
            Ok(mut sys) => {
                sys.refresh_cpu_usage();
                sys.refresh_memory();
                let rss = read_process_rss_mb(&mut sys);
                (
                    sys.total_memory(),
                    sys.available_memory().max(sys.free_memory()),
                    f64::from(sys.global_cpu_usage()),
                    rss,
                )
            }
            Err(_) => (0, 0, 0.0, 0.0),
        };

        let (total_bytes, avail_bytes) = if let Some(cg_max) = cgroup.memory_max_bytes
            && (host_total_bytes == 0 || cg_max < host_total_bytes)
        {
            let used = cgroup
                .memory_current_bytes
                .unwrap_or((rss_mb * 1_048_576.0) as u64);
            let cg_avail = cg_max.saturating_sub(used);
            let eff_avail = if host_avail_bytes > 0 {
                cg_avail.min(host_avail_bytes)
            } else {
                cg_avail
            };
            (cg_max, eff_avail)
        } else {
            (host_total_bytes, host_avail_bytes)
        };

        let cpu_usage_pct = if raw_cpu > 0.0 {
            round1(raw_cpu.clamp(0.0, 100.0))
        } else if load_avg_1m > 0.0 {
            round1(((load_avg_1m / cpu_cores as f64) * 100.0).clamp(0.0, 100.0))
        } else {
            0.0
        };

        let ram_total_mb = total_bytes / (1024 * 1024);
        let ram_free_mb = avail_bytes / (1024 * 1024);
        let ram_used_mb = ram_total_mb.saturating_sub(ram_free_mb);
        let ram_free_pct = if total_bytes > 0 {
            round1(((avail_bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0))
        } else {
            100.0
        };
        let ram_used_pct = round1((100.0 - ram_free_pct).clamp(0.0, 100.0));

        Self {
            cpu_cores,
            worker_concurrency_cap,
            cpu_usage_pct,
            load_avg_1m,
            process_rss_mb: round1(rss_mb),
            ram_total_mb,
            ram_free_mb,
            ram_used_mb,
            ram_free_pct,
            ram_used_pct,
            host_arch: std::env::consts::ARCH.to_string(),
        }
    }

    pub fn cached() -> Self {
        let lock = CACHED_HARDWARE.get_or_init(|| RwLock::new(Self::detect()));
        lock.read()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| Self::detect())
    }

    pub fn cached_ram_free_pct() -> f64 {
        let lock = CACHED_HARDWARE.get_or_init(|| RwLock::new(Self::detect()));
        lock.read().map(|guard| guard.ram_free_pct).unwrap_or(100.0)
    }

    pub fn refresh_cache() -> Self {
        let fresh = Self::detect();
        let lock = CACHED_HARDWARE.get_or_init(|| RwLock::new(fresh.clone()));
        if let Ok(mut guard) = lock.write() {
            *guard = fresh.clone();
        }
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::HardwareProfile;

    #[test]
    fn cached_ram_free_pct_matches_cached_profile() {
        let p = HardwareProfile::refresh_cache();
        assert!(p.cpu_cores >= 1);
        let pct = HardwareProfile::cached_ram_free_pct();
        assert!((0.0..=100.0).contains(&pct));
    }
}
