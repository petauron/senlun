//! Structured operation history (`audit_events`), keyset pagination, and
//! active-page dual-watermark pruning with zero-progress exit.

use rusqlite::{Connection, Transaction, named_params};
use serde_json::{Value, json};

use super::{AuditEvent, StorageError, to_i64};
use crate::control::unsigned;

pub(crate) const DEFAULT_AUDIT_MAX_ROWS: u64 = 1_000_000;
pub(crate) const MIN_AUDIT_MAX_ROWS: u64 = 1_000;
pub(crate) const MAX_AUDIT_MAX_ROWS: u64 = 10_000_000;
pub(crate) const MAX_AUDIT_RETENTION_DAYS: u64 = 3_650;
pub(crate) const AUDIT_PRUNE_BATCH_ROWS: i64 = 250;
pub(crate) const AUDIT_AGE_PRUNE_BATCH_ROWS: i64 = 100;
pub(crate) const MAX_AUDIT_PRUNE_BATCHES_PER_TICK: usize = 40;
pub(crate) const MAX_NOTIFICATION_FAILURE_AUDIT_ROWS: i64 = 10_000;

pub(crate) fn parse_audit_max_rows() -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    match std::env::var("SENLUN_AUDIT_MAX_ROWS") {
        Ok(raw) => {
            let parsed = raw.parse::<u64>().map_err(
                |_| "SENLUN_AUDIT_MAX_ROWS must be an integer between 1000 and 10000000",
            )?;
            if !(MIN_AUDIT_MAX_ROWS..=MAX_AUDIT_MAX_ROWS).contains(&parsed) {
                return Err("SENLUN_AUDIT_MAX_ROWS must be between 1000 and 10000000".into());
            }
            Ok(parsed)
        }
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_AUDIT_MAX_ROWS),
        Err(err) => Err(Box::new(err)),
    }
}

pub(crate) fn parse_audit_retention_days()
-> Result<Option<u64>, Box<dyn std::error::Error + Send + Sync>> {
    match std::env::var("SENLUN_AUDIT_RETENTION_DAYS") {
        Ok(raw) => {
            let parsed = raw
                .parse::<u64>()
                .map_err(|_| "SENLUN_AUDIT_RETENTION_DAYS must be an integer between 0 and 3650")?;
            if parsed > MAX_AUDIT_RETENTION_DAYS {
                return Err("SENLUN_AUDIT_RETENTION_DAYS must be between 0 and 3650".into());
            }
            Ok((parsed > 0).then_some(parsed))
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(err) => Err(Box::new(err)),
    }
}

/// A single page item from keyset-paginated `audit_events` queries.
#[derive(Debug, Clone)]
pub struct AuditPageRow {
    pub id: i64,
    pub happened_at_unix_ms: u64,
    pub action: String,
    pub actor: String,
    pub subject_type: String,
    pub subject_id: String,
    pub detail_json: String,
}

/// Result of a bounded `audit_events` pruning cycle.
#[derive(Debug, Clone, Copy, Default)]
pub struct AuditTrimOutcome {
    pub deleted_rows: usize,
    pub zero_progress: bool,
    pub continue_trimming: bool,
}

pub(crate) fn insert_audit_structured(
    tx: &Transaction<'_>,
    now_ms: u64,
    action: &str,
    actor: &str,
    subject_type: &str,
    subject_id: &str,
    detail: &Value,
) -> Result<(), StorageError> {
    let detail_json = detail.to_string();
    if detail_json.len() > 4096 {
        return Err(StorageError::InvalidInput(
            "audit detail_json exceeds 4096 bytes",
        ));
    }
    tx.prepare_cached(
        "INSERT INTO audit_events(happened_at_ms, action, actor, subject_type, subject_id, detail_json)
         VALUES(:ts, :action, :actor, :stype, :sid, :detail)",
    )?
    .execute(named_params! {
        ":ts": to_i64(now_ms)?,
        ":action": action,
        ":actor": actor,
        ":stype": subject_type,
        ":sid": subject_id,
        ":detail": detail_json,
    })?;
    Ok(())
}

/// Compatibility helper that populates structured columns cleanly while preserving
/// deterministic mapping to `AuditEvent { happened_at_unix_ms, action, subject }`.
pub(crate) fn insert_audit_compat(
    tx: &Transaction<'_>,
    now_ms: u64,
    action: &str,
    actor: &str,
    subject: &str,
) -> Result<(), StorageError> {
    let (subject_type, subject_id, detail) = classify_subject(action, subject);
    insert_audit_structured(
        tx,
        now_ms,
        action,
        actor,
        subject_type,
        &subject_id,
        &detail,
    )
}

fn classify_subject(action: &str, subject: &str) -> (&'static str, String, Value) {
    if subject.starts_with('{') && serde_json::from_str::<Value>(subject).is_ok() {
        let parsed: Value = serde_json::from_str(subject).unwrap_or_else(|_| json!({}));
        let sid = parsed["node_id"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(128)
            .collect();
        return ("node", sid, parsed);
    }
    if subject.len() <= 128 {
        let stype = if action.starts_with("node.") {
            "node"
        } else if action.starts_with("enrollment.") {
            "enrollment"
        } else if action.starts_with("auth.") {
            "auth"
        } else if action.starts_with("notification.") {
            "notification"
        } else if action.starts_with("settings.") {
            "settings"
        } else {
            "config"
        };
        (stype, subject.to_owned(), json!({}))
    } else {
        let sid: String = subject.chars().take(128).collect();
        ("text", sid, json!({ "subject": subject }))
    }
}

pub(crate) fn map_audit_subject(subject_id: &str, detail_json: &str) -> String {
    if detail_json != "{}"
        && let Ok(val) = serde_json::from_str::<Value>(detail_json)
    {
        if let Some(raw) = val["subject"].as_str() {
            return raw.to_owned();
        }
        if val.get("node_id").is_some() {
            return detail_json.to_owned();
        }
    }
    subject_id.to_owned()
}

pub(crate) fn query_recent(db: &Connection, limit: u32) -> Result<Vec<AuditEvent>, StorageError> {
    let mut stmt = db.prepare_cached(
        "SELECT happened_at_ms, action, subject_id, detail_json
         FROM audit_events
         WHERE id < :cursor
         ORDER BY id DESC
         LIMIT :limit",
    )?;
    let rows = stmt.query_map(
        named_params! {
            ":cursor": i64::MAX,
            ":limit": i64::from(limit),
        },
        |row| {
            let sid: String = row.get(2)?;
            let detail: String = row.get(3)?;
            Ok(AuditEvent {
                happened_at_unix_ms: unsigned(row.get(0)?),
                action: row.get(1)?,
                subject: map_audit_subject(&sid, &detail),
            })
        },
    )?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

pub(crate) fn query_by_id_cursor(
    db: &Connection,
    cursor_id: i64,
    limit: u32,
) -> Result<Vec<AuditPageRow>, StorageError> {
    let mut stmt = db.prepare_cached(
        "SELECT id, happened_at_ms, action, actor, subject_type, subject_id, detail_json
         FROM audit_events
         WHERE id < :cursor
         ORDER BY id DESC
         LIMIT :limit",
    )?;
    collect_page_rows(stmt.query_map(
        named_params! { ":cursor": cursor_id, ":limit": i64::from(limit) },
        map_page_row,
    )?)
}

pub(crate) fn query_by_time_cursor(
    db: &Connection,
    cursor_ts: i64,
    cursor_id: i64,
    limit: u32,
) -> Result<Vec<AuditPageRow>, StorageError> {
    let mut stmt = db.prepare_cached(
        "SELECT id, happened_at_ms, action, actor, subject_type, subject_id, detail_json
         FROM audit_events
         WHERE (happened_at_ms, id) < (:ts, :id)
         ORDER BY happened_at_ms DESC, id DESC
         LIMIT :limit",
    )?;
    collect_page_rows(stmt.query_map(
        named_params! { ":ts": cursor_ts, ":id": cursor_id, ":limit": i64::from(limit) },
        map_page_row,
    )?)
}

pub(crate) fn query_by_action_cursor(
    db: &Connection,
    action: &str,
    cursor_id: i64,
    limit: u32,
) -> Result<Vec<AuditPageRow>, StorageError> {
    let mut stmt = db.prepare_cached(
        "SELECT id, happened_at_ms, action, actor, subject_type, subject_id, detail_json
         FROM audit_events
         WHERE action = :action AND id < :cursor
         ORDER BY id DESC
         LIMIT :limit",
    )?;
    collect_page_rows(stmt.query_map(
        named_params! { ":action": action, ":cursor": cursor_id, ":limit": i64::from(limit) },
        map_page_row,
    )?)
}

pub(crate) fn query_by_subject_cursor(
    db: &Connection,
    subject_id: &str,
    cursor_id: i64,
    limit: u32,
) -> Result<Vec<AuditPageRow>, StorageError> {
    if subject_id.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached(
        "SELECT id, happened_at_ms, action, actor, subject_type, subject_id, detail_json
         FROM audit_events
         WHERE subject_id = :subject_id AND subject_id != '' AND id < :cursor
         ORDER BY id DESC
         LIMIT :limit",
    )?;
    collect_page_rows(stmt.query_map(
        named_params! {
            ":subject_id": subject_id,
            ":cursor": cursor_id,
            ":limit": i64::from(limit),
        },
        map_page_row,
    )?)
}

fn map_page_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditPageRow> {
    Ok(AuditPageRow {
        id: row.get(0)?,
        happened_at_unix_ms: unsigned(row.get(1)?),
        action: row.get(2)?,
        actor: row.get(3)?,
        subject_type: row.get(4)?,
        subject_id: row.get(5)?,
        detail_json: row.get(6)?,
    })
}

fn collect_page_rows<I>(rows: I) -> Result<Vec<AuditPageRow>, StorageError>
where
    I: Iterator<Item = rusqlite::Result<AuditPageRow>>,
{
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Production SQL for O(1) audit ID span upper bound: two single-aggregate scalar subqueries
/// so SQLite's `nFunc == 1` MIN/MAX optimization performs two B-tree edge seeks (0 full scan).
pub(crate) const AUDIT_ID_SPAN_SQL: &str = "SELECT COALESCE(
    (SELECT MAX(id) FROM audit_events) - (SELECT MIN(id) FROM audit_events) + 1,
    0
)";

/// Fast-path O(1) upper-bound check using two single-aggregate primary-key edge seeks.
pub(crate) fn audit_id_span(conn: &Connection) -> Result<i64, StorageError> {
    conn.query_row(AUDIT_ID_SPAN_SQL, [], |r| r.get(0))
        .map_err(Into::into)
}

/// Steps at most `step` rows down the covering index `audit_events_time_id(happened_at_ms DESC, id DESC)`
/// in a bounded short read so `LOCK_SH` is never held for a full 1M-row scan.
/// Returns `(rows_counted_in_slice, next_cursor)`.
pub(crate) fn count_audit_slice(
    conn: &Connection,
    cursor: Option<(i64, i64)>,
    step: i64,
) -> Result<(i64, Option<(i64, i64)>), StorageError> {
    use rusqlite::OptionalExtension as _;

    let offset = step.saturating_sub(1);
    let next: Option<(i64, i64)> = match cursor {
        None => conn
            .prepare_cached(
                "SELECT happened_at_ms, id FROM audit_events
                 ORDER BY happened_at_ms DESC, id DESC
                 LIMIT 1 OFFSET ?1",
            )?
            .query_row([offset], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?,
        Some((ts, id)) => conn
            .prepare_cached(
                "SELECT happened_at_ms, id FROM audit_events
                 WHERE (happened_at_ms, id) < (?1, ?2)
                 ORDER BY happened_at_ms DESC, id DESC
                 LIMIT 1 OFFSET ?3",
            )?
            .query_row(rusqlite::params![ts, id, offset], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?,
    };
    if let Some(next_cursor) = next {
        return Ok((step, Some(next_cursor)));
    }
    let remainder: i64 = match cursor {
        None => conn.query_row("SELECT COUNT(*) FROM audit_events", [], |r| r.get(0))?,
        Some((ts, id)) => conn
            .prepare_cached(
                "SELECT COUNT(*) FROM audit_events
                 WHERE (happened_at_ms, id) < (?1, ?2)",
            )?
            .query_row(rusqlite::params![ts, id], |r| r.get(0))?,
    };
    Ok((remainder, None))
}

/// Deletes at most `AUDIT_AGE_PRUNE_BATCH_ROWS` oldest rows older than `cutoff_ms` in a
/// single short `BEGIN IMMEDIATE` transaction using the reverse covering index
/// `audit_events_time_id(happened_at_ms DESC, id DESC)` (0 table scan, 0 TEMP B-TREE).
pub(crate) fn trim_age_one_batch(
    conn: &mut Connection,
    cutoff_ms: u64,
) -> Result<usize, StorageError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let deleted = tx.execute(
        "DELETE FROM audit_events
         WHERE id IN (
            SELECT id FROM audit_events
            WHERE happened_at_ms < :cutoff
            ORDER BY happened_at_ms ASC, id ASC LIMIT :batch
         )",
        named_params! { ":cutoff": to_i64(cutoff_ms)?, ":batch": AUDIT_AGE_PRUNE_BATCH_ROWS },
    )?;
    tx.commit()?;
    Ok(deleted)
}

/// Deletes at most `batch` oldest rows by primary key in a single short `BEGIN IMMEDIATE` transaction.
pub(crate) fn trim_oldest_one_batch(
    conn: &mut Connection,
    batch: i64,
) -> Result<usize, StorageError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let deleted = tx.execute(
        "DELETE FROM audit_events
         WHERE id IN (SELECT id FROM audit_events ORDER BY id ASC LIMIT :batch)",
        named_params! { ":batch": batch },
    )?;
    tx.commit()?;
    Ok(deleted)
}

pub(crate) fn active_page_stats(conn: &Connection) -> Result<(u64, u64), StorageError> {
    let page_count = unsigned(conn.query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))?);
    let freelist_count =
        unsigned(conn.query_row("PRAGMA freelist_count", [], |r| r.get::<_, i64>(0))?);
    let max_pages = unsigned(conn.query_row("PRAGMA max_page_count", [], |r| r.get::<_, i64>(0))?);
    Ok((page_count.saturating_sub(freelist_count), max_pages))
}
