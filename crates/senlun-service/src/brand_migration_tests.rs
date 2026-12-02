//! Synthetic fixtures only; never open deployed storage or credentials.

use crate::storage::{SCHEMA_VERSION, Storage};
use rusqlite::Connection;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn schema_four_fixture(directory: &Path, title: &str) -> PathBuf {
    let path = directory.join("senlun.db");
    let (_fixture, source, db) = crate::storage::version_six_store();
    drop(db);
    std::fs::copy(&source, &path).unwrap();
    std::fs::copy(
        source.with_file_name("senlun.metrics.db"),
        directory.join("senlun.metrics.db"),
    )
    .unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute(
        "ATTACH DATABASE ?1 AS metrics",
        [directory.join("senlun.metrics.db").to_str().unwrap()],
    )
    .unwrap();
    // Build the released v4 shape from the immutable split-schema fixture,
    // rather than relabelling the latest schema as an older version.
    db.execute(
        "UPDATE monitoring_settings SET data=json_set(data,'$.site_name',?1,'$.private_site',json('false'))",
        [title],
    )
    .unwrap();
    db.execute_batch(
        "DROP TABLE external_traffic_sources;
         PRAGMA main.user_version=4;",
    )
    .unwrap();
    drop(db);
    path
}

fn has_external_traffic_table(db: &Connection) -> bool {
    db.query_row(
        "SELECT name FROM sqlite_master WHERE type='table' AND name='external_traffic_sources'",
        [],
        |r| r.get::<_, String>(0),
    )
    .is_ok()
}

fn migration_backups(directory: &Path) -> Vec<PathBuf> {
    directory
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir() && path.join("manifest.json").is_file())
        .collect()
}

#[test]
fn brand_migration_backs_up_pair_and_preserves_custom_titles_and_identity() {
    for (before, expected) in [
        ("Pulse", "Senulun"),
        ("My Pulse", "My Pulse"),
        ("Custom monitor", "Custom monitor"),
        ("Senlun", "Senlun"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = schema_four_fixture(directory.path(), before);
        let storage = Storage::open(&path, 64 * 1024 * 1024).unwrap();
        let settings = storage.settings().unwrap();
        assert_eq!(settings.site_name, expected);
        assert!(!settings.private_site);
        let db = storage.connection().unwrap();
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        assert!(!has_external_traffic_table(&db));
        assert_eq!(
            db.query_row("SELECT token_hash FROM nodes WHERE id='node-a'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "credential-hash"
        );
        assert_eq!(
            db.query_row(
                "SELECT used_up+used_down FROM metrics.traffic_periods WHERE node_id='node-a'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            150
        );
        assert_eq!(
            db.query_row("SELECT token_hash FROM auth_sessions", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "test-session-hash"
        );
        drop(db);
        drop(storage);
        let backups = migration_backups(directory.path());
        assert_eq!(backups.len(), 1);
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(backups[0].join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["control_schema"], 4);
        assert!(backups[0].join("senlun.metrics.db").is_file());
        let original = Connection::open(backups[0].join("senlun.db")).unwrap();
        assert_eq!(
            original
                .query_row(
                    "SELECT json_extract(data,'$.site_name') FROM monitoring_settings",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            before
        );
        let reopened = Storage::open(&path, 64 * 1024 * 1024).unwrap();
        assert_eq!(reopened.settings().unwrap().site_name, expected);
        assert_eq!(migration_backups(directory.path()).len(), 1);
    }
}

#[test]
fn external_traffic_migration_from_five_preserves_existing_state_and_backs_up_pair() {
    let directory = tempfile::tempdir().unwrap();
    let path = schema_four_fixture(directory.path(), "Senlun");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA user_version=5;").unwrap();
    drop(db);

    let storage = Storage::open(&path, 64 * 1024 * 1024).unwrap();
    let db = storage.connection().unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
    assert_eq!(
        db.query_row("SELECT token_hash FROM nodes WHERE id='node-a'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "credential-hash"
    );
    assert_eq!(
        db.query_row(
            "SELECT used_up+used_down FROM metrics.traffic_periods WHERE node_id='node-a'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        150
    );
    assert!(!has_external_traffic_table(&db));
    drop(db);
    drop(storage);

    let backups = migration_backups(directory.path());
    assert_eq!(backups.len(), 1);
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(backups[0].join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["control_schema"], 5);
    assert!(backups[0].join("senlun.metrics.db").is_file());
}

#[test]
fn external_traffic_migration_failure_keeps_schema_five() {
    let directory = tempfile::tempdir().unwrap();
    let path = schema_four_fixture(directory.path(), "Senlun");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE external_traffic_sources (collision INTEGER); PRAGMA user_version=5;",
    )
    .unwrap();
    drop(db);

    assert!(Storage::open(&path, 64 * 1024 * 1024).is_err());
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        5
    );
    assert_eq!(
        db.query_row("SELECT token_hash FROM nodes WHERE id='node-a'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "credential-hash"
    );
    assert_eq!(migration_backups(directory.path()).len(), 1);
}

#[test]
fn brand_migration_failure_leaves_old_schema_and_title() {
    let directory = tempfile::tempdir().unwrap();
    let path = schema_four_fixture(directory.path(), "Pulse");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_brand BEFORE UPDATE ON monitoring_settings
        BEGIN SELECT RAISE(ABORT,'fixture migration failure'); END;",
    )
    .unwrap();
    drop(db);
    assert!(Storage::open(&path, 64 * 1024 * 1024).is_err());
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        4
    );
    assert_eq!(
        db.query_row(
            "SELECT json_extract(data,'$.site_name') FROM monitoring_settings",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "Pulse"
    );
    assert_eq!(migration_backups(directory.path()).len(), 1);
}

#[test]
fn brand_migration_rejects_missing_metrics_without_replacing_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = schema_four_fixture(directory.path(), "Pulse");
    let metrics = directory.path().join("senlun.metrics.db");
    std::fs::rename(&metrics, directory.path().join("saved.metrics.db")).unwrap();
    assert!(Storage::open(&path, 64 * 1024 * 1024).is_err());
    assert!(!metrics.exists());
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        4
    );
}

fn seed_v12_external_traffic_fixture(storage: &Storage, provider_id: &str, local_id: &str) {
    let db = storage.connection().unwrap();
    db.execute_batch(
        "CREATE TABLE external_traffic_sources (
            node_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
            config TEXT NOT NULL,
            credential BLOB NOT NULL,
            snapshot TEXT,
            last_attempt_ms INTEGER NOT NULL DEFAULT 0,
            last_success_ms INTEGER NOT NULL DEFAULT 0,
            generation TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending'
         );
         PRAGMA metrics.user_version=3;
         PRAGMA main.user_version=12;",
    )
    .unwrap();
    db.execute(
        "INSERT INTO external_traffic_sources(
             node_id,config,credential,snapshot,last_attempt_ms,last_success_ms,generation,status
         ) VALUES(?1,'{}',X'',NULL,0,0,'gen','ok')",
        [provider_id],
    )
    .unwrap();
    let provider_options = format!(
        r#"{{"id":"{provider_id}","name":"Node A","currency":"USD","traffic_source":"provider","traffic_limit_bytes":500,"traffic_limit_type":"sum","traffic_reset_day":15}}"#
    );
    let local_options = format!(
        r#"{{"id":"{local_id}","name":"Node B","currency":"USD","traffic_source":"local","traffic_limit_bytes":500,"traffic_limit_type":"sum","traffic_reset_day":1}}"#
    );
    db.execute(
        "INSERT OR REPLACE INTO node_options(node_id,data) VALUES(?1,?2)",
        [provider_id, provider_options.as_str()],
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO node_options(node_id,data) VALUES(?1,?2)",
        [local_id, local_options.as_str()],
    )
    .unwrap();
    let channel = r#"{"id":"ch-1","name":"wh","kind":"webhook","url":"https://example.invalid/wh","enabled":true}"#;
    let rule = r#"{"id":"rule-traffic","name":"quota","node_ids":[],"metric":"traffic","threshold":80.0,"duration_seconds":0,"cooldown_seconds":60,"channel_ids":["ch-1"],"enabled":true}"#;
    db.execute(
        "INSERT INTO alert_channels(id,data) VALUES('ch-1',?1)",
        [channel],
    )
    .unwrap();
    db.execute(
        "INSERT INTO alert_rules(id,data) VALUES('rule-traffic',?1)",
        [rule],
    )
    .unwrap();
    db.execute(
        "INSERT INTO alert_incidents(
             id,node_id,rule_id,status,message,opened_at_ms,updated_at_ms,last_sent_at_ms,firing_notified,recovery_pending
         ) VALUES('inc-provider',?1,'rule-traffic','firing','Node A: quota',1000,2000,1500,1,0)",
        [provider_id],
    )
    .unwrap();
    db.execute(
        "INSERT INTO alert_incidents(
             id,node_id,rule_id,status,message,opened_at_ms,updated_at_ms,last_sent_at_ms,firing_notified,recovery_pending
         ) VALUES('inc-local',?1,'rule-traffic','firing','Node B: quota',1000,2000,1500,1,0)",
        [local_id],
    )
    .unwrap();
    db.execute(
        "INSERT INTO alert_deliveries(id,incident_id,channel_id,payload,attempts,next_attempt_ms,created_at_ms)
         VALUES('del-provider','inc-provider','ch-1','{}',0,2000,1500)",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO alert_deliveries(id,incident_id,channel_id,payload,attempts,next_attempt_ms,created_at_ms)
         VALUES('del-local','inc-local','ch-1','{}',0,2000,1500)",
        [],
    )
    .unwrap();
}

#[test]
fn schema_thirteen_migration_removes_external_traffic_table_and_node_option() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("senlun.db");
    let storage = Storage::open(&path, 64 * 1024 * 1024).unwrap();
    let enrolled = crate::control_tests::enroll_node(&storage);
    let local_node = crate::control_tests::enroll_node(&storage);
    seed_v12_external_traffic_fixture(&storage, &enrolled.node_id, &local_node.node_id);
    drop(storage);

    let migrated = Storage::open(&path, 64 * 1024 * 1024).unwrap();
    {
        let db = migrated.connection().unwrap();
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        assert!(!has_external_traffic_table(&db));
        let raw_options: String = db
            .query_row(
                "SELECT data FROM node_options WHERE node_id=?1",
                [&enrolled.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let options: Value = serde_json::from_str(&raw_options).unwrap();
        assert!(options.get("traffic_source").is_none());
        assert_eq!(options["traffic_limit_bytes"], 500);
        assert_eq!(options["traffic_reset_day"], 15);

        let provider_inc: (String, i64, i64, i64) = db
            .query_row(
                "SELECT status,last_sent_at_ms,firing_notified,recovery_pending
                 FROM alert_incidents WHERE id='inc-provider'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(provider_inc, ("superseded".into(), 0, 0, 0));

        let local_inc: (String, i64, i64, i64) = db
            .query_row(
                "SELECT status,last_sent_at_ms,firing_notified,recovery_pending
                 FROM alert_incidents WHERE id='inc-local'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(local_inc, ("firing".into(), 1500, 1, 0));

        let remaining_deliveries: Vec<String> = db
            .prepare("SELECT id FROM alert_deliveries ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(remaining_deliveries, vec!["del-local"]);
    }
    let state = migrated
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    let provider_node = state["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == enrolled.node_id)
        .unwrap();
    assert_eq!(provider_node["traffic_limit_bytes"], 500);
    assert_eq!(provider_node["selected_traffic"]["source"], "local");
    drop(migrated);

    let backups = migration_backups(directory.path());
    assert_eq!(backups.len(), 1);
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(backups[0].join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["control_schema"], 12);
}
