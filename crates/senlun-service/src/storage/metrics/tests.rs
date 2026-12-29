use std::{fs, path::PathBuf};

use rusqlite::Connection;
use tempfile::TempDir;

use super::*;
use crate::storage::{
    Storage,
    backup::{backup_from_path, restore_from_backup},
    lifecycle::validate_pair_files,
    schema::{CONTROL_SCHEMA_VERSION, METRICS_SCHEMA_VERSION},
};

const NODE_A: &str = "11111111-1111-4111-8111-111111111111";
const NODE_B: &str = "22222222-2222-4222-8222-222222222222";
const TASK_A: &str = "33333333-3333-4333-8333-333333333333";

fn seeded_store() -> (TempDir, PathBuf, Storage) {
    let directory = tempfile::tempdir().unwrap();
    let control = directory.path().join("senlun.db");
    let storage = Storage::open(&control, 64 * 1024 * 1024).unwrap();
    {
        let main_w = storage.main_writer_raw().unwrap();
        let tok_a = "a".repeat(64);
        let tok_b = "b".repeat(64);
        main_w
            .execute_batch(&format!(
                "INSERT INTO nodes(id,token_hash,enrolled_name,enrolled_agent_version,created_at_ms,updated_at_ms)
                     VALUES('{NODE_A}','{tok_a}','alpha','1.0.0',100,100),
                           ('{NODE_B}','{tok_b}','beta','1.0.0',100,100);
                 INSERT INTO probe_tasks(id,name,weight,kind,target,interval_seconds,timeout_seconds,scope_mode,enabled,created_at_ms,updated_at_ms)
                     VALUES('{TASK_A}','ping',0,'icmp','1.1.1.1',60,5,'selected',1,100,100);
                 INSERT INTO probe_task_nodes(task_id,node_id) VALUES('{TASK_A}','{NODE_A}');"
            ))
            .unwrap();
    }
    {
        let metrics_w = storage.metrics_writer_raw().unwrap();
        metrics_w
            .execute_batch(&format!(
                "INSERT INTO snapshot_minutes(node_id,bucket_ms,samples,data)
                     VALUES('{NODE_A}',60000,1,'{{\"samples\":1,\"first_received\":60000,\"last_received\":60000,\"metrics\":{{}},\"last\":{{}},\"recent_ids\":[]}}'),
                           ('{NODE_B}',60000,1,'{{\"samples\":1,\"first_received\":60000,\"last_received\":60000,\"metrics\":{{}},\"last\":{{}},\"recent_ids\":[]}}');
                 INSERT INTO probe_minutes(node_id,task_id,bucket_ms,samples,data)
                     VALUES('{NODE_A}','{TASK_A}',60000,1,'{{\"node\":\"{NODE_A}\",\"task\":\"{TASK_A}\",\"samples\":1,\"successful\":1,\"latency_sum\":5.5,\"latencies\":[[5.5,1]],\"last_received\":60000,\"last_collected\":60000,\"last_latency\":5.5,\"last_error\":null,\"last_success\":[60000,5.5],\"recent_ids\":[]}}');
                 INSERT INTO snapshot_rollups(node_id,resolution_ms,bucket_ms,samples,data)
                     VALUES('{NODE_A}',300000,300000,1,'{{\"samples\":1,\"first_received\":300000,\"last_received\":300000,\"metrics\":{{}},\"last\":{{}},\"recent_ids\":[]}}');
                 INSERT INTO probe_rollups(node_id,task_id,resolution_ms,bucket_ms,samples,data)
                     VALUES('{NODE_A}','{TASK_A}',300000,300000,1,'{{\"node\":\"{NODE_A}\",\"task\":\"{TASK_A}\",\"samples\":1,\"successful\":1,\"latency_sum\":5.5,\"latencies\":[[5.5,1]],\"last_received\":300000,\"last_collected\":300000,\"last_latency\":5.5,\"last_error\":null,\"last_success\":[300000,5.5],\"recent_ids\":[]}}');
                 INSERT INTO traffic_periods(node_id,cycle_start_ms,counter_epoch,last_raw_up,last_raw_down,accumulated_up,accumulated_down,updated_at_ms)
                     VALUES('{NODE_A}',0,0,100,90,80,70,60000),('{NODE_B}',0,0,10,10,10,10,60000);
                 INSERT INTO node_live_state(
                     node_id,last_seen_at_ms,last_collected_at_ms,last_sample_id,
                     host_name,agent_version,uptime_seconds,cpu_usage_percent,
                     load_one,load_five,load_fifteen,memory_total_bytes,memory_used_bytes,
                     swap_total_bytes,swap_used_bytes,disk_total_bytes,disk_used_bytes,
                     net_rx_bps,net_tx_bps,net_total_rx_bytes,net_total_tx_bytes
                 ) VALUES
                     ('{NODE_A}',60000,60000,'s-a','alpha','1.0.0',1,0,0,0,0,100,0,0,0,100,0,0,0,0,0),
                     ('{NODE_B}',60000,60000,'s-b','beta','1.0.0',1,0,0,0,0,100,0,0,0,100,0,0,0,0,0);
                 INSERT INTO probe_last_received(node_id,task_id,last_received_at_ms,bucket_ms,bucket_count)
                     VALUES('{NODE_A}','{TASK_A}',60000,60000,1);
                 INSERT INTO recent_sample_ids(node_id,kind,task_id,sample_id,expires_at_ms)
                     VALUES('{NODE_A}',1,'','s-a',120000),('{NODE_A}',2,'{TASK_A}','p-a',120000);"
            ))
            .unwrap();
    }
    (directory, control, storage)
}

#[test]
fn mismatched_pair_is_rejected() {
    let (_directory, control, storage) = seeded_store();
    storage
        .metrics_writer_raw()
        .unwrap()
        .execute(
            "UPDATE storage_identity SET store_id='00000000-0000-4000-8000-000000000000'",
            [],
        )
        .unwrap();
    drop(storage);
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());
}

#[test]
fn newer_or_older_version_of_either_file_fails_closed() {
    let (_directory, control, storage) = seeded_store();
    let active_control = storage.active_control_path().to_path_buf();
    let active_metrics = storage.active_metrics_path().to_path_buf();
    let future_control = CONTROL_SCHEMA_VERSION + 1;
    let future_metrics = METRICS_SCHEMA_VERSION + 1;
    storage
        .metrics_writer_raw()
        .unwrap()
        .execute_batch(&format!("PRAGMA user_version={future_metrics};"))
        .unwrap();
    drop(storage);
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());

    Connection::open(&active_metrics)
        .unwrap()
        .execute_batch(&format!("PRAGMA user_version={METRICS_SCHEMA_VERSION};"))
        .unwrap();
    Connection::open(&active_control)
        .unwrap()
        .execute_batch(&format!("PRAGMA user_version={future_control};"))
        .unwrap();
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());

    Connection::open(&active_control)
        .unwrap()
        .execute_batch(&format!("PRAGMA user_version={CONTROL_SCHEMA_VERSION};"))
        .unwrap();
    Connection::open(&active_metrics)
        .unwrap()
        .execute_batch("PRAGMA user_version=0;")
        .unwrap();
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());
}

#[test]
fn interrupted_delete_cleanup_removes_all_node_metrics() {
    let (_directory, _control, storage) = seeded_store();
    storage
        .main_writer_raw()
        .unwrap()
        .execute("DELETE FROM nodes WHERE id=?1", [NODE_A])
        .unwrap();
    let lock = storage.acquire_exclusive_lock().unwrap();
    let removed = storage.reconcile_orphans_with_guard(&lock).unwrap();
    assert_eq!(removed, 9);
    assert_eq!(storage.reconcile_orphans_with_guard(&lock).unwrap(), 0);
    // Unrelated node-b data stays intact.
    assert_eq!(
        storage
            .metrics_reader()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM snapshot_minutes WHERE node_id=?1",
                [NODE_B],
                |r| r.get::<_, i64>(0),
            )
            .unwrap(),
        1
    );
}

#[test]
fn interrupted_probe_delete_cleanup_preserves_other_metrics() {
    let (_directory, _control, storage) = seeded_store();
    storage
        .main_writer_raw()
        .unwrap()
        .execute("DELETE FROM probe_tasks WHERE id=?1", [TASK_A])
        .unwrap();
    let lock = storage.acquire_exclusive_lock().unwrap();
    let removed = storage.reconcile_orphans_with_guard(&lock).unwrap();
    assert_eq!(removed, 4);
    assert_eq!(storage.reconcile_orphans_with_guard(&lock).unwrap(), 0);
    assert_eq!(
        storage
            .metrics_reader()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM snapshot_minutes WHERE node_id=?1",
                [NODE_A],
                |r| r.get::<_, i64>(0),
            )
            .unwrap(),
        1
    );
}

#[test]
fn backup_contains_a_restorable_pair_and_manifest() {
    let (_directory, control, _storage) = seeded_store();
    let target = backup_from_path(&control, 64 * 1024 * 1024).unwrap();
    assert!(target.join("manifest.json").is_file());
    validate_pair_files(
        &target.join("senlun.db"),
        &target.join("senlun.metrics.db"),
        64 * 1024 * 1024,
        None,
    )
    .unwrap();
    let restored = Connection::open(target.join("senlun.metrics.db")).unwrap();
    assert_eq!(
        restored
            .query_row("SELECT count(*) FROM snapshot_minutes", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        2
    );
    assert_eq!(
        restored
            .query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
}

#[test]
fn missing_metrics_file_is_not_silently_recreated() {
    let (_directory, control, storage) = seeded_store();
    let metrics = storage.active_metrics_path().to_path_buf();
    drop(storage);
    let retained = metrics.with_extension("retained");
    fs::rename(&metrics, &retained).unwrap();
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());
    assert!(!metrics.exists());
    fs::rename(&retained, &metrics).unwrap();
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_ok());
}

#[test]
fn capacity_is_enforced_on_both_files() {
    let (_directory, control, storage) = seeded_store();
    {
        let main_w = storage.main_writer_raw().unwrap();
        let metrics_w = storage.metrics_writer_raw().unwrap();
        for conn in [&*main_w, &*metrics_w] {
            configure_limit(conn, "main", 64 * 1024 * 1024 + 1).unwrap();
            let pages: i64 = conn
                .query_row("PRAGMA max_page_count", [], |r| r.get(0))
                .unwrap();
            let size: i64 = conn
                .query_row("PRAGMA page_size", [], |r| r.get(0))
                .unwrap();
            assert!(pages * size <= 64 * 1024 * 1024 + 1);
        }
        metrics_w
            .execute("CREATE TABLE padding(data BLOB)", [])
            .unwrap();
        metrics_w
            .execute("INSERT INTO padding VALUES(zeroblob(1048576))", [])
            .unwrap();
    }
    drop(storage);
    let error = Storage::open(&control, 512 * 1024)
        .err()
        .expect("oversized database should be rejected")
        .to_string();
    assert!(error.contains("SENLUN_MAX_DATABASE_BYTES"));
}

#[test]
fn backup_and_offline_restore_publish_a_fresh_generation() {
    let (_directory, control, storage) = seeded_store();
    let old_gen = storage.active_generation().gen_id.clone();
    let target = backup_from_path(&control, 64 * 1024 * 1024).unwrap();
    // Mutate after backup.
    storage
        .main_writer_raw()
        .unwrap()
        .execute("DELETE FROM nodes WHERE id=?1", [NODE_B])
        .unwrap();
    drop(storage);

    let restored_gen = restore_from_backup(&control, &target, 64 * 1024 * 1024).unwrap();
    assert_ne!(restored_gen, old_gen);
    let reopened = Storage::open(&control, 64 * 1024 * 1024).unwrap();
    assert_eq!(reopened.active_generation().gen_id, restored_gen);
    let count: i64 = reopened
        .main_reader()
        .unwrap()
        .query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2);
}

#[test]
#[allow(clippy::too_many_lines)]
fn restore_preserves_unmanaged_entries_rejects_swapped_roles_and_recovers_corrupt_active_gen() {
    use std::os::unix::fs::PermissionsExt;

    let (directory, control, storage) = seeded_store();
    let store_root = storage.layout().state_root.clone();
    let generations_dir = storage.layout().generations_dir.clone();
    let gen0 = storage.active_generation().gen_id.clone();
    let backup = backup_from_path(&control, 64 * 1024 * 1024).unwrap();
    drop(storage);

    // Plant unmanaged manual dir, fake `.partial` dir, managed-named partial dir with foreign file,
    // and stray regular file inside `generations/`.
    let manual_dir = generations_dir.join("manual-backup");
    let fake_partial = generations_dir.join("evil.partial");
    let foreign_partial = generations_dir.join(".restore-0123456789abcdef0123456789abcdef.partial");
    let stray_file = generations_dir.join("README.txt");
    fs::create_dir(&manual_dir).unwrap();
    fs::write(manual_dir.join("keep.txt"), b"important-manual-data").unwrap();
    fs::create_dir(&fake_partial).unwrap();
    fs::write(fake_partial.join("keep.txt"), b"fake-partial-data").unwrap();
    fs::create_dir(&foreign_partial).unwrap();
    fs::write(foreign_partial.join("notes.txt"), b"foreign-file").unwrap();
    fs::write(&stray_file, b"stray").unwrap();

    // Also create a real managed `.restore-<32hex>.partial` containing only managed files (should be cleaned).
    let valid_partial = generations_dir.join(".restore-fedcba9876543210fedcba9876543210.partial");
    fs::create_dir(&valid_partial).unwrap();
    fs::write(valid_partial.join("senlun.db"), b"partial").unwrap();

    // 1. Consecutive restores: gen0 -> gen1 -> gen2.
    let gen1 = restore_from_backup(&control, &backup, 64 * 1024 * 1024).unwrap();
    assert!(
        !valid_partial.exists(),
        "managed partial dir must be cleaned"
    );
    assert!(manual_dir.join("keep.txt").is_file());
    assert!(fake_partial.join("keep.txt").is_file());
    assert!(foreign_partial.join("notes.txt").is_file());
    assert!(stray_file.is_file());
    assert!(generations_dir.join(&gen0).is_dir(), "prev gen0 protected");

    let gen2 = restore_from_backup(&control, &backup, 64 * 1024 * 1024).unwrap();
    assert!(generations_dir.join(&gen1).is_dir(), "prev gen1 protected");
    assert!(
        !generations_dir.join(&gen0).exists(),
        "old managed gen0 pruned"
    );
    assert!(
        manual_dir.join("keep.txt").is_file(),
        "manual dir preserved"
    );
    assert!(
        fake_partial.join("keep.txt").is_file(),
        "fake partial preserved"
    );
    assert!(
        foreign_partial.join("notes.txt").is_file(),
        "partial with foreign file preserved"
    );
    assert!(stray_file.is_file(), "stray file preserved");

    // 2. Swapped database roles (control <-> metrics) with recalculated valid manifest hashes MUST fail!
    let swapped_dir = directory.path().join("swapped-backup");
    fs::create_dir(&swapped_dir).unwrap();
    fs::set_permissions(&swapped_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::copy(
        backup.join("senlun.metrics.db"),
        swapped_dir.join("senlun.db"),
    )
    .unwrap();
    fs::copy(
        backup.join("senlun.db"),
        swapped_dir.join("senlun.metrics.db"),
    )
    .unwrap();
    fs::set_permissions(
        swapped_dir.join("senlun.db"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fs::set_permissions(
        swapped_dir.join("senlun.metrics.db"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(backup.join("manifest.json")).unwrap()).unwrap();
    let c_sha = manifest["control_sha256"].clone();
    let m_sha = manifest["metrics_sha256"].clone();
    let c_bytes = manifest["control_bytes"].clone();
    let m_bytes = manifest["metrics_bytes"].clone();
    manifest["control_sha256"] = m_sha;
    manifest["metrics_sha256"] = c_sha;
    manifest["control_bytes"] = m_bytes;
    manifest["metrics_bytes"] = c_bytes;
    fs::write(
        swapped_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    fs::set_permissions(
        swapped_dir.join("manifest.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(
        restore_from_backup(&control, &swapped_dir, 64 * 1024 * 1024).is_err(),
        "swapped control/metrics roles must be rejected even with matching store_id and hashes"
    );

    // 3. Corrupt/delete active generation's `senlun.db` while keeping `CURRENT` -> disaster restore MUST succeed!
    fs::remove_file(generations_dir.join(&gen2).join("senlun.db")).unwrap();
    assert!(store_root.join("CURRENT").exists());
    let gen3 = restore_from_backup(&control, &backup, 64 * 1024 * 1024).unwrap();
    assert_ne!(gen3, gen2);
    let reopened = Storage::open(&control, 64 * 1024 * 1024).unwrap();
    assert_eq!(reopened.active_generation().gen_id, gen3);

    // 4. Stale admin handle MUST reject reads after offline restore switches CURRENT!
    let gen4 = restore_from_backup(&control, &backup, 64 * 1024 * 1024).unwrap();
    assert_ne!(gen4, gen3);
    assert!(
        matches!(reopened.audit_events(10), Err(StorageError::Conflict(_))),
        "stale admin handle must reject reads after generation switch"
    );

    // 5. `backup_from_path` on nonexistent path must fail without creating an empty `.store/` dir,
    //    and `restore_from_backup` fails closed if an unmanaged file sits at `database_path`.
    let missing = directory.path().join("never-created.db");
    assert!(backup_from_path(&missing, 64 * 1024 * 1024).is_err());
    assert!(!directory.path().join("never-created.db.store").exists());

    let unmanaged = directory.path().join("unmanaged-restore.db");
    fs::write(&unmanaged, b"external").unwrap();
    assert!(restore_from_backup(&unmanaged, &backup, 64 * 1024 * 1024).is_err());
    assert_eq!(fs::read(&unmanaged).unwrap(), b"external");
}

#[test]
fn backup_enforces_max_database_bytes_and_busy_maps_to_503() {
    let (_directory, control, storage) = seeded_store();
    // Backup with limit smaller than actual DB size must fail cleanly.
    assert!(backup_from_path(&control, 4096).is_err());
    // StorageError::Busy maps to HTTP 503 Service Unavailable.
    let api_err = crate::map_storage_error(StorageError::Busy("busy test"));
    assert_eq!(api_err.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
    drop(storage);
}

#[test]
fn initialize_fresh_preserves_unmanaged_current_next_files_and_cleans_only_managed_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    // 1. Regular file `.CURRENT.next-notes` MUST be preserved and fail-closed.
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("senlun.db");
        let root = dir.path().join("senlun.db.store");
        fs::create_dir_all(root.join("generations")).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(root.join("generations"), fs::Permissions::from_mode(0o700)).unwrap();
        let notes = root.join(".CURRENT.next-notes");
        fs::write(&notes, b"manual-operator-notes").unwrap();
        assert!(Storage::open(&db, 64 * 1024 * 1024).is_err());
        assert_eq!(fs::read(&notes).unwrap(), b"manual-operator-notes");
    }

    // 2. Regular file with exact `.CURRENT.next-<32hex>` name (not symlink!) MUST be preserved and fail-closed.
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("senlun.db");
        let root = dir.path().join("senlun.db.store");
        fs::create_dir_all(root.join("generations")).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(root.join("generations"), fs::Permissions::from_mode(0o700)).unwrap();
        let fake = root.join(".CURRENT.next-0123456789abcdef0123456789abcdef");
        fs::write(&fake, b"not-a-symlink").unwrap();
        assert!(Storage::open(&db, 64 * 1024 * 1024).is_err());
        assert_eq!(fs::read(&fake).unwrap(), b"not-a-symlink");
    }

    // 3. Symlink `.CURRENT.next-<32hex>` pointing outside `generations/<32hex>` MUST be preserved and fail-closed.
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("senlun.db");
        let root = dir.path().join("senlun.db.store");
        fs::create_dir_all(root.join("generations")).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(root.join("generations"), fs::Permissions::from_mode(0o700)).unwrap();
        let bad_link = root.join(".CURRENT.next-0123456789abcdef0123456789abcdef");
        symlink("/tmp/foreign-target", &bad_link).unwrap();
        assert!(Storage::open(&db, 64 * 1024 * 1024).is_err());
        assert!(fs::symlink_metadata(&bad_link).is_ok());
    }

    // 4. Genuine managed `.CURRENT.next-<32hex>` symlink targeting `generations/<32hex>` is cleaned and init succeeds.
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("senlun.db");
        let root = dir.path().join("senlun.db.store");
        fs::create_dir_all(root.join("generations")).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(root.join("generations"), fs::Permissions::from_mode(0o700)).unwrap();
        let valid_link = root.join(".CURRENT.next-0123456789abcdef0123456789abcdef");
        symlink("generations/fedcba9876543210fedcba9876543210", &valid_link).unwrap();
        let opened = Storage::open(&db, 64 * 1024 * 1024).unwrap();
        assert!(fs::symlink_metadata(&valid_link).is_err());
        drop(opened);
    }
}
