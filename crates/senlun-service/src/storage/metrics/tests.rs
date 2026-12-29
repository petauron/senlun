use super::*;
use crate::storage::Storage;
use tempfile::TempDir;

fn seeded_store() -> (TempDir, PathBuf, Storage) {
    let directory = tempfile::tempdir().unwrap();
    let control = directory.path().join("senlun.db");
    let storage = Storage::open(&control, 64 * 1024 * 1024).unwrap();
    let db = storage.connection().unwrap();
    db.execute_batch(
        "INSERT INTO nodes(id,token_hash,name,agent_version,created_at_ms,updated_at_ms)
             VALUES('node-a','tok-a','alpha','0.4.0',100,100),
                   ('node-b','tok-b','beta','0.4.0',100,100);
         INSERT INTO probe_tasks(id,data)
             VALUES('task-a','{\"id\":\"task-a\",\"name\":\"ping\",\"kind\":\"icmp\",\"target\":\"1.1.1.1\",\"interval_seconds\":60,\"timeout_seconds\":5,\"enabled\":true,\"node_ids\":[\"node-a\"]}');
         INSERT INTO metrics.snapshot_minutes(node_id,bucket_ms,samples,data)
             VALUES('node-a',60000,1,'{\"samples\":1,\"first_received\":60000,\"last_received\":60000,\"metrics\":{},\"last\":{},\"recent_ids\":[]}'),
                   ('node-b',60000,1,'{\"samples\":1,\"first_received\":60000,\"last_received\":60000,\"metrics\":{},\"last\":{},\"recent_ids\":[]}');
         INSERT INTO metrics.probe_minutes(node_id,task_id,bucket_ms,samples,data)
             VALUES('node-a','task-a',60000,1,'{\"node\":\"node-a\",\"task\":\"task-a\",\"samples\":1,\"successful\":1,\"latency_sum\":5.5,\"latencies\":[[5.5,1]],\"last_received\":60000,\"last_collected\":60000,\"last_latency\":5.5,\"last_error\":null,\"last_success\":[60000,5.5],\"recent_ids\":[]}');
         INSERT INTO metrics.snapshot_rollups(node_id,resolution_ms,bucket_ms,samples,data)
             VALUES('node-a',300000,300000,1,'{\"samples\":1,\"first_received\":300000,\"last_received\":300000,\"metrics\":{},\"last\":{},\"recent_ids\":[]}');
         INSERT INTO metrics.probe_rollups(node_id,task_id,resolution_ms,bucket_ms,samples,data)
             VALUES('node-a','task-a',300000,300000,1,'{\"node\":\"node-a\",\"task\":\"task-a\",\"samples\":1,\"successful\":1,\"latency_sum\":5.5,\"latencies\":[[5.5,1]],\"last_received\":300000,\"last_collected\":300000,\"last_latency\":5.5,\"last_error\":null,\"last_success\":[300000,5.5],\"recent_ids\":[]}');
         INSERT INTO metrics.traffic_periods VALUES('node-a',0,100,90,80,70),('node-b',0,10,10,10,10);
         INSERT INTO metrics.node_state(node_id,last_seen_at_ms,last_sample_id)
             VALUES('node-a',60000,'s-a'),('node-b',60000,'s-b');",
    )
    .unwrap();
    drop(db);
    (directory, control, storage)
}

#[test]
fn mismatched_pair_is_rejected() {
    let (_directory, control, storage) = seeded_store();
    storage
        .connection()
        .unwrap()
        .execute("UPDATE metrics.storage_identity SET store_id='wrong'", [])
        .unwrap();
    drop(storage);
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());
}

#[test]
fn newer_or_legacy_version_of_either_file_fails_closed() {
    let (_directory, control, storage) = seeded_store();
    let future_control = super::super::SCHEMA_VERSION + 1;
    let future_metrics = METRICS_SCHEMA_VERSION + 1;
    storage
        .connection()
        .unwrap()
        .execute_batch(&format!("PRAGMA metrics.user_version={future_metrics};"))
        .unwrap();
    drop(storage);
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());

    let db = Connection::open(&control).unwrap();
    let metrics = path(&control).unwrap();
    db.execute("ATTACH DATABASE ?1 AS metrics", [metrics.to_str().unwrap()])
        .unwrap();
    db.execute_batch(&format!(
        "PRAGMA metrics.user_version={METRICS_SCHEMA_VERSION}; PRAGMA main.user_version={future_control};"
    ))
    .unwrap();
    drop(db);
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());

    let db = Connection::open(&control).unwrap();
    db.execute("ATTACH DATABASE ?1 AS metrics", [metrics.to_str().unwrap()])
        .unwrap();
    db.execute_batch(&format!(
        "PRAGMA main.user_version={}; PRAGMA metrics.user_version=4;",
        super::super::SCHEMA_VERSION
    ))
    .unwrap();
    drop(db);
    assert!(Storage::open(&control, 64 * 1024 * 1024).is_err());
}

#[test]
fn interrupted_delete_cleanup_removes_all_node_metrics() {
    let (_directory, _control, storage) = seeded_store();
    let mut db = storage.connection().unwrap();
    db.execute("DELETE FROM nodes WHERE id='node-a'", [])
        .unwrap();
    assert_eq!(prune_orphans(&mut db).unwrap(), 6);
    assert_eq!(prune_orphans(&mut db).unwrap(), 0);
    // Unrelated node-b data stays intact.
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM metrics.snapshot_minutes WHERE node_id='node-b'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap(),
        1
    );
}

#[test]
fn interrupted_probe_delete_cleanup_preserves_other_metrics() {
    let (_directory, _control, storage) = seeded_store();
    let mut db = storage.connection().unwrap();
    db.execute("DELETE FROM probe_tasks WHERE id='task-a'", [])
        .unwrap();
    assert_eq!(prune_orphans(&mut db).unwrap(), 2);
    assert_eq!(prune_orphans(&mut db).unwrap(), 0);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM metrics.snapshot_minutes WHERE node_id='node-a'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap(),
        1
    );
}

#[test]
fn backup_contains_a_restorable_pair_and_manifest() {
    let (_directory, control, storage) = seeded_store();
    let mut db = storage.connection().unwrap();
    let target = backup(&mut db, &control).unwrap();
    assert!(target.join("manifest.json").is_file());
    let restored = Connection::open(target.join("senlun.db")).unwrap();
    restored
        .execute(
            "ATTACH DATABASE ?1 AS metrics",
            [target.join("senlun.metrics.db").to_str().unwrap()],
        )
        .unwrap();
    validate_pair(&restored).unwrap();
    assert_eq!(
        restored
            .query_row("SELECT count(*) FROM metrics.snapshot_minutes", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        2
    );
    assert_eq!(
        restored
            .query_row("PRAGMA metrics.integrity_check(1)", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
        "ok"
    );
}

#[test]
fn missing_metrics_file_is_not_silently_recreated() {
    let (_directory, control, storage) = seeded_store();
    drop(storage);
    let metrics = path(&control).unwrap();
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
        let db = storage.connection().unwrap();
        for schema in ["main", "metrics"] {
            configure_limit(&db, schema, 64 * 1024 * 1024 + 1).unwrap();
            let pages: i64 = db
                .query_row(&format!("PRAGMA {schema}.max_page_count"), [], |r| r.get(0))
                .unwrap();
            let size: i64 = db
                .query_row(&format!("PRAGMA {schema}.page_size"), [], |r| r.get(0))
                .unwrap();
            assert!(pages * size <= 64 * 1024 * 1024 + 1);
        }
        db.execute("CREATE TABLE metrics.padding(data BLOB)", [])
            .unwrap();
        db.execute("INSERT INTO metrics.padding VALUES(zeroblob(1048576))", [])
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
fn paired_backup_reserves_external_writers_consistently() {
    let (_directory, control, storage) = seeded_store();
    let mut db = storage.connection().unwrap();
    db.execute_batch(
        "CREATE TABLE main.backup_invariant(value INTEGER); INSERT INTO main.backup_invariant VALUES(0);
         CREATE TABLE metrics.backup_invariant(value INTEGER); INSERT INTO metrics.backup_invariant VALUES(0);"
    ).unwrap();
    let writer_path = control.clone();
    let (sender, ready) = std::sync::mpsc::sync_channel(1);
    let writer = std::thread::spawn(move || {
        let mut writer = Connection::open(&writer_path).unwrap();
        writer.busy_timeout(Duration::from_secs(5)).unwrap();
        writer
            .execute(
                "ATTACH DATABASE ?1 AS metrics",
                [path(&writer_path).unwrap().to_str().unwrap()],
            )
            .unwrap();
        for value in 1..=30 {
            let tx = writer
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            tx.execute("UPDATE main.backup_invariant SET value=?1", [value])
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
            tx.execute("UPDATE metrics.backup_invariant SET value=?1", [value])
                .unwrap();
            tx.commit().unwrap();
            if value == 1 {
                sender.send(()).unwrap();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let target = backup(&mut db, &control).unwrap();
    writer.join().unwrap();
    let restored = Connection::open(target.join("senlun.db")).unwrap();
    restored
        .execute(
            "ATTACH DATABASE ?1 AS metrics",
            [target.join("senlun.metrics.db").to_str().unwrap()],
        )
        .unwrap();
    let values: (i64, i64) = restored
        .query_row(
            "SELECT (SELECT value FROM main.backup_invariant),(SELECT value FROM metrics.backup_invariant)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(values.0, values.1);
    assert!(values.0 > 0);
}
