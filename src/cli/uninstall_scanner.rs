use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::Serialize;

use crate::utils::dir_walker::{DEFAULT_WALK_DEPTH, TreeStats, walk_regular_files};
use crate::utils::path_validator::canonical_comparable_key;

use super::cli_readonly_db::open_readonly_pool_optional;
use super::uninstall_data_groups::{DataGroups, collect_data_groups};
use super::uninstall_paths::UninstallPaths;
use super::uninstall_video_rules::{
    is_safe_cleanup_root, is_swatch_video_rel_path, is_video_extension,
};

#[derive(Debug, Clone, Default, Serialize)]
pub struct UninstallVideoSummary {
    pub video_count: usize,
    pub video_bytes: u64,
    pub video_dirs: Vec<PathBuf>,
    pub volume_dirs: Vec<PathBuf>,
    pub camera_uuids: Vec<String>,
    pub db_segment_rel_paths: Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone)]
pub struct VolumeInventory {
    pub mount_path: PathBuf,
    pub present: bool,
    pub videos: TreeStats,
}

#[derive(Debug, Clone)]
pub struct UninstallInventory {
    pub summary: UninstallVideoSummary,
    pub volumes: Vec<VolumeInventory>,
    pub groups: DataGroups,
    pub media: TreeStats,
    pub db: TreeStats,
    pub logs: TreeStats,
}

pub fn format_human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn query_strings(conn: &Connection, sql: &str) -> Vec<String> {
    conn.prepare(sql)
        .and_then(|mut stmt| {
            stmt.query_map([], |r| r.get::<_, String>(0))
                .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

fn query_segments(conn: &Connection) -> Vec<(PathBuf, String)> {
    conn.prepare(
        "SELECT sv.mount_path, rs.relative_path FROM recording_segments rs \
         JOIN storage_volumes sv ON sv.id = rs.volume_id",
    )
    .and_then(|mut stmt| {
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map(|rows| {
                rows.flatten()
                    .filter(|(mp, rel)| !mp.trim().is_empty() && !rel.trim().is_empty())
                    .map(|(mp, rel)| (PathBuf::from(mp.trim()), rel.trim().to_string()))
                    .collect()
            })
    })
    .unwrap_or_default()
}

fn scan_swatch_videos(
    root: &Path,
    inside_data_dir: bool,
    camera_uuids: &[String],
    known_rel_set: &HashSet<PathBuf>,
) -> TreeStats {
    walk_regular_files(root, DEFAULT_WALK_DEPTH)
        .into_iter()
        .filter(|(path, _)| {
            path.strip_prefix(root).is_ok_and(|rel| {
                is_video_extension(path)
                    && (inside_data_dir
                        || known_rel_set.contains(rel)
                        || is_swatch_video_rel_path(rel, camera_uuids))
            })
        })
        .fold(TreeStats::default(), |mut acc, (_, len)| {
            acc.merge(TreeStats {
                files: 1,
                bytes: len,
            });
            acc
        })
}

pub fn inspect_uninstall_volumes(
    paths: &UninstallPaths,
) -> (UninstallVideoSummary, Vec<VolumeInventory>) {
    let data_dir = paths.data_dir();
    let mut summary = UninstallVideoSummary::default();
    let mut seen_vols: HashSet<String> = HashSet::new();
    let mut register_volume = |summary: &mut UninstallVideoSummary, path: PathBuf| {
        if seen_vols.insert(canonical_comparable_key(&path)) {
            summary.volume_dirs.push(path);
        }
    };

    for volume in &paths.manifest.storage_volumes {
        register_volume(&mut summary, volume.mount_path.clone());
    }
    if let Ok(Some(pool)) = open_readonly_pool_optional(data_dir) {
        let queried = pool.read(|conn| {
            Ok((
                query_strings(conn, "SELECT mount_path FROM storage_volumes"),
                query_strings(conn, "SELECT uuid FROM cameras"),
                query_segments(conn),
            ))
        });
        if let Ok((mounts, uuids, segments)) = queried {
            for mount in mounts.iter().map(|m| m.trim()).filter(|m| !m.is_empty()) {
                register_volume(&mut summary, PathBuf::from(mount));
            }
            summary.camera_uuids = uuids
                .into_iter()
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty())
                .collect();
            summary.db_segment_rel_paths = segments;
        }
    }
    register_volume(&mut summary, data_dir.join("recordings"));

    let mut per_vol_rels: HashMap<String, HashSet<PathBuf>> = HashMap::new();
    for (vol, rel) in &summary.db_segment_rel_paths {
        per_vol_rels
            .entry(canonical_comparable_key(vol))
            .or_default()
            .insert(PathBuf::from(rel));
    }
    let empty_set: HashSet<PathBuf> = HashSet::new();
    let data_key = canonical_comparable_key(data_dir);
    let data_prefix = format!("{data_key}/");

    let mut inventories = Vec::new();
    for vol in summary.volume_dirs.clone() {
        let present = vol.is_dir() && is_safe_cleanup_root(&vol);
        let mut videos = TreeStats::default();
        if present {
            let vol_key = canonical_comparable_key(&vol);
            let inside_data = vol_key == data_key || vol_key.starts_with(&data_prefix);
            let rel_set = per_vol_rels.get(&vol_key).unwrap_or(&empty_set);
            videos = scan_swatch_videos(&vol, inside_data, &summary.camera_uuids, rel_set);
            if videos.files > 0 {
                summary.video_count += videos.files;
                summary.video_bytes = summary.video_bytes.saturating_add(videos.bytes);
                summary.video_dirs.push(vol.clone());
            }
        }
        inventories.push(VolumeInventory {
            mount_path: vol,
            present,
            videos,
        });
    }
    (summary, inventories)
}

pub fn inspect_uninstall_videos(paths: &UninstallPaths) -> UninstallVideoSummary {
    inspect_uninstall_volumes(paths).0
}

fn stats_of(paths: &[PathBuf]) -> TreeStats {
    paths.iter().fold(TreeStats::default(), |mut acc, p| {
        acc.merge(TreeStats::of_path(p));
        acc
    })
}

impl UninstallInventory {
    pub fn collect(paths: &UninstallPaths) -> Self {
        let (summary, volumes) = inspect_uninstall_volumes(paths);
        let groups = collect_data_groups(paths, &summary.volume_dirs);
        Self {
            media: stats_of(&groups.media),
            db: stats_of(&groups.db),
            logs: stats_of(&groups.logs),
            summary,
            volumes,
            groups,
        }
    }
}
