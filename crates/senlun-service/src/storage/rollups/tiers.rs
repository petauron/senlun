//! Promote complete UTC buckets in bounded, atomic transactions.
use super::{MINUTE, ProbeMinute, SnapshotMinute, decode, encode};
use crate::storage::{StorageError, to_i64};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};

const FIVE_MINUTES: u64 = 5 * MINUTE;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const GROUPS_PER_BATCH: usize = 16;
// Keep a full parent interval past the finer tier's age limit before promotion.
const PROMOTIONS: [(u64, u64, u64); 3] = [
    (MINUTE, FIVE_MINUTES, 600 * MINUTE),
    (FIVE_MINUTES, HOUR, 3_000 * MINUTE),
    (HOUR, DAY, 600 * HOUR),
];

pub(in crate::storage) fn migrate(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE metrics.snapshot_rollups (
            id INTEGER PRIMARY KEY, node_id TEXT NOT NULL,
            resolution_ms INTEGER NOT NULL CHECK(resolution_ms IN (300000,3600000,86400000)),
            bucket_ms INTEGER NOT NULL CHECK(bucket_ms>=0 AND bucket_ms%resolution_ms=0),
            samples INTEGER NOT NULL CHECK(samples>0), data TEXT NOT NULL CHECK(json_valid(data)),
            UNIQUE(node_id,resolution_ms,bucket_ms)
         );
         CREATE INDEX metrics.snapshot_rollups_node_time ON snapshot_rollups(node_id,bucket_ms);
         CREATE INDEX metrics.snapshot_rollups_time ON snapshot_rollups(resolution_ms,bucket_ms);
         CREATE TABLE metrics.probe_rollups (
            id INTEGER PRIMARY KEY, node_id TEXT NOT NULL, task_id TEXT NOT NULL,
            resolution_ms INTEGER NOT NULL CHECK(resolution_ms IN (300000,3600000,86400000)),
            bucket_ms INTEGER NOT NULL CHECK(bucket_ms>=0 AND bucket_ms%resolution_ms=0),
            samples INTEGER NOT NULL CHECK(samples>0), data TEXT NOT NULL CHECK(json_valid(data)),
            UNIQUE(node_id,task_id,resolution_ms,bucket_ms)
         );
         CREATE INDEX metrics.probe_rollups_node_time ON probe_rollups(node_id,resolution_ms,bucket_ms);
         CREATE INDEX metrics.probe_rollups_time ON probe_rollups(resolution_ms,bucket_ms);
         PRAGMA metrics.user_version=3;",
    )
}

const SNAPSHOT_TABLES: (&str, &str) = ("snapshot_minutes", "snapshot_rollups");
const PROBE_TABLES: (&str, &str) = ("probe_minutes", "probe_rollups");

pub(in crate::storage) fn prune(db: &Connection, cutoff: u64) -> Result<usize, StorageError> {
    let mut removed = 0;
    for (_, table) in [SNAPSHOT_TABLES, PROBE_TABLES] {
        let sql = format!(
            "DELETE FROM metrics.{table} WHERE id IN(
               SELECT id FROM metrics.{table}
               WHERE resolution_ms=?1 AND bucket_ms<=?2 ORDER BY bucket_ms LIMIT 10000)"
        );
        let mut stmt = db.prepare_cached(&sql)?;
        for (_, resolution, _) in PROMOTIONS {
            if let Some(before) = cutoff.checked_sub(resolution) {
                removed += stmt.execute(params![to_i64(resolution)?, to_i64(before)?])?;
            }
        }
    }
    Ok(removed)
}

pub(in crate::storage) fn compact(db: &Connection, now: u64) -> Result<bool, StorageError> {
    for (from, to, age) in PROMOTIONS {
        let end = now.saturating_sub(age) / to * to;
        if end == 0 {
            continue;
        }
        let snapshots_moved = promote::<SnapshotMinute>(db, SNAPSHOT_TABLES, from, to, end)?;
        let probes_moved = promote::<ProbeMinute>(db, PROBE_TABLES, from, to, end)?;
        if snapshots_moved || probes_moved {
            // Drain the lower tier before advancing to its parent.
            return Ok(true);
        }
    }
    Ok(false)
}

trait Summary: DeserializeOwned + Serialize {
    const MAX_SAMPLES: u64;
    fn combine(&mut self, next: &Self);
    fn samples(&self) -> u64;
    fn forget_recent_ids(&mut self);
}

impl Summary for SnapshotMinute {
    // Its accumulator is bounded by the set of host metrics, not by samples.
    const MAX_SAMPLES: u64 = u64::MAX;
    fn combine(&mut self, next: &Self) {
        self.merge(next);
    }
    fn samples(&self) -> u64 {
        self.samples
    }
    fn forget_recent_ids(&mut self) {
        self.recent_ids.clear();
    }
}

impl Summary for ProbeMinute {
    // A UTC day at 32 accepted samples/minute fits with room for legacy
    // contributions. Exact value frequencies never grow into an unbounded list.
    const MAX_SAMPLES: u64 = 64 * DAY / MINUTE;
    fn combine(&mut self, next: &Self) {
        self.merge(next);
    }
    fn samples(&self) -> u64 {
        self.samples
    }
    fn forget_recent_ids(&mut self) {
        self.recent_ids.clear();
    }
}

fn promote<T: Summary>(
    db: &Connection,
    (minutes, archive): (&str, &str),
    from: u64,
    to: u64,
    end: u64,
) -> Result<bool, StorageError> {
    let (source, tier) = if from == MINUTE {
        (minutes, " AND ?1=60000")
    } else {
        (archive, " AND resolution_ms=?1")
    };
    let (task, target_task, task_value) = if minutes == PROBE_TABLES.0 {
        ("task_id", ",task_id", ",?2")
    } else {
        ("NULL", "", "")
    };
    let key = format!("node_id=?2 AND {task} IS ?3");
    let mut oldest = db.prepare_cached(&format!(
        "SELECT node_id,{task},bucket_ms FROM metrics.{source}
         WHERE bucket_ms<?2{tier} ORDER BY bucket_ms LIMIT 1"
    ))?;
    let mut children = db.prepare_cached(&format!(
        "SELECT data,samples FROM metrics.{source}
         WHERE {key}{tier} AND bucket_ms>=?4 AND bucket_ms<?5 ORDER BY bucket_ms,id"
    ))?;
    let mut remove = db.prepare_cached(&format!(
        "DELETE FROM metrics.{source} WHERE {key}{tier} AND bucket_ms>=?4 AND bucket_ms<?5"
    ))?;
    let mut parent = db.prepare_cached(&format!(
        "SELECT data,samples FROM metrics.{archive}
         WHERE node_id=?1 AND {task} IS ?2 AND resolution_ms=?3 AND bucket_ms=?4"
    ))?;
    let mut insert = db.prepare_cached(&format!(
        "INSERT INTO metrics.{archive}(node_id{target_task},resolution_ms,bucket_ms,samples,data)
         VALUES (?1{task_value},?3,?4,?5,?6)
         ON CONFLICT(node_id{target_task},resolution_ms,bucket_ms)
         DO UPDATE SET samples=excluded.samples,data=excluded.data",
    ))?;
    let from = to_i64(from)?;
    let end = to_i64(end)?;
    let mut moved = false;
    for _ in 0..GROUPS_PER_BATCH {
        let Some((node, task_id, bucket)) = oldest
            .query_row(params![from, end], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    super::read_u64(row, 2)?,
                ))
            })
            .optional()?
        else {
            break;
        };
        let start = bucket / to * to;
        let args = params![
            from,
            node,
            task_id,
            to_i64(start)?,
            to_i64(start.saturating_add(to))?
        ];
        let existing = parent
            .query_row(params![node, task_id, to_i64(to)?, to_i64(start)?], |row| {
                Ok((row.get::<_, String>(0)?, super::read_u64(row, 1)?))
            })
            .optional()?
            .map(|(raw, samples)| check_samples(decode::<T>(&raw)?, samples))
            .transpose()?;
        let mut rows = children.query(args)?;
        let merged = combine_children(&mut rows, existing)?;
        drop(rows);
        // Reuse freed pages near the hard size cap. A failure rolls back both
        // statements, so the old resolution stays available until commit.
        remove.execute(args)?;
        insert.execute(params![
            node,
            task_id,
            to_i64(to)?,
            to_i64(start)?,
            to_i64(merged.samples())?,
            encode(&merged)?
        ])?;
        moved = true;
    }
    Ok(moved)
}

fn combine_children<T: Summary>(
    rows: &mut rusqlite::Rows<'_>,
    mut summary: Option<T>,
) -> Result<T, StorageError> {
    while let Some(row) = rows.next()? {
        let mut child = check_samples(
            super::queries::decode_minute::<T>(row)?,
            super::read_u64(row, 1)?,
        )?;
        child.forget_recent_ids();
        if let Some(parent) = &mut summary {
            if parent
                .samples()
                .checked_add(child.samples())
                .is_none_or(|samples| samples > T::MAX_SAMPLES)
            {
                return Err(StorageError::InvalidInput("rollup sample limit exceeded"));
            }
            parent.combine(&child);
        } else {
            summary = Some(child);
        }
    }
    summary.ok_or(StorageError::InvalidInput("missing rollup children"))
}

fn check_samples<T: Summary>(summary: T, samples: u64) -> Result<T, StorageError> {
    if samples == 0 || samples > T::MAX_SAMPLES || samples != summary.samples() {
        return Err(StorageError::InvalidInput("invalid rollup sample count"));
    }
    Ok(summary)
}
