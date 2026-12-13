use std::sync::Arc;

use rusqlite::params;
use tempfile::TempDir;

use swatch::app_state::AppState;
use swatch::config::app_config::bootstrap_system;
use swatch::config::config_backup_service::{export_config_backup, restore_config_backup};
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::utils::crypto_helper::encrypt_secret;

#[tokio::test]
async fn config_backup_and_atomic_restore_across_clean_db() {
    // 1. Setup source DB with cameras, schedules, zones, alert rules, and permissions
    let src_dir = TempDir::new().unwrap();
    let src_pool = Arc::new(SqlitePool::open(src_dir.path()).unwrap());
    let src_writer = DbBatchWriter::start(src_pool.open_writer_conn().unwrap());
    let src_boot = bootstrap_system(&src_pool, &src_writer, src_dir.path(), 8080)
        .await
        .unwrap();
    let src_state = AppState::from_bootstrap(
        src_dir.path().to_path_buf(),
        src_pool.clone(),
        src_writer.clone(),
        src_boot,
        HardwareProfile::detect(),
    )
    .unwrap();

    let vol_id: i64 = src_pool
        .read(|conn| {
            conn.query_row("SELECT id FROM storage_volumes LIMIT 1", [], |r| r.get(0))
                .map_err(Into::into)
        })
        .unwrap();

    let enc_cam_pwd = encrypt_secret(&src_state.master_enc_key, "CamSecretPass!").unwrap();
    src_writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, brand, username, password_enc, \
                 main_rtsp_url, record_mode, record_schedule_json, storage_volume_id, created_at) \
                 VALUES('cam-backup-01', 'Front Door', '192.168.1.99', 'Dahua', 'admin', ?1, \
                        'rtsp://192.168.1.99/1', 'always', '{\"mon\":[\"08:00-18:00\"]}', ?2, 1000)",
                params![enc_cam_pwd, vol_id],
            )?;
            let cam_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO zones(camera_id, name, zone_type, polygon_norm_json, created_at) \
                 VALUES(?1, 'Driveway', 'detection', '[[0.1,0.1],[0.9,0.1],[0.9,0.9],[0.1,0.9]]', 1000)",
                params![cam_id],
            )?;
            conn.execute(
                "INSERT INTO alert_rules(name, camera_id, created_at) VALUES('Person Alert', ?1, 1000)",
                params![cam_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let mut exported = export_config_backup(&src_state).unwrap();
    assert_eq!(exported.schema_version, "1.1.0");
    assert_eq!(exported.payload.cameras.len(), 1);
    assert_eq!(exported.payload.zones.len(), 1);
    assert_eq!(exported.payload.alert_rules.len(), 1);

    // 2. Setup brand-new destination DB (different master_enc_key!)
    let dst_dir = TempDir::new().unwrap();
    let dst_pool = Arc::new(SqlitePool::open(dst_dir.path()).unwrap());
    let dst_writer = DbBatchWriter::start(dst_pool.open_writer_conn().unwrap());
    let dst_boot = bootstrap_system(&dst_pool, &dst_writer, dst_dir.path(), 8080)
        .await
        .unwrap();
    let dst_state = AppState::from_bootstrap(
        dst_dir.path().to_path_buf(),
        dst_pool.clone(),
        dst_writer.clone(),
        dst_boot,
        HardwareProfile::detect(),
    )
    .unwrap();

    // Update volume path in exported backup to point inside dst_dir so it tests new-host migration
    exported.payload.storage_volumes[0].mount_path = dst_dir
        .path()
        .join("recordings")
        .to_string_lossy()
        .to_string();
    // Recompute checksum after modifying mount_path in test, AND verify tampered checksum fails first
    let mut tampered = exported.clone();
    tampered.checksum_sha256 = "0000deadbeef".to_string();
    assert!(
        restore_config_backup(&dst_state, None, tampered)
            .await
            .is_err()
    );

    let valid_bytes = serde_json::to_vec(&exported.payload).unwrap();
    exported.checksum_sha256 = swatch::utils::crypto_helper::sha256_hex(&valid_bytes);

    let summary = restore_config_backup(&dst_state, None, exported)
        .await
        .unwrap();
    assert_eq!(summary.cameras_restored, 1);
    assert_eq!(summary.zones_restored, 1);
    assert_eq!(summary.alert_rules_restored, 1);

    // Verify camera password is decrypted & re-encrypted cleanly with destination master_enc_key
    let (restored_name, restored_sched, restored_enc_pwd): (String, String, String) = dst_pool
        .read(|conn| {
            conn.query_row(
                "SELECT name, record_schedule_json, password_enc FROM cameras WHERE uuid = 'cam-backup-01'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(restored_name, "Front Door");
    assert_eq!(restored_sched, "{\"mon\":[\"08:00-18:00\"]}");
    assert_eq!(
        swatch::utils::crypto_helper::decrypt_secret(&dst_state.master_enc_key, &restored_enc_pwd)
            .unwrap(),
        "CamSecretPass!"
    );

    src_writer.shutdown().await;
    dst_writer.shutdown().await;
}
