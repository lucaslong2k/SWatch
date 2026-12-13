use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::utils::command_runner::{run_command_sync, validate_block_device_path};
use crate::utils::path_validator::resolve_existing_prefix;

pub const NEAR_FULL_DEFAULT_THRESHOLD_PCT: f64 = 15.0;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MountedBlockInfo {
    pub device_path: String,
    pub mount_point: String,
    pub filesystem_type: Option<String>,
    pub label: Option<String>,
    pub is_external: bool,
    pub transport: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UnmountedBlockDeviceDto {
    pub device_path: String,
    pub name: String,
    pub label: Option<String>,
    pub filesystem_type: Option<String>,
    pub size_bytes: u64,
    pub is_external: bool,
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mount_hint_command: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BlockDeviceSnapshot {
    pub mounted: Vec<MountedBlockInfo>,
    pub unmounted_external: Vec<UnmountedBlockDeviceDto>,
}

/// POSIX single-quote escaping safe for spaces, `$`, backticks, `!`, and quotes.
pub fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

pub fn path_dev_id(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let prefix = resolve_existing_prefix(path);
        fs::metadata(&prefix).ok().map(|m| m.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

pub fn root_dev_id() -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata("/").ok().map(|m| m.dev())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

pub fn is_path_on_os_disk(path: &Path) -> bool {
    matches!((path_dev_id(path), root_dev_id()), (Some(p), Some(r)) if p == r)
}

pub fn is_path_writable_fast(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let target = if path.exists() {
            path.to_path_buf()
        } else {
            resolve_existing_prefix(path)
        };
        let Ok(c_path) = CString::new(target.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        !fs::metadata(path)
            .map(|m| m.permissions().readonly())
            .unwrap_or(true)
    }
}

fn sanitize_mount_slug(label: Option<&str>, fallback_name: &str) -> String {
    let source = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name);
    let mut slug = String::new();
    let mut prev_sep = false;
    for ch in source.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch);
            prev_sep = false;
        } else if !prev_sep && !slug.is_empty() {
            slug.push('_');
            prev_sep = true;
        }
    }
    let cleaned = slug.trim_matches('_').to_string();
    if cleaned.is_empty() {
        let fb: String = fallback_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if fb.is_empty() {
            "external_drive".to_string()
        } else {
            fb
        }
    } else {
        cleaned.chars().take(48).collect()
    }
}

pub fn build_mount_hint_command(
    device_path: &str,
    name: &str,
    label: Option<&str>,
    fstype: Option<&str>,
) -> Option<String> {
    let fs_clean = fstype.map(str::trim).filter(|s| !s.is_empty())?;
    if fs_clean.eq_ignore_ascii_case("swap")
        || fs_clean.eq_ignore_ascii_case("lvm2_member")
        || fs_clean.eq_ignore_ascii_case("crypto_luks")
    {
        return None;
    }
    if validate_block_device_path(device_path).is_err() {
        return None;
    }
    let slug = sanitize_mount_slug(label, name);
    let target = format!("/mnt/{slug}");
    Some(format!(
        "sudo mkdir -p {} && sudo mount {} {}",
        shell_single_quote(&target),
        shell_single_quote(device_path),
        shell_single_quote(&target)
    ))
}

fn json_bool(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "TRUE" | "yes"),
        _ => false,
    }
}

fn json_u64(val: Option<&Value>) -> u64 {
    match val {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn json_non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn is_external_transport(tran: Option<&str>) -> bool {
    matches!(
        tran.map(|t| t.to_ascii_lowercase()).as_deref(),
        Some("usb" | "mmc" | "firewire" | "thunderbolt")
    )
}

fn is_ignored_device_type(dev_type: &str) -> bool {
    matches!(dev_type, "loop" | "ram" | "rom" | "zram")
}

fn is_ignored_unmounted_fs(fstype: Option<&str>) -> bool {
    matches!(
        fstype.map(|f| f.to_ascii_lowercase()).as_deref(),
        Some("swap" | "squashfs" | "iso9660" | "lvm2_member" | "crypto_luks" | "linux_raid_member")
    )
}

fn is_system_mountpoint(mp: &str) -> bool {
    mp == "/boot"
        || mp.starts_with("/boot/")
        || mp.starts_with("/proc")
        || mp.starts_with("/sys")
        || mp.starts_with("/dev")
        || mp.starts_with("/snap")
        || mp.starts_with("/var/lib/docker")
        || mp == "[SWAP]"
}

fn extract_mountpoints(node: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = node.get("mountpoints").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = json_non_empty_str(Some(item))
                && !out.contains(&s)
            {
                out.push(s);
            }
        }
    }
    if out.is_empty()
        && let Some(single) = json_non_empty_str(node.get("mountpoint"))
    {
        out.push(single);
    }
    out
}

fn walk_lsblk_node(
    node: &Value,
    parent_rm: bool,
    parent_hotplug: bool,
    parent_tran: Option<&str>,
    out: &mut BlockDeviceSnapshot,
) {
    let dev_type = json_non_empty_str(node.get("type")).unwrap_or_default();
    if is_ignored_device_type(&dev_type) {
        return;
    }

    let rm = parent_rm || json_bool(node.get("rm"));
    let hotplug = parent_hotplug || json_bool(node.get("hotplug"));
    let own_tran = json_non_empty_str(node.get("tran"));
    let eff_tran = own_tran.as_deref().or(parent_tran);
    let children = node
        .get("children")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let name = json_non_empty_str(node.get("name"))
        .or_else(|| json_non_empty_str(node.get("kname")))
        .unwrap_or_default();
    let device_path = json_non_empty_str(node.get("path")).unwrap_or_else(|| {
        if name.is_empty() {
            String::new()
        } else {
            format!("/dev/{name}")
        }
    });
    let fstype = json_non_empty_str(node.get("fstype"));
    let label = json_non_empty_str(node.get("label"));
    let size_bytes = json_u64(node.get("size"));
    let mountpoints = extract_mountpoints(node);

    let hw_external = rm || hotplug || is_external_transport(eff_tran);

    if !mountpoints.is_empty() {
        for mp in &mountpoints {
            if is_system_mountpoint(mp) {
                continue;
            }
            let mount_looks_external = mp != "/"
                && (mp.starts_with("/media/")
                    || mp.starts_with("/run/media/")
                    || mp.starts_with("/mnt/"));
            out.mounted.push(MountedBlockInfo {
                device_path: device_path.clone(),
                mount_point: mp.clone(),
                filesystem_type: fstype.clone(),
                label: label.clone(),
                is_external: hw_external || mount_looks_external,
                transport: eff_tran.map(ToOwned::to_owned),
            });
        }
    } else if children.is_empty()
        && hw_external
        && size_bytes > 0
        && !device_path.is_empty()
        && !is_ignored_unmounted_fs(fstype.as_deref())
    {
        let mount_hint_command =
            build_mount_hint_command(&device_path, &name, label.as_deref(), fstype.as_deref());
        out.unmounted_external.push(UnmountedBlockDeviceDto {
            device_path,
            name,
            label,
            filesystem_type: fstype,
            size_bytes,
            is_external: true,
            transport: eff_tran.map(ToOwned::to_owned),
            mount_hint_command,
        });
    }

    for child in children {
        walk_lsblk_node(child, rm, hotplug, eff_tran, out);
    }
}

pub fn parse_lsblk_json(raw: &str) -> Result<BlockDeviceSnapshot, serde_json::Error> {
    let val: Value = serde_json::from_str(raw)?;
    let mut snap = BlockDeviceSnapshot::default();
    if let Some(devices) = val.get("blockdevices").and_then(|v| v.as_array()) {
        for dev in devices {
            walk_lsblk_node(dev, false, false, None, &mut snap);
        }
    }
    snap.mounted
        .sort_by_key(|a| std::cmp::Reverse(a.mount_point.len()));
    Ok(snap)
}

fn fallback_snapshot_from_sysinfo() -> BlockDeviceSnapshot {
    let mut snap = BlockDeviceSnapshot::default();
    let disks = sysinfo::Disks::new_with_refreshed_list();
    for disk in disks.list() {
        let mp = disk.mount_point().to_string_lossy().to_string();
        if mp.is_empty() || is_system_mountpoint(&mp) {
            continue;
        }
        let fs_str = disk.file_system().to_string_lossy().trim().to_string();
        let dev_str = disk.name().to_string_lossy().trim().to_string();
        let mount_looks_external = mp != "/"
            && (mp.starts_with("/media/")
                || mp.starts_with("/run/media/")
                || mp.starts_with("/mnt/"));
        snap.mounted.push(MountedBlockInfo {
            device_path: dev_str,
            mount_point: mp,
            filesystem_type: if fs_str.is_empty() {
                None
            } else {
                Some(fs_str)
            },
            label: None,
            is_external: disk.is_removable() || mount_looks_external,
            transport: None,
        });
    }
    snap.mounted
        .sort_by_key(|a| std::cmp::Reverse(a.mount_point.len()));
    snap
}

pub fn inspect_block_devices() -> BlockDeviceSnapshot {
    let res = run_command_sync(
        "lsblk",
        &[
            "-J",
            "-b",
            "-o",
            "NAME,KNAME,PATH,TYPE,RM,TRAN,HOTPLUG,FSTYPE,LABEL,SIZE,MOUNTPOINT,MOUNTPOINTS",
        ],
        Duration::from_secs(2),
    );
    if let Ok(out) = res
        && out.exit_code == Some(0)
        && let Ok(snap) = parse_lsblk_json(&out.stdout)
        && (!snap.mounted.is_empty() || !snap.unmounted_external.is_empty())
    {
        return snap;
    }
    fallback_snapshot_from_sysinfo()
}

pub fn find_mounted_info_for_path<'a>(
    snap: &'a BlockDeviceSnapshot,
    path: &Path,
) -> Option<&'a MountedBlockInfo> {
    let resolved = resolve_existing_prefix(path);
    let resolved_str = resolved.to_string_lossy();
    let on_os = is_path_on_os_disk(&resolved);

    snap.mounted.iter().find(|m| {
        if m.mount_point == "/" {
            return on_os;
        }
        let mp = m.mount_point.trim_end_matches('/');
        resolved_str == mp || resolved_str.starts_with(&format!("{mp}/"))
    })
}
