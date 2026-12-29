//! SQLite PRAGMA enforcement, cross-file orphan reconciliation, and metrics deletion.

use std::{error::Error, time::Duration};

use rusqlite::{Connection, TransactionBehavior};
use serde_json::json;

use super::StorageError;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub(crate) const METRICS_BUSINESS_TABLES: [&str; 10] = [
    "node_live_state",
    "traffic_periods",
    "probe_last_received",
    "recent_sample_ids",
    "hot_snapshots",
    "hot_probe_results",
    "snapshot_minutes",
    "probe_minutes",
    "snapshot_rollups",
    "probe_rollups",
];

pub(crate) const METRICS_PROBE_TABLES: [&str; 4] = [
    "probe_last_received",
    "hot_probe_results",
    "probe_minutes",
    "probe_rollups",
];

#[cfg(test)]
pub(crate) mod tests;

pub(crate) fn configure_limit(db: &Connection, schema: &str, max_bytes: u64) -> Result<()> {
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

pub(crate) fn configure_runtime_connection(
    db: &Connection,
    is_metrics: bool,
    max_database_bytes: u64,
) -> Result<()> {
    db.busy_timeout(Duration::from_secs(10))?;
    let cache_kib = if is_metrics { -8192 } else { -2048 };
    db.execute_batch(&format!(
        "PRAGMA foreign_keys=ON;
         PRAGMA journal_mode=WAL;
         PRAGMA synchronous=FULL;
         PRAGMA wal_autocheckpoint=1000;
         PRAGMA journal_size_limit=67108864;
         PRAGMA cache_size={cache_kib};
         PRAGMA temp_store=MEMORY;
         PRAGMA trusted_schema=OFF;"
    ))?;
    configure_limit(db, "main", max_database_bytes)?;
    db.set_prepared_statement_cache_capacity(64);
    Ok(())
}

pub(crate) fn configure_readonly_connection(db: &Connection) -> rusqlite::Result<()> {
    db.busy_timeout(Duration::from_secs(10))?;
    db.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA query_only = ON;
         PRAGMA cache_size = -2048;
         PRAGMA temp_store = MEMORY;
         PRAGMA trusted_schema = OFF;",
    )?;
    db.set_prepared_statement_cache_capacity(64);
    Ok(())
}

/// Deletes all rows belonging to `node_id` across all 10 metrics business tables in one
/// `BEGIN IMMEDIATE` transaction (called under `ExclusiveLifecycleGuard`).
pub(crate) fn delete_node_metrics(
    metrics_writer: &mut Connection,
    node_id: &str,
) -> std::result::Result<(), StorageError> {
    let tx = metrics_writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for table in METRICS_BUSINESS_TABLES {
        tx.execute(
            &format!("DELETE FROM {table} WHERE node_id = ?1"),
            [node_id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Deletes all rows belonging to `task_id` across all 4 metrics probe tables in one
/// `BEGIN IMMEDIATE` transaction (called under `ExclusiveLifecycleGuard`).
pub(crate) fn delete_probe_metrics(
    metrics_writer: &mut Connection,
    task_id: &str,
) -> std::result::Result<(), StorageError> {
    let tx = metrics_writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for table in METRICS_PROBE_TABLES {
        tx.execute(
            &format!("DELETE FROM {table} WHERE task_id = ?1"),
            [task_id],
        )?;
    }
    tx.execute(
        "DELETE FROM recent_sample_ids WHERE kind = 2 AND task_id = ?1",
        [task_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// Reconciles orphaned metrics rows against the authoritative `main.nodes` and
/// `main.probe_tasks` sets (must be called under `ExclusiveLifecycleGuard` so concurrent
/// enrollments cannot be mistaken for orphans).
pub(crate) fn reconcile_orphans_with_locks(
    main_reader: &Connection,
    metrics_writer: &mut Connection,
) -> std::result::Result<usize, StorageError> {
    let valid_nodes: Vec<String> = {
        let mut stmt = main_reader.prepare("SELECT id FROM nodes")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let valid_tasks: Vec<String> = {
        let mut stmt = main_reader.prepare("SELECT id FROM probe_tasks")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let nodes_json = json!(valid_nodes).to_string();
    let tasks_json = json!(valid_tasks).to_string();

    let tx = metrics_writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut removed = 0usize;

    // 1. Rowid tables: bounded batch delete by id.
    for table in ["hot_snapshots", "snapshot_minutes", "snapshot_rollups"] {
        removed += tx.execute(
            &format!(
                "DELETE FROM {table} WHERE id IN (
                    SELECT id FROM {table}
                    WHERE node_id NOT IN (SELECT value FROM json_each(?1))
                    LIMIT 10000
                 )"
            ),
            [&nodes_json],
        )?;
    }
    for table in ["hot_probe_results", "probe_minutes", "probe_rollups"] {
        removed += tx.execute(
            &format!(
                "DELETE FROM {table} WHERE id IN (
                    SELECT id FROM {table}
                    WHERE node_id NOT IN (SELECT value FROM json_each(?1))
                       OR task_id NOT IN (SELECT value FROM json_each(?2))
                    LIMIT 10000
                 )"
            ),
            rusqlite::params![&nodes_json, &tasks_json],
        )?;
    }

    // 2. WITHOUT ROWID tables keyed by node_id (and task_id / kind / sample_id).
    for table in ["node_live_state", "traffic_periods"] {
        removed += tx.execute(
            &format!(
                "DELETE FROM {table} WHERE node_id IN (
                    SELECT node_id FROM {table}
                    WHERE node_id NOT IN (SELECT value FROM json_each(?1))
                    LIMIT 10000
                 )"
            ),
            [&nodes_json],
        )?;
    }
    removed += tx.execute(
        "DELETE FROM recent_sample_ids WHERE node_id IN (
            SELECT DISTINCT node_id FROM recent_sample_ids
            WHERE node_id NOT IN (SELECT value FROM json_each(?1))
            LIMIT 10000
         )",
        [&nodes_json],
    )?;
    removed += tx.execute(
        "DELETE FROM recent_sample_ids
         WHERE kind = 2 AND task_id != '' AND task_id NOT IN (SELECT value FROM json_each(?1))",
        [&tasks_json],
    )?;
    removed += tx.execute(
        "DELETE FROM probe_last_received
         WHERE node_id NOT IN (SELECT value FROM json_each(?1))
            OR task_id NOT IN (SELECT value FROM json_each(?2))",
        rusqlite::params![&nodes_json, &tasks_json],
    )?;

    tx.commit()?;
    Ok(removed)
}
