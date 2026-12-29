//! Durable ten-minute exact hot window (`hot_snapshots` / `hot_probe_results`)
//! and sealed UTC minute/rollup history inside `senlun.metrics.db`.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{StorageError, format_timestamp, snapshot_row, to_i64};

mod queries;
#[cfg(test)]
mod tests;
pub(super) mod tiers;

pub(crate) use queries::{ProbeWindow, dashboard_probe_windows, history, probe_history};

pub(crate) const MINUTE: u64 = 60_000;
pub(crate) const HOT_WINDOW: u64 = 10 * MINUTE;
pub(crate) const FLUSH_CHUNK_ROWS: i64 = 1_000;
pub(crate) const HOT_PRUNE_CHUNK_ROWS: i64 = 2_000;

fn read_u64(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    value.try_into().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Integer,
            Box::new(error),
        )
    })
}

pub(crate) const SNAPSHOT_COLUMNS: &str = "node_id,received_at_ms,collected_at_ms,cpu_usage_percent,
 memory_used_bytes,memory_total_bytes,swap_used_bytes,swap_total_bytes,
 load_one,load_five,load_fifteen,disk_used_bytes,disk_total_bytes,
 net_rx_bps,net_tx_bps,net_total_rx_bytes,net_total_tx_bytes,process_count,extensions_json,uptime_seconds";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Statistic {
    pub count: u64,
    pub sum: f64,
    pub max: f64,
}

impl Statistic {
    fn one(value: f64) -> Self {
        Self {
            count: 1,
            sum: value,
            max: value,
        }
    }

    fn merge(&mut self, other: &Self) {
        self.count += other.count;
        self.sum += other.sum;
        self.max = self.max.max(other.max);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SnapshotMinute {
    pub samples: u64,
    pub first_received: u64,
    pub last_received: u64,
    pub metrics: BTreeMap<String, Statistic>,
    pub last: Value,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub recent_ids: BTreeSet<String>,
}

impl SnapshotMinute {
    fn one(record: Value, received: u64) -> Self {
        let metrics = record
            .as_object()
            .into_iter()
            .flat_map(|v| v.iter())
            .filter_map(|(name, value)| value.as_f64().map(|v| (name.clone(), Statistic::one(v))))
            .collect();
        Self {
            samples: 1,
            first_received: received,
            last_received: received,
            metrics,
            last: record,
            recent_ids: BTreeSet::new(),
        }
    }

    fn merge(&mut self, other: &Self) {
        self.samples += other.samples;
        self.first_received = self.first_received.min(other.first_received);
        for (name, stat) in &other.metrics {
            self.metrics
                .entry(name.clone())
                .and_modify(|v| v.merge(stat))
                .or_insert_with(|| stat.clone());
        }
        if other.last_received >= self.last_received {
            self.last_received = other.last_received;
            self.last.clone_from(&other.last);
        }
    }

    #[cfg(test)]
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub(crate) fn record(&self, resolution: u64) -> Value {
        let mut value = self.last.clone();
        if let Some(object) = value.as_object_mut() {
            object.retain(|key, _| queries::chart_field(key));
        }
        if self.samples > 1 || resolution > 0 {
            for (name, stat) in &self.metrics {
                if !queries::chart_field(name)
                    || matches!(name.as_str(), "net_total_up" | "net_total_down")
                {
                    continue;
                }
                let v = if matches!(
                    name.as_str(),
                    "ram_total" | "swap_total" | "disk_total" | "temp"
                ) {
                    stat.max
                } else {
                    stat.sum / stat.count as f64
                };
                value[name] = if matches!(
                    name.as_str(),
                    "cpu" | "gpu" | "temp" | "load" | "connections" | "connections_udp"
                ) {
                    json!(v)
                } else {
                    json!(v.max(0.0) as u64)
                };
            }
        }
        value["time"] = json!(format_timestamp(self.last_received));
        value
    }
}

#[derive(Deserialize)]
struct ReadSnapshotMinute {
    samples: u64,
    first_received: u64,
    last_received: u64,
    metrics: BTreeMap<String, Statistic>,
    last: Value,
}

impl From<SnapshotMinute> for ReadSnapshotMinute {
    fn from(minute: SnapshotMinute) -> Self {
        Self {
            samples: minute.samples,
            first_received: minute.first_received,
            last_received: minute.last_received,
            metrics: minute.metrics,
            last: minute.last,
        }
    }
}

impl ReadSnapshotMinute {
    fn merge_owned(&mut self, other: Self) {
        self.samples += other.samples;
        self.first_received = self.first_received.min(other.first_received);
        for (name, stat) in other.metrics {
            self.metrics
                .entry(name)
                .and_modify(|v| v.merge(&stat))
                .or_insert(stat);
        }
        if other.last_received >= self.last_received {
            self.last_received = other.last_received;
            self.last = other.last;
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn into_record(self, resolution: u64) -> Value {
        let mut value = self.last;
        for (name, stat) in self.metrics {
            let keep_last = matches!(name.as_str(), "net_total_up" | "net_total_down");
            if (self.samples > 1 || resolution > 0) && !keep_last {
                let v = if matches!(
                    name.as_str(),
                    "ram_total" | "swap_total" | "disk_total" | "temp"
                ) {
                    stat.max
                } else {
                    stat.sum / stat.count as f64
                };
                value[&name] = if matches!(
                    name.as_str(),
                    "cpu" | "gpu" | "temp" | "load" | "connections" | "connections_udp"
                ) {
                    json!(v)
                } else {
                    json!(v.max(0.0) as u64)
                };
            }
        }
        value["time"] = json!(format_timestamp(self.last_received));
        value
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ProbeMinute {
    pub node: String,
    pub task: String,
    pub samples: u64,
    pub successful: u64,
    pub latency_sum: f64,
    pub latencies: Vec<(f64, u64)>,
    pub last_received: u64,
    pub last_collected: u64,
    pub last_latency: Option<f64>,
    pub last_error: Option<String>,
    pub last_success: Option<(u64, f64)>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub recent_ids: BTreeSet<String>,
}

#[derive(Deserialize)]
struct ReadProbeMinute {
    node: String,
    task: String,
    samples: u64,
    successful: u64,
    latency_sum: f64,
    last_received: u64,
    last_collected: u64,
    last_latency: Option<f64>,
    last_error: Option<String>,
    last_success: Option<(u64, f64)>,
}

impl ReadProbeMinute {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let latency: Option<f64> = row.get(4)?;
        let successful: bool = row.get(5)?;
        let error: Option<String> = row.get(6)?;
        let received = read_u64(row, 3)?;
        Ok(Self {
            node: row.get(0)?,
            task: row.get(1)?,
            samples: 1,
            successful: u64::from(successful),
            latency_sum: latency.unwrap_or(0.0),
            last_received: received,
            last_collected: read_u64(row, 2)?,
            last_latency: latency,
            last_error: error,
            last_success: latency.map(|value| (received, value)),
        })
    }

    #[allow(clippy::cast_precision_loss)]
    fn average(&self) -> Option<f64> {
        (self.successful > 0).then(|| self.latency_sum / self.successful as f64)
    }
}

impl ProbeMinute {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let p = ReadProbeMinute::from_row(row)?;
        Ok(Self {
            node: p.node,
            task: p.task,
            samples: p.samples,
            successful: p.successful,
            latency_sum: p.latency_sum,
            latencies: p.last_latency.map(|v| vec![(v, 1)]).unwrap_or_default(),
            last_received: p.last_received,
            last_collected: p.last_collected,
            last_latency: p.last_latency,
            last_error: p.last_error,
            last_success: p.last_success,
            recent_ids: BTreeSet::new(),
        })
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        self.samples += other.samples;
        self.successful += other.successful;
        self.latency_sum += other.latency_sum;
        if self.latencies.len() <= 32 && other.latencies.len() <= 32 {
            for &(value, count) in &other.latencies {
                match self
                    .latencies
                    .binary_search_by(|(v, _)| v.total_cmp(&value))
                {
                    Ok(i) => self.latencies[i].1 += count,
                    Err(i) => self.latencies.insert(i, (value, count)),
                }
            }
        } else {
            let prior = std::mem::take(&mut self.latencies);
            let mut left = prior.into_iter().peekable();
            let mut right = other.latencies.iter().copied().peekable();
            self.latencies.reserve(left.len() + right.len());
            while let (Some(&(a, n)), Some(&(b, m))) = (left.peek(), right.peek()) {
                match a.total_cmp(&b) {
                    std::cmp::Ordering::Less => self.latencies.extend(left.next()),
                    std::cmp::Ordering::Greater => self.latencies.extend(right.next()),
                    std::cmp::Ordering::Equal => {
                        let _ = left.next();
                        let _ = right.next();
                        self.latencies.push((a, n + m));
                    }
                }
            }
            self.latencies.extend(left);
            self.latencies.extend(right);
        }
        if other.last_received >= self.last_received {
            self.last_received = other.last_received;
            self.last_collected = other.last_collected;
            self.last_latency = other.last_latency;
            self.last_error.clone_from(&other.last_error);
        }
        if other
            .last_success
            .is_some_and(|(at, _)| self.last_success.is_none_or(|(old, _)| at >= old))
        {
            self.last_success = other.last_success;
        }
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, StorageError> {
    serde_json::from_str(value)
        .map_err(|_| StorageError::InvalidInput("invalid persisted minute summary"))
}

fn encode<T: Serialize>(value: &T) -> Result<String, StorageError> {
    serde_json::to_string(value).map_err(|_| StorageError::InvalidInput("invalid minute summary"))
}

fn save_snapshot(
    db: &Connection,
    node: &str,
    bucket: u64,
    mut summary: SnapshotMinute,
) -> Result<(), StorageError> {
    let old: Option<String> = db
        .prepare_cached("SELECT data FROM snapshot_minutes WHERE node_id = ?1 AND bucket_ms = ?2")?
        .query_row(params![node, to_i64(bucket)?], |r| r.get(0))
        .optional()?;
    if let Some(old) = old {
        let mut previous: SnapshotMinute = decode(&old)?;
        previous.merge(&summary);
        summary = previous;
    }
    if summary.samples == 0
        || summary.samples > 64
        || summary.metrics.values().any(|v| {
            v.count == 0 || v.count > summary.samples || !v.sum.is_finite() || !v.max.is_finite()
        })
    {
        return Err(StorageError::InvalidInput(
            "invalid or oversized snapshot minute",
        ));
    }
    db.prepare_cached(
        "INSERT INTO snapshot_minutes(node_id, bucket_ms, samples, data)
         VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(node_id, bucket_ms)
         DO UPDATE SET samples = excluded.samples, data = excluded.data",
    )?
    .execute(params![
        node,
        to_i64(bucket)?,
        to_i64(summary.samples)?,
        encode(&summary)?
    ])?;
    Ok(())
}

fn save_probe(db: &Connection, bucket: u64, mut summary: ProbeMinute) -> Result<(), StorageError> {
    let old: Option<String> = db
        .prepare_cached(
            "SELECT data FROM probe_minutes WHERE node_id = ?1 AND task_id = ?2 AND bucket_ms = ?3",
        )?
        .query_row(params![summary.node, summary.task, to_i64(bucket)?], |r| {
            r.get(0)
        })
        .optional()?;
    if let Some(old) = old {
        let mut previous: ProbeMinute = decode(&old)?;
        previous.merge(&summary);
        summary = previous;
    }
    let histogram_count = summary
        .latencies
        .iter()
        .try_fold(0_u64, |n, (_, count)| n.checked_add(*count));
    if summary.samples == 0
        || summary.samples > 32
        || summary.latencies.len() > 32
        || summary.successful > summary.samples
        || histogram_count != Some(summary.successful)
        || !summary.latency_sum.is_finite()
        || summary
            .latencies
            .iter()
            .any(|(v, count)| !v.is_finite() || !(0.0..=30_000.0).contains(v) || *count == 0)
        || summary
            .latencies
            .windows(2)
            .any(|v| v[0].0.total_cmp(&v[1].0) != std::cmp::Ordering::Less)
    {
        return Err(StorageError::InvalidInput(
            "invalid or oversized probe minute",
        ));
    }
    db.prepare_cached(
        "INSERT INTO probe_minutes(node_id, task_id, bucket_ms, samples, data)
         VALUES(?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(node_id, task_id, bucket_ms)
         DO UPDATE SET samples = excluded.samples, data = excluded.data",
    )?
    .execute(params![
        summary.node,
        summary.task,
        to_i64(bucket)?,
        to_i64(summary.samples)?,
        encode(&summary)?
    ])?;
    Ok(())
}

/// Flushes at most one bounded chunk (`<= FLUSH_CHUNK_ROWS`) of unpersisted snapshots
/// OR probes inside the caller's `BEGIN IMMEDIATE` transaction, plus a bounded prune
/// chunk of already-persisted expired hot rows and expired dedup IDs.
/// Returns the number of unpersisted raw rows processed in this chunk.
pub(crate) fn flush_chunk(
    tx: &Connection,
    now: u64,
    include_open: bool,
) -> Result<usize, StorageError> {
    let cutoff = if include_open {
        i64::MAX
    } else {
        to_i64(now / MINUTE * MINUTE)?
    };
    let snap_flushed = flush_snapshots_chunk(tx, cutoff, FLUSH_CHUNK_ROWS)?;
    let remaining =
        FLUSH_CHUNK_ROWS.saturating_sub(i64::try_from(snap_flushed).unwrap_or(FLUSH_CHUNK_ROWS));
    let probe_flushed = if remaining > 0 {
        flush_probes_chunk(tx, cutoff, remaining)?
    } else {
        0
    };
    prune_hot_and_dedup_chunk(tx, now)?;
    Ok(snap_flushed.saturating_add(probe_flushed))
}

/// Prunes at most `HOT_PRUNE_CHUNK_ROWS` already-persisted hot rows older than the 10-minute
/// window and expired `recent_sample_ids`. Never deletes `persisted = 0` rows.
pub(crate) fn prune_hot_and_dedup_chunk(tx: &Connection, now: u64) -> Result<usize, StorageError> {
    let before = to_i64(now.saturating_sub(HOT_WINDOW))?;
    let now_i64 = to_i64(now)?;
    let s = tx.execute(
        "DELETE FROM hot_snapshots WHERE id IN (
            SELECT h.id FROM hot_snapshots h
            WHERE h.persisted = 1
              AND h.received_at_ms < ?1
              AND h.id < coalesce(
                  (SELECT MIN(h2.id) FROM hot_snapshots h2
                   WHERE h2.node_id = h.node_id AND h2.received_at_ms >= ?1),
                  9223372036854775807
              )
            ORDER BY h.received_at_ms ASC LIMIT ?2
         )",
        params![before, HOT_PRUNE_CHUNK_ROWS],
    )?;
    let p = tx.execute(
        "DELETE FROM hot_probe_results WHERE id IN (
            SELECT id FROM hot_probe_results
            WHERE persisted = 1 AND received_at_ms < ?1
            ORDER BY received_at_ms ASC LIMIT ?2
         )",
        params![before, HOT_PRUNE_CHUNK_ROWS],
    )?;
    let d = tx.execute(
        "DELETE FROM recent_sample_ids
         WHERE (node_id, kind, task_id, sample_id) IN (
            SELECT node_id, kind, task_id, sample_id FROM recent_sample_ids
            WHERE expires_at_ms <= ?1
            ORDER BY expires_at_ms ASC LIMIT ?2
         )",
        params![now_i64, HOT_PRUNE_CHUNK_ROWS],
    )?;
    Ok(s.saturating_add(p).saturating_add(d))
}

fn flush_snapshots_chunk(db: &Connection, cutoff: i64, limit: i64) -> Result<usize, StorageError> {
    let sql = format!(
        "SELECT {SNAPSHOT_COLUMNS}, id
         FROM hot_snapshots
         WHERE persisted = 0 AND received_at_ms < ?1
         ORDER BY received_at_ms ASC, id ASC
         LIMIT ?2"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![cutoff, limit])?;
    let mut groups: BTreeMap<(String, u64), SnapshotMinute> = BTreeMap::new();
    let mut processed_ids = Vec::new();
    while let Some(row) = rows.next()? {
        let record = snapshot_row(row, true)?;
        let node: String = row.get(0)?;
        let received = read_u64(row, 1)?;
        let row_id: i64 = row.get(20)?;
        let summary = SnapshotMinute::one(record, received);
        let bucket = received / MINUTE * MINUTE;
        groups
            .entry((node, bucket))
            .and_modify(|existing| existing.merge(&summary))
            .or_insert(summary);
        processed_ids.push(row_id);
    }
    drop(rows);
    drop(statement);

    if processed_ids.is_empty() {
        return Ok(0);
    }
    for ((node, bucket), summary) in groups {
        save_snapshot(db, &node, bucket, summary)?;
    }
    let ids_json = json!(processed_ids).to_string();
    db.prepare_cached(
        "UPDATE hot_snapshots SET persisted = 1
         WHERE id IN (SELECT value FROM json_each(?1))",
    )?
    .execute([ids_json])?;
    Ok(processed_ids.len())
}

fn flush_probes_chunk(db: &Connection, cutoff: i64, limit: i64) -> Result<usize, StorageError> {
    let mut statement = db.prepare_cached(
        "SELECT node_id, task_id, collected_at_ms, received_at_ms, latency_ms, success, error, id
         FROM hot_probe_results
         WHERE persisted = 0 AND received_at_ms < ?1
         ORDER BY received_at_ms ASC, id ASC
         LIMIT ?2",
    )?;
    let mut rows = statement.query(params![cutoff, limit])?;
    let mut groups: BTreeMap<(String, String, u64), ProbeMinute> = BTreeMap::new();
    let mut processed_ids = Vec::new();
    while let Some(row) = rows.next()? {
        let summary = ProbeMinute::from_row(row)?;
        let row_id: i64 = row.get(7)?;
        let key = (
            summary.node.clone(),
            summary.task.clone(),
            summary.last_received / MINUTE * MINUTE,
        );
        groups
            .entry(key)
            .and_modify(|existing| existing.merge(&summary))
            .or_insert(summary);
        processed_ids.push(row_id);
    }
    drop(rows);
    drop(statement);

    if processed_ids.is_empty() {
        return Ok(0);
    }
    for ((_, _, bucket), summary) in groups {
        save_probe(db, bucket, summary)?;
    }
    let ids_json = json!(processed_ids).to_string();
    db.prepare_cached(
        "UPDATE hot_probe_results SET persisted = 1
         WHERE id IN (SELECT value FROM json_each(?1))",
    )?
    .execute([ids_json])?;
    Ok(processed_ids.len())
}
