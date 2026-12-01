//! Merge exact hot rows with persisted minutes without counting both copies.
use super::{
    MINUTE, ReadProbeMinute, ReadSnapshotMinute, SNAPSHOT_COLUMNS, SnapshotMinute, decode, read_u64,
};
use crate::{
    control::{ProbeDefinition, visible},
    storage::{
        HistoryCoverage, HistorySeries, HistoryView, StorageError, history_row_for_view, to_i64,
    },
};
use rusqlite::{Connection, params};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet, btree_map::Entry};

// A persisted minute is replaced by exact hot rows only while ALL its
// persisted samples remain in memory. After eviction or restart, use its
// summary plus any as-yet-unpersisted hot rows. Partial shutdown buckets and
// late arrivals therefore cannot create gaps or double counting.
const SNAPSHOT_COVERED: &str = "CASE WHEN EXISTS(
 SELECT 1 FROM hot.snapshots h INDEXED BY snapshots_node_received
 WHERE h.node_id=m.node_id AND h.persisted=1 AND h.received_at_ms>=m.bucket_ms AND h.received_at_ms<m.bucket_ms+60000)
 THEN (SELECT sum(x.samples) FROM metrics.snapshot_minutes x
       WHERE x.node_id=m.node_id AND x.bucket_ms=m.bucket_ms)
 =(SELECT count(*) FROM hot.snapshots h INDEXED BY snapshots_node_received
 WHERE h.node_id=m.node_id AND h.persisted=1
 AND h.received_at_ms>=m.bucket_ms AND h.received_at_ms<m.bucket_ms+60000) ELSE 0 END";
const PROBE_COVERED: &str = "CASE WHEN EXISTS(
 SELECT 1 FROM hot.probe_results h INDEXED BY probe_node_task_time
 WHERE h.node_id=m.node_id AND h.task_id=m.task_id AND h.persisted=1
 AND h.received_at_ms>=m.bucket_ms AND h.received_at_ms<m.bucket_ms+60000)
 THEN (SELECT sum(x.samples) FROM metrics.probe_minutes x WHERE x.node_id=m.node_id
 AND x.task_id=m.task_id AND x.bucket_ms=m.bucket_ms)
 =(SELECT count(*) FROM hot.probe_results h INDEXED BY probe_node_task_time
 WHERE h.node_id=m.node_id AND h.task_id=m.task_id AND h.persisted=1
 AND h.received_at_ms>=m.bucket_ms AND h.received_at_ms<m.bucket_ms+60000) ELSE 0 END";

const ARCHIVE_TIERS: &str = "tiers(ms) AS (VALUES (300000),(3600000),(86400000))";

// The leading tier is fixed on each seek. Like minute history, a partially
// requested persisted bucket is included whole and carries its resolution.
fn archive_range(start: usize, end: usize) -> String {
    format!("m.resolution_ms=t.ms AND m.bucket_ms BETWEEN (?{start}/t.ms)*t.ms AND ?{end}")
}

fn probe_hot_bucket(db: &Connection) -> rusqlite::Result<Option<i64>> {
    db.prepare_cached(
        "SELECT (min(received_at_ms)/60000)*60000 FROM hot.probe_results WHERE persisted=1",
    )?
    .query_row([], |r| r.get(0))
}

fn snapshot_selects(hot_columns: &str, cold_columns: &str) -> (String, String) {
    let hot = format!(
        "SELECT {hot_columns} FROM hot.snapshots s
      WHERE node_id=?1 AND received_at_ms BETWEEN ?2 AND ?3 AND
      (persisted=0 OR NOT EXISTS(SELECT 1 FROM metrics.snapshot_minutes m
        WHERE m.node_id=s.node_id AND m.bucket_ms=(s.received_at_ms/60000)*60000
        AND NOT ({SNAPSHOT_COVERED})))"
    );
    let cold = format!(
        "SELECT {cold_columns} FROM metrics.snapshot_minutes m
         WHERE node_id=?1 AND bucket_ms BETWEEN ?2 AND ?3
         AND CASE WHEN ?4 IS NULL OR m.bucket_ms<?4 THEN 1 ELSE NOT ({SNAPSHOT_COVERED}) END"
    );
    (hot, cold)
}

pub(super) fn snapshot_count_sql() -> (String, String) {
    snapshot_selects("count(*)", "coalesce(sum(m.samples),0), count(*)")
}

pub(super) fn snapshot_sql() -> (String, String) {
    let (mut hot, mut cold) = snapshot_selects(SNAPSHOT_COLUMNS, "data");
    hot.push_str(" ORDER BY received_at_ms,id");
    cold.push_str(" ORDER BY bucket_ms");
    (hot, cold)
}

pub(super) fn decode_minute<T: DeserializeOwned>(
    row: &rusqlite::Row<'_>,
) -> Result<T, StorageError> {
    let data = row
        .get_ref(0)?
        .as_str()
        .map_err(|_| StorageError::InvalidInput("invalid persisted minute text"))?;
    decode(data)
}

fn snapshots(
    db: &Connection,
    hot_args: &[&dyn rusqlite::ToSql],
    cold_args: &[&dyn rusqlite::ToSql],
    view: HistoryView,
    visit: &mut impl FnMut(ReadSnapshotMinute),
) -> Result<(), StorageError> {
    let (hot, cold) = snapshot_sql();
    let mut statement = db.prepare_cached(&hot)?;
    let mut rows = statement.query(hot_args)?;
    while let Some(row) = rows.next()? {
        let record = history_row_for_view(row, view)?;
        visit(SnapshotMinute::one(record, read_u64(row, 1)?).into());
    }
    let mut statement = db.prepare_cached(&cold)?;
    let mut rows = statement.query(cold_args)?;
    while let Some(row) = rows.next()? {
        visit(snapshot_summary(row, view)?);
    }
    Ok(())
}

fn snapshot_summary(
    row: &rusqlite::Row<'_>,
    view: HistoryView,
) -> Result<ReadSnapshotMinute, StorageError> {
    let mut summary: ReadSnapshotMinute = decode_minute(row)?;
    if view == HistoryView::Chart {
        summary.metrics.retain(|key, _| chart_field(key));
        if let Some(last) = summary.last.as_object_mut() {
            last.retain(|key, _| chart_field(key));
        }
    }
    Ok(summary)
}

fn chart_field(key: &str) -> bool {
    matches!(
        key,
        "time"
            | "cpu"
            | "gpu"
            | "ram"
            | "ram_total"
            | "swap"
            | "swap_total"
            | "load"
            | "temp"
            | "disk"
            | "disk_total"
            | "net_in"
            | "net_out"
            | "net_total_down"
            | "net_total_up"
            | "process"
            | "connections"
            | "connections_udp"
    )
}

pub(crate) fn history(
    db: &Connection,
    node: &str,
    start: u64,
    end: u64,
    limit: u32,
    view: HistoryView,
) -> Result<HistorySeries, StorageError> {
    let min_hot_bucket: Option<i64> = db
        .prepare_cached(
            "SELECT (min(received_at_ms)/60000)*60000 FROM hot.snapshots WHERE persisted=1",
        )?
        .query_row([], |r| r.get(0))?;
    let hot_args = params![node, to_i64(start)?, to_i64(end)?];
    let cold_args = params![
        node,
        to_i64(start / MINUTE * MINUTE)?,
        to_i64(end / MINUTE * MINUTE)?,
        min_hot_bucket
    ];
    let (hot, cold) = snapshot_count_sql();
    let hot_count = db
        .prepare_cached(&hot)?
        .query_row(hot_args, |r| read_u64(r, 0))?;
    let (cold_samples, cold_rows) = db.prepare_cached(&cold)?.query_row(cold_args, |r| {
        let samples = read_u64(r, 0)?;
        Ok((samples, read_u64(r, 1)?))
    })?;
    let archive = format!(
        "FROM tiers t CROSS JOIN metrics.snapshot_rollups m
         WHERE m.node_id=?1 AND {}",
        archive_range(2, 3)
    );
    let archive_args = params![node, to_i64(start)?, to_i64(end)?];
    let (archived_samples, archive_resolution) = db
        .prepare_cached(&format!(
            "WITH {ARCHIVE_TIERS} SELECT coalesce(sum(m.samples),0),coalesce(max(t.ms),0) {archive}"
        ))?
        .query_row(archive_args, |r| Ok((read_u64(r, 0)?, read_u64(r, 1)?)))?;
    let source = hot_count
        .saturating_add(cold_samples)
        .saturating_add(archived_samples);
    let mut coverage = HistoryCoverage {
        requested_start_unix_ms: start,
        requested_end_unix_ms: end,
        actual_start_unix_ms: None,
        actual_end_unix_ms: None,
        source_points: source,
        returned_points: 0,
        bucket_ms: 0,
        source_resolution_ms: (archive_resolution > 0).then_some(archive_resolution),
        downsampled: false,
    };
    if source == 0 {
        return Ok(HistorySeries {
            coverage,
            records: Vec::new(),
        });
    }
    let resolution = archive_resolution.max(if cold_rows > 0 { MINUTE } else { 0 });
    let width = snapshot_bucket_width(start, end, limit, source, resolution);
    let mut groups = BTreeMap::<u64, ReadSnapshotMinute>::new();
    let mut visit = |summary: ReadSnapshotMinute| {
        let first = summary.first_received;
        let last = summary.last_received;
        coverage.actual_start_unix_ms = Some(
            coverage
                .actual_start_unix_ms
                .map_or(first, |v| v.min(first)),
        );
        coverage.actual_end_unix_ms =
            Some(coverage.actual_end_unix_ms.map_or(last, |v| v.max(last)));
        let key = if limit == 1 {
            0
        } else {
            summary.last_received.min(end) / width * width
        };
        match groups.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(summary);
            }
            Entry::Occupied(mut entry) => {
                entry.get_mut().merge_owned(summary);
            }
        }
    };
    snapshots(db, hot_args, cold_args, view, &mut visit)?;
    if archived_samples > 0 {
        let mut stmt = db.prepare_cached(&format!(
            "WITH {ARCHIVE_TIERS} SELECT m.data {archive} ORDER BY m.bucket_ms"
        ))?;
        let mut rows = stmt.query(archive_args)?;
        while let Some(row) = rows.next()? {
            visit(snapshot_summary(row, view)?);
        }
    }
    Ok(history_series(groups, coverage, resolution, width, view))
}

fn snapshot_bucket_width(start: u64, end: u64, limit: u32, source: u64, resolution: u64) -> u64 {
    if resolution == 0 && source <= u64::from(limit) {
        return 1;
    }
    let span = end.saturating_sub(start).saturating_add(1);
    let width = span.div_ceil(u64::from(limit.saturating_sub(1).max(1)));
    let resolution = resolution.max(1);
    width.div_ceil(resolution) * resolution
}

fn history_series(
    groups: BTreeMap<u64, ReadSnapshotMinute>,
    mut coverage: HistoryCoverage,
    resolution: u64,
    width: u64,
    view: HistoryView,
) -> HistorySeries {
    let records: Vec<_> = groups
        .into_values()
        .map(|mut minute| {
            let resolution = resolution.max(if minute.samples > 1 { width } else { 0 });
            if view == HistoryView::Chart && coverage.source_resolution_ms.is_some() {
                // A whole archive bucket can intersect the requested range even
                // when its final sample falls outside the chart's time axis.
                minute.last_received = minute.last_received.clamp(
                    coverage.requested_start_unix_ms,
                    coverage.requested_end_unix_ms,
                );
            }
            minute.into_record(resolution, view)
        })
        .collect();
    coverage.returned_points = records.len();
    coverage.downsampled = resolution > 0 || coverage.source_points > records.len() as u64;
    coverage.bucket_ms = if coverage.downsampled { width } else { 0 };
    HistorySeries { records, coverage }
}

pub(super) fn probe_summary_sql(by_node: bool, by_task: bool) -> (String, String) {
    // Fixed predicates let SQLite seek by node and task when provided.
    let hot_node = if by_node { " AND s.node_id=?1" } else { "" };
    let hot_task = if by_task { " AND s.task_id=?2" } else { "" };
    let hot = format!(
        "SELECT s.node_id,s.task_id,s.collected_at_ms,s.received_at_ms,s.latency_ms,s.success,s.error
        FROM hot.probe_results s WHERE s.received_at_ms BETWEEN ?3 AND ?4{hot_node}{hot_task}
        AND (s.persisted=0 OR NOT EXISTS(
        SELECT 1 FROM metrics.probe_minutes m WHERE m.node_id=s.node_id AND m.task_id=s.task_id
        AND m.bucket_ms=(s.received_at_ms/60000)*60000 AND NOT ({PROBE_COVERED}))) ORDER BY s.received_at_ms,s.id"
    );
    let minute_node = if by_node { " AND m.node_id=?1" } else { "" };
    let minute_task = if by_task { " AND m.task_id=?2" } else { "" };
    let cold = format!(
        "SELECT data FROM metrics.probe_minutes m
        WHERE m.bucket_ms BETWEEN ?3 AND ?4{minute_node}{minute_task}
        AND CASE WHEN ?5 IS NULL OR m.bucket_ms<?5 THEN 1 ELSE NOT ({PROBE_COVERED}) END
        ORDER BY m.bucket_ms"
    );
    (hot, cold)
}

fn probe_summaries<F>(
    db: &Connection,
    node: Option<&str>,
    task: Option<&str>,
    start: u64,
    end: u64,
    min_hot_bucket: Option<i64>,
    mut visit: F,
) -> Result<(), StorageError>
where
    F: FnMut(ReadProbeMinute, u64) -> Result<(), StorageError>,
{
    let (hot, cold) = probe_summary_sql(node.is_some(), task.is_some());
    let mut statement = db.prepare_cached(&hot)?;
    let mut rows = statement.query(params![node, task, to_i64(start)?, to_i64(end)?])?;
    while let Some(row) = rows.next()? {
        visit(ReadProbeMinute::from_row(row)?, 0)?;
    }
    let mut statement = db.prepare_cached(&cold)?;
    let mut rows = statement.query(params![
        node,
        task,
        to_i64(start / MINUTE * MINUTE)?,
        to_i64(end / MINUTE * MINUTE)?,
        min_hot_bucket
    ])?;
    while let Some(row) = rows.next()? {
        visit(decode_minute(row)?, MINUTE)?;
    }
    let node_filter = if node.is_some() {
        "AND m.node_id=?1"
    } else {
        ""
    };
    let task_filter = if task.is_some() {
        "AND m.task_id=?2"
    } else {
        ""
    };
    let mut statement = db.prepare_cached(&format!(
        "WITH {ARCHIVE_TIERS}
         SELECT m.data,t.ms FROM tiers t CROSS JOIN metrics.probe_rollups m
         WHERE {} {node_filter} {task_filter} ORDER BY m.bucket_ms,m.id",
        archive_range(3, 4)
    ))?;
    let mut rows = statement.query(params![node, task, to_i64(start)?, to_i64(end)?])?;
    while let Some(row) = rows.next()? {
        visit(decode_minute(row)?, read_u64(row, 1)?)?;
    }
    Ok(())
}

// Driving both range searches from json_each also supplies the accumulator index.
pub(super) fn dashboard_probe_sql() -> (String, String) {
    let cold = format!(
        "SELECT k.key,m.samples,json_extract(m.data,'$.successful'),
                json_extract(m.data,'$.latency_sum'),json_extract(m.data,'$.last_received')
         FROM json_each(?1) k CROSS JOIN metrics.probe_minutes m INDEXED BY probe_minutes_node_task_time
         WHERE m.node_id=json_extract(k.value,'$[0]') AND m.task_id=json_extract(k.value,'$[1]')
           AND m.bucket_ms BETWEEN ?2 AND ?3
           AND CASE WHEN ?4 IS NULL OR m.bucket_ms<?4 THEN 1 ELSE NOT ({PROBE_COVERED}) END"
    );
    let hot = format!(
        "SELECT k.key,1,s.success,coalesce(s.latency_ms,0),s.received_at_ms
         FROM json_each(?1) k CROSS JOIN hot.probe_results s INDEXED BY probe_node_task_time
         WHERE s.node_id=json_extract(k.value,'$[0]') AND s.task_id=json_extract(k.value,'$[1]')
           AND s.received_at_ms BETWEEN ?2 AND ?3 AND (s.persisted=0 OR NOT EXISTS (
             SELECT 1 FROM metrics.probe_minutes m WHERE m.node_id=s.node_id AND m.task_id=s.task_id
               AND m.bucket_ms=(s.received_at_ms/60000)*60000 AND NOT ({PROBE_COVERED})))"
    );
    (cold, hot)
}

#[derive(Default)]
pub(crate) struct ProbeWindow {
    pub total: ProbeTotals,
    pub hour: ProbeTotals,
    pub buckets: [ProbeTotals; 10],
}

pub(crate) fn dashboard_probe_windows(
    db: &Connection,
    pairs: &[(&str, &str)],
    start: u64,
    now: u64,
    width: u64,
) -> Result<Vec<ProbeWindow>, StorageError> {
    let mut windows: Vec<_> = pairs.iter().map(|_| ProbeWindow::default()).collect();
    if pairs.is_empty() {
        return Ok(windows);
    }
    let keys = super::encode(&pairs)?;
    let min_hot_bucket = probe_hot_bucket(db)?;
    let (cold, hot) = dashboard_probe_sql();
    let first = start.saturating_add(1);
    let mut visit = |rows: &mut rusqlite::Rows<'_>| -> Result<(), StorageError> {
        while let Some(row) = rows.next()? {
            let window = read_u64(row, 0)
                .ok()
                .and_then(|key| usize::try_from(key).ok())
                .and_then(|index| windows.get_mut(index))
                .ok_or(StorageError::InvalidInput("invalid probe index"))?;
            let contribution = ProbeTotals {
                samples: read_u64(row, 1)?,
                successful: read_u64(row, 2)?,
                sum: row.get(3)?,
                last: read_u64(row, 4)?,
            };
            window.total.merge(&contribution);
            if contribution.last > now.saturating_sub(3_600_000) {
                window.hour.merge(&contribution);
            }
            let bucket = contribution
                .last
                .min(now)
                .saturating_sub(start)
                .saturating_sub(1)
                / width;
            if let Some(target) = usize::try_from(bucket)
                .ok()
                .and_then(|i| window.buckets.get_mut(i))
            {
                target.merge(&contribution);
            }
        }
        Ok(())
    };
    visit(&mut db.prepare_cached(&cold)?.query(params![
        keys,
        to_i64(first / MINUTE * MINUTE)?,
        to_i64(now / MINUTE * MINUTE)?,
        min_hot_bucket
    ])?)?;
    visit(
        &mut db
            .prepare_cached(&hot)?
            .query(params![keys, to_i64(first)?, to_i64(now)?])?,
    )?;
    let bounds = archive_range(1, 2);
    let overlap: bool = db
        .prepare_cached(&format!(
            "WITH {ARCHIVE_TIERS} SELECT EXISTS(
                SELECT 1 FROM tiers t CROSS JOIN metrics.probe_rollups m WHERE {bounds})"
        ))?
        .query_row(params![to_i64(first)?, to_i64(now)?], |row| row.get(0))?;
    if overlap {
        visit(
            &mut db
                .prepare_cached(&format!(
                    "WITH {ARCHIVE_TIERS}
             SELECT k.key,m.samples,json_extract(m.data,'$.successful'),
                    json_extract(m.data,'$.latency_sum'),json_extract(m.data,'$.last_received')
             FROM json_each(?1) k CROSS JOIN tiers t CROSS JOIN metrics.probe_rollups m
             WHERE m.node_id=json_extract(k.value,'$[0]') AND m.task_id=json_extract(k.value,'$[1]')
               AND {}",
                    archive_range(2, 3)
                ))?
                .query(params![keys, to_i64(first)?, to_i64(now)?])?,
        )?;
    }
    Ok(windows)
}

#[derive(Default)]
pub(crate) struct ProbeTotals {
    pub samples: u64,
    pub successful: u64,
    pub sum: f64,
    pub last: u64,
}
impl ProbeTotals {
    fn merge(&mut self, other: &Self) {
        self.samples += other.samples;
        self.successful += other.successful;
        self.sum += other.sum;
        self.last = self.last.max(other.last);
    }

    fn add(&mut self, p: &ReadProbeMinute) {
        self.samples += p.samples;
        self.successful += p.successful;
        self.sum += p.latency_sum;
        self.last = self.last.max(p.last_received);
    }
    #[allow(clippy::cast_precision_loss)] // Display-only aggregate values, never the byte ledger.
    pub(crate) fn average(&self) -> Option<f64> {
        (self.successful > 0).then(|| self.sum / self.successful as f64)
    }
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn loss(&self) -> Option<f64> {
        (self.samples > 0)
            .then(|| (self.samples - self.successful) as f64 * 100.0 / self.samples as f64)
    }
}

struct RecentRecord {
    collected: u64,
    latency: Option<f64>,
    success: bool,
    error: Option<String>,
    samples: u64,
    failed: u64,
    resolution: u64,
}

impl RecentRecord {
    fn from_minute(p: ReadProbeMinute, resolution: u64) -> Self {
        let (latency, success) = if resolution > 0 {
            (p.average(), p.samples == p.successful)
        } else {
            (p.last_latency, p.last_latency.is_some())
        };
        Self {
            collected: p.last_collected,
            latency,
            success,
            error: p.last_error,
            samples: p.samples,
            failed: p.samples - p.successful,
            resolution,
        }
    }

    fn json(self, task: &str, received: u64) -> Value {
        json!({"task_id":task,"collected_at_unix_ms":self.collected,
            "received_at_unix_ms":received,"latency_ms":self.latency,
            "success":self.success,"error":self.error,"samples":self.samples,
            "failed_samples":self.failed,"resolution_ms":self.resolution,
            "aggregated":self.resolution>0})
    }
}

#[derive(Default)]
struct ProbeStatistics {
    total: ProbeTotals,
    latest_success: Option<(u64, f64)>,
}
impl ProbeStatistics {
    fn add(&mut self, p: &ReadProbeMinute) {
        self.total.add(p);
        if p.last_success
            .is_some_and(|(at, _)| self.latest_success.is_none_or(|(old, _)| at >= old))
        {
            self.latest_success = p.last_success;
        }
    }
}

pub(super) fn quantiles_sql() -> String {
    format!(
        "WITH {ARCHIVE_TIERS}, samples(value,weight) AS (
        SELECT latency_ms,1 FROM hot.probe_results s WHERE node_id=?1 AND task_id=?2
          AND received_at_ms BETWEEN ?3 AND ?4 AND success=1 AND latency_ms IS NOT NULL
          AND (persisted=0 OR NOT EXISTS(SELECT 1 FROM metrics.probe_minutes m
            WHERE m.node_id=s.node_id AND m.task_id=s.task_id
            AND m.bucket_ms=(s.received_at_ms/60000)*60000 AND NOT ({PROBE_COVERED})))
        UNION ALL
        SELECT json_extract(j.value,'$[0]'),json_extract(j.value,'$[1]')
        FROM metrics.probe_minutes m,json_each(m.data,'$.latencies') j
        WHERE node_id=?1 AND task_id=?2 AND bucket_ms BETWEEN ?5 AND ?6
          AND CASE WHEN ?7 IS NULL OR m.bucket_ms<?7 THEN 1 ELSE NOT ({PROBE_COVERED}) END
        UNION ALL
        SELECT json_extract(j.value,'$[0]'),json_extract(j.value,'$[1]')
        FROM tiers t CROSS JOIN metrics.probe_rollups m CROSS JOIN json_each(m.data,'$.latencies') j
        WHERE m.node_id=?1 AND m.task_id=?2 AND {}
        ) SELECT value,sum(weight) FROM samples GROUP BY value ORDER BY value",
        archive_range(3, 4)
    )
}

// Let SQLite merge/sort counted latency values using its bounded cache and
// mature temporary sorter. Application memory holds only six percentile ranks,
// even when all values differ across a long retained range.
#[allow(clippy::cast_precision_loss)]
pub(super) fn quantiles(
    db: &Connection,
    node: &str,
    task: &str,
    start: u64,
    end: u64,
    total: u64,
    min_hot_bucket: Option<i64>,
) -> Result<[Option<f64>; 5], StorageError> {
    if total == 0 {
        return Ok([None; 5]);
    }
    let mut statement = db.prepare_cached(&quantiles_sql())?;
    let mut rows = statement.query(params![
        node,
        task,
        to_i64(start)?,
        to_i64(end)?,
        to_i64(start / MINUTE * MINUTE)?,
        to_i64(end / MINUTE * MINUTE)?,
        min_hot_bucket
    ])?;
    let ranks = [50_u64, 95, 99].map(|p| (total - 1) * p);
    let mut selected = [[None::<f64>; 2]; 3];
    let mut count = 0;
    let mut min = None;
    let mut max = None;
    while let Some(row) = rows.next()? {
        let value: f64 = row.get(0)?;
        let weight = read_u64(row, 1)?;
        count += weight;
        min.get_or_insert(value);
        max = Some(value);
        for (i, rank) in ranks.iter().copied().enumerate() {
            let lower = rank / 100;
            let upper = lower + u64::from(rank % 100 != 0);
            if count > lower {
                selected[i][0].get_or_insert(value);
            }
            if count > upper {
                selected[i][1].get_or_insert(value);
            }
        }
    }
    if count != total {
        return Err(StorageError::InvalidInput("probe histogram count mismatch"));
    }
    let percentile = |i: usize| {
        selected[i][0]
            .zip(selected[i][1])
            .map(|(a, b)| a + (b - a) * (ranks[i] % 100) as f64 / 100.0)
    };
    Ok([min, max, percentile(0), percentile(1), percentile(2)])
}

pub(super) fn persisted_probe_sql() -> String {
    format!(
        "WITH {ARCHIVE_TIERS}
         SELECT EXISTS(SELECT 1 FROM metrics.probe_minutes m
         WHERE node_id=?1 AND bucket_ms BETWEEN ?2 AND ?3
         AND task_id IN(SELECT value FROM json_each(?4))
         AND CASE WHEN ?5 IS NULL OR m.bucket_ms<?5 THEN 1 ELSE NOT ({PROBE_COVERED}) END
         UNION ALL SELECT 1 FROM tiers t CROSS JOIN metrics.probe_rollups m
         WHERE m.node_id=?1 AND m.task_id IN(SELECT value FROM json_each(?4)) AND {})",
        archive_range(2, 3)
    )
}

fn chart_resolution(
    db: &Connection,
    node: &str,
    ids: &HashSet<&str>,
    start: u64,
    end: u64,
    min_bucket: Option<i64>,
) -> Result<u64, StorageError> {
    let tasks = json!(ids).to_string();
    let persisted: bool = db.prepare_cached(&persisted_probe_sql())?.query_row(
        params![
            node,
            to_i64(start / MINUTE * MINUTE)?,
            to_i64(end / MINUTE * MINUTE)?,
            tasks,
            min_bucket
        ],
        |r| r.get(0),
    )?;
    let width = chart_bucket_ms(ids.len(), start, end, persisted);
    if !persisted {
        return Ok(width);
    }
    let resolution = db
        .prepare_cached(&format!(
            "WITH {ARCHIVE_TIERS} SELECT coalesce(max(t.ms),60000) FROM tiers t WHERE EXISTS(
            SELECT 1 FROM metrics.probe_rollups m WHERE m.node_id=?1
            AND m.task_id IN(SELECT value FROM json_each(?2)) AND {})",
            archive_range(3, 4)
        ))?
        .query_row(params![node, tasks, to_i64(start)?, to_i64(end)?], |row| {
            read_u64(row, 0)
        })?;
    Ok(width.div_ceil(resolution) * resolution)
}

fn chart_bucket_ms(tasks: usize, start: u64, end: u64, persisted: bool) -> u64 {
    let points_per_task = 1000_usize.min(12000 / tasks.max(1));
    let width = end
        .saturating_sub(start)
        .saturating_add(1)
        .div_ceil(points_per_task.saturating_sub(1).max(1) as u64)
        .max(1);
    if persisted {
        width.div_ceil(MINUTE) * MINUTE
    } else {
        width
    }
}

pub(crate) fn probe_history(
    db: &Connection,
    node: &str,
    tasks: &[ProbeDefinition],
    start: u64,
    end: u64,
    include_chart: bool,
) -> Result<Value, StorageError> {
    if tasks.is_empty() {
        return Ok(if include_chart {
            json!({"tasks":[], "records":[], "chart":[], "summary":[], "chart_source_points":0,
                "chart_bucket_ms":chart_bucket_ms(0, start, end, false), "history_resolution_ms":0,
                "range_start_unix_ms":start, "range_end_unix_ms":end})
        } else {
            json!({"records":[], "summary":[]})
        });
    }
    let ids: HashSet<_> = tasks.iter().map(|t| t.id.as_str()).collect();
    let min_bucket = probe_hot_bucket(db)?;
    let resolution_for_chart = if include_chart {
        Some(chart_resolution(db, node, &ids, start, end, min_bucket)?)
    } else {
        None
    };
    let mut summaries = BTreeMap::<String, ProbeStatistics>::new();
    let mut chart = BTreeMap::<(String, u64), ProbeTotals>::new();
    let mut records = BTreeMap::new();
    let mut ordinal = 0_u64;
    let mut history_resolution = 0;
    // A single-task detail view can use the existing node/task/time index.
    // Multiple tasks still share one scan so their existing ordering is kept.
    let selected_task = match tasks {
        [task] => Some(task.id.as_str()),
        _ => None,
    };
    probe_summaries(
        db,
        Some(node),
        selected_task,
        start,
        end,
        min_bucket,
        |mut p, resolution| {
            if !ids.contains(p.task.as_str()) {
                return Ok(());
            }
            history_resolution = history_resolution.max(resolution);
            if let Some(width) = resolution_for_chart {
                let bucket = p.last_received.min(end) / width * width;
                chart.entry((p.task.clone(), bucket)).or_default().add(&p);
            }
            summaries.entry(p.task.clone()).or_default().add(&p);
            let key = (p.last_received, std::mem::take(&mut p.task), ordinal);
            ordinal += 1;
            if records.len() == 100 {
                if records.first_key_value().is_some_and(|(old, _)| key < *old) {
                    return Ok(());
                }
                records.pop_first();
            }
            records.insert(key, RecentRecord::from_minute(p, resolution));
            Ok(())
        },
    )?;
    let mut summary = Vec::new();
    for (task, p) in &summaries {
        let total = p.total.successful;
        let [min, max, p50, p95, p99] = quantiles(db, node, task, start, end, total, min_bucket)?;
        let ratio = p50
            .zip(p99)
            .and_then(|(a, b)| (a > 0.0 && b >= a).then(|| (b - a) / a.clamp(10.0, 50.0)));
        summary.push(json!({"task_id":task,"samples":p.total.samples,"loss_percent":p.total.loss(),"avg_latency_ms":p.total.average(),
            "min_latency_ms":min,"max_latency_ms":max,
            "latest_latency_ms":p.latest_success.map(|v|v.1),"p50_latency_ms":p50,"p95_latency_ms":p95,
            "p99_latency_ms":p99,"p99_p50_ratio":ratio}));
    }
    let records: Vec<_> = records
        .into_iter()
        .rev()
        .map(|((received, task, _), record)| record.json(&task, received))
        .collect();
    let Some(width) = resolution_for_chart else {
        return Ok(json!({"records":records,"summary":summary}));
    };
    let source: u64 = summaries.values().map(|v| v.total.samples).sum();
    let chart: Vec<_> = chart
        .into_iter()
        .map(|((task, _), v)| {
            let at = if history_resolution > MINUTE {
                v.last.clamp(start, end)
            } else {
                v.last
            };
            json!({"task_id":task,"received_at_unix_ms":at,
        "latency_ms":v.average(),"failed_samples":v.samples-v.successful,"samples":v.samples})
        })
        .collect();
    let tasks:Vec<_>=tasks.iter().map(|t|json!({"id":t.id,"name":t.name,"kind":t.kind,"interval_seconds":t.interval_seconds})).collect();
    Ok(json!({
        "tasks":tasks,"records":records,"chart":chart,"summary":summary,
        "chart_source_points":source,"chart_bucket_ms":width,
        "history_resolution_ms":history_resolution,
        "range_start_unix_ms":start,"range_end_unix_ms":end
    }))
}

pub(crate) fn probe_overview(
    db: &Connection,
    task: Option<&str>,
    start: u64,
    end: u64,
) -> Result<Vec<Value>, StorageError> {
    let mut records = BTreeMap::new();
    let mut visibility = BTreeMap::new();
    let mut ordinal = 0_u64;
    let visit = |p: ReadProbeMinute, resolution: u64| {
        let allowed = if let Some(v) = visibility.get(&p.node) {
            *v
        } else {
            if visibility.len() >= 10000 {
                return Err(StorageError::InvalidInput("overview node limit exceeded"));
            }
            let v = visible(db, &p.node)?;
            visibility.insert(p.node.clone(), v);
            v
        };
        if allowed {
            records.insert((p.last_received,p.node.clone(),p.task.clone(),ordinal),json!({"node_id":p.node,"task_id":p.task,
                "received_at_unix_ms":p.last_received,"latency_ms":p.average(),"success":p.successful==p.samples,
                "samples":p.samples,"failed_samples":p.samples-p.successful,"resolution_ms":resolution}));
            ordinal += 1;
            if records.len() > 4000 {
                records.pop_first();
            }
        }
        Ok(())
    };
    let min_hot_bucket = probe_hot_bucket(db)?;
    probe_summaries(db, None, task, start, end, min_hot_bucket, visit)?;
    Ok(records.into_values().rev().collect())
}
