//! Shared lifecycle and public check state for family-specific Agent collectors.

use std::{collections::HashMap, net::IpAddr};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiError, AppState,
    control::{NodeOptions, integer, unsigned},
    storage::{Storage, StorageError},
};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    IpUnlock,
}

pub(crate) struct KindConfig {
    pub kind: Kind,
    pub route_segment: &'static str,
    pub audit_start: &'static str,
    pub audit_detected: &'static str,
    pub audit_finish: &'static str,
    pub schema_version: u16,
    pub lease_ms: u64,
    pub pending_ttl_ms: u64,
    pub max_running: u32,
    pub err_unavailable: &'static str,
    pub err_address: &'static str,
    pub err_busy: &'static str,
    pub err_expired: &'static str,
    pub err_collector: &'static str,
    pub err_invalid_error: &'static str,
    pub err_missing_result: &'static str,
    pub err_mismatch: &'static str,
    pub err_not_registered: &'static str,
    pub err_stored_reports: &'static str,
    pub allowed_errors: &'static [&'static str],
    pub decorate: fn(&NodeOptions, &mut Value),
}

pub(crate) struct ClaimFields<'a> {
    pub schema_version: u16,
    pub agent_version: &'a str,
    pub available: bool,
}

pub(crate) struct TaskFields {
    pub id: String,
    pub family: u8,
    pub address: String,
    pub expires_at_unix_ms: u64,
}

pub(crate) struct OutcomeFields<R> {
    pub id: String,
    pub report: Option<R>,
    pub error: Option<String>,
}

pub(crate) trait CollectorKind: 'static {
    type Report: Serialize + DeserializeOwned + Send + 'static;
    type Claim;
    type Task;
    type Outcome: DeserializeOwned + Send + 'static;

    const CONFIG: KindConfig;

    fn claim_fields(claim: &Self::Claim) -> ClaimFields<'_>;
    fn into_task(fields: TaskFields) -> Self::Task;
    fn into_outcome_fields(outcome: Self::Outcome) -> OutcomeFields<Self::Report>;
    fn report_family(report: &Self::Report) -> u8;
    fn report_address(report: &Self::Report) -> &str;
    fn report_checked_at(report: &Self::Report) -> u64;
    fn validate_report(report: &Self::Report, now: u64) -> Result<IpAddr, StorageError>;
}

pub(crate) fn routes<K: CollectorKind>() -> Router<AppState> {
    let seg = K::CONFIG.route_segment;
    Router::new()
        .route(&format!("/api/admin/nodes/{{id}}/{seg}"), get(status::<K>))
        .route(
            &format!("/api/admin/nodes/{{id}}/{seg}/check"),
            post(start::<K>),
        )
        .route(&format!("/api/v1/agents/{seg}/result"), post(finish::<K>))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartInput {
    family: u8,
}

async fn status<K: CollectorKind>(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let now = crate::current_time()?;
    Ok(Json(
        state
            .database(move |storage| storage.collector_status::<K>(&id, now))
            .await?,
    ))
}

async fn start<K: CollectorKind>(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<StartInput>,
) -> Result<Json<Value>, ApiError> {
    let now = crate::current_time()?;
    let offline = state.offline_after_seconds;
    Ok(Json(
        state
            .database(move |storage| {
                storage.start_collector_check::<K>(&id, input.family, now, offline)
            })
            .await?,
    ))
}

async fn finish<K: CollectorKind>(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<K::Outcome>,
) -> Result<Json<Value>, ApiError> {
    let token = crate::bearer_token(&headers)?.to_owned();
    let now = crate::current_time()?;
    state
        .database(move |storage| storage.finish_collector_check::<K>(&token, input, now))
        .await?;
    Ok(Json(json!({"accepted": true})))
}

impl Storage {
    pub(crate) fn collector_status<K: CollectorKind>(
        &self,
        node: &str,
        now: u64,
    ) -> Result<Value, StorageError> {
        let cfg = &K::CONFIG;
        let main_r = self.main_reader()?;
        let active: bool = main_r.query_row(
            "SELECT EXISTS(SELECT 1 FROM nodes WHERE id = ?1 AND disabled_at_ms IS NULL)",
            [node],
            |r| r.get(0),
        )?;
        if !active {
            return Err(StorageError::NotFound);
        }
        let options =
            crate::control::options_or_none(&main_r, node)?.ok_or(StorageError::NotFound)?;
        let mut value = json!({});
        (cfg.decorate)(&options, &mut value);
        let metrics_r = self.metrics_reader()?;
        cfg.kind
            .load(&main_r, &metrics_r, &json!([node]).to_string(), now)?
            .decorate(node, &mut value);
        Ok(value)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn start_collector_check<K: CollectorKind>(
        &self,
        node: &str,
        family: u8,
        now: u64,
        offline: u64,
    ) -> Result<Value, StorageError> {
        if !matches!(family, 4 | 6) {
            return Err(StorageError::InvalidInput("invalid address family"));
        }
        let cfg = &K::CONFIG;
        let prefix = cfg.kind.prefix();
        let live: Option<(String, i64)> = {
            let metrics_r = self.metrics_reader()?;
            metrics_r
                .query_row(
                    "SELECT agent_version, last_seen_at_ms FROM node_live_state WHERE node_id = ?1",
                    [node],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
        };
        let lock = self.acquire_shared_lock()?;
        {
            let mut db = self.main_writer(&lock)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let offline_after_ms =
                crate::control::effective_offline_ms(&tx, offline.max(60).saturating_mul(1_000))?;
            let min_seen = integer(now.saturating_sub(offline_after_ms));
            let node_row: Option<(String, Option<String>, Option<i64>)> = tx
                .query_row(
                    &format!(
                        "SELECT n.enrolled_agent_version, c.agent_version, c.available
                         FROM nodes n
                         LEFT JOIN {prefix}_collectors c ON c.node_id = n.id
                         WHERE n.id = ?1 AND n.disabled_at_ms IS NULL"
                    ),
                    [node],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((enrolled_ver, collector_ver, available)) = node_row else {
                return Err(StorageError::Conflict(cfg.err_unavailable));
            };
            let current_ver = live
                .as_ref()
                .map_or(enrolled_ver.as_str(), |(ver, _)| ver.as_str());
            let seen_ok = live.as_ref().is_some_and(|(_, seen)| *seen >= min_seen);
            let ready =
                seen_ok && available == Some(1) && collector_ver.as_deref() == Some(current_ver);
            if !ready {
                return Err(StorageError::Conflict(cfg.err_unavailable));
            }
            let options = crate::control::options_or_none(&tx, node)?
                .ok_or(StorageError::InvalidInput(cfg.err_address))?;
            let raw_addr = if family == 4 {
                &options.ipv4
            } else {
                &options.ipv6
            };
            let address = raw_addr
                .parse::<IpAddr>()
                .ok()
                .filter(|ip| ip.is_ipv4() == (family == 4) && crate::ip_info::public_ip(*ip))
                .ok_or(StorageError::InvalidInput(cfg.err_address))?;
            let busy: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM {prefix}_checks \
                     WHERE node_id=?1 AND state IN('pending','running') AND expires_at_ms>?2)"
                ),
                params![node, integer(now)],
                |r| r.get(0),
            )?;
            if busy {
                return Err(StorageError::Conflict(cfg.err_busy));
            }
            let limited: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM {prefix}_checks \
                     WHERE node_id=?1 AND family=?2 AND created_at_ms>?3) \
                     OR (SELECT count(*) FROM {prefix}_checks \
                         WHERE state IN('pending','running') AND expires_at_ms>?4)>=8"
                ),
                params![
                    node,
                    family,
                    integer(now.saturating_sub(60_000)),
                    integer(now)
                ],
                |r| r.get(0),
            )?;
            if limited {
                return Err(StorageError::RateLimited);
            }
            tx.execute(
                &format!(
                    "INSERT INTO {prefix}_checks(node_id,family,id,address,state,created_at_ms,\
                     expires_at_ms) VALUES(?1,?2,?3,?4,'pending',?5,?6) \
                     ON CONFLICT(node_id,family) DO UPDATE SET \
                       id=excluded.id,address=excluded.address,state='pending',error='',\
                       created_at_ms=excluded.created_at_ms,started_at_ms=0,finished_at_ms=0,\
                       expires_at_ms=excluded.expires_at_ms"
                ),
                params![
                    node,
                    family,
                    Uuid::new_v4().to_string(),
                    address.to_string(),
                    integer(now),
                    integer(now.saturating_add(cfg.pending_ttl_ms))
                ],
            )?;
            crate::control::configuration_audit(&tx, cfg.audit_start, "node", node)?;
            tx.commit()?;
        }
        drop(lock);
        self.collector_status::<K>(node, now)
    }

    pub(crate) fn validate_collector_claim<K: CollectorKind>(
        input: &K::Claim,
    ) -> Result<(), StorageError> {
        let cfg = &K::CONFIG;
        let fields = K::claim_fields(input);
        if fields.schema_version != cfg.schema_version
            || fields.agent_version.is_empty()
            || fields.agent_version.len() > 64
        {
            return Err(StorageError::InvalidInput(cfg.err_collector));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn claim_collector_check<K: CollectorKind>(
        &self,
        token: &str,
        input: &K::Claim,
        now: u64,
    ) -> Result<Option<K::Task>, StorageError> {
        Self::validate_collector_claim::<K>(input)?;
        let lock = self.acquire_shared_lock()?;
        let mut db = self.main_writer(&lock)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let node = crate::control::authenticated_node(&tx, token)?;
        let task = Self::claim_collector_tx::<K>(&tx, &node, input, now)?;
        tx.commit()?;
        Ok(task)
    }

    pub(crate) fn claim_collector_tx<K: CollectorKind>(
        tx: &Connection,
        node: &str,
        input: &K::Claim,
        now: u64,
    ) -> Result<Option<K::Task>, StorageError> {
        let cfg = &K::CONFIG;
        let prefix = cfg.kind.prefix();
        let fields = K::claim_fields(input);
        tx.execute(
            &format!(
                "INSERT INTO {prefix}_collectors(node_id,agent_version,available,updated_at_ms)
                 VALUES(?1,?2,?3,?4)
                 ON CONFLICT(node_id) DO UPDATE SET
                   agent_version=excluded.agent_version,
                   available=excluded.available,
                   updated_at_ms=excluded.updated_at_ms
                 WHERE agent_version<>excluded.agent_version OR available<>excluded.available"
            ),
            params![
                node,
                fields.agent_version,
                i64::from(fields.available),
                integer(now)
            ],
        )?;
        let active: u32 = tx.query_row(
            &format!(
                "SELECT count(*) FROM {prefix}_checks WHERE state='running' AND expires_at_ms>?1"
            ),
            [integer(now)],
            |r| r.get(0),
        )?;
        let task = if fields.available && active < cfg.max_running {
            tx.query_row(
                &format!(
                    "SELECT id,family,address FROM {prefix}_checks \
                     WHERE node_id=?1 AND state='pending' AND expires_at_ms>?2 \
                     ORDER BY created_at_ms LIMIT 1"
                ),
                params![node, integer(now)],
                |r| {
                    Ok(TaskFields {
                        id: r.get(0)?,
                        family: r.get(1)?,
                        address: r.get(2)?,
                        expires_at_unix_ms: now.saturating_add(cfg.lease_ms),
                    })
                },
            )
            .optional()?
        } else {
            None
        };
        if let Some(task) = &task {
            tx.execute(
                &format!(
                    "UPDATE {prefix}_checks SET state='running',started_at_ms=?2,expires_at_ms=?3 \
                     WHERE id=?1"
                ),
                params![task.id, integer(now), integer(task.expires_at_unix_ms)],
            )?;
        }
        Ok(task.map(K::into_task))
    }

    pub(crate) fn finish_collector_check<K: CollectorKind>(
        &self,
        token: &str,
        input: K::Outcome,
        now: u64,
    ) -> Result<(), StorageError> {
        let cfg = &K::CONFIG;
        let prefix = cfg.kind.prefix();
        let outcome = K::into_outcome_fields(input);
        let lock = self.acquire_shared_lock()?;
        let mut db = self.main_writer(&lock)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let node = crate::control::authenticated_node(&tx, token)?;
        let job: Option<(u8, String, i64)> = tx
            .query_row(
                &format!(
                    "SELECT family,address,started_at_ms FROM {prefix}_checks \
                     WHERE id=?1 AND node_id=?2 AND state='running' AND expires_at_ms>?3"
                ),
                params![outcome.id, node, integer(now)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (family, address, started) = job.ok_or(StorageError::Conflict(cfg.err_expired))?;
        let mut error = outcome.error.unwrap_or_default();
        if !error.is_empty() && !cfg.allowed_errors.contains(&error.as_str()) {
            return Err(StorageError::InvalidInput(cfg.err_invalid_error));
        }
        let options = crate::control::options_or_none(&tx, &node)?
            .ok_or(StorageError::InvalidInput("invalid node options"))?;
        let registered_raw = if family == 4 {
            &options.ipv4
        } else {
            &options.ipv6
        };
        if registered_raw
            .parse::<IpAddr>()
            .ok()
            .is_none_or(|ip| Some(ip) != address.parse::<IpAddr>().ok())
        {
            "address_changed".clone_into(&mut error);
        }
        if error.is_empty() {
            let report = outcome
                .report
                .ok_or(StorageError::InvalidInput(cfg.err_missing_result))?;
            if K::report_family(&report) != family
                || K::report_address(&report) != address
                || K::report_checked_at(&report).saturating_add(60_000) < unsigned(started)
            {
                return Err(StorageError::InvalidInput(cfg.err_mismatch));
            }
            Self::save_collector_report_tx::<K>(&tx, &node, &report, now)?;
        }
        tx.execute(
            &format!("UPDATE {prefix}_checks SET state=?2,error=?3,finished_at_ms=?4 WHERE id=?1"),
            params![
                outcome.id,
                if error.is_empty() {
                    "succeeded"
                } else {
                    "failed"
                },
                error,
                integer(now)
            ],
        )?;
        crate::control::configuration_audit(&tx, cfg.audit_finish, "node", &node)?;
        tx.commit()?;
        Ok(())
    }

    fn save_collector_report_tx<K: CollectorKind>(
        tx: &Transaction<'_>,
        id: &str,
        report: &K::Report,
        now: u64,
    ) -> Result<(), StorageError> {
        let cfg = &K::CONFIG;
        let address = K::validate_report(report, now)?;
        let family = K::report_family(report);
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM nodes WHERE id = ?1 AND disabled_at_ms IS NULL)",
            [id],
            |r| r.get(0),
        )?;
        if !active {
            return Err(StorageError::InvalidInput(
                "configure node public addresses before detecting",
            ));
        }
        let options = crate::control::options_or_none(tx, id)?.ok_or(
            StorageError::InvalidInput("configure node public addresses before detecting"),
        )?;
        let registered_raw = if family == 4 {
            &options.ipv4
        } else {
            &options.ipv6
        };
        if registered_raw.parse::<IpAddr>().ok() != Some(address) {
            return Err(StorageError::InvalidInput(cfg.err_not_registered));
        }
        let report_json = serde_json::to_string(&report)
            .map_err(|_| StorageError::InvalidInput(cfg.err_stored_reports))?;
        if report_json.len() > 16_384 {
            return Err(StorageError::InvalidInput(cfg.err_stored_reports));
        }
        let checked_at_ms = integer(K::report_checked_at(report).max(1));
        tx.execute(
            "INSERT INTO node_ip_unlock_reports(node_id, family, address, checked_at_ms, report_json)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(node_id, family) DO UPDATE SET
                address = excluded.address,
                checked_at_ms = excluded.checked_at_ms,
                report_json = excluded.report_json",
            params![id, family, address.to_string(), checked_at_ms, report_json],
        )?;
        crate::control::configuration_audit(tx, cfg.audit_detected, "node", id)?;
        Ok(())
    }
}

pub(crate) fn for_clients<'a>(
    main_db: &Connection,
    metrics_db: &Connection,
    nodes: impl Iterator<Item = &'a str>,
    now: u64,
) -> Result<Checks, StorageError> {
    let ids = json!(nodes.collect::<Vec<_>>()).to_string();
    Kind::IpUnlock.load(main_db, metrics_db, &ids, now)
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::IpUnlock => "ip_unlock",
        }
    }

    pub(crate) fn load(
        self,
        main_db: &Connection,
        metrics_db: &Connection,
        ids: &str,
        now: u64,
    ) -> Result<Checks, StorageError> {
        let prefix = self.prefix();
        // Read latest accepted agent_version from `metrics.node_live_state`, falling back to
        // `nodes.enrolled_agent_version` when a node has not yet sent a heartbeat.
        let mut live_versions: HashMap<String, String> = HashMap::new();
        {
            let mut stmt = metrics_db.prepare_cached(
                "SELECT node_id, agent_version FROM node_live_state
                 WHERE node_id IN (SELECT value FROM json_each(?1))",
            )?;
            let mut rows = stmt.query([ids])?;
            while let Some(row) = rows.next()? {
                live_versions.insert(row.get(0)?, row.get(1)?);
            }
        }
        let mut statement = main_db.prepare_cached(&format!(
            "SELECT n.id, n.enrolled_agent_version, c.agent_version, c.available,
                    k.family, k.state, k.error, k.created_at_ms, k.finished_at_ms, k.expires_at_ms
             FROM nodes n
             LEFT JOIN {prefix}_collectors c ON c.node_id = n.id
             LEFT JOIN {prefix}_checks k ON k.node_id = n.id
             WHERE n.id IN (SELECT value FROM json_each(?1))
             ORDER BY n.id, k.family"
        ))?;
        let mut rows = statement.query([ids])?;
        let mut nodes = HashMap::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let enrolled_ver: String = row.get(1)?;
            let collector_ver: Option<String> = row.get(2)?;
            let available: Option<i64> = row.get(3)?;
            let current_ver = live_versions
                .get(&id)
                .map_or(enrolled_ver.as_str(), String::as_str);
            let matched = collector_ver.as_deref() == Some(current_ver);
            let capability = match (matched, available) {
                (true, Some(1)) => "ready",
                (true, Some(_)) => "unavailable",
                _ => "pending",
            };
            let (_, checks) = nodes.entry(id).or_insert_with(|| (capability, Vec::new()));
            if let Some(family) = row.get::<_, Option<u8>>(4)? {
                let state: String = row.get(5)?;
                let error: String = row.get(6)?;
                let deadline = unsigned(row.get(9)?);
                let expired = matches!(state.as_str(), "pending" | "running") && deadline <= now;
                checks.push(json!({
                    "family": family,
                    "state": if expired { "failed" } else { &state },
                    "error": if expired { "timeout" } else { &error },
                    "created_at_unix_ms": unsigned(row.get(7)?),
                    "finished_at_unix_ms": unsigned(row.get(8)?),
                }));
            }
        }
        Ok(Checks {
            capability_key: format!("{prefix}_capability"),
            list_key: format!("{prefix}_checks"),
            nodes,
        })
    }
}

pub(crate) struct Checks {
    capability_key: String,
    list_key: String,
    nodes: HashMap<String, (&'static str, Vec<Value>)>,
}

impl Checks {
    pub(crate) fn decorate(&mut self, id: &str, value: &mut Value) {
        if let Some((capability, checks)) = self.nodes.remove(id) {
            value[&self.capability_key] = json!(capability);
            value[&self.list_key] = Value::Array(checks);
        }
    }
}
