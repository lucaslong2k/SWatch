#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CgroupV2Limits {
    pub cpu_quota_cores: Option<usize>,
    pub memory_max_bytes: Option<u64>,
    pub memory_current_bytes: Option<u64>,
}

/// Parses Linux cgroup v2 `cpu.max`, `memory.max`, and `memory.current` values.
pub fn parse_cgroup_v2_values(
    cpu_max: Option<&str>,
    mem_max: Option<&str>,
    mem_cur: Option<&str>,
) -> CgroupV2Limits {
    let cpu_quota_cores = cpu_max.and_then(|raw| {
        let mut parts = raw.split_whitespace();
        let quota_str = parts.next()?;
        let period_str = parts.next()?;
        if quota_str == "max" {
            return None;
        }
        let quota: u64 = quota_str.parse().ok()?;
        let period: u64 = period_str.parse().ok()?;
        if quota == 0 || period == 0 {
            return None;
        }
        Some(quota.div_ceil(period).max(1) as usize)
    });

    let memory_max_bytes = mem_max.and_then(|raw| {
        let s = raw.trim();
        if s.is_empty() || s == "max" {
            None
        } else {
            s.parse::<u64>().ok().filter(|&v| v > 0)
        }
    });

    let memory_current_bytes = mem_cur.and_then(|raw| raw.trim().parse::<u64>().ok());

    CgroupV2Limits {
        cpu_quota_cores,
        memory_max_bytes,
        memory_current_bytes,
    }
}

#[cfg(target_os = "linux")]
pub fn read_linux_cgroup_limits() -> CgroupV2Limits {
    let Ok(cg_file) = std::fs::read_to_string("/proc/self/cgroup") else {
        return CgroupV2Limits::default();
    };
    let Some(rel_path) = cg_file
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
    else {
        return CgroupV2Limits::default();
    };

    let root = std::path::Path::new("/sys/fs/cgroup");
    let leaf = root.join(rel_path.trim_start_matches('/'));
    let mut cpu_quota_cores: Option<usize> = None;
    let mut memory_max_bytes: Option<u64> = None;
    let memory_current_bytes = std::fs::read_to_string(leaf.join("memory.current"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok());

    let mut cur = leaf.as_path();
    loop {
        let cpu_raw = std::fs::read_to_string(cur.join("cpu.max")).ok();
        let mem_raw = std::fs::read_to_string(cur.join("memory.max")).ok();
        let parsed = parse_cgroup_v2_values(cpu_raw.as_deref(), mem_raw.as_deref(), None);
        if let Some(c) = parsed.cpu_quota_cores {
            cpu_quota_cores = Some(cpu_quota_cores.map_or(c, |prev| prev.min(c)));
        }
        if let Some(m) = parsed.memory_max_bytes {
            memory_max_bytes = Some(memory_max_bytes.map_or(m, |prev| prev.min(m)));
        }
        if cur == root {
            break;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
    }

    CgroupV2Limits {
        cpu_quota_cores,
        memory_max_bytes,
        memory_current_bytes,
    }
}

#[cfg(not(target_os = "linux"))]
pub fn read_linux_cgroup_limits() -> CgroupV2Limits {
    CgroupV2Limits::default()
}
