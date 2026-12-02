//! Metrics storage, pair validation, orphan cleanup, and paired backups.

use super::{
    StorageError, backup_path, containing_directory, online_backup, prepare_database_path,
    set_private_directory_permissions,
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::{
    error::Error,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
pub(super) const METRICS_SCHEMA_VERSION: i64 = 5;

#[cfg(test)]
pub(crate) mod tests;

pub(super) const SCHEMA: &str = "
CREATE TABLE metrics.storage_identity (
    id INTEGER PRIMARY KEY CHECK(id=1), store_id TEXT NOT NULL
);
CREATE TABLE metrics.traffic_periods (
    node_id TEXT PRIMARY KEY, cycle_start_ms INTEGER NOT NULL,
    raw_up INTEGER NOT NULL, raw_down INTEGER NOT NULL,
    used_up INTEGER NOT NULL, used_down INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE metrics.node_state (
    node_id TEXT PRIMARY KEY, last_seen_at_ms INTEGER NOT NULL, last_sample_id TEXT
) WITHOUT ROWID;
CREATE TABLE metrics.snapshot_minutes (
    id INTEGER PRIMARY KEY, node_id TEXT NOT NULL, bucket_ms INTEGER NOT NULL,
    samples INTEGER NOT NULL CHECK(samples>0 AND samples<=64),
    data TEXT NOT NULL CHECK(json_valid(data)), dedup_until_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX metrics.snapshot_minutes_node_time ON snapshot_minutes(node_id, bucket_ms);
CREATE INDEX metrics.snapshot_minutes_time ON snapshot_minutes(bucket_ms);
CREATE INDEX metrics.snapshot_minutes_dedup ON snapshot_minutes(dedup_until_ms) WHERE dedup_until_ms>0;
CREATE TABLE metrics.probe_minutes (
    id INTEGER PRIMARY KEY, node_id TEXT NOT NULL, task_id TEXT NOT NULL, bucket_ms INTEGER NOT NULL,
    samples INTEGER NOT NULL CHECK(samples>0 AND samples<=32),
    data TEXT NOT NULL CHECK(json_valid(data)), dedup_until_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX metrics.probe_minutes_node_task_time ON probe_minutes(node_id, task_id, bucket_ms);
CREATE INDEX metrics.probe_minutes_time ON probe_minutes(bucket_ms);
CREATE INDEX metrics.probe_minutes_dedup ON probe_minutes(dedup_until_ms) WHERE dedup_until_ms>0;
CREATE INDEX metrics.probe_minutes_node_time ON probe_minutes(node_id, bucket_ms);
CREATE TABLE metrics.snapshot_rollups (
    id INTEGER PRIMARY KEY, node_id TEXT NOT NULL,
    resolution_ms INTEGER NOT NULL CHECK(resolution_ms IN (300000,3600000,86400000)),
    bucket_ms INTEGER NOT NULL CHECK(bucket_ms>=0 AND bucket_ms%resolution_ms=0),
    samples INTEGER NOT NULL CHECK(samples>0), data TEXT NOT NULL CHECK(json_valid(data)),
    UNIQUE(node_id, resolution_ms, bucket_ms)
);
CREATE INDEX metrics.snapshot_rollups_node_time ON snapshot_rollups(node_id, bucket_ms);
CREATE INDEX metrics.snapshot_rollups_time ON snapshot_rollups(resolution_ms, bucket_ms);
CREATE TABLE metrics.probe_rollups (
    id INTEGER PRIMARY KEY, node_id TEXT NOT NULL, task_id TEXT NOT NULL,
    resolution_ms INTEGER NOT NULL CHECK(resolution_ms IN (300000,3600000,86400000)),
    bucket_ms INTEGER NOT NULL CHECK(bucket_ms>=0 AND bucket_ms%resolution_ms=0),
    samples INTEGER NOT NULL CHECK(samples>0), data TEXT NOT NULL CHECK(json_valid(data)),
    UNIQUE(node_id, task_id, resolution_ms, bucket_ms)
);
CREATE INDEX metrics.probe_rollups_node_time ON probe_rollups(node_id, resolution_ms, bucket_ms);
CREATE INDEX metrics.probe_rollups_time ON probe_rollups(resolution_ms, bucket_ms);
";

pub(super) fn path(control: &Path) -> Result<PathBuf> {
    let name = control
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("database path must end in a valid UTF-8 file name")?;
    let stem = name.strip_suffix(".db").unwrap_or(name);
    Ok(control.with_file_name(format!("{stem}.metrics.db")))
}

pub(super) fn configure_limit(db: &Connection, schema: &str, max_bytes: u64) -> Result<()> {
    // Only static schema names from this module / Storage::open reach this function.
    let page_size = u64::try_from(db.query_row(
        &format!("PRAGMA {schema}.page_size"),
        [],
        |r| r.get::<_, i64>(0),
    )?)?;
    let pages = u64::try_from(
        db.query_row(&format!("PRAGMA {schema}.page_count"), [], |r| {
            r.get::<_, i64>(0)
        })?,
    )?;
    if page_size == 0 || max_bytes < page_size {
        return Err("SENLUN_MAX_DATABASE_BYTES must contain at least one SQLite page".into());
    }
    if pages.saturating_mul(page_size) > max_bytes {
        return Err(format!(
            "{schema} database already exceeds SENLUN_MAX_DATABASE_BYTES ({max_bytes} bytes)"
        )
        .into());
    }
    let max_pages = i64::try_from(max_bytes / page_size)?;
    db.pragma_update(Some(schema), "max_page_count", max_pages)?;
    Ok(())
}

pub(super) fn attach_fresh(db: &Connection, control: &Path, max_bytes: u64) -> Result<()> {
    let metrics = path(control)?;
    prepare_database_path(&metrics)?;
    db.execute(
        "ATTACH DATABASE ?1 AS metrics",
        [metrics.to_str().ok_or("invalid metrics path")?],
    )?;
    configure_limit(db, "metrics", max_bytes)?;
    let metrics_version: i64 = db.query_row("PRAGMA metrics.user_version", [], |r| r.get(0))?;
    let objects: i64 = db.query_row("SELECT count(*) FROM metrics.sqlite_schema", [], |r| {
        r.get(0)
    })?;
    if metrics_version != 0 || objects != 0 {
        return Err(
            "refusing to initialize into an existing metrics database; restore a consistent pair"
                .into(),
        );
    }
    Ok(())
}

pub(super) fn attach_existing(db: &mut Connection, control: &Path, max_bytes: u64) -> Result<()> {
    let metrics = path(control)?;
    if !metrics.is_file() {
        return Err(
            "metrics database is missing; restore the matching database pair, not an empty file"
                .into(),
        );
    }
    prepare_database_path(&metrics)?;
    db.execute(
        "ATTACH DATABASE ?1 AS metrics",
        [metrics.to_str().ok_or("invalid metrics path")?],
    )?;
    configure_limit(db, "metrics", max_bytes)?;
    validate_pair(db)?;
    configure_runtime(db)?;
    // Cross-file foreign keys are unsupported. A committed control-plane delete
    // is authoritative; recover interrupted cleanup before exposing read APIs.
    while prune_orphans(db)? != 0 {}
    Ok(())
}

pub(super) fn configure_runtime(db: &Connection) -> Result<()> {
    db.execute_batch(
        "PRAGMA main.journal_mode=WAL;
         PRAGMA main.synchronous=FULL;
         PRAGMA main.cache_size=-1024;
         PRAGMA main.wal_autocheckpoint=1000;
         PRAGMA main.journal_size_limit=67108864;
         PRAGMA metrics.journal_mode=WAL;
         PRAGMA metrics.synchronous=FULL;
         PRAGMA metrics.cache_size=-3072;
         PRAGMA metrics.wal_autocheckpoint=1000;
         PRAGMA metrics.journal_size_limit=67108864;",
    )?;
    db.set_prepared_statement_cache_capacity(32);
    Ok(())
}

fn validate_pair(db: &Connection) -> Result<()> {
    let control_version: i64 = db.query_row("PRAGMA main.user_version", [], |r| r.get(0))?;
    if control_version != super::SCHEMA_VERSION {
        return Err(format!(
            "unsupported control schema version {control_version}; expected {}",
            super::SCHEMA_VERSION
        )
        .into());
    }
    let version: i64 = db.query_row("PRAGMA metrics.user_version", [], |r| r.get(0))?;
    if version != METRICS_SCHEMA_VERSION {
        return Err(format!(
            "unsupported metrics schema version {version}; expected {METRICS_SCHEMA_VERSION}"
        )
        .into());
    }
    let matches: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.storage_identity c JOIN metrics.storage_identity m
         ON c.store_id=m.store_id WHERE c.id=1 AND m.id=1)",
        [],
        |r| r.get(0),
    )?;
    if !matches {
        return Err("control and metrics databases do not belong to the same store".into());
    }
    Ok(())
}

pub(super) fn prune_orphans(db: &mut Connection) -> std::result::Result<usize, StorageError> {
    // Reserve both writers before reading either snapshot. A concurrent
    // enrollment followed by ingestion must not be mistaken for an orphan.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut removed = 0;
    for table in [
        "snapshot_minutes",
        "probe_minutes",
        "snapshot_rollups",
        "probe_rollups",
    ] {
        let missing_task = if table.starts_with("probe_") {
            " OR NOT EXISTS(SELECT 1 FROM main.probe_tasks WHERE id=m.task_id)"
        } else {
            ""
        };
        removed += tx.execute(
            &format!(
                "DELETE FROM metrics.{table} WHERE id IN (SELECT id FROM metrics.{table} m
                 WHERE NOT EXISTS(SELECT 1 FROM main.nodes WHERE id=m.node_id){missing_task} LIMIT 10000)"
            ),
            [],
        )?;
    }
    for table in ["traffic_periods", "node_state"] {
        removed += tx.execute(
            &format!(
                "DELETE FROM metrics.{table} WHERE node_id IN (SELECT m.node_id FROM metrics.{table} m
                 WHERE NOT EXISTS(SELECT 1 FROM main.nodes WHERE id=m.node_id) LIMIT 10000)"
            ),
            [],
        )?;
    }
    tx.commit()?;
    Ok(removed)
}

pub(super) fn delete_node(
    db: &mut Connection,
    node: &str,
) -> std::result::Result<(), StorageError> {
    let tx = db.transaction()?;
    for table in [
        "snapshot_minutes",
        "probe_minutes",
        "snapshot_rollups",
        "probe_rollups",
        "traffic_periods",
        "node_state",
    ] {
        tx.execute(
            &format!("DELETE FROM metrics.{table} WHERE node_id=?1"),
            [node],
        )?;
    }
    for table in ["snapshots", "probe_results"] {
        tx.execute(&format!("DELETE FROM hot.{table} WHERE node_id=?1"), [node])?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn backup(db: &mut Connection, control: &Path) -> Result<PathBuf> {
    let target = backup_path(control)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid backup name")?;
    let temporary = target.with_file_name(format!(".{name}.partial"));
    fs::create_dir(&temporary)?;
    set_private_directory_permissions(&temporary)?;
    // Hold writer reservations on BOTH databases. Separate read connections let
    // the Backup API progress without SQLITE_LOCKED on the reserving connection.
    // External authentication writes wait briefly; live reads remain available.
    let reservation = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    validate_pair(&reservation)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let main_source = Connection::open_with_flags(control, flags)?;
    let metrics_source = Connection::open_with_flags(path(control)?, flags)?;
    main_source.busy_timeout(Duration::from_secs(5))?;
    metrics_source.busy_timeout(Duration::from_secs(5))?;
    online_backup(&main_source, &temporary.join("senlun.db"))?;
    online_backup(&metrics_source, &temporary.join("senlun.metrics.db"))?;
    let identity: String = reservation.query_row(
        "SELECT store_id FROM main.storage_identity WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    let control_version: i64 =
        reservation.query_row("PRAGMA main.user_version", [], |r| r.get(0))?;
    let metrics_version: i64 =
        reservation.query_row("PRAGMA metrics.user_version", [], |r| r.get(0))?;
    reservation.rollback()?;
    let manifest = serde_json::json!({
        "format_version": 1, "store_id": identity,
        "control": "senlun.db", "metrics": "senlun.metrics.db",
        "control_schema": control_version, "metrics_schema": metrics_version,
        "created_at_unix_ms": super::unix_time_ms()?
    });
    let manifest_path = temporary.join("manifest.json");
    prepare_database_path(&manifest_path)?;
    let mut file = fs::OpenOptions::new().write(true).open(&manifest_path)?;
    file.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
    file.sync_all()?;
    fs::File::open(&temporary)?.sync_all()?;
    if target.exists() {
        return Err("backup target already exists".into());
    }
    fs::rename(&temporary, &target)?;
    fs::File::open(containing_directory(&target))?.sync_all()?;
    Ok(target)
}
