//! Control and metrics storage facade, lifecycle operations, and dashboard projections.

use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt::{self, Display, Formatter, Write as _},
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use senlun_protocol::{EnrollmentRequest, EnrollmentResponse};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::control::unsigned;

pub(crate) mod audit;
pub(crate) mod backup;
pub(crate) mod connections;
pub(crate) mod lifecycle;
pub(crate) mod metrics;
pub(crate) mod rollups;
pub(crate) mod schema;

pub(crate) use connections::{Storage, with_read_snapshot};

pub(crate) const RETENTION_PRUNE_BATCH_SIZE: usize = 10_000;

static CRASH_SYNC_HOOK: std::sync::OnceLock<fn(&'static str)> = std::sync::OnceLock::new();

/// Internal deterministic sync-point hook used exclusively by Rust integration tests
/// to pause real production code paths at exact crash boundaries before OS `SIGKILL`.
/// Never installed by the production `senlun-service` binary.
#[doc(hidden)]
pub fn install_crash_sync_hook(hook: fn(&'static str)) {
    let _ = CRASH_SYNC_HOOK.set(hook);
}

#[inline]
pub(crate) fn crash_sync(point: &'static str) {
    if let Some(hook) = CRASH_SYNC_HOOK.get() {
        hook(point);
    }
}

/// Service-local evidence for the currently authenticated monitoring credential.
#[derive(Debug, Serialize)]
pub struct NodeReportingRecord {
    pub node_id: String,
    pub observed_at_unix_ms: u64,
    pub rotated_at_unix_ms: Option<u64>,
    pub last_seen_at_unix_ms: Option<u64>,
}

#[derive(Debug)]
pub(crate) enum StorageError {
    Unauthorized,
    InvalidEnrollment,
    NodeLimit,
    RateLimited,
    NotFound,
    InvalidInput(&'static str),
    Conflict(&'static str),
    Busy(&'static str),
    Database(rusqlite::Error),
}

impl Display for StorageError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => formatter.write_str("unauthorized"),
            Self::InvalidEnrollment => formatter.write_str("invalid enrollment token"),
            Self::NodeLimit => formatter.write_str("node limit reached"),
            Self::RateLimited => formatter.write_str("snapshot rate limited"),
            Self::NotFound => formatter.write_str("record not found"),
            Self::InvalidInput(message) | Self::Conflict(message) | Self::Busy(message) => {
                formatter.write_str(message)
            }
            Self::Database(error) => write!(formatter, "database error: {error}"),
        }
    }
}

impl Error for StorageError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Debug, Serialize)]
pub struct EnrollmentSecret {
    pub id: String,
    pub token: String,
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Serialize)]
pub struct EnrollmentRecord {
    pub id: String,
    pub expires_at_unix_ms: u64,
    pub consumed_at_unix_ms: Option<u64>,
    pub node_id: Option<String>,
    pub node_active: bool,
}

/// Persisted revocation of the exact enrolled node.
#[derive(Debug, Serialize)]
pub struct NodeRetirementRecord {
    pub node_id: String,
    pub disabled_at_unix_ms: u64,
}

#[derive(Debug, Serialize)]
pub struct AuditEvent {
    pub happened_at_unix_ms: u64,
    pub action: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HistoryCoverage {
    pub requested_start_unix_ms: u64,
    pub requested_end_unix_ms: u64,
    pub actual_start_unix_ms: Option<u64>,
    pub actual_end_unix_ms: Option<u64>,
    pub source_points: u64,
    pub returned_points: usize,
    pub bucket_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_resolution_ms: Option<u64>,
    pub downsampled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HistorySeries {
    pub records: Vec<Value>,
    pub coverage: HistoryCoverage,
}

impl Storage {
    pub(crate) fn create_enrollment(
        &self,
        ttl_seconds: u64,
        now_ms: u64,
    ) -> Result<EnrollmentSecret, StorageError> {
        let lock = self.acquire_shared_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = Uuid::new_v4().to_string();
        let token = format!(
            "senlun_enroll_{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let expires_at = now_ms.saturating_add(ttl_seconds.saturating_mul(1_000));
        tx.execute(
            "INSERT INTO enrollment_tokens
                (id, token_hash, created_at_ms, expires_at_ms, revoked_at_ms, consumed_at_ms, node_id)
             VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL)",
            params![id, hash_token(&token), to_i64(now_ms)?, to_i64(expires_at)?],
        )?;
        audit::insert_audit_structured(
            &tx,
            now_ms,
            "enrollment.create",
            "administrator",
            "enrollment",
            &id,
            &json!({}),
        )?;
        tx.commit()?;
        Ok(EnrollmentSecret {
            id,
            token,
            expires_at_unix_ms: expires_at,
        })
    }

    pub(crate) fn inspect_enrollment(&self, id: &str) -> Result<EnrollmentRecord, StorageError> {
        let _lock = self.acquire_shared_lock()?;
        let db = self.main_reader()?;
        db.query_row(
            "SELECT e.id, e.expires_at_ms, e.consumed_at_ms, e.node_id,
                    n.id IS NOT NULL AND n.disabled_at_ms IS NULL
             FROM enrollment_tokens e LEFT JOIN nodes n ON n.id = e.node_id
             WHERE e.id = ?1",
            [id],
            |row| {
                Ok(EnrollmentRecord {
                    id: row.get(0)?,
                    expires_at_unix_ms: unsigned(row.get(1)?),
                    consumed_at_unix_ms: row.get::<_, Option<i64>>(2)?.map(unsigned),
                    node_id: row.get(3)?,
                    node_active: row.get(4)?,
                })
            },
        )
        .optional()?
        .ok_or(StorageError::NotFound)
    }

    pub(crate) fn revoke_enrollment(&self, id: &str, now_ms: u64) -> Result<(), StorageError> {
        let lock = self.acquire_shared_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = to_i64(now_ms)?;
        let changed = tx.execute(
            "UPDATE enrollment_tokens
             SET revoked_at_ms = COALESCE(revoked_at_ms, ?2),
                 expires_at_ms = CASE
                     WHEN ?2 < created_at_ms THEN created_at_ms
                     ELSE MIN(expires_at_ms, ?2)
                 END
             WHERE id = ?1 AND consumed_at_ms IS NULL",
            params![id, now],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        audit::insert_audit_structured(
            &tx,
            now_ms,
            "enrollment.revoke",
            "administrator",
            "enrollment",
            id,
            &json!({}),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn enroll(
        &self,
        request: &EnrollmentRequest,
        enrollment_token_hash: &str,
        max_nodes: u32,
        now_ms: u64,
    ) -> Result<EnrollmentResponse, StorageError> {
        let lock = self.acquire_shared_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let enrollment: Option<(String, i64, Option<i64>, Option<i64>)> = tx
            .query_row(
                "SELECT id, expires_at_ms, revoked_at_ms, consumed_at_ms
                 FROM enrollment_tokens WHERE token_hash = ?1",
                params![enrollment_token_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((enrollment_id, expires_at_ms, revoked_at_ms, consumed_at_ms)) = enrollment else {
            return Err(StorageError::InvalidEnrollment);
        };
        let now = to_i64(now_ms)?;
        // Strict `expires_at_ms > now` and `revoked_at_ms IS NULL` closes same-ms revoke races.
        if consumed_at_ms.is_some() || revoked_at_ms.is_some() || expires_at_ms <= now {
            return Err(StorageError::InvalidEnrollment);
        }
        let count: u32 = tx.query_row(
            "SELECT COUNT(*) FROM nodes WHERE disabled_at_ms IS NULL",
            [],
            |row| row.get(0),
        )?;
        if count >= max_nodes {
            return Err(StorageError::NodeLimit);
        }

        let node_id = Uuid::new_v4().to_string();
        let agent_token = new_agent_token();
        // Enroll inserts only `nodes` (never inserts an empty `node_options` row).
        tx.execute(
            "INSERT INTO nodes (
                id, token_hash, enrolled_name, enrolled_agent_version,
                enrolled_region, enrolled_group, config_revision,
                token_rotated_at_ms, created_at_ms, updated_at_ms, disabled_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, NULL, ?7, ?7, NULL)",
            params![
                node_id,
                hash_token(&agent_token),
                request.node_name,
                request.agent_version,
                request.region,
                request.group,
                now,
            ],
        )?;
        let consumed = tx.execute(
            "UPDATE enrollment_tokens
             SET consumed_at_ms = ?2, node_id = ?3
             WHERE id = ?1 AND consumed_at_ms IS NULL AND revoked_at_ms IS NULL AND expires_at_ms > ?2",
            params![enrollment_id, now, node_id],
        )?;
        if consumed != 1 {
            return Err(StorageError::InvalidEnrollment);
        }
        audit::insert_audit_structured(
            &tx,
            now_ms,
            "node.enroll",
            "agent",
            "node",
            &node_id,
            &json!({}),
        )?;
        tx.commit()?;

        Ok(EnrollmentResponse {
            node_id,
            agent_token,
        })
    }

    pub(crate) fn rotate_node_token(
        &self,
        node_id: &str,
        now_ms: u64,
    ) -> Result<String, StorageError> {
        let lock = self.acquire_exclusive_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let token = new_agent_token();
        let now = to_i64(now_ms)?;
        let changed = tx.execute(
            "UPDATE nodes
             SET token_hash = ?2, token_rotated_at_ms = ?3, updated_at_ms = ?3
             WHERE id = ?1 AND disabled_at_ms IS NULL",
            params![node_id, hash_token(&token), now],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        audit::insert_audit_structured(
            &tx,
            now_ms,
            "node.token.rotate",
            "administrator",
            "node",
            node_id,
            &json!({}),
        )?;
        tx.commit()?;
        Ok(token)
    }

    pub(crate) fn inspect_node_reporting(
        &self,
        node_id: &str,
        token: &str,
        now_ms: u64,
    ) -> Result<NodeReportingRecord, StorageError> {
        let lock = self.acquire_shared_lock()?;
        let main_r = self.main_reader()?;
        let rotated_at: Option<Option<i64>> = main_r
            .query_row(
                "SELECT token_rotated_at_ms FROM nodes
                 WHERE id = ?1 AND token_hash = ?2 AND disabled_at_ms IS NULL",
                params![node_id, hash_token(token)],
                |row| row.get(0),
            )
            .optional()?;
        let Some(rotated_at) = rotated_at else {
            return Err(StorageError::Unauthorized);
        };
        drop(main_r);
        let metrics_r = self.metrics_reader()?;
        let last_seen: Option<i64> = metrics_r
            .query_row(
                "SELECT last_seen_at_ms FROM node_live_state WHERE node_id = ?1",
                params![node_id],
                |row| row.get(0),
            )
            .optional()?;
        drop(metrics_r);
        drop(lock);
        Ok(NodeReportingRecord {
            node_id: node_id.to_owned(),
            observed_at_unix_ms: now_ms,
            rotated_at_unix_ms: rotated_at.map(unsigned),
            last_seen_at_unix_ms: last_seen.map(unsigned),
        })
    }

    pub(crate) fn retire_enrollments(
        &self,
        ids: &[String],
        now_ms: u64,
    ) -> Result<NodeRetirementRecord, StorageError> {
        if ids.is_empty() || ids.len() > 64 {
            return Err(StorageError::Unauthorized);
        }
        let unique: HashSet<_> = ids.iter().collect();
        if unique.len() != ids.len() || ids.iter().any(|id| Uuid::parse_str(id).is_err()) {
            return Err(StorageError::Unauthorized);
        }
        let lock = self.acquire_exclusive_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut node_id = None;
        for id in ids {
            let (consumed, owner, exists): (Option<i64>, Option<String>, bool) = tx
                .query_row(
                    "SELECT e.consumed_at_ms, e.node_id, n.id IS NOT NULL
                     FROM enrollment_tokens e LEFT JOIN nodes n ON n.id = e.node_id
                     WHERE e.id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?
                .ok_or(StorageError::NotFound)?;
            if consumed.is_none() && owner.is_none() {
                continue;
            }
            let owner = owner.filter(|_| consumed.is_some() && exists);
            if owner.is_none() || node_id.is_some() && node_id != owner {
                return Err(StorageError::Unauthorized);
            }
            node_id = owner;
        }
        let node_id = node_id.ok_or(StorageError::Unauthorized)?;
        let now = to_i64(now_ms)?;
        for id in ids {
            let changed = tx.execute(
                "UPDATE enrollment_tokens
                 SET revoked_at_ms = COALESCE(revoked_at_ms, ?2),
                     expires_at_ms = CASE
                         WHEN ?2 < created_at_ms THEN created_at_ms
                         ELSE MIN(expires_at_ms, ?2)
                     END
                 WHERE id = ?1 AND consumed_at_ms IS NULL AND revoked_at_ms IS NULL",
                params![id, now],
            )?;
            if changed != 0 {
                audit::insert_audit_structured(
                    &tx,
                    now_ms,
                    "enrollment.revoke",
                    "administrator",
                    "enrollment",
                    id,
                    &json!({}),
                )?;
            }
        }
        Self::revoke_node_in(&tx, &node_id, now_ms)?;
        let disabled_at: i64 = tx.query_row(
            "SELECT disabled_at_ms FROM nodes WHERE id = ?1 AND disabled_at_ms IS NOT NULL",
            [&node_id],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok(NodeRetirementRecord {
            node_id,
            disabled_at_unix_ms: unsigned(disabled_at),
        })
    }

    pub(crate) fn revoke_node(&self, node_id: &str, now_ms: u64) -> Result<(), StorageError> {
        let lock = self.acquire_exclusive_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::revoke_node_in(&tx, node_id, now_ms)? {
            return Err(StorageError::NotFound);
        }
        tx.commit()?;
        Ok(())
    }

    fn revoke_node_in(
        tx: &Transaction<'_>,
        node_id: &str,
        now_ms: u64,
    ) -> Result<bool, StorageError> {
        let now = to_i64(now_ms)?;
        let changed = tx.execute(
            "UPDATE nodes
             SET disabled_at_ms = ?2, token_hash = ?3, updated_at_ms = ?2
             WHERE id = ?1 AND disabled_at_ms IS NULL",
            params![
                node_id,
                now,
                hash_token(&format!("revoked-{}", Uuid::new_v4()))
            ],
        )?;
        if changed != 0 {
            // Immediately stop queued webhook alerts, resolve incidents, and release ip_unlock slots.
            tx.execute(
                "DELETE FROM alert_deliveries
                 WHERE incident_id IN (SELECT id FROM alert_incidents WHERE node_id = ?1)",
                [node_id],
            )?;
            tx.execute(
                "UPDATE alert_incidents
                 SET status = CASE WHEN status = 'superseded' THEN 'superseded' ELSE 'resolved' END,
                     updated_at_ms = ?2,
                     firing_notified = 0,
                     recovery_pending = 0
                 WHERE node_id = ?1 AND (status NOT IN ('resolved', 'superseded') OR firing_notified != 0 OR recovery_pending != 0)",
                params![node_id, now],
            )?;
            tx.execute(
                "UPDATE ip_unlock_checks
                 SET state = 'failed', error = 'node_revoked', finished_at_ms = ?2
                 WHERE node_id = ?1 AND state IN ('pending', 'running')",
                params![node_id, now],
            )?;
            audit::insert_audit_structured(
                tx,
                now_ms,
                "node.revoke",
                "administrator",
                "node",
                node_id,
                &json!({}),
            )?;
        }
        Ok(changed != 0)
    }

    pub(crate) fn delete_node(&self, node_id: &str, now_ms: u64) -> Result<(), StorageError> {
        let lock = self.acquire_exclusive_lock()?;
        // Stage 1: Authoritative control-plane deletion (cascades 7 direct + 1 indirect table + SET NULL).
        {
            let mut main_w = self.main_writer(&lock)?;
            let tx = main_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute("DELETE FROM nodes WHERE id = ?1", params![node_id])?;
            if changed == 0 {
                return Err(StorageError::NotFound);
            }
            crate::control::disable_empty_selected_scopes(&tx, now_ms)?;
            audit::insert_audit_structured(
                &tx,
                now_ms,
                "node.delete",
                "administrator",
                "node",
                node_id,
                &json!({}),
            )?;
            tx.commit()?;
        }
        crash_sync("delete_after_stage1");
        // Stage 2: Metrics cleanup under the same `LOCK_EX` (reconcile_orphans retries if crashed).
        {
            let mut metrics_w = self.metrics_writer(&lock)?;
            metrics::delete_node_metrics(&mut metrics_w, node_id)?;
        }
        Ok(())
    }

    pub(crate) fn audit_events(&self, limit: u32) -> Result<Vec<AuditEvent>, StorageError> {
        let _lock = self.acquire_shared_lock()?;
        let db = self.main_reader()?;
        audit::query_recent(&db, limit)
    }

    /// Active-page dual-watermark + row/age audit pruning that releases `main_writer` and
    /// `LOCK_SH` after EVERY short batch (250 oldest rows / 100 age rows; shared per-tick
    /// budget of at most 40 oldest batches = 10,000 rows + 100 age rows) so concurrent HTTP
    /// writes never stall behind multi-batch maintenance loops.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn maintain_audit_capacity(
        &self,
        max_rows: u64,
        cutoff_ms: Option<u64>,
    ) -> Result<audit::AuditTrimOutcome, StorageError> {
        let mut outcome = audit::AuditTrimOutcome::default();

        // 1. Optional age-based trim (1 short batch of <= 100 rows; off-lock PASSIVE checkpoint).
        if let Some(cutoff) = cutoff_ms {
            let deleted = {
                let lock = self.acquire_shared_lock()?;
                let deleted = {
                    let mut main_w = self.main_writer(&lock)?;
                    audit::trim_age_one_batch(&mut main_w, cutoff)?
                };
                if deleted > 0 {
                    self.checkpoint_control_passive(&lock);
                }
                deleted
            };
            outcome.deleted_rows = outcome.deleted_rows.saturating_add(deleted);
            if i64::try_from(deleted).unwrap_or(0) >= audit::AUDIT_AGE_PRUNE_BATCH_ROWS {
                outcome.continue_trimming = true;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        // Shared per-tick batch budget across soft-cap and active-page watermark loops
        // (at most `MAX_AUDIT_PRUNE_BATCHES_PER_TICK * AUDIT_PRUNE_BATCH_ROWS` = 10,000 rows + 100 age rows).
        let mut remaining_batches = audit::MAX_AUDIT_PRUNE_BATCHES_PER_TICK;

        // 2. Soft row-count cap trim (yields `main_writer` and runs off-lock PASSIVE checkpoint
        //    after every 3rd batch so concurrent HTTP writes never hit synchronous autocheckpoint).
        //    Row counting runs in bounded 100k-row index slices under short `LOCK_SH` windows so
        //    concurrent `LOCK_EX` admin writes never stall behind a full 1M-row index scan.
        let max_rows_i64 = i64::try_from(max_rows).unwrap_or(i64::MAX);
        let budget_rows = i64::try_from(remaining_batches)
            .unwrap_or(40)
            .saturating_mul(audit::AUDIT_PRUNE_BATCH_ROWS);
        let total_rows = {
            let span = {
                let _lock = self.acquire_shared_lock()?;
                let main_r = self.main_reader()?;
                audit::audit_id_span(&main_r)?
            };
            if span <= max_rows_i64 {
                span
            } else {
                let stop_at = max_rows_i64.saturating_add(budget_rows);
                let mut counted = 0_i64;
                let mut cursor = None;
                loop {
                    let (slice_rows, next) = {
                        let _lock = self.acquire_shared_lock()?;
                        let main_r = self.main_reader()?;
                        audit::count_audit_slice(&main_r, cursor, 100_000)?
                    };
                    counted = counted.saturating_add(slice_rows);
                    if next.is_none() || counted >= stop_at {
                        break;
                    }
                    cursor = next;
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                counted
            }
        };
        if total_rows > max_rows_i64 {
            let mut to_trim = total_rows - max_rows_i64;
            let mut batch_idx = 0usize;
            while remaining_batches > 0 && to_trim > 0 {
                remaining_batches -= 1;
                batch_idx += 1;
                let batch = to_trim.min(audit::AUDIT_PRUNE_BATCH_ROWS);
                let deleted = {
                    let lock = self.acquire_shared_lock()?;
                    let deleted = {
                        let mut main_w = self.main_writer(&lock)?;
                        audit::trim_oldest_one_batch(&mut main_w, batch)?
                    };
                    if deleted > 0 && batch_idx.is_multiple_of(3) {
                        self.checkpoint_control_passive(&lock);
                    }
                    deleted
                };
                if deleted == 0 {
                    break;
                }
                outcome.deleted_rows = outcome.deleted_rows.saturating_add(deleted);
                to_trim = to_trim.saturating_sub(i64::try_from(deleted).unwrap_or(i64::MAX));
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if to_trim > 0 {
                outcome.continue_trimming = true;
            }
        }

        // 3. Active-page dual-watermark emergency trim (70% trigger -> persistent drain to 55%).
        let (active_pages, max_pages) = {
            let lock = self.acquire_shared_lock()?;
            let main_w = self.main_writer(&lock)?;
            audit::active_page_stats(&main_w)?
        };
        let target_pages = max_pages.saturating_mul(55) / 100;
        let mut draining = self.audit_watermark_draining();
        if max_pages > 0 && active_pages.saturating_mul(100) >= max_pages.saturating_mul(70) {
            draining = true;
        }
        if max_pages > 0 && draining {
            if active_pages <= target_pages {
                draining = false;
            } else {
                let mut batch_idx = 0usize;
                while remaining_batches > 0 {
                    remaining_batches -= 1;
                    batch_idx += 1;
                    let (current_active, deleted) = {
                        let lock = self.acquire_shared_lock()?;
                        let (cur, del) = {
                            let mut main_w = self.main_writer(&lock)?;
                            let (cur, _) = audit::active_page_stats(&main_w)?;
                            if cur <= target_pages {
                                (cur, usize::MAX)
                            } else {
                                let del = audit::trim_oldest_one_batch(
                                    &mut main_w,
                                    audit::AUDIT_PRUNE_BATCH_ROWS,
                                )?;
                                (cur, del)
                            }
                        };
                        if del > 0 && del != usize::MAX && batch_idx.is_multiple_of(3) {
                            self.checkpoint_control_passive(&lock);
                        }
                        (cur, del)
                    };
                    if deleted == usize::MAX {
                        draining = false;
                        break;
                    }
                    if deleted == 0 {
                        outcome.zero_progress = true;
                        draining = false;
                        tracing::warn!(
                            active_pages = current_active,
                            max_pages,
                            "audit_trim_zero_progress: main database exceeds watermark with no audit rows remaining"
                        );
                        break;
                    }
                    outcome.deleted_rows = outcome.deleted_rows.saturating_add(deleted);
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                if draining {
                    let (current_active, _) = {
                        let lock = self.acquire_shared_lock()?;
                        let main_w = self.main_writer(&lock)?;
                        audit::active_page_stats(&main_w)?
                    };
                    if current_active <= target_pages {
                        draining = false;
                    } else {
                        outcome.continue_trimming = true;
                    }
                }
            }
        }
        self.set_audit_watermark_draining(draining);

        Ok(outcome)
    }

    /// Runs a non-blocking `PRAGMA wal_checkpoint(PASSIVE)` on a short-lived connection
    /// completely outside `main_writer` (while `LOCK_SH` prevents generation switches) so
    /// WAL frames produced by audit pruning are drained without stalling concurrent writers.
    fn checkpoint_control_passive(&self, _lock: &lifecycle::SharedLifecycleGuard) {
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if let Ok(conn) = Connection::open_with_flags(self.control_path(), flags) {
            let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        }
    }

    pub(crate) fn prune_expired(
        &self,
        now_ms: u64,
        retention_days: u32,
    ) -> Result<(usize, bool), StorageError> {
        let cutoff_ms = now_ms.saturating_sub(u64::from(retention_days) * 86_400_000);
        let cutoff = to_i64(cutoff_ms)?;
        let metrics_removed = {
            let lock = self.acquire_shared_lock()?;
            let mut metrics_w = self.metrics_writer(&lock)?;
            let tx = metrics_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Never delete unpersisted (`persisted = 0`) hot rows; flush first if overdue.
            let archived_removed = rollups::tiers::prune(&tx, cutoff_ms)?;
            let snap_min_removed = tx.execute(
                "DELETE FROM snapshot_minutes WHERE id IN (
                    SELECT id FROM snapshot_minutes
                    WHERE bucket_ms <= ?1 - 60000
                    ORDER BY bucket_ms LIMIT 10000
                 )",
                [cutoff],
            )?;
            let probe_min_removed = tx.execute(
                "DELETE FROM probe_minutes WHERE id IN (
                    SELECT id FROM probe_minutes
                    WHERE bucket_ms <= ?1 - 60000
                    ORDER BY bucket_ms LIMIT 10000
                 )",
                [cutoff],
            )?;
            let hot_removed = rollups::prune_hot_and_dedup_chunk(&tx, now_ms)?;
            tx.commit()?;
            archived_removed
                .saturating_add(snap_min_removed)
                .saturating_add(probe_min_removed)
                .saturating_add(hot_removed)
        };

        // Enforce active-page dual-watermark audit retention on `main` using validated env bounds.
        let max_audit_rows = audit::parse_audit_max_rows()
            .map_err(|_| StorageError::InvalidInput("invalid SENLUN_AUDIT_MAX_ROWS"))?;
        let audit_cutoff = audit::parse_audit_retention_days()
            .map_err(|_| StorageError::InvalidInput("invalid SENLUN_AUDIT_RETENTION_DAYS"))?
            .map(|days| now_ms.saturating_sub(days.saturating_mul(86_400_000)));
        let audit_outcome = self.maintain_audit_capacity(max_audit_rows, audit_cutoff)?;

        Ok((metrics_removed, audit_outcome.continue_trimming))
    }

    pub(crate) fn compact_history(&self, now_ms: u64) -> Result<bool, StorageError> {
        let lock = self.acquire_shared_lock()?;
        let mut metrics_w = self.metrics_writer(&lock)?;
        let tx = metrics_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let moved = rollups::tiers::compact(&tx, now_ms)?;
        tx.commit()?;
        Ok(moved)
    }

    /// Runs a single bounded flush chunk (`<= 2,000` rows) in one short transaction and
    /// returns the number of unpersisted hot rows processed.
    pub(crate) fn flush_monitoring_chunk(
        &self,
        now_ms: u64,
        include_open: bool,
    ) -> Result<usize, StorageError> {
        let lock = self.acquire_shared_lock()?;
        let mut metrics_w = self.metrics_writer(&lock)?;
        let tx = metrics_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let flushed = rollups::flush_chunk(&tx, now_ms, include_open)?;
        tx.commit()?;
        Ok(flushed)
    }

    /// Drains all sealed (or open, on shutdown) unpersisted hot rows in bounded chunks,
    /// releasing locks between chunks so heartbeats can interleave cleanly.
    #[cfg(test)]
    pub(crate) fn flush_monitoring(
        &self,
        now_ms: u64,
        include_open: bool,
    ) -> Result<(), StorageError> {
        loop {
            let flushed = self.flush_monitoring_chunk(now_ms, include_open)?;
            if flushed == 0 {
                break;
            }
            std::thread::yield_now();
        }
        Ok(())
    }

    pub(crate) fn node_statuses(
        &self,
        offline_after_seconds: u64,
        limit: u32,
        id: Option<&str>,
    ) -> Result<serde_json::Map<String, Value>, StorageError> {
        let main_r = self.main_reader()?;
        let metrics_r = self.metrics_reader()?;
        with_read_snapshot(&main_r, |main_db| {
            let page = query_page(main_db, limit, id)?;
            if page.is_empty() {
                return Ok(serde_json::Map::new());
            }
            let clock = DashboardClock::read(main_db, offline_after_seconds)?;
            let node_ids: Vec<&str> = page.iter().map(|(c, _)| c.id.as_str()).collect();
            let keys = json!(&node_ids).to_string();
            with_read_snapshot(&metrics_r, |metrics_db| {
                let live_states = query_live_states(metrics_db, &keys, &clock)?;
                let mut traffic = crate::control::TrafficBatch::load(
                    main_db,
                    metrics_db,
                    page.iter()
                        .filter(|(c, _)| live_states.contains_key(&c.id))
                        .map(|(c, _)| c.id.as_str()),
                )?;
                let mut values = serde_json::Map::new();
                for (client, options) in page {
                    if let Some(live) = live_states.get(&client.id) {
                        let meta = traffic.take(&client.id, options.as_ref(), clock.now);
                        let mut value = live.status.status_json();
                        meta.decorate_status(&mut value, &live.extensions);
                        values.insert(client.id, value);
                    }
                }
                Ok(values)
            })
        })
    }

    pub(crate) fn dashboard_projection(
        &self,
        offline_after_seconds: u64,
        limit: u32,
        id: Option<&str>,
    ) -> Result<ClientProjection, StorageError> {
        let main_r = self.main_reader()?;
        let metrics_r = self.metrics_reader()?;
        with_read_snapshot(&main_r, |main_db| {
            let page = query_page(main_db, limit, id)?;
            let clock = DashboardClock::read(main_db, offline_after_seconds)?;
            let mut projection = ClientProjection {
                probe_window: crate::control::dashboard_probe_window(clock.now),
                ..ClientProjection::default()
            };
            if page.is_empty() {
                return Ok(projection);
            }
            projection.scores_enabled = clock.scores_enabled;
            let keys =
                json!(page.iter().map(|(c, _)| c.id.as_str()).collect::<Vec<_>>()).to_string();
            let tasks = crate::control::list_probe_tasks(main_db)?;

            with_read_snapshot(&metrics_r, |metrics_db| {
                let live_states = query_live_states(metrics_db, &keys, &clock)?;
                let mut probes = crate::control::dashboard_probes(
                    metrics_db,
                    page.iter().map(|(c, _)| c.id.as_str()),
                    &tasks,
                    clock.now,
                )?;
                let mut unlocks = crate::collector_checks::for_clients(
                    main_db,
                    metrics_db,
                    page.iter()
                        .filter(|(_, options)| options.is_some())
                        .map(|(c, _)| c.id.as_str()),
                    clock.now,
                )?;
                let mut traffic = crate::control::TrafficBatch::load(
                    main_db,
                    metrics_db,
                    page.iter().map(|(c, _)| c.id.as_str()),
                )?;

                for (client, options) in &page {
                    let id = &client.id;
                    let live = live_states.get(id);
                    let mut projected = client.clone();
                    if let Some(live) = live {
                        projected.apply_live_profile(&live.profile);
                    }
                    let meta = traffic.take(id, options.as_ref(), clock.now);
                    let mut value = projected.dashboard_json();
                    meta.decorate_client(
                        &mut value,
                        options.as_ref(),
                        live.map(|l| &l.extensions),
                        live.is_none(),
                    );
                    unlocks.decorate(id, &mut value);
                    if let Some(live) = live {
                        let mut status_val = live.status.status_json();
                        meta.decorate_status(&mut status_val, &live.extensions);
                        projection.statuses.insert(id.clone(), status_val);
                    }
                    value["probes"] = Value::Array(probes.remove(id.as_str()).unwrap_or_default());
                    projection.addresses.insert(
                        id.clone(),
                        options
                            .as_ref()
                            .map(|o| [o.ipv4.clone(), o.ipv6.clone()])
                            .unwrap_or_default(),
                    );
                    projection.clients.insert(id.clone(), value);
                }
                Ok(projection)
            })
        })
    }

    pub(crate) fn history(
        &self,
        node_id: &str,
        hours: u32,
        limit: u32,
        now_ms: u64,
    ) -> Result<HistorySeries, StorageError> {
        let requested_start = now_ms.saturating_sub(u64::from(hours) * 60 * 60 * 1_000);
        let requested_end = now_ms;
        {
            let main_r = self.main_reader()?;
            if !crate::control::visible(&main_r, node_id)? {
                return Err(StorageError::NotFound);
            }
        }
        let metrics_r = self.metrics_reader()?;
        with_read_snapshot(&metrics_r, |metrics_db| {
            rollups::history(metrics_db, node_id, requested_start, requested_end, limit)
        })
    }
}

#[derive(Default)]
pub(crate) struct ClientProjection {
    probe_window: (u64, u64),
    pub clients: serde_json::Map<String, Value>,
    pub statuses: serde_json::Map<String, Value>,
    pub addresses: HashMap<String, [String; 2]>,
    pub scores_enabled: bool,
}

impl ClientProjection {
    pub(crate) fn dashboard(self) -> Value {
        let (start, width) = self.probe_window;
        json!({
            "clients": self.clients,
            "statuses": self.statuses,
            "probe_window": { "start": start, "width": width },
        })
    }
}

struct DashboardClock {
    scores_enabled: bool,
    now: u64,
    offline_ms: u64,
}

impl DashboardClock {
    fn read(main_r: &Connection, offline_seconds: u64) -> Result<Self, StorageError> {
        let settings = crate::control::read_settings(main_r)?;
        Ok(Self {
            scores_enabled: settings.ip_info_enabled,
            now: unix_time_ms()?,
            offline_ms: settings.offline_ms(offline_seconds.saturating_mul(1000)),
        })
    }
}

fn query_page(
    main_r: &Connection,
    limit: u32,
    id: Option<&str>,
) -> Result<Vec<(DashboardClient, Option<crate::control::NodeOptions>)>, StorageError> {
    let direct = if id.is_some() {
        !main_r
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM nodes LIMIT 1 OFFSET ?1)")?
            .query_row([limit], |row| row.get::<_, bool>(0))?
    } else {
        false
    };
    let (scope, filter) = if direct {
        (" AND n.id = ?2", "")
    } else if id.is_some() {
        ("", "WHERE p.id = ?2")
    } else {
        ("", "")
    };
    let sql = format!(
        "WITH page AS (
            SELECT n.id, n.enrolled_name, n.enrolled_agent_version, n.enrolled_region,
                   n.enrolled_group, n.created_at_ms, n.updated_at_ms,
                   coalesce(o.weight, 0) AS weight
            FROM nodes n LEFT JOIN node_options o ON o.node_id = n.id
            WHERE n.disabled_at_ms IS NULL AND coalesce(o.hidden, 0) != 1{scope}
            ORDER BY weight DESC, n.created_at_ms ASC, n.id ASC
            LIMIT ?1
        )
        SELECT p.id, p.enrolled_name, p.enrolled_agent_version, p.enrolled_region,
               p.enrolled_group, p.created_at_ms, p.updated_at_ms
        FROM page p {filter}
        ORDER BY p.weight DESC, p.created_at_ms ASC, p.id ASC"
    );
    let mut stmt = main_r.prepare_cached(&sql)?;
    let mut rows = if let Some(id) = id {
        stmt.query(params![limit, id])?
    } else {
        stmt.query(params![limit])?
    };
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let node_id: String = row.get(0)?;
        let client = DashboardClient {
            id: node_id.clone(),
            name: row.get(1)?,
            agent_version: row.get(2)?,
            operating_system: String::new(),
            kernel_version: String::new(),
            architecture: String::new(),
            cpu_name: String::new(),
            cpu_cores: 1,
            virtualization: String::new(),
            region: row.get(3)?,
            group: row.get(4)?,
            memory_total_bytes: 0,
            swap_total_bytes: 0,
            disk_total_bytes: 0,
            created_at_ms: unsigned(row.get(5)?),
            updated_at_ms: unsigned(row.get(6)?),
        };
        let options = crate::control::options_or_none(main_r, &node_id)?;
        result.push((client, options));
    }
    Ok(result)
}

struct LiveProfile {
    host_name: String,
    agent_version: String,
    operating_system: String,
    kernel_version: String,
    architecture: String,
    cpu_name: String,
    cpu_cores: u32,
    virtualization: String,
    region: String,
    group: String,
    memory_total_bytes: u64,
    swap_total_bytes: u64,
    disk_total_bytes: u64,
}

struct LiveEntry {
    profile: LiveProfile,
    status: DashboardStatus,
    extensions: Value,
}

fn query_live_states(
    metrics_r: &Connection,
    ids_json: &str,
    clock: &DashboardClock,
) -> Result<HashMap<String, LiveEntry>, StorageError> {
    let mut stmt = metrics_r.prepare_cached(
        "SELECT node_id, last_seen_at_ms, host_name, agent_version, operating_system,
                kernel_version, architecture, cpu_name, cpu_cores, virtualization,
                region, node_group, uptime_seconds, cpu_usage_percent,
                load_one, load_five, load_fifteen,
                memory_total_bytes, memory_used_bytes, swap_total_bytes, swap_used_bytes,
                disk_total_bytes, disk_used_bytes, net_rx_bps, net_tx_bps,
                net_total_rx_bytes, net_total_tx_bytes, process_count, extensions_json
         FROM node_live_state
         WHERE node_id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows = stmt.query([ids_json])?;
    let mut map = HashMap::new();
    while let Some(row) = rows.next()? {
        let node_id: String = row.get(0)?;
        let last_seen = unsigned(row.get(1)?);
        let mem_total = unsigned(row.get(17)?);
        let swap_total = unsigned(row.get(19)?);
        let disk_total = unsigned(row.get(21)?);
        let ext_raw: String = row.get(28)?;
        let extensions: Value = serde_json::from_str(&ext_raw)
            .map_err(|_| StorageError::InvalidInput("invalid snapshot extensions"))?;
        map.insert(
            node_id,
            LiveEntry {
                profile: LiveProfile {
                    host_name: row.get(2)?,
                    agent_version: row.get(3)?,
                    operating_system: row.get(4)?,
                    kernel_version: row.get(5)?,
                    architecture: row.get(6)?,
                    cpu_name: row.get(7)?,
                    cpu_cores: row.get(8)?,
                    virtualization: row.get(9)?,
                    region: row.get(10)?,
                    group: row.get(11)?,
                    memory_total_bytes: mem_total,
                    swap_total_bytes: swap_total,
                    disk_total_bytes: disk_total,
                },
                status: DashboardStatus {
                    received_at_ms: last_seen,
                    uptime_seconds: unsigned(row.get(12)?),
                    cpu_usage_percent: row.get(13)?,
                    load_one: row.get(14)?,
                    load_five: row.get(15)?,
                    load_fifteen: row.get(16)?,
                    memory_total_bytes: mem_total,
                    memory_used_bytes: unsigned(row.get(18)?),
                    swap_total_bytes: swap_total,
                    swap_used_bytes: unsigned(row.get(20)?),
                    disk_total_bytes: disk_total,
                    disk_used_bytes: unsigned(row.get(22)?),
                    network_receive_bytes_per_second: unsigned(row.get(23)?),
                    network_transmit_bytes_per_second: unsigned(row.get(24)?),
                    network_total_received_bytes: unsigned(row.get(25)?),
                    network_total_transmitted_bytes: unsigned(row.get(26)?),
                    process_count: row.get::<_, Option<i64>>(27)?.map(unsigned),
                    online: clock.now.saturating_sub(last_seen) <= clock.offline_ms,
                },
                extensions,
            },
        );
    }
    Ok(map)
}

#[cfg(test)]
pub(crate) fn insert_snapshot(
    db: &Connection,
    node_id: &str,
    snapshot: &senlun_protocol::SystemSnapshot,
    received_at_ms: i64,
) -> Result<(), StorageError> {
    let extensions_json = json!({
        "tcp_connection_count": snapshot.tcp_connection_count,
        "udp_connection_count": snapshot.udp_connection_count,
        "gpus": snapshot.gpus
    })
    .to_string();
    db.prepare_cached(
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
        node_id,
        snapshot.sample_id,
        to_i64(snapshot.collected_at_unix_ms)?,
        received_at_ms,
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
    Ok(())
}

pub(crate) fn snapshot_row(row: &Row<'_>, full: bool) -> rusqlite::Result<Value> {
    let mut value = json!({
        "cpu": row.get::<_, f64>(3)?,
        "gpu": Value::Null,
        "ram": unsigned(row.get(4)?),
        "ram_total": unsigned(row.get(5)?),
        "swap": unsigned(row.get(6)?),
        "swap_total": unsigned(row.get(7)?),
        "load": row.get::<_, f64>(8)?,
        "temp": Value::Null,
        "disk": unsigned(row.get(11)?),
        "disk_total": unsigned(row.get(12)?),
        "net_in": unsigned(row.get(13)?),
        "net_out": unsigned(row.get(14)?),
        "net_total_down": unsigned(row.get(15)?),
        "net_total_up": unsigned(row.get(16)?),
        "process": row.get::<_, Option<i64>>(17)?.map(unsigned),
        "connections": Value::Null,
        "connections_udp": Value::Null
    });
    let raw: String = row.get(18)?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(18, rusqlite::types::Type::Text, Box::new(e))
    })?;
    crate::control::apply_extensions(&data, &mut value);
    if full {
        let received_at = unsigned(row.get(1)?);
        value["time"] = json!(format_timestamp(received_at));
        let collected_at = unsigned(row.get(2)?);
        value["client"] = json!(row.get::<_, String>(0)?);
        value["collected_time"] = json!(format_timestamp(collected_at));
        value["clock_skew_ms"] = json!(signed_difference(received_at, collected_at));
        value["load5"] = json!(row.get::<_, f64>(9)?);
        value["load15"] = json!(row.get::<_, f64>(10)?);
        value["extensions"] = data;
        value["uptime"] = json!(unsigned(row.get(19)?));
    }
    Ok(value)
}

pub(crate) fn unix_time_ms() -> Result<u64, StorageError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| StorageError::Database(rusqlite::Error::InvalidQuery))?
        .as_millis()
        .try_into()
        .map_err(|_| StorageError::Database(rusqlite::Error::InvalidQuery))
}

pub(crate) fn to_i64(value: u64) -> Result<i64, StorageError> {
    value
        .try_into()
        .map_err(|_| StorageError::Database(rusqlite::Error::IntegralValueOutOfRange(0, i64::MAX)))
}

pub(crate) fn format_timestamp(timestamp_ms: u64) -> String {
    let nanos = i128::from(timestamp_ms) * 1_000_000;
    OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .ok()
        .and_then(|timestamp| timestamp.format(&Rfc3339).ok())
        .unwrap_or_default()
}

pub(crate) fn hash_token(token: &str) -> String {
    let mut encoded = String::with_capacity(64);
    for byte in Sha256::digest(token.as_bytes()) {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

pub(crate) fn signed_difference(left: u64, right: u64) -> i64 {
    let difference = i128::from(left) - i128::from(right);
    difference
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX))
        .try_into()
        .unwrap_or_else(|_| {
            if difference.is_negative() {
                i64::MIN
            } else {
                i64::MAX
            }
        })
}

fn new_agent_token() -> String {
    format!(
        "senlun_agent_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

#[derive(Debug, Clone)]
pub(crate) struct DashboardClient {
    id: String,
    name: String,
    agent_version: String,
    operating_system: String,
    kernel_version: String,
    architecture: String,
    cpu_name: String,
    cpu_cores: u32,
    virtualization: String,
    region: String,
    group: String,
    memory_total_bytes: u64,
    swap_total_bytes: u64,
    disk_total_bytes: u64,
    created_at_ms: u64,
    updated_at_ms: u64,
}

impl DashboardClient {
    fn apply_live_profile(&mut self, live: &LiveProfile) {
        self.name.clone_from(&live.host_name);
        self.agent_version.clone_from(&live.agent_version);
        self.operating_system.clone_from(&live.operating_system);
        self.kernel_version.clone_from(&live.kernel_version);
        self.architecture.clone_from(&live.architecture);
        self.cpu_name.clone_from(&live.cpu_name);
        self.cpu_cores = live.cpu_cores;
        self.virtualization.clone_from(&live.virtualization);
        self.region.clone_from(&live.region);
        self.group.clone_from(&live.group);
        self.memory_total_bytes = live.memory_total_bytes;
        self.swap_total_bytes = live.swap_total_bytes;
        self.disk_total_bytes = live.disk_total_bytes;
    }

    fn dashboard_json(&self) -> Value {
        json!({
            "uuid": self.id,
            "name": self.name,
            "cpu_name": self.cpu_name,
            "virtualization": self.virtualization,
            "arch": self.architecture,
            "cpu_cores": self.cpu_cores,
            "os": self.operating_system,
            "kernel_version": self.kernel_version,
            "gpu_name": "",
            "region": self.region,
            "public_remark": "",
            "mem_total": self.memory_total_bytes,
            "swap_total": self.swap_total_bytes,
            "disk_total": self.disk_total_bytes,
            "version": self.agent_version,
            "weight": 0,
            "price": 0,
            "billing_cycle": 0,
            "auto_renewal": false,
            "currency": "USD",
            "expired_at": "",
            "group": self.group,
            "tags": "",
            "hidden": false,
            "traffic_limit": 0,
            "traffic_limit_type": "sum",
            "created_at": format_timestamp(self.created_at_ms),
            "updated_at": format_timestamp(self.updated_at_ms)
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DashboardStatus {
    received_at_ms: u64,
    uptime_seconds: u64,
    cpu_usage_percent: f64,
    load_one: f64,
    load_five: f64,
    load_fifteen: f64,
    memory_total_bytes: u64,
    memory_used_bytes: u64,
    swap_total_bytes: u64,
    swap_used_bytes: u64,
    disk_total_bytes: u64,
    disk_used_bytes: u64,
    network_receive_bytes_per_second: u64,
    network_transmit_bytes_per_second: u64,
    network_total_received_bytes: u64,
    network_total_transmitted_bytes: u64,
    process_count: Option<u64>,
    online: bool,
}

impl DashboardStatus {
    fn status_json(&self) -> Value {
        json!({
            "time": format_timestamp(self.received_at_ms),
            "cpu": self.cpu_usage_percent,
            "gpu": Value::Null,
            "ram": self.memory_used_bytes,
            "ram_total": self.memory_total_bytes,
            "swap": self.swap_used_bytes,
            "swap_total": self.swap_total_bytes,
            "load": self.load_one,
            "load5": self.load_five,
            "load15": self.load_fifteen,
            "temp": Value::Null,
            "disk": self.disk_used_bytes,
            "disk_total": self.disk_total_bytes,
            "net_in": self.network_receive_bytes_per_second,
            "net_out": self.network_transmit_bytes_per_second,
            "net_total_up": self.network_total_transmitted_bytes,
            "net_total_down": self.network_total_received_bytes,
            "process": self.process_count,
            "connections": Value::Null,
            "connections_udp": Value::Null,
            "online": self.online,
            "uptime": self.uptime_seconds
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use senlun_protocol::{PROTOCOL_VERSION, SystemSnapshot};
    use tempfile::{TempDir, tempdir};

    fn sample(sample_id: String, collected_at: u64) -> SystemSnapshot {
        SystemSnapshot {
            protocol_version: PROTOCOL_VERSION,
            sample_id,
            collected_at_unix_ms: collected_at,
            host_name: Some("test-node".to_owned()),
            agent_version: "test".to_owned(),
            operating_system: "Linux".to_owned(),
            kernel_version: "6.0".to_owned(),
            architecture: "x86_64".to_owned(),
            cpu_name: "Test CPU".to_owned(),
            cpu_cores: 2,
            virtualization: "kvm".to_owned(),
            region: "SG".to_owned(),
            group: "test".to_owned(),
            uptime_seconds: 100,
            cpu_usage_percent: 12.5,
            load_one: 0.1,
            load_five: 0.2,
            load_fifteen: 0.3,
            memory_total_bytes: 1_024,
            memory_used_bytes: 512,
            swap_total_bytes: 256,
            swap_used_bytes: 0,
            disk_total_bytes: 4_096,
            disk_used_bytes: 1_024,
            network_receive_bytes_per_second: 10,
            network_transmit_bytes_per_second: 20,
            network_total_received_bytes: 100,
            network_total_transmitted_bytes: 200,
            process_count: None,
            tcp_connection_count: None,
            udp_connection_count: None,
            gpus: None,
        }
    }

    fn request() -> EnrollmentRequest {
        EnrollmentRequest {
            protocol_version: PROTOCOL_VERSION,
            node_name: "test-node".to_owned(),
            agent_version: "test".to_owned(),
            region: "SG".to_owned(),
            group: "test".to_owned(),
        }
    }

    fn enrolled_storage() -> (TempDir, Storage, EnrollmentResponse) {
        let directory = tempdir().unwrap();
        let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        let enrollment = storage.create_enrollment(600, 10_000).unwrap();
        let credentials = storage
            .enroll(&request(), &hash_token(&enrollment.token), 10, 11_000)
            .unwrap();
        (directory, storage, credentials)
    }

    #[test]
    fn reporting_inspection_binds_current_credential_and_service_timestamps() {
        let (_directory, storage, original) = enrolled_storage();
        let before = storage
            .inspect_node_reporting(&original.node_id, &original.agent_token, 12_000)
            .unwrap();
        assert_eq!(before.rotated_at_unix_ms, None);
        assert_eq!(before.last_seen_at_unix_ms, None);
        storage
            .ingest(
                &hash_token(&original.agent_token),
                &sample(Uuid::new_v4().to_string(), 13_000),
                13_000,
            )
            .unwrap();
        let token = storage
            .rotate_node_token(&original.node_id, 14_000)
            .unwrap();
        assert!(matches!(
            storage.inspect_node_reporting(&original.node_id, &original.agent_token, 15_000),
            Err(StorageError::Unauthorized)
        ));
        let retained = storage
            .inspect_node_reporting(&original.node_id, &token, 15_000)
            .unwrap();
        assert_eq!(retained.rotated_at_unix_ms, Some(14_000));
        assert_eq!(retained.last_seen_at_unix_ms, Some(13_000));
        storage
            .ingest(
                &hash_token(&token),
                &sample(Uuid::new_v4().to_string(), 16_000),
                16_000,
            )
            .unwrap();
        let reporting = storage
            .inspect_node_reporting(&original.node_id, &token, 17_000)
            .unwrap();
        assert_eq!(reporting.node_id, original.node_id);
        assert_eq!(reporting.observed_at_unix_ms, 17_000);
        assert_eq!(reporting.rotated_at_unix_ms, Some(14_000));
        assert_eq!(reporting.last_seen_at_unix_ms, Some(16_000));
        let encoded = serde_json::to_string(&reporting).unwrap();
        assert!(!encoded.contains(&token));
        assert!(!encoded.contains(&hash_token(&token)));
        let next = storage
            .rotate_node_token(&original.node_id, 18_000)
            .unwrap();
        assert!(matches!(
            storage.inspect_node_reporting(&original.node_id, &token, 19_000),
            Err(StorageError::Unauthorized)
        ));
        assert_eq!(
            storage
                .inspect_node_reporting(&original.node_id, &next, 19_000)
                .unwrap()
                .rotated_at_unix_ms,
            Some(18_000)
        );
        storage.revoke_node(&original.node_id, 20_000).unwrap();
        assert!(matches!(
            storage.inspect_node_reporting(&original.node_id, &next, 21_000),
            Err(StorageError::Unauthorized)
        ));
    }

    #[test]
    fn discovered_region_updates_existing_node_and_dashboard_without_reenrollment() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("senlun.db");
        let storage = Storage::open(&path, 64 * 1024 * 1024).unwrap();
        let enrollment = storage.create_enrollment(600, 10_000).unwrap();
        let mut enrollment_request = request();
        enrollment_request.region.clear();
        let credentials = storage
            .enroll(
                &enrollment_request,
                &hash_token(&enrollment.token),
                10,
                11_000,
            )
            .unwrap();
        let token = hash_token(&credentials.agent_token);
        assert_eq!(
            storage
                .dashboard_projection(90, 10, None)
                .unwrap()
                .dashboard()["clients"][&credentials.node_id]["region"],
            ""
        );

        for (index, region) in ["", "US", "JP"].into_iter().enumerate() {
            let mut snapshot = sample(Uuid::new_v4().to_string(), 20_000);
            snapshot.region = region.to_owned();
            storage
                .ingest(
                    &token,
                    &snapshot,
                    20_000 + u64::try_from(index).unwrap() * 5_000,
                )
                .unwrap();
            let dashboard = storage
                .dashboard_projection(90, 10, None)
                .unwrap()
                .dashboard();
            assert_eq!(dashboard["clients"].as_object().unwrap().len(), 1);
            assert_eq!(dashboard["clients"][&credentials.node_id]["region"], region);
        }

        drop(storage);
        let reopened = Storage::open(&path, 64 * 1024 * 1024).unwrap();
        assert_eq!(
            reopened
                .dashboard_projection(90, 10, None)
                .unwrap()
                .dashboard()["clients"][&credentials.node_id]["region"],
            "JP"
        );
    }

    #[test]
    fn heartbeats_never_dirty_control_database_even_on_profile_change() {
        let (_directory, storage, credentials) = enrolled_storage();
        let token = hash_token(&credentials.agent_token);
        storage
            .ingest(&token, &sample(Uuid::new_v4().to_string(), 20_000), 20_000)
            .unwrap();
        let observer = Connection::open(storage.active_control_path()).unwrap();
        let version = || {
            observer
                .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let before = version();
        for index in 1..=10 {
            let now = 20_000 + index * 1000;
            let mut snapshot = sample(Uuid::new_v4().to_string(), now);
            snapshot.network_total_received_bytes += index;
            storage.ingest(&token, &snapshot, now).unwrap();
        }
        let mut changed = sample(Uuid::new_v4().to_string(), 35_000);
        changed.region = "JP".into();
        storage.ingest(&token, &changed, 35_000).unwrap();
        assert_eq!(
            version(),
            before,
            "heartbeats must never dirty control database pages (HostProfile lives in metrics)"
        );
    }

    #[test]
    fn enrollment_is_expiring_single_use_and_revocable_even_same_ms() {
        let directory = tempdir().unwrap();
        let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();

        let expired = storage.create_enrollment(60, 1_000).unwrap();
        // Exact expiry millisecond is rejected (strict `expires_at_ms > now`).
        assert!(matches!(
            storage.enroll(&request(), &hash_token(&expired.token), 10, 61_000),
            Err(StorageError::InvalidEnrollment)
        ));

        let revoked = storage.create_enrollment(60, 2_000).unwrap();
        storage.revoke_enrollment(&revoked.id, 3_000).unwrap();
        // Same-millisecond consume after revoke must fail.
        assert!(matches!(
            storage.enroll(&request(), &hash_token(&revoked.token), 10, 3_000),
            Err(StorageError::InvalidEnrollment)
        ));
    }

    #[test]
    fn lifecycle_changes_roll_back_when_audit_insertion_fails() {
        let (_directory, storage, credentials) = enrolled_storage();
        let enrollment = storage.create_enrollment(600, 12_000).unwrap();
        let original_token_hash = hash_token(&credentials.agent_token);
        {
            let conn = storage.main_writer_raw().unwrap();
            conn.execute_batch(
                "CREATE TRIGGER reject_audit_insert
                 BEFORE INSERT ON audit_events
                 BEGIN
                   SELECT RAISE(ABORT, 'injected audit failure');
                 END;",
            )
            .unwrap();
        }
        assert!(storage.create_enrollment(600, 20_000).is_err());
        assert!(storage.revoke_enrollment(&enrollment.id, 20_000).is_err());
        assert!(
            storage
                .rotate_node_token(&credentials.node_id, 20_000)
                .is_err()
        );
        assert!(storage.revoke_node(&credentials.node_id, 20_000).is_err());

        let reader = storage.main_reader().unwrap();
        let (current_token_hash, disabled_at): (String, Option<i64>) = reader
            .query_row(
                "SELECT token_hash, disabled_at_ms FROM nodes WHERE id = ?1",
                params![credentials.node_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(current_token_hash, original_token_hash);
        assert_eq!(disabled_at, None);
    }

    #[cfg(unix)]
    #[test]
    fn database_and_backups_have_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempdir().unwrap();
        let database = directory.path().join("senlun.db");
        let storage = Storage::open(&database, 64 * 1024 * 1024).unwrap();
        assert_eq!(
            std::fs::metadata(storage.active_control_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let backup = storage.backup().unwrap();
        assert_eq!(
            std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for file in ["senlun.db", "senlun.metrics.db", "manifest.json"] {
            assert_eq!(
                std::fs::metadata(backup.join(file))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let active_control = storage.active_control_path().to_path_buf();
        drop(storage);
        std::fs::set_permissions(&active_control, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Storage::open(&database, 64 * 1024 * 1024).is_err());
    }
}
