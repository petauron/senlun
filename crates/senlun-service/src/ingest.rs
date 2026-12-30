//! Bounded single-database group commit for agent ingestion (100% writes to
//! `senlun.metrics.db`, 0 writes to `senlun.db`, no synchronous flush on ingest path).

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use senlun_protocol::{CompactSystemSnapshot, HostProfile, ProbeBatch, SystemSnapshot};
use serde_json::json;
use tokio::sync::{Mutex, Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};
use uuid::Uuid;

use crate::{
    ApiError, HANDLER_TIMEOUT,
    control::{NodeOptions, ProbeDefinition, integer, unsigned},
    map_storage_error,
    snapshot_validation::SnapshotMetrics,
    storage::{Storage, StorageError, hash_token, to_i64, unix_time_ms},
};

pub(crate) const QUEUE_CAPACITY: usize = 512;
const MAX_BATCH: usize = 128;
const MAX_BATCH_DELAY: Duration = Duration::from_millis(250);
const MIN_SNAPSHOT_SPACING_MS: i64 = 950;
const DEDUP_WINDOW_MS: i64 = 660_000;
const KIND_SNAPSHOT: i64 = 1;
const KIND_PROBE: i64 = 2;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IngestOutcome {
    Inserted,
    Deduplicated,
    ProbesAccepted,
}

pub(crate) enum Input {
    Snapshot {
        token_hash: String,
        snapshot: Box<SystemSnapshot>,
        received_at: u64,
    },
    Compact {
        token_hash: String,
        snapshot: Box<CompactSystemSnapshot>,
        received_at: u64,
    },
    Probes {
        token: String,
        batch: ProbeBatch,
        received_at: u64,
    },
}

impl Input {
    fn set_received_at(&mut self, ts: u64) {
        match self {
            Self::Snapshot { received_at, .. }
            | Self::Compact { received_at, .. }
            | Self::Probes { received_at, .. } => *received_at = ts,
        }
    }
}

struct Pending {
    input: Input,
    reply: oneshot::Sender<Result<IngestOutcome, ApiError>>,
}

pub(crate) struct Ingestor {
    sender: Mutex<Option<mpsc::Sender<Pending>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    peak_queue_depth: AtomicUsize,
}

impl Ingestor {
    pub(crate) fn start(storage: Arc<Storage>, flush_notify: Arc<Notify>) -> Self {
        Self::start_with_clock(
            storage,
            flush_notify,
            Arc::new(|| unix_time_ms().unwrap_or(0)),
        )
    }

    pub(crate) fn start_with_clock(
        storage: Arc<Storage>,
        flush_notify: Arc<Notify>,
        wall_clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        const MAX_TRACKED_NODES: usize = 2_048;
        let (sender, mut receiver) = mpsc::channel::<Pending>(QUEUE_CAPACITY);
        let worker = tokio::spawn(async move {
            // Separate per-node monotonic `Instant` rate-limiting spacing from business
            // wall-clock `received_at_ms`. Wall-clock timestamps never drift permanently
            // ahead of real time across NTP rollbacks or restarts.
            let mut last_snapshot_instant: HashMap<String, Instant> = HashMap::new();
            let mut last_notified_minute: u64 = 0;
            while let Some(first) = receiver.recv().await {
                let mut pending = Vec::with_capacity(MAX_BATCH);
                pending.push(first);
                let deadline = Instant::now() + MAX_BATCH_DELAY;
                while pending.len() < MAX_BATCH {
                    match timeout_at(deadline, receiver.recv()).await {
                        Ok(Some(item)) => pending.push(item),
                        Ok(None) | Err(_) => break,
                    }
                }
                let batch_now = (wall_clock)();
                let now_inst = Instant::now();
                let mut rollback_spacing_limited = Vec::with_capacity(pending.len());
                for item in &mut pending {
                    item.input.set_received_at(batch_now);
                    let limited = match &item.input {
                        Input::Snapshot { token_hash, .. } | Input::Compact { token_hash, .. } => {
                            last_snapshot_instant.get(token_hash).is_some_and(|prev| {
                                now_inst.saturating_duration_since(*prev)
                                    < Duration::from_millis(
                                        u64::try_from(MIN_SNAPSHOT_SPACING_MS).unwrap_or(950),
                                    )
                            })
                        }
                        Input::Probes { .. } => false,
                    };
                    rollback_spacing_limited.push(limited);
                }

                let storage = Arc::clone(&storage);
                let token_keys: Vec<Option<String>> = pending
                    .iter()
                    .map(|p| match &p.input {
                        Input::Snapshot { token_hash, .. } | Input::Compact { token_hash, .. } => {
                            Some(token_hash.clone())
                        }
                        Input::Probes { .. } => None,
                    })
                    .collect();
                let blocking = tokio::task::spawn_blocking(move || {
                    let inputs: Vec<&Input> = pending.iter().map(|p| &p.input).collect();
                    let outcome =
                        storage.ingest_batch_with_spacing(&inputs, &rollback_spacing_limited, true);
                    let mut accepted_indices = Vec::new();
                    match outcome {
                        Ok(results) => {
                            for (idx, (item, result)) in
                                pending.into_iter().zip(results).enumerate()
                            {
                                if matches!(result, Ok(IngestOutcome::Inserted)) {
                                    accepted_indices.push(idx);
                                }
                                let _ = item.reply.send(result.map_err(map_storage_error));
                            }
                        }
                        Err(error) => {
                            let error = map_storage_error(error);
                            for item in pending {
                                let _ = item.reply.send(Err(error.clone()));
                            }
                        }
                    }
                    accepted_indices
                })
                .await;
                match blocking {
                    Ok(accepted_indices) => {
                        if last_snapshot_instant.len() >= MAX_TRACKED_NODES {
                            last_snapshot_instant.clear();
                        }
                        for idx in accepted_indices {
                            if let Some(Some(th)) = token_keys.get(idx) {
                                last_snapshot_instant.insert(th.clone(), now_inst);
                            }
                        }
                        let cur_minute = batch_now / 60_000;
                        if cur_minute != last_notified_minute {
                            last_notified_minute = cur_minute;
                            flush_notify.notify_one();
                        }
                    }
                    Err(_) => {
                        tracing::error!("ingestion database worker failed");
                    }
                }
            }
        });
        Self {
            sender: Mutex::new(Some(sender)),
            worker: Mutex::new(Some(worker)),
            peak_queue_depth: AtomicUsize::new(0),
        }
    }

    pub(crate) fn peak_queue_depth(&self) -> usize {
        self.peak_queue_depth.load(Ordering::Relaxed)
    }

    pub(crate) async fn submit(&self, input: Input) -> Result<IngestOutcome, ApiError> {
        let sender = {
            let guard = self.sender.lock().await;
            guard
                .clone()
                .ok_or_else(|| ApiError::unavailable("ingestion worker is shutting down"))?
        };
        let (reply, response) = oneshot::channel();
        sender
            .try_send(Pending { input, reply })
            .map_err(|_| ApiError::unavailable("ingestion queue is unavailable or full"))?;
        let depth = QUEUE_CAPACITY.saturating_sub(sender.capacity());
        self.peak_queue_depth.fetch_max(depth, Ordering::Relaxed);
        timeout(HANDLER_TIMEOUT, response)
            .await
            .map_err(|_| ApiError::unavailable("ingestion commit timed out"))?
            .map_err(|_| ApiError::unavailable("ingestion worker is unavailable"))?
    }

    /// Closes the ingestion channel and waits for every accepted batch to commit durably.
    pub(crate) async fn shutdown_and_drain(&self) {
        {
            let mut sender = self.sender.lock().await;
            sender.take();
        }
        let handle = {
            let mut worker = self.worker.lock().await;
            worker.take()
        };
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }
}

struct AuthNodeContext {
    node_id: String,
    enrolled_name: String,
    options: Option<NodeOptions>,
}

impl Storage {
    /// Group-commits a batch of snapshots/probes strictly into `senlun.metrics.db`.
    /// Under `LOCK_SH`, reads authoritative auth/options/probe definitions from
    /// `main_readers` (zero writes to `main`), then commits `metrics_writer` with
    /// per-item savepoints. Never runs synchronous `flush` on the heartbeat path.
    #[cfg(test)]
    pub(crate) fn ingest_batch(
        &self,
        inputs: &[&Input],
    ) -> Result<Vec<Result<IngestOutcome, StorageError>>, StorageError> {
        let no_spacing = vec![false; inputs.len()];
        self.ingest_batch_with_spacing(inputs, &no_spacing, false)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn ingest_batch_with_spacing(
        &self,
        inputs: &[&Input],
        rollback_spacing_limited: &[bool],
        enforce_same_batch_spacing: bool,
    ) -> Result<Vec<Result<IngestOutcome, StorageError>>, StorageError> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let lock = self.acquire_shared_lock()?;
        let mut metrics_w = self.metrics_writer(&lock)?;

        // Collect all distinct token hashes and check whether probes exist in batch.
        let mut token_hashes = HashSet::new();
        let mut has_probes = false;
        for input in inputs {
            match input {
                Input::Snapshot { token_hash, .. } | Input::Compact { token_hash, .. } => {
                    token_hashes.insert(token_hash.clone());
                }
                Input::Probes { token, .. } => {
                    token_hashes.insert(hash_token(token));
                    has_probes = true;
                }
            }
        }

        // Short read-only lookup on `main_readers` under `LOCK_SH` (mutually excluded from
        // `LOCK_EX` delete/revoke/rotate/probe/options updates!).
        let (auth_map, probe_tasks) = {
            let main_r = self.main_reader()?;
            let mut map = HashMap::with_capacity(token_hashes.len());
            let mut stmt = main_r.prepare_cached(
                "SELECT id, enrolled_name FROM nodes
                 WHERE token_hash = ?1 AND disabled_at_ms IS NULL",
            )?;
            for th in token_hashes {
                if let Some((node_id, enrolled_name)) = stmt
                    .query_row([&th], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .optional()?
                {
                    let options = crate::control::options_or_none(&main_r, &node_id)?;
                    map.insert(
                        th,
                        AuthNodeContext {
                            node_id,
                            enrolled_name,
                            options,
                        },
                    );
                }
            }
            let tasks = if has_probes {
                Some(crate::control::list_probe_tasks(&main_r)?)
            } else {
                None
            };
            (map, tasks)
        };

        let tx = metrics_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut results = Vec::with_capacity(inputs.len());
        let mut inserted_nodes: HashSet<&str> = HashSet::new();

        for (idx, input) in inputs.iter().enumerate() {
            let base_spacing_limited = rollback_spacing_limited.get(idx).copied().unwrap_or(false);
            tx.execute_batch("SAVEPOINT ingest_item")?;
            let mut inserted_node_id: Option<&str> = None;
            let result = match input {
                Input::Snapshot {
                    token_hash,
                    snapshot,
                    received_at,
                } => match auth_map.get(token_hash) {
                    Some(ctx) => {
                        let spacing_limited = base_spacing_limited
                            || (enforce_same_batch_spacing
                                && inserted_nodes.contains(ctx.node_id.as_str()));
                        let res =
                            ingest_snapshot_tx(&tx, ctx, snapshot, *received_at, spacing_limited);
                        if matches!(res, Ok(IngestOutcome::Inserted)) {
                            inserted_node_id = Some(ctx.node_id.as_str());
                        }
                        res
                    }
                    None => Err(StorageError::Unauthorized),
                },
                Input::Compact {
                    token_hash,
                    snapshot,
                    received_at,
                } => match auth_map.get(token_hash) {
                    Some(ctx) => {
                        let spacing_limited = base_spacing_limited
                            || (enforce_same_batch_spacing
                                && inserted_nodes.contains(ctx.node_id.as_str()));
                        let res = expand_and_ingest_compact(
                            &tx,
                            ctx,
                            snapshot,
                            *received_at,
                            spacing_limited,
                        );
                        if matches!(res, Ok(IngestOutcome::Inserted)) {
                            inserted_node_id = Some(ctx.node_id.as_str());
                        }
                        res
                    }
                    None => Err(StorageError::Unauthorized),
                },
                Input::Probes {
                    token,
                    batch,
                    received_at,
                } => {
                    let th = hash_token(token);
                    match auth_map.get(&th) {
                        Some(ctx) => ingest_probes_tx(
                            &tx,
                            &ctx.node_id,
                            batch,
                            *received_at,
                            probe_tasks.as_deref().unwrap_or(&[]),
                        )
                        .map(|()| IngestOutcome::ProbesAccepted),
                        None => Err(StorageError::Unauthorized),
                    }
                }
            };
            match result {
                Ok(outcome) => {
                    tx.execute_batch("RELEASE ingest_item")?;
                    if let Some(nid) = inserted_node_id {
                        inserted_nodes.insert(nid);
                    }
                    results.push(Ok(outcome));
                }
                Err(error @ StorageError::Database(_)) => return Err(error),
                Err(error) => {
                    tx.execute_batch("ROLLBACK TO ingest_item; RELEASE ingest_item")?;
                    results.push(Err(error));
                }
            }
        }

        if !inserted_nodes.is_empty() {
            crate::storage::crash_sync("ingest_mid_group_commit");
        }
        tx.commit()?;
        Ok(results)
    }

    #[cfg(test)]
    pub(crate) fn ingest(
        &self,
        token_hash: &str,
        snapshot: &SystemSnapshot,
        received_at: u64,
    ) -> Result<(), StorageError> {
        self.ingest_batch(&[&Input::Snapshot {
            token_hash: token_hash.into(),
            snapshot: Box::new(snapshot.clone()),
            received_at,
        }])?
        .remove(0)
        .map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn ingest_probes(
        &self,
        token: &str,
        batch: &ProbeBatch,
        received_at: u64,
    ) -> Result<(), StorageError> {
        self.ingest_batch(&[&Input::Probes {
            token: token.into(),
            batch: batch.clone(),
            received_at,
        }])?
        .remove(0)
        .map(|_| ())
    }
}

fn expand_and_ingest_compact(
    tx: &Connection,
    ctx: &AuthNodeContext,
    compact: &CompactSystemSnapshot,
    received_at: u64,
    rollback_spacing_limited: bool,
) -> Result<IngestOutcome, StorageError> {
    let row: Option<(Option<String>, HostProfile)> = tx
        .prepare_cached(
            "SELECT host_profile_hash, host_name, agent_version, operating_system,
                    kernel_version, architecture, cpu_name, cpu_cores, virtualization,
                    region, node_group
             FROM node_live_state WHERE node_id = ?1",
        )?
        .query_row([&ctx.node_id], |row| {
            Ok((
                row.get(0)?,
                HostProfile {
                    host_name: row.get(1)?,
                    agent_version: row.get(2)?,
                    operating_system: row.get(3)?,
                    kernel_version: row.get(4)?,
                    architecture: row.get(5)?,
                    cpu_name: row.get(6)?,
                    cpu_cores: row.get(7)?,
                    virtualization: row.get(8)?,
                    region: row.get(9)?,
                    group: row.get(10)?,
                },
            ))
        })
        .optional()?;
    let Some((stored_hash, profile)) = row else {
        return Err(StorageError::Conflict("host profile mismatch"));
    };
    if stored_hash.as_deref() != Some(compact.host_profile_hash.as_str())
        || profile.operating_system.is_empty()
        || profile.hash() != compact.host_profile_hash
    {
        return Err(StorageError::Conflict("host profile mismatch"));
    }
    let full = compact.clone().into_full(profile);
    crate::validate_snapshot_profile(&full)
        .map_err(|_| StorageError::InvalidInput("invalid snapshot"))?;
    ingest_snapshot_tx(tx, ctx, &full, received_at, rollback_spacing_limited)
}

struct ExistingLive {
    last_seen_at_ms: i64,
    last_sample_id: String,
    snapshot_bucket_ms: i64,
    snapshot_bucket_count: i64,
    host_profile_hash: Option<String>,
    host_name: String,
}

#[allow(clippy::too_many_lines)]
fn ingest_snapshot_tx(
    tx: &Connection,
    ctx: &AuthNodeContext,
    snapshot: &SystemSnapshot,
    received_at_ms: u64,
    rollback_spacing_limited: bool,
) -> Result<IngestOutcome, StorageError> {
    SnapshotMetrics::from(snapshot).validate_integers()?;
    if snapshot.cpu_cores == 0
        || snapshot.cpu_cores > 65_536
        || !snapshot.cpu_usage_percent.is_finite()
        || !(0.0..=100.0).contains(&snapshot.cpu_usage_percent)
        || !snapshot.load_one.is_finite()
        || !(0.0..=1_000_000.0).contains(&snapshot.load_one)
        || !snapshot.load_five.is_finite()
        || !(0.0..=1_000_000.0).contains(&snapshot.load_five)
        || !snapshot.load_fifteen.is_finite()
        || !(0.0..=1_000_000.0).contains(&snapshot.load_fifteen)
        || snapshot.memory_used_bytes > snapshot.memory_total_bytes
        || snapshot.swap_used_bytes > snapshot.swap_total_bytes
        || snapshot.disk_used_bytes > snapshot.disk_total_bytes
    {
        return Err(StorageError::InvalidInput("invalid snapshot telemetry"));
    }

    let extensions_json = json!({
        "tcp_connection_count": snapshot.tcp_connection_count,
        "udp_connection_count": snapshot.udp_connection_count,
        "gpus": snapshot.gpus
    })
    .to_string();
    if extensions_json.len() > 32_768 {
        return Err(StorageError::InvalidInput("snapshot extensions too large"));
    }

    let received_at = to_i64(received_at_ms)?;
    let bucket_ms = received_at / 60_000 * 60_000;
    let dedup_expires = bucket_ms.saturating_add(DEDUP_WINDOW_MS);

    let existing: Option<ExistingLive> = tx
        .prepare_cached(
            "SELECT last_seen_at_ms, last_sample_id, snapshot_bucket_ms, snapshot_bucket_count,
                    host_profile_hash, host_name
             FROM node_live_state WHERE node_id = ?1",
        )?
        .query_row([&ctx.node_id], |row| {
            Ok(ExistingLive {
                last_seen_at_ms: row.get(0)?,
                last_sample_id: row.get(1)?,
                snapshot_bucket_ms: row.get(2)?,
                snapshot_bucket_count: row.get(3)?,
                host_profile_hash: row.get(4)?,
                host_name: row.get(5)?,
            })
        })
        .optional()?;

    // 1. Deduplication chain: last_sample_id + recent_sample_ids + hot_snapshots unique key.
    if existing
        .as_ref()
        .is_some_and(|live| live.last_sample_id == snapshot.sample_id)
    {
        return Ok(IngestOutcome::Deduplicated);
    }
    let in_dedup: bool = tx
        .prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM recent_sample_ids
                WHERE node_id = ?1 AND kind = ?2 AND task_id = '' AND sample_id = ?3
             ) OR EXISTS(
                SELECT 1 FROM hot_snapshots
                WHERE node_id = ?1 AND sample_id = ?3
             )",
        )?
        .query_row(
            params![ctx.node_id, KIND_SNAPSHOT, snapshot.sample_id],
            |r| r.get(0),
        )?;
    if in_dedup {
        return Ok(IngestOutcome::Deduplicated);
    }

    // 2. Rate limiting: >= 950ms spacing & <= 64 samples per minute (strictly invariant
    //    even under backwards timestamps / NTP rollback so `save_snapshot` never sees > 64).
    let next_bucket_count = if let Some(live) = &existing {
        if received_at >= live.last_seen_at_ms
            && received_at.saturating_sub(live.last_seen_at_ms) < MIN_SNAPSHOT_SPACING_MS
        {
            return Err(StorageError::RateLimited);
        }
        if rollback_spacing_limited {
            return Err(StorageError::RateLimited);
        }
        if received_at >= live.last_seen_at_ms && live.snapshot_bucket_ms == bucket_ms {
            if live.snapshot_bucket_count >= 64 {
                return Err(StorageError::RateLimited);
            }
            live.snapshot_bucket_count + 1
        } else {
            // Whenever entering a different minute OR receiving a backwards timestamp
            // (`received_at < live.last_seen_at_ms`), compute the exact persisted +
            // unpersisted count in `bucket_ms` so the <= 64 invariant can never be breached.
            let exact_in_bucket: i64 = tx
                .prepare_cached(
                    "SELECT coalesce((SELECT samples FROM snapshot_minutes WHERE node_id = ?1 AND bucket_ms = ?2), 0)
                          + (SELECT count(*) FROM hot_snapshots WHERE node_id = ?1 AND persisted = 0
                             AND received_at_ms >= ?2 AND received_at_ms < ?2 + 60000)",
                )?
                .query_row(params![ctx.node_id, bucket_ms], |r| r.get(0))?;
            if exact_in_bucket >= 64 {
                return Err(StorageError::RateLimited);
            }
            exact_in_bucket + 1
        }
    } else {
        1
    };

    // 3. Optional HostProfile handling (`host_name = None` preserves previous host_name / falls back to enrolled_name).
    let (host_name, host_profile_hash) = match snapshot.host_profile() {
        Some(profile) => (profile.host_name.clone(), Some(profile.hash())),
        None => (
            existing
                .as_ref()
                .map_or_else(|| ctx.enrolled_name.clone(), |e| e.host_name.clone()),
            existing.as_ref().and_then(|e| e.host_profile_hash.clone()),
        ),
    };

    // 4. Insert durable hot snapshot + dedup entry.
    tx.prepare_cached(
        "INSERT INTO hot_snapshots (
            node_id, sample_id, collected_at_ms, received_at_ms, uptime_seconds,
            cpu_usage_percent, load_one, load_five, load_fifteen,
            memory_total_bytes, memory_used_bytes, swap_total_bytes, swap_used_bytes,
            disk_total_bytes, disk_used_bytes, net_rx_bps, net_tx_bps,
            net_total_rx_bytes, net_total_tx_bytes, process_count, extensions_json, persisted
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, 0
         )",
    )?
    .execute(params![
        ctx.node_id,
        snapshot.sample_id,
        to_i64(snapshot.collected_at_unix_ms)?,
        received_at,
        to_i64(snapshot.uptime_seconds)?,
        snapshot.cpu_usage_percent,
        snapshot.load_one,
        snapshot.load_five,
        snapshot.load_fifteen,
        to_i64(snapshot.memory_total_bytes)?,
        to_i64(snapshot.memory_used_bytes)?,
        to_i64(snapshot.swap_total_bytes)?,
        to_i64(snapshot.swap_used_bytes)?,
        to_i64(snapshot.disk_total_bytes)?,
        to_i64(snapshot.disk_used_bytes)?,
        to_i64(snapshot.network_receive_bytes_per_second)?,
        to_i64(snapshot.network_transmit_bytes_per_second)?,
        to_i64(snapshot.network_total_received_bytes)?,
        to_i64(snapshot.network_total_transmitted_bytes)?,
        snapshot.process_count.map(to_i64).transpose()?,
        extensions_json,
    ])?;

    tx.prepare_cached(
        "INSERT INTO recent_sample_ids(node_id, kind, task_id, sample_id, expires_at_ms)
         VALUES(?1, ?2, '', ?3, ?4)
         ON CONFLICT(node_id, kind, task_id, sample_id) DO UPDATE SET expires_at_ms = MAX(expires_at_ms, excluded.expires_at_ms)",
    )?
    .execute(params![
        ctx.node_id,
        KIND_SNAPSHOT,
        snapshot.sample_id,
        dedup_expires
    ])?;

    // 5. Upsert `node_live_state` in commit order (deduplication already ran above, so every
    //    `Inserted` snapshot is the newest authoritative live state even during NTP rollbacks).
    tx.prepare_cached(
        "INSERT INTO node_live_state (
            node_id, last_seen_at_ms, last_collected_at_ms, last_sample_id,
            snapshot_bucket_ms, snapshot_bucket_count,
            host_profile_hash, host_name, agent_version, operating_system,
            kernel_version, architecture, cpu_name, cpu_cores, virtualization,
            region, node_group, uptime_seconds, cpu_usage_percent,
            load_one, load_five, load_fifteen,
            memory_total_bytes, memory_used_bytes, swap_total_bytes, swap_used_bytes,
            disk_total_bytes, disk_used_bytes, net_rx_bps, net_tx_bps,
            net_total_rx_bytes, net_total_tx_bytes, process_count, extensions_json
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19,
            ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28,
            ?29, ?30, ?31, ?32, ?33, ?34
         )
         ON CONFLICT(node_id) DO UPDATE SET
            last_seen_at_ms = excluded.last_seen_at_ms,
            last_collected_at_ms = excluded.last_collected_at_ms,
            last_sample_id = excluded.last_sample_id,
            snapshot_bucket_ms = excluded.snapshot_bucket_ms,
            snapshot_bucket_count = excluded.snapshot_bucket_count,
            host_profile_hash = excluded.host_profile_hash,
            host_name = excluded.host_name,
            agent_version = excluded.agent_version,
            operating_system = excluded.operating_system,
            kernel_version = excluded.kernel_version,
            architecture = excluded.architecture,
            cpu_name = excluded.cpu_name,
            cpu_cores = excluded.cpu_cores,
            virtualization = excluded.virtualization,
            region = excluded.region,
            node_group = excluded.node_group,
            uptime_seconds = excluded.uptime_seconds,
            cpu_usage_percent = excluded.cpu_usage_percent,
            load_one = excluded.load_one,
            load_five = excluded.load_five,
            load_fifteen = excluded.load_fifteen,
            memory_total_bytes = excluded.memory_total_bytes,
            memory_used_bytes = excluded.memory_used_bytes,
            swap_total_bytes = excluded.swap_total_bytes,
            swap_used_bytes = excluded.swap_used_bytes,
            disk_total_bytes = excluded.disk_total_bytes,
            disk_used_bytes = excluded.disk_used_bytes,
            net_rx_bps = excluded.net_rx_bps,
            net_tx_bps = excluded.net_tx_bps,
            net_total_rx_bytes = excluded.net_total_rx_bytes,
            net_total_tx_bytes = excluded.net_total_tx_bytes,
            process_count = excluded.process_count,
            extensions_json = excluded.extensions_json",
    )?
    .execute(params![
        ctx.node_id,
        received_at,
        to_i64(snapshot.collected_at_unix_ms)?,
        snapshot.sample_id,
        bucket_ms,
        next_bucket_count,
        host_profile_hash,
        host_name,
        snapshot.agent_version,
        snapshot.operating_system,
        snapshot.kernel_version,
        snapshot.architecture,
        snapshot.cpu_name,
        snapshot.cpu_cores,
        snapshot.virtualization,
        snapshot.region,
        snapshot.group,
        to_i64(snapshot.uptime_seconds)?,
        snapshot.cpu_usage_percent,
        snapshot.load_one,
        snapshot.load_five,
        snapshot.load_fifteen,
        to_i64(snapshot.memory_total_bytes)?,
        to_i64(snapshot.memory_used_bytes)?,
        to_i64(snapshot.swap_total_bytes)?,
        to_i64(snapshot.swap_used_bytes)?,
        to_i64(snapshot.disk_total_bytes)?,
        to_i64(snapshot.disk_used_bytes)?,
        to_i64(snapshot.network_receive_bytes_per_second)?,
        to_i64(snapshot.network_transmit_bytes_per_second)?,
        to_i64(snapshot.network_total_received_bytes)?,
        to_i64(snapshot.network_total_transmitted_bytes)?,
        snapshot.process_count.map(to_i64).transpose()?,
        extensions_json,
    ])?;

    // 6. Advance raw monotonic traffic ledger (three-branch algorithm).
    crate::control::update_traffic(
        tx,
        &ctx.node_id,
        snapshot,
        received_at_ms,
        ctx.options.as_ref(),
    )?;

    Ok(IngestOutcome::Inserted)
}

#[allow(clippy::too_many_lines)]
fn ingest_probes_tx(
    tx: &Connection,
    node_id: &str,
    batch: &ProbeBatch,
    now_ms: u64,
    tasks: &[ProbeDefinition],
) -> Result<(), StorageError> {
    if batch.schema_version != 1 || batch.results.len() > 16 {
        return Err(StorageError::InvalidInput("invalid probe batch"));
    }
    let now = integer(now_ms);
    let bucket_ms = now / 60_000 * 60_000;
    let dedup_expires = bucket_ms.saturating_add(DEDUP_WINDOW_MS);

    for result in &batch.results {
        let task = tasks
            .iter()
            .find(|t| t.id == result.task_id && t.enabled && t.applies_to(node_id))
            .ok_or(StorageError::InvalidInput(
                "probe not assigned to this node",
            ))?;
        if Uuid::parse_str(&result.sample_id).is_err()
            || result.collected_at_unix_ms > i64::MAX as u64
            || result
                .latency_ms
                .is_some_and(|v| !v.is_finite() || v < 0.0 || v > 30_000.0)
            || result.success != result.latency_ms.is_some()
            || (result.success && result.error.is_some())
            || result.error.as_ref().is_some_and(|e| {
                ![
                    "timeout",
                    "dns",
                    "connect",
                    "http_status",
                    "response_read",
                    "response_too_large",
                    "unavailable",
                    "probe_failed",
                    "invalid_target",
                    "response_parse",
                ]
                .contains(&e.as_str())
            })
        {
            return Err(StorageError::InvalidInput("invalid probe result"));
        }

        let duplicate: bool = tx
            .prepare_cached(
                "SELECT EXISTS(
                    SELECT 1 FROM recent_sample_ids
                    WHERE node_id = ?1 AND kind = ?2 AND task_id = ?3 AND sample_id = ?4
                 ) OR EXISTS(
                    SELECT 1 FROM hot_probe_results
                    WHERE node_id = ?1 AND task_id = ?3 AND sample_id = ?4
                 )",
            )?
            .query_row(
                params![node_id, KIND_PROBE, result.task_id, result.sample_id],
                |r| r.get(0),
            )?;
        if duplicate {
            continue;
        }

        // Long-interval sliding window rate limit via `probe_last_received`:
        // Allows up to 2 results inside `(now - interval_ms, now]`, rejects the 3rd!
        let interval_ms = integer(task.interval_seconds.saturating_mul(1_000));
        let prev_state: Option<(Option<i64>, i64, i64, i64)> = tx
            .prepare_cached(
                "SELECT prev_received_at_ms, last_received_at_ms, bucket_ms, bucket_count
                 FROM probe_last_received WHERE node_id = ?1 AND task_id = ?2",
            )?
            .query_row(params![node_id, task.id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?;

        let (should_advance_watermark, sync_backdated_bucket, next_prev, next_bucket_count) =
            if let Some((prev_ts, last_ts, old_bucket, old_count)) = prev_state {
                let window_start = now.saturating_sub(interval_ms);
                if now < last_ts {
                    // Backwards timestamp (e.g. direct call under NTP rollback): check exact
                    // sliding window in `(window_start, now]` and exact bucket cap `< 32`
                    // without locking out probes behind a future `prev_ts` or regressing watermark.
                    let recent_in_window: i64 = tx
                        .prepare_cached(
                            "SELECT count(*) FROM hot_probe_results
                             WHERE node_id = ?1 AND task_id = ?2
                               AND received_at_ms > ?3 AND received_at_ms <= ?4",
                        )?
                        .query_row(params![node_id, task.id, window_start, now], |r| r.get(0))?;
                    if recent_in_window >= 2 {
                        return Err(StorageError::RateLimited);
                    }
                    let exact_in_bucket: i64 = tx
                        .prepare_cached(
                            "SELECT coalesce((SELECT samples FROM probe_minutes WHERE node_id = ?1 AND task_id = ?2 AND bucket_ms = ?3), 0)
                                  + (SELECT count(*) FROM hot_probe_results WHERE node_id = ?1 AND task_id = ?2
                                     AND persisted = 0 AND received_at_ms >= ?3 AND received_at_ms < ?3 + 60000)",
                        )?
                        .query_row(params![node_id, task.id, bucket_ms], |r| r.get(0))?;
                    if exact_in_bucket >= 32 {
                        return Err(StorageError::RateLimited);
                    }
                    (false, old_bucket == bucket_ms, prev_ts, exact_in_bucket + 1)
                } else {
                    if prev_ts.is_some_and(|p| p > window_start) {
                        return Err(StorageError::RateLimited);
                    }
                    let next_count = if old_bucket == bucket_ms {
                        if old_count >= 32 {
                            return Err(StorageError::RateLimited);
                        }
                        old_count + 1
                    } else {
                        let persisted_in_bucket: i64 = tx
                            .prepare_cached(
                                "SELECT coalesce((SELECT samples FROM probe_minutes WHERE node_id = ?1 AND task_id = ?2 AND bucket_ms = ?3), 0)
                                      + (SELECT count(*) FROM hot_probe_results WHERE node_id = ?1 AND task_id = ?2
                                         AND persisted = 0 AND received_at_ms >= ?3 AND received_at_ms < ?3 + 60000)",
                            )?
                            .query_row(params![node_id, task.id, bucket_ms], |r| r.get(0))?;
                        if persisted_in_bucket >= 32 {
                            return Err(StorageError::RateLimited);
                        }
                        persisted_in_bucket + 1
                    };
                    (true, false, Some(last_ts), next_count)
                }
            } else {
                (true, false, None, 1)
            };

        if should_advance_watermark {
            tx.prepare_cached(
                "INSERT INTO probe_last_received(
                    node_id, task_id, prev_received_at_ms, last_received_at_ms, bucket_ms, bucket_count
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(node_id, task_id) DO UPDATE SET
                    prev_received_at_ms = excluded.prev_received_at_ms,
                    last_received_at_ms = excluded.last_received_at_ms,
                    bucket_ms = excluded.bucket_ms,
                    bucket_count = excluded.bucket_count",
            )?
            .execute(params![
                node_id,
                task.id,
                next_prev,
                now,
                bucket_ms,
                next_bucket_count
            ])?;
        } else if sync_backdated_bucket {
            tx.prepare_cached(
                "UPDATE probe_last_received
                 SET bucket_count = ?3
                 WHERE node_id = ?1 AND task_id = ?2 AND bucket_ms = ?4",
            )?
            .execute(params![node_id, task.id, next_bucket_count, bucket_ms])?;
        }

        tx.prepare_cached(
            "INSERT INTO hot_probe_results(
                node_id, task_id, sample_id, collected_at_ms, received_at_ms,
                latency_ms, success, error, persisted
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
        )?
        .execute(params![
            node_id,
            result.task_id,
            result.sample_id,
            integer(result.collected_at_unix_ms),
            now,
            result.latency_ms,
            i64::from(result.success),
            result.error
        ])?;

        tx.prepare_cached(
            "INSERT INTO recent_sample_ids(node_id, kind, task_id, sample_id, expires_at_ms)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(node_id, kind, task_id, sample_id) DO UPDATE SET expires_at_ms = MAX(expires_at_ms, excluded.expires_at_ms)",
        )?
        .execute(params![
            node_id,
            KIND_PROBE,
            result.task_id,
            result.sample_id,
            dedup_expires
        ])?;
    }
    let _ = unsigned(now);
    Ok(())
}
