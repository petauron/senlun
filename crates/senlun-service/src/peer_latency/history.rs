use rusqlite::{Connection, params};
use senlun_protocol::{PeerProbeKind, PeerProbeObservation};
use serde::Serialize;

use crate::{
    control::{integer, unsigned},
    storage::StorageError,
};

const HOUR: u64 = 3_600_000;
const FINE: u64 = 300_000;
const QUARTER: u64 = 900_000;
const FINE_RETENTION: u64 = 12 * HOUR;
const QUARTER_RETENTION: u64 = 26 * HOUR;
pub(super) const MAX_HOURS: u32 = 7 * 24;
const MAINTENANCE_BATCH: u32 = 10_000;

pub(super) fn has_room(db: &Connection) -> Result<bool, StorageError> {
    let allocated: i64 = db.query_row("PRAGMA metrics.page_count", [], |row| row.get(0))?;
    let reusable: i64 = db.query_row("PRAGMA metrics.freelist_count", [], |row| row.get(0))?;
    let limit: i64 = db.query_row("PRAGMA metrics.max_page_count", [], |row| row.get(0))?;
    // Leave space for the shared metrics and traffic tables even at the smallest
    // supported database limit. Free pages in the file can be used again.
    Ok(allocated - reusable < limit - (limit / 10).max(1))
}

pub(crate) fn migrate(db: &Connection) -> Result<(), StorageError> {
    db.execute_batch(
        "CREATE TABLE metrics.peer_probe_buckets (
             source_id TEXT NOT NULL,
             target_id TEXT NOT NULL,
             kind TEXT NOT NULL,
             family INTEGER NOT NULL,
             resolution_ms INTEGER NOT NULL,
             bucket_ms INTEGER NOT NULL,
             last_sample_ms INTEGER NOT NULL,
             successes INTEGER NOT NULL,
             timeouts INTEGER NOT NULL,
             failures INTEGER NOT NULL,
             unavailable INTEGER NOT NULL,
             latency_sum REAL NOT NULL,
             PRIMARY KEY(source_id,target_id,resolution_ms,bucket_ms,kind,family)
         ) WITHOUT ROWID;
         CREATE INDEX metrics.peer_probe_buckets_age ON peer_probe_buckets(resolution_ms,bucket_ms);
         PRAGMA metrics.user_version=4;",
    )?;
    Ok(())
}

pub(super) fn record(
    db: &Connection,
    source: &str,
    target: &str,
    kind: PeerProbeKind,
    sample: PeerProbeObservation,
    issued_at: u64,
) -> Result<(), StorageError> {
    let family = if sample.address.is_ipv4() { 4 } else { 6 };
    let status = super::status_name(sample.status);
    db.prepare_cached(
        "INSERT INTO metrics.peer_probe_buckets VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
         ON CONFLICT DO UPDATE SET last_sample_ms=excluded.last_sample_ms,
             successes=successes+excluded.successes,timeouts=timeouts+excluded.timeouts,
             failures=failures+excluded.failures,unavailable=unavailable+excluded.unavailable,
             latency_sum=latency_sum+excluded.latency_sum
         WHERE excluded.last_sample_ms>peer_probe_buckets.last_sample_ms",
    )?
    .execute(params![
        source,
        target,
        super::kind_name(kind),
        family,
        integer(FINE),
        integer(issued_at / FINE * FINE),
        integer(issued_at),
        status == "ready",
        status == "timeout",
        status == "failed",
        status == "unavailable",
        sample.latency_ms.unwrap_or(0.0),
    ])?;
    Ok(())
}

pub(crate) fn prune(
    db: &Connection,
    now: u64,
    retention_cutoff: u64,
) -> Result<usize, StorageError> {
    let cutoff = retention_cutoff.max(now.saturating_sub(u64::from(MAX_HOURS) * HOUR));
    let deleted = db.execute(
        "DELETE FROM metrics.peer_probe_buckets
         WHERE (source_id,target_id,resolution_ms,bucket_ms,kind,family) IN (
             SELECT source_id,target_id,resolution_ms,bucket_ms,kind,family
             FROM metrics.peer_probe_buckets
             WHERE (resolution_ms=?1 AND bucket_ms<=?4-?1)
                OR (resolution_ms=?2 AND bucket_ms<=?4-?2)
                OR (resolution_ms=?3 AND bucket_ms<=?4-?3)
             LIMIT ?5
         )",
        params![
            integer(FINE),
            integer(QUARTER),
            integer(HOUR),
            integer(cutoff),
            MAINTENANCE_BATCH
        ],
    )?;
    if has_room(db)? {
        return Ok(deleted);
    }

    // Retire the oldest peer buckets before ordinary metrics run out of space.
    // Prefer the older tiers, and leave further cleanup to the next batch.
    let mut remaining = MAINTENANCE_BATCH as usize;
    for resolution in [HOUR, QUARTER, FINE] {
        let limit = u32::try_from(remaining).expect("remaining rows cannot exceed the batch");
        remaining -= db.execute(
            "DELETE FROM metrics.peer_probe_buckets
             WHERE (source_id,target_id,resolution_ms,bucket_ms,kind,family) IN (
                 SELECT source_id,target_id,resolution_ms,bucket_ms,kind,family
                 FROM metrics.peer_probe_buckets
                 WHERE resolution_ms=?1 ORDER BY bucket_ms LIMIT ?2
             )",
            params![integer(resolution), limit],
        )?;
        if remaining == 0 {
            break;
        }
    }
    Ok(deleted + MAINTENANCE_BATCH as usize - remaining)
}

pub(crate) fn compact(db: &Connection, now: u64) -> Result<bool, StorageError> {
    if !has_room(db)? {
        return Ok(false);
    }
    let quarter_cutoff = now.saturating_sub(FINE_RETENTION) / QUARTER * QUARTER;
    let hour_cutoff = now.saturating_sub(QUARTER_RETENTION) / HOUR * HOUR;
    let fine_moved = promote(db, FINE, QUARTER, quarter_cutoff)?;
    let quarter_moved = promote(db, QUARTER, HOUR, hour_cutoff)?;
    Ok(fine_moved || quarter_moved)
}

// Move each bounded batch inside the same maintenance transaction. Select
// only complete parent buckets so no partially open data advances.
fn promote(db: &Connection, from: u64, to: u64, cutoff: u64) -> Result<bool, StorageError> {
    db.execute(
        "INSERT INTO metrics.peer_probe_buckets
         SELECT source_id,target_id,kind,family,?2,bucket_ms/?2*?2,max(last_sample_ms),
             sum(successes),sum(timeouts),sum(failures),sum(unavailable),sum(latency_sum)
         FROM (
             SELECT * FROM metrics.peer_probe_buckets WHERE resolution_ms=?1 AND bucket_ms<?3
             ORDER BY bucket_ms,source_id,target_id,kind,family LIMIT ?4
         )
         WHERE true GROUP BY source_id,target_id,kind,family,bucket_ms/?2
         ON CONFLICT DO UPDATE SET last_sample_ms=max(last_sample_ms,excluded.last_sample_ms),
             successes=successes+excluded.successes,timeouts=timeouts+excluded.timeouts,
             failures=failures+excluded.failures,unavailable=unavailable+excluded.unavailable,
             latency_sum=latency_sum+excluded.latency_sum",
        params![
            integer(from),
            integer(to),
            integer(cutoff),
            MAINTENANCE_BATCH
        ],
    )?;
    let removed = db.execute(
        "DELETE FROM metrics.peer_probe_buckets
         WHERE (source_id,target_id,resolution_ms,bucket_ms,kind,family) IN (
             SELECT source_id,target_id,resolution_ms,bucket_ms,kind,family
             FROM metrics.peer_probe_buckets WHERE resolution_ms=?1 AND bucket_ms<?2
             ORDER BY bucket_ms,source_id,target_id,kind,family LIMIT ?3
         )",
        params![integer(from), integer(cutoff), MAINTENANCE_BATCH],
    )?;
    Ok(removed != 0)
}

#[derive(Serialize)]
pub(super) struct PeerHistory {
    start_unix_ms: u64,
    end_unix_ms: u64,
    bucket_ms: u64,
    points: Vec<PeerHistoryPoint>,
}

#[derive(Serialize)]
struct PeerHistoryPoint {
    bucket_unix_ms: u64,
    family: u8,
    kind: String,
    latency_ms: Option<f64>,
    successes: u32,
    timeouts: u32,
    failures: u32,
    unavailable: u32,
}

pub(super) fn read(
    db: &Connection,
    source: &str,
    target: &str,
    hours: u32,
    now: u64,
    retention_cutoff: u64,
) -> Result<PeerHistory, StorageError> {
    let start = now.saturating_sub(u64::from(hours) * HOUR);
    let width = match hours {
        1 | 6 | 12 => FINE,
        24 => QUARTER,
        _ => HOUR,
    };
    let mut statement = db.prepare_cached(
        "SELECT bucket_ms/?3*?3 AS display_bucket,family,kind,sum(successes),sum(timeouts),
             sum(failures),sum(unavailable),sum(latency_sum)
         FROM metrics.peer_probe_buckets
         WHERE source_id=?1 AND target_id=?2
           AND ((resolution_ms=?6 AND bucket_ms>=?4/?6*?6)
             OR (resolution_ms=?7 AND bucket_ms>=?4/?7*?7)
             OR (resolution_ms=?8 AND bucket_ms>=?4/?8*?8))
           AND bucket_ms<=?5
         GROUP BY display_bucket,family,kind ORDER BY display_bucket,family,kind",
    )?;
    let rows = statement.query_map(
        params![
            source,
            target,
            integer(width),
            integer(start.max(retention_cutoff)),
            integer(now),
            integer(FINE),
            integer(QUARTER),
            integer(HOUR),
        ],
        |row| {
            let successes = row.get::<_, u32>(3)?;
            let latency_total = row.get::<_, f64>(7)?;
            Ok(PeerHistoryPoint {
                bucket_unix_ms: unsigned(row.get(0)?),
                family: row.get(1)?,
                kind: row.get(2)?,
                latency_ms: (successes > 0).then(|| latency_total / f64::from(successes)),
                successes,
                timeouts: row.get(4)?,
                failures: row.get(5)?,
                unavailable: row.get(6)?,
            })
        },
    )?;
    Ok(PeerHistory {
        start_unix_ms: start,
        end_unix_ms: now,
        bucket_ms: width,
        points: rows.collect::<Result<_, _>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use senlun_protocol::PeerProbeStatus;

    #[test]
    fn space_pressure_prunes_unexpired_peer_buckets() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("ATTACH DATABASE ':memory:' AS metrics")
            .unwrap();
        migrate(&db).unwrap();
        let now = 100 * HOUR;
        record(
            &db,
            "a",
            "b",
            PeerProbeKind::Tcp,
            PeerProbeObservation {
                address: "192.0.2.1".parse().unwrap(),
                status: PeerProbeStatus::Ready,
                latency_ms: Some(10.0),
            },
            now,
        )
        .unwrap();
        let pages: i64 = db
            .query_row("PRAGMA metrics.page_count", [], |row| row.get(0))
            .unwrap();
        db.pragma_update(Some("metrics"), "max_page_count", pages)
            .unwrap();

        assert!(!has_room(&db).unwrap());
        assert_eq!(prune(&db, now, 0).unwrap(), 1);
        assert!(read(&db, "a", "b", 1, now, 0).unwrap().points.is_empty());
    }

    #[test]
    fn compaction_is_idempotent_and_averages_successes_by_count() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("ATTACH DATABASE ':memory:' AS metrics")
            .unwrap();
        migrate(&db).unwrap();
        let base = 100 * HOUR;
        let sample = |status, latency_ms| PeerProbeObservation {
            address: "192.0.2.1".parse().unwrap(),
            status,
            latency_ms,
        };
        for (elapsed, point) in [
            (0, sample(PeerProbeStatus::Ready, Some(10.0))),
            (FINE, sample(PeerProbeStatus::Ready, Some(20.0))),
            (FINE + 60_000, sample(PeerProbeStatus::Ready, Some(30.0))),
            (FINE + 60_000, sample(PeerProbeStatus::Ready, Some(99.0))),
            (FINE + 120_000, sample(PeerProbeStatus::Timeout, None)),
            (FINE + 180_000, sample(PeerProbeStatus::Unavailable, None)),
        ] {
            record(&db, "a", "b", PeerProbeKind::Icmp, point, base + elapsed).unwrap();
        }
        let now = base + 14 * HOUR;
        for _ in 0..2 {
            compact(&db, now).unwrap();
        }
        let quarter_history = read(&db, "a", "b", 24, now, 0).unwrap();
        assert_eq!(quarter_history.bucket_ms, QUARTER);
        let points = quarter_history.points;
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].bucket_unix_ms, base);
        assert_eq!(points[0].successes, 3);
        assert_eq!(points[0].timeouts, 1);
        assert_eq!(points[0].unavailable, 1);
        assert_eq!(points[0].latency_ms, Some(20.0));
        assert!(read(&db, "b", "a", 24, now, 0).unwrap().points.is_empty());
        let later = base + 27 * HOUR;
        assert!(compact(&db, later).unwrap());
        assert!(!compact(&db, later).unwrap());
        let history = read(&db, "a", "b", 72, later, 0).unwrap();
        assert_eq!(history.bucket_ms, HOUR);
        assert_eq!(history.points[0].successes, 3);
        assert_eq!(history.points[0].latency_ms, Some(20.0));
        let limited = read(&db, "a", "b", 72, later, later - 24 * HOUR).unwrap();
        assert_eq!(limited.start_unix_ms, history.start_unix_ms);
        assert!(limited.points.is_empty());
        prune(&db, base + 8 * 24 * HOUR, 0).unwrap();
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM metrics.peer_probe_buckets",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }
}
