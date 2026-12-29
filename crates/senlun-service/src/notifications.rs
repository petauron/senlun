//! Bounded alert evaluation and a durable webhook outbox. No network operation
//! runs while holding the SQLite connection; the Service owns one sender worker.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::json;
use uuid::Uuid;

use crate::{
    control::{
        AlertRule, NodeOptions, ScopeMode, TrafficBatch, integer, list_alert_rules,
        options_or_none, unsigned, validate_webhook,
    },
    storage::{Storage, StorageError, audit, with_read_snapshot},
};

const MAX_NODES: usize = 1_000;
const MAX_RULES: usize = 128;
// Every supported node/rule combination has one row; evaluation reads rows
// individually, so increasing persistent capacity does not cache incidents.
const MAX_INCIDENTS: usize = MAX_NODES * MAX_RULES;
const MAX_DELIVERIES: usize = 256;
const DELIVERY_BATCH: usize = 4;
const MAX_ATTEMPTS: u32 = 5;
const DELIVERY_LEASE_MS: u64 = 30_000;
const MAX_PAYLOAD_BYTES: usize = 8192;

pub(crate) struct Delivery {
    pub id: String,
    pub lease_generation: i64,
    // Do not derive Debug: webhook URLs may contain administrator-provided keys.
    url: String,
    payload: String,
}

struct NodeState {
    name: String,
    created_at: u64,
    last_seen: Option<u64>,
    cpu: Option<f64>,
    memory: Option<f64>,
    disk: Option<f64>,
    traffic: Option<f64>,
    expiry: Option<u64>,
}

struct Incident {
    id: String,
    status: String,
    opened_at: u64,
    // Timestamp (unix ms) of the last genuinely enqueued firing notification (0 if none).
    last_sent_at: u64,
    firing_notified: bool,
    recovery_pending: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnqueueOutcome {
    Enqueued,
    AlreadyPending,
    NoTargets,
    OutboxFull,
}

impl Storage {
    pub(crate) fn evaluate_alerts(
        &self,
        now_ms: u64,
        offline_after_ms: u64,
    ) -> Result<(), StorageError> {
        let lock = self.acquire_shared_lock()?;
        let metrics_r = self.metrics_reader()?;
        let mut db = self.main_writer(&lock)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let offline_after_ms = crate::control::effective_offline_ms(&tx, offline_after_ms)?;
        let (enabled, rules, nodes) = with_read_snapshot(&metrics_r, |metrics_db| {
            crate::control::advance_expiry_estimates(&tx, metrics_db, now_ms, offline_after_ms)?;
            let enabled: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM alert_rules WHERE enabled = 1)",
                [],
                |row| row.get(0),
            )?;
            if !enabled {
                return Ok((false, Vec::new(), HashMap::new()));
            }
            let rules = list_alert_rules(&tx)?;
            let nodes = load_nodes(&tx, metrics_db, now_ms, &rules)?;
            Ok((true, rules, nodes))
        })?;
        if !enabled {
            tx.execute("DELETE FROM alert_deliveries", [])?;
            tx.execute(
                "UPDATE alert_incidents
                 SET status=CASE WHEN status='superseded' THEN 'superseded' ELSE 'resolved' END,
                     updated_at_ms=CASE WHEN status NOT IN ('resolved','superseded') THEN ?1 ELSE updated_at_ms END,
                     firing_notified=0,recovery_pending=0
                 WHERE status NOT IN ('resolved','superseded') OR firing_notified!=0 OR recovery_pending!=0",
                [integer(now_ms)],
            )?;
            tx.commit()?;
            return Ok(());
        }
        let occupied: i64 =
            tx.query_row("SELECT count(*) FROM alert_incidents", [], |row| row.get(0))?;
        let mut incident_slots =
            MAX_INCIDENTS.saturating_sub(usize::try_from(occupied).unwrap_or(MAX_INCIDENTS));
        for rule in rules {
            if !rule.enabled {
                tx.execute("DELETE FROM alert_deliveries WHERE incident_id IN (SELECT id FROM alert_incidents WHERE rule_id=?1)", [&rule.id])?;
                tx.execute(
                    "UPDATE alert_incidents
                     SET status=CASE WHEN status='superseded' THEN 'superseded' ELSE 'resolved' END,
                         updated_at_ms=CASE WHEN status NOT IN ('resolved','superseded') THEN ?2 ELSE updated_at_ms END,
                         firing_notified=0,recovery_pending=0
                     WHERE rule_id=?1 AND (status NOT IN ('resolved','superseded') OR firing_notified!=0 OR recovery_pending!=0)",
                    params![rule.id, integer(now_ms)],
                )?;
                continue;
            }
            retire_unassigned(&tx, &rule, &nodes, now_ms)?;
            if rule.effective_scope_mode() == ScopeMode::All {
                for (node_id, node) in &nodes {
                    evaluate_node(
                        &tx,
                        &rule,
                        node_id,
                        node,
                        now_ms,
                        offline_after_ms,
                        &mut incident_slots,
                    )?;
                }
            } else {
                for node_id in &rule.node_ids {
                    if let Some(node) = nodes.get(node_id) {
                        evaluate_node(
                            &tx,
                            &rule,
                            node_id,
                            node,
                            now_ms,
                            offline_after_ms,
                            &mut incident_slots,
                        )?;
                    }
                }
            }
        }
        tx.execute("DELETE FROM alert_deliveries WHERE incident_id IN (SELECT a.id FROM alert_incidents a JOIN nodes n ON n.id=a.node_id WHERE n.disabled_at_ms IS NOT NULL)", [])?;
        tx.execute(
            "UPDATE alert_incidents
             SET status=CASE WHEN status='superseded' THEN 'superseded' ELSE 'resolved' END,
                 updated_at_ms=CASE WHEN status NOT IN ('resolved','superseded') THEN ?1 ELSE updated_at_ms END,
                 firing_notified=0,recovery_pending=0
             WHERE node_id IN (SELECT id FROM nodes WHERE disabled_at_ms IS NOT NULL)
               AND (status NOT IN ('resolved','superseded') OR firing_notified!=0 OR recovery_pending!=0)",
            [integer(now_ms)],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Claim up to four messages with a bounded lease and monotonically incremented `lease_generation`.
    pub(crate) fn pending_deliveries(&self, now_ms: u64) -> Result<Vec<Delivery>, StorageError> {
        let lock = self.acquire_shared_lock()?;
        let mut db = self.main_writer(&lock)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut statement = tx.prepare(
            "SELECT d.id, d.payload, d.lease_generation, c.kind, c.url, c.enabled
             FROM alert_deliveries d
             JOIN alert_channels c ON c.id = d.channel_id
             WHERE d.next_attempt_ms <= ?1 AND d.attempts < ?2
             ORDER BY d.next_attempt_ms ASC, d.created_at_ms ASC, d.id ASC
             LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![
                integer(now_ms),
                MAX_ATTEMPTS,
                i64::try_from(DELIVERY_BATCH).expect("delivery batch fits SQLite")
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)? != 0,
                ))
            },
        )?;
        let mut deliveries = Vec::with_capacity(DELIVERY_BATCH);
        for row in rows {
            let (id, payload, lease_generation, kind, url, enabled) = row?;
            if !enabled {
                tx.execute("DELETE FROM alert_deliveries WHERE id = ?1", [&id])?;
                continue;
            }
            validate_webhook(&url)?;
            if kind != "webhook" || payload.len() > MAX_PAYLOAD_BYTES {
                return Err(StorageError::InvalidInput("invalid stored alert delivery"));
            }
            let next_generation = lease_generation.saturating_add(1);
            tx.execute(
                "UPDATE alert_deliveries
                 SET next_attempt_ms = ?2, lease_generation = ?3
                 WHERE id = ?1",
                params![
                    id,
                    integer(now_ms.saturating_add(DELIVERY_LEASE_MS)),
                    next_generation
                ],
            )?;
            deliveries.push(Delivery {
                id,
                lease_generation: next_generation,
                url,
                payload,
            });
        }
        drop(statement);
        tx.commit()?;
        Ok(deliveries)
    }

    pub(crate) fn delivery_result(
        &self,
        id: &str,
        lease_generation: i64,
        success: bool,
        now_ms: u64,
    ) -> Result<(), StorageError> {
        let lock = self.acquire_shared_lock()?;
        let mut db = self.main_writer(&lock)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let delivery: Option<(u32, String, String)> = tx
            .query_row(
                "SELECT attempts, incident_id, channel_id
                 FROM alert_deliveries
                 WHERE id = ?1 AND lease_generation = ?2",
                params![id, lease_generation],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((attempts, incident_id, channel_id)) = delivery else {
            // Either replaced by a newer transition or superseded by a newer lease_generation.
            return Ok(());
        };
        if success || attempts + 1 >= MAX_ATTEMPTS {
            if !success {
                let subject = format!("{incident_id}/{channel_id}/{id}");
                let dedup_cutoff = integer(now_ms.saturating_sub(60_000));
                let dedup_prefix = format!("{incident_id}/{channel_id}/%");
                let recently_logged: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM audit_events
                        WHERE action = 'notification.failed'
                          AND happened_at_ms >= ?1
                          AND subject_id LIKE ?2
                     )",
                    params![dedup_cutoff, dedup_prefix],
                    |r| r.get(0),
                )?;
                if !recently_logged {
                    audit::insert_audit_structured(
                        &tx,
                        now_ms,
                        "notification.failed",
                        "system",
                        "notification",
                        &subject,
                        &json!({
                            "incident_id": incident_id,
                            "channel_id": channel_id,
                            "delivery_id": id
                        }),
                    )?;
                    tx.execute(
                        "DELETE FROM audit_events WHERE id IN (
                            SELECT id FROM audit_events
                            WHERE action = 'notification.failed'
                            ORDER BY id DESC LIMIT -1 OFFSET ?1
                         )",
                        [audit::MAX_NOTIFICATION_FAILURE_AUDIT_ROWS],
                    )?;
                }
                tracing::warn!("alert delivery exhausted its five attempts");
            }
            tx.execute(
                "DELETE FROM alert_deliveries WHERE id = ?1 AND lease_generation = ?2",
                params![id, lease_generation],
            )?;
        } else {
            let retry_ms = retry_delay_ms(attempts);
            tx.execute(
                "UPDATE alert_deliveries
                 SET attempts = attempts + 1, next_attempt_ms = ?2
                 WHERE id = ?1 AND lease_generation = ?3",
                params![
                    id,
                    integer(now_ms.saturating_add(retry_ms)),
                    lease_generation
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[allow(clippy::cast_precision_loss)]
type LiveNodeMetrics = (String, u64, f64, f64, f64, f64, f64);

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn load_nodes(
    main_db: &Connection,
    metrics_db: &Connection,
    now_ms: u64,
    rules: &[AlertRule],
) -> Result<HashMap<String, NodeState>, StorageError> {
    let mut all_traffic = false;
    let mut target_ids = HashSet::new();
    for rule in rules
        .iter()
        .filter(|rule| rule.enabled && rule.metric == "traffic")
    {
        if rule.effective_scope_mode() == ScopeMode::All {
            all_traffic = true;
            break;
        }
        target_ids.extend(rule.node_ids.iter().map(String::as_str));
    }

    let mut base_rows: Vec<(String, String, u64)> = {
        let mut stmt = main_db.prepare_cached(
            "SELECT id, enrolled_name, created_at_ms
             FROM nodes WHERE disabled_at_ms IS NULL
             ORDER BY id LIMIT ?1",
        )?;
        let rows = stmt.query_map(
            [i64::try_from(MAX_NODES).expect("node limit fits SQLite")],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    unsigned(row.get::<_, i64>(2)?),
                ))
            },
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let ids_json = json!(
        base_rows
            .iter()
            .map(|(id, ..)| id.as_str())
            .collect::<Vec<_>>()
    )
    .to_string();
    let mut live_map: HashMap<String, LiveNodeMetrics> = HashMap::new();
    if !base_rows.is_empty() {
        let mut stmt = metrics_db.prepare_cached(
            "SELECT node_id, host_name, last_seen_at_ms, cpu_usage_percent,
                    memory_used_bytes, memory_total_bytes, disk_used_bytes, disk_total_bytes
             FROM node_live_state
             WHERE node_id IN (SELECT value FROM json_each(?1))",
        )?;
        let mut rows = stmt.query([&ids_json])?;
        while let Some(row) = rows.next()? {
            live_map.insert(
                row.get(0)?,
                (
                    row.get(1)?,
                    unsigned(row.get::<_, i64>(2)?),
                    row.get::<_, f64>(3)?,
                    row.get::<_, i64>(4)? as f64,
                    row.get::<_, i64>(5)? as f64,
                    row.get::<_, i64>(6)? as f64,
                    row.get::<_, i64>(7)? as f64,
                ),
            );
        }
    }

    let mut targets = Vec::new();
    let mut nodes = HashMap::with_capacity(base_rows.len());
    for (id, enrolled_name, created_at) in base_rows.drain(..) {
        let options = options_or_none(main_db, &id)?;
        let live = live_map.get(&id);
        let needs_traffic = all_traffic || target_ids.contains(id.as_str());
        let name = options
            .as_ref()
            .map(|o| o.name.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| live.map(|l| l.0.as_str()))
            .unwrap_or(&enrolled_name)
            .to_owned();
        nodes.insert(
            id.clone(),
            NodeState {
                name,
                created_at,
                last_seen: live.map(|l| l.1),
                cpu: live.map(|l| l.2),
                memory: live.and_then(|l| percentage(Some(l.3), Some(l.4))),
                disk: live.and_then(|l| percentage(Some(l.5), Some(l.6))),
                traffic: None,
                expiry: options.as_ref().and_then(NodeOptions::effective_expiry),
            },
        );
        if needs_traffic {
            targets.push((id, options));
        }
    }
    let mut batch = TrafficBatch::load(
        main_db,
        metrics_db,
        targets.iter().map(|(id, _)| id.as_str()),
    )?;
    for (id, options) in targets {
        if let Some(node) = nodes.get_mut(&id) {
            let selected = batch.take(&id, options.as_ref(), now_ms).selected;
            node.traffic = selected.percentage;
        }
    }
    Ok(nodes)
}

// Unknown data breaks pending duration and cancels queued traffic transitions,
// but it cannot prove recovery of an already firing incident.
fn pause_evaluation(
    tx: &Transaction<'_>,
    rule: &AlertRule,
    incident: Option<&Incident>,
    now: u64,
) -> Result<(), StorageError> {
    let Some(incident) = incident else {
        return Ok(());
    };
    if rule.metric == "traffic" {
        let removed = tx.execute(
            "DELETE FROM alert_deliveries WHERE incident_id=?1",
            [&incident.id],
        )?;
        if incident.status == "resolved" && incident.recovery_pending {
            tx.execute(
                "UPDATE alert_incidents
                 SET status='superseded',updated_at_ms=?2,last_sent_at_ms=0,
                     firing_notified=0,recovery_pending=0
                 WHERE id=?1",
                params![incident.id, integer(now)],
            )?;
        } else if removed > 0 {
            // A temporary unknown traffic state cancels queued reminders/deliveries,
            // but keeps firing_notified for an already-firing episode so a later
            // confirmed healthy sample still sends recovery. Disables and retirements
            // clear firing_notified explicitly.
            tx.execute(
                "UPDATE alert_incidents SET last_sent_at_ms=0 WHERE id=?1",
                [&incident.id],
            )?;
        }
    }
    if incident.status == "pending" {
        let status = if rule.metric == "traffic" {
            "superseded"
        } else {
            "resolved"
        };
        tx.execute(
            "UPDATE alert_incidents
             SET status=?3,updated_at_ms=?2,firing_notified=0,recovery_pending=0
             WHERE id=?1",
            params![incident.id, integer(now), status],
        )?;
    }
    Ok(())
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

fn resolve_incident(
    tx: &Transaction<'_>,
    rule: &AlertRule,
    node_id: &str,
    node: &NodeState,
    incident: &Incident,
    now: u64,
) -> Result<(), StorageError> {
    if incident.status == "superseded" {
        return Ok(());
    }
    let message = truncate_utf8_bytes(&format!("{}: {} recovered", node.name, rule.name), 1024);
    let needs_recovery = (incident.status == "firing" && incident.firing_notified)
        || (incident.status == "resolved" && incident.recovery_pending);
    if incident.status != "resolved" {
        tx.execute(
            "UPDATE alert_incidents
             SET status='resolved',message=?2,updated_at_ms=?3,
                 firing_notified=0,recovery_pending=?4
             WHERE id=?1",
            params![
                incident.id,
                message,
                integer(now),
                i64::from(needs_recovery)
            ],
        )?;
    }
    if needs_recovery {
        let outcome = enqueue(tx, incident, rule, node_id, node, "resolved", &message, now)?;
        if matches!(
            outcome,
            EnqueueOutcome::Enqueued | EnqueueOutcome::AlreadyPending | EnqueueOutcome::NoTargets
        ) {
            tx.execute(
                "UPDATE alert_incidents SET recovery_pending=0 WHERE id=?1",
                [&incident.id],
            )?;
        }
    }
    Ok(())
}

fn load_incident(
    tx: &Transaction<'_>,
    node_id: &str,
    rule_id: &str,
) -> Result<Option<Incident>, StorageError> {
    Ok(tx
        .query_row(
            "SELECT id,status,opened_at_ms,last_sent_at_ms,firing_notified,recovery_pending
             FROM alert_incidents WHERE node_id=?1 AND rule_id=?2",
            params![node_id, rule_id],
            |row| {
                Ok(Incident {
                    id: row.get(0)?,
                    status: row.get(1)?,
                    opened_at: unsigned(row.get(2)?),
                    last_sent_at: unsigned(row.get(3)?),
                    firing_notified: row.get::<_, i64>(4)? != 0,
                    recovery_pending: row.get::<_, i64>(5)? != 0,
                })
            },
        )
        .optional()?)
}

fn open_or_resume_incident(
    tx: &Transaction<'_>,
    old: Option<Incident>,
    rule: &AlertRule,
    node_id: &str,
    now: u64,
    incident_slots: &mut usize,
) -> Result<Option<Incident>, StorageError> {
    let mut incident = if let Some(incident) = old {
        incident
    } else {
        if !reserve_incident(tx, incident_slots)? {
            return Ok(None);
        }
        let incident = Incident {
            id: Uuid::new_v4().to_string(),
            status: "pending".into(),
            opened_at: now,
            last_sent_at: 0,
            firing_notified: false,
            recovery_pending: false,
        };
        tx.execute(
            "INSERT INTO alert_incidents(
                 id,node_id,rule_id,status,message,opened_at_ms,updated_at_ms,
                 last_sent_at_ms,firing_notified,recovery_pending
             ) VALUES(?1,?2,?3,'pending','',?4,?4,0,0,0)",
            params![incident.id, node_id, rule.id, integer(now)],
        )?;
        incident
    };
    if incident.status == "resolved" || incident.status == "superseded" {
        incident.status = "pending".into();
        incident.opened_at = now;
        incident.firing_notified = false;
        incident.recovery_pending = false;
        if rule.metric == "traffic" {
            incident.last_sent_at = 0;
        }
    }
    Ok(Some(incident))
}

fn evaluate_node(
    tx: &Transaction<'_>,
    rule: &AlertRule,
    node_id: &str,
    node: &NodeState,
    now: u64,
    offline_after: u64,
    incident_slots: &mut usize,
) -> Result<(), StorageError> {
    let old = load_incident(tx, node_id, &rule.id)?;
    let Some(breached) = condition(rule, node, now, offline_after) else {
        pause_evaluation(tx, rule, old.as_ref(), now)?;
        return Ok(());
    };
    if !breached {
        if let Some(incident) = old {
            resolve_incident(tx, rule, node_id, node, &incident, now)?;
        }
        return Ok(());
    }
    let Some(mut incident) = open_or_resume_incident(tx, old, rule, node_id, now, incident_slots)?
    else {
        return Ok(());
    };
    let ready =
        now.saturating_sub(incident.opened_at) >= rule.duration_seconds.saturating_mul(1000);
    if incident.status == "pending" && ready {
        incident.status = "firing".into();
    }
    let reason = alert_reason(&rule.metric);
    let message = truncate_utf8_bytes(&format!("{}: {}: {reason}", node.name, rule.name), 1024);
    tx.execute(
        "UPDATE alert_incidents
         SET status=?2,message=?3,opened_at_ms=?4,updated_at_ms=?5,last_sent_at_ms=?6,
             firing_notified=?7,recovery_pending=?8
         WHERE id=?1 AND (status!=?2 OR message!=?3 OR opened_at_ms!=?4 OR last_sent_at_ms!=?6
             OR firing_notified!=?7 OR recovery_pending!=?8)",
        params![
            incident.id,
            incident.status,
            message,
            integer(incident.opened_at),
            integer(now),
            integer(incident.last_sent_at),
            i64::from(incident.firing_notified),
            i64::from(incident.recovery_pending)
        ],
    )?;
    if incident.status == "firing"
        && (incident.last_sent_at == 0
            || now.saturating_sub(incident.last_sent_at)
                >= rule.cooldown_seconds.saturating_mul(1000))
    {
        let outcome = enqueue(tx, &incident, rule, node_id, node, "firing", &message, now)?;
        if outcome == EnqueueOutcome::Enqueued {
            tx.execute(
                "UPDATE alert_incidents SET last_sent_at_ms=?2,firing_notified=1 WHERE id=?1",
                params![incident.id, integer(now)],
            )?;
        }
    }
    Ok(())
}

fn alert_reason(metric: &str) -> &'static str {
    match metric {
        "offline" => "node is offline",
        "cpu" => "CPU usage exceeded the configured threshold",
        "memory" => "memory usage exceeded the configured threshold",
        "disk" => "disk usage exceeded the configured threshold",
        "traffic" => "local traffic usage exceeded the configured threshold",
        "expiry" => "node expiry is within the configured warning window",
        _ => "monitoring rule triggered",
    }
}

// Elapsed seconds and fractional days are presentation/threshold values, not stored counters.
#[allow(clippy::cast_precision_loss)]
fn condition(rule: &AlertRule, node: &NodeState, now: u64, offline_after: u64) -> Option<bool> {
    let online = node
        .last_seen
        .is_some_and(|seen| now.saturating_sub(seen) <= offline_after);
    let value = match rule.metric.as_str() {
        "offline" => {
            let elapsed = now.saturating_sub(node.last_seen.unwrap_or(node.created_at));
            return Some(elapsed > offline_after);
        }
        "cpu" if online => node.cpu,
        "memory" if online => node.memory,
        "disk" if online => node.disk,
        "traffic" => node.traffic,
        "expiry" => {
            let days = node
                .expiry
                .map(|expiry| (expiry as f64 - now as f64) / 86_400_000.0);
            return days.map(|days| days <= rule.threshold);
        }
        _ => None,
    };
    value.map(|value| value >= rule.threshold)
}

fn reserve_incident(tx: &Transaction<'_>, available: &mut usize) -> Result<bool, StorageError> {
    if *available > 0 {
        *available -= 1;
        return Ok(true);
    }
    let removed = tx.execute("DELETE FROM alert_incidents WHERE id IN (SELECT id FROM alert_incidents WHERE status IN ('resolved','superseded') AND NOT EXISTS(SELECT 1 FROM alert_deliveries WHERE incident_id=alert_incidents.id) ORDER BY updated_at_ms,id LIMIT 1)", [])?;
    Ok(removed > 0)
}

#[allow(clippy::too_many_arguments)]
fn enqueue(
    tx: &Transaction<'_>,
    incident: &Incident,
    rule: &AlertRule,
    node_id: &str,
    node: &NodeState,
    event: &str,
    message: &str,
    now: u64,
) -> Result<EnqueueOutcome, StorageError> {
    // This is the administrator-approved disclosure: identifiers, names, rule,
    // state, time and a short reason. Never IPs, keys or raw/individual metrics.
    let payload = json!({ "status":event, "incident_id":incident.id, "node_id":node_id,
        "node_name":node.name, "rule_id":rule.id, "rule_name":rule.name,
        "message":message, "occurred_at_unix_ms":now })
    .to_string();
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(StorageError::InvalidInput(
            "alert payload exceeded its bound",
        ));
    }
    let mut channels = Vec::new();
    let mut required_slots = 0_usize;
    let mut skipped_same_event = false;
    for channel_id in &rule.channel_ids {
        let enabled: Option<bool> = tx
            .query_row(
                "SELECT enabled FROM alert_channels WHERE id = ?1",
                [channel_id],
                |row| Ok(row.get::<_, i64>(0)? != 0),
            )
            .optional()?;
        if enabled != Some(true) {
            continue;
        }
        let existing: Option<String> = tx
            .query_row(
                "SELECT payload FROM alert_deliveries WHERE incident_id=?1 AND channel_id=?2",
                params![incident.id, channel_id],
                |row| row.get(0),
            )
            .optional()?;
        // A cooldown reminder must not reset a failing current-episode delivery's
        // retry count, while stale rows from a previous episode must be replaced.
        if existing
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .is_some_and(|body| {
                body["status"].as_str() == Some(event)
                    && body["occurred_at_unix_ms"]
                        .as_u64()
                        .is_some_and(|occurred_at| occurred_at >= incident.opened_at)
            })
        {
            skipped_same_event = true;
            continue;
        }
        if existing.is_none() {
            required_slots += 1;
        }
        channels.push(channel_id);
    }
    if channels.is_empty() {
        return Ok(if skipped_same_event {
            EnqueueOutcome::AlreadyPending
        } else {
            EnqueueOutcome::NoTargets
        });
    }
    let count: i64 = tx.query_row("SELECT count(*) FROM alert_deliveries", [], |row| {
        row.get(0)
    })?;
    let count = usize::try_from(count).unwrap_or(MAX_DELIVERIES);
    if count.saturating_add(required_slots) > MAX_DELIVERIES {
        return Ok(EnqueueOutcome::OutboxFull);
    }
    for channel_id in channels {
        tx.execute(
            "INSERT INTO alert_deliveries(id,incident_id,channel_id,payload,attempts,lease_generation,next_attempt_ms,created_at_ms)
             VALUES(?1,?2,?3,?4,0,0,?5,?5)
             ON CONFLICT(incident_id,channel_id) DO UPDATE SET
                id=excluded.id,
                payload=excluded.payload,
                attempts=0,
                lease_generation=0,
                next_attempt_ms=excluded.next_attempt_ms,
                created_at_ms=excluded.created_at_ms",
            params![Uuid::new_v4().to_string(), incident.id, channel_id, payload, integer(now)],
        )?;
    }
    Ok(EnqueueOutcome::Enqueued)
}

fn retire_unassigned(
    tx: &Transaction<'_>,
    rule: &AlertRule,
    nodes: &HashMap<String, NodeState>,
    now: u64,
) -> Result<(), StorageError> {
    let mut statement =
        tx.prepare("SELECT id,node_id FROM alert_incidents WHERE rule_id=?1 LIMIT ?2")?;
    let rows = statement.query_map(
        params![
            rule.id,
            i64::try_from(MAX_INCIDENTS).expect("incident limit fits SQLite")
        ],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    for row in rows {
        let (id, node_id) = row?;
        if !nodes.contains_key(&node_id)
            || (rule.effective_scope_mode() == ScopeMode::Selected
                && !rule.node_ids.contains(&node_id))
        {
            tx.execute("DELETE FROM alert_deliveries WHERE incident_id=?1", [&id])?;
            tx.execute(
                "UPDATE alert_incidents
                 SET status='resolved',
                     updated_at_ms=CASE WHEN status!='resolved' THEN ?2 ELSE updated_at_ms END,
                     last_sent_at_ms=0,firing_notified=0,recovery_pending=0
                 WHERE id=?1 AND status!='superseded'
                   AND (status!='resolved' OR last_sent_at_ms!=0 OR firing_notified!=0 OR recovery_pending!=0)",
                params![id, integer(now)],
            )?;
        }
    }
    Ok(())
}

pub(crate) async fn send_delivery(delivery: &Delivery) -> bool {
    let Ok(url) = validate_webhook(&delivery.url) else {
        return false;
    };
    let Ok(client) = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(0)
        .build()
    else {
        return false;
    };
    client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(delivery.payload.clone())
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

fn retry_delay_ms(previous_failures: u32) -> u64 {
    5_000_u64.saturating_mul(1_u64 << previous_failures.min(MAX_ATTEMPTS))
}

fn percentage(used: Option<f64>, total: Option<f64>) -> Option<f64> {
    let (used, total) = (used?, total?);
    (used.is_finite() && total.is_finite() && total > 0.0).then_some(used / total * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Channel;

    fn node() -> NodeState {
        NodeState {
            name: "example".into(),
            created_at: 1,
            last_seen: Some(1000),
            cpu: Some(90.0),
            memory: Some(80.0),
            disk: None,
            traffic: Some(99.0),
            expiry: Some(86_400_000),
        }
    }

    fn rule(metric: &str) -> AlertRule {
        AlertRule {
            id: "rule".into(),
            name: "example".into(),
            scope_mode: None,
            node_ids: Vec::new(),
            metric: metric.into(),
            threshold: 85.0,
            duration_seconds: 10,
            cooldown_seconds: 60,
            channel_ids: Vec::new(),
            enabled: true,
        }
    }

    #[test]
    fn stale_or_missing_usage_is_not_a_proven_recovery() {
        assert_eq!(condition(&rule("cpu"), &node(), 1000, 90_000), Some(true));
        assert_eq!(condition(&rule("cpu"), &node(), 100_000, 90_000), None);
        assert_eq!(condition(&rule("disk"), &node(), 1000, 90_000), None);
        assert_eq!(
            condition(&rule("offline"), &node(), 100_000, 90_000),
            Some(true)
        );
    }

    #[test]
    fn expiry_uses_days_remaining_and_percentages_require_a_denominator() {
        let mut expiry = rule("expiry");
        expiry.threshold = 1.0;
        assert_eq!(condition(&expiry, &node(), 0, 90_000), Some(true));
        assert_eq!(percentage(Some(50.0), Some(100.0)), Some(50.0));
        assert_eq!(percentage(Some(0.0), Some(0.0)), None);
        assert_eq!(percentage(None, Some(100.0)), None);
    }

    #[test]
    fn nontraffic_rules_do_not_require_traffic_table() {
        let (_dir, storage, _) = configured_storage();
        let mut disabled = rule("traffic");
        disabled.id.clear();
        disabled.enabled = false;
        storage.save_alert_rule(&mut disabled).unwrap();
        storage
            .metrics_writer_raw()
            .unwrap()
            .execute_batch("DROP TABLE traffic_periods")
            .unwrap();
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        assert_eq!(incident_status(&storage), "pending");
    }

    #[test]
    fn mixed_rules_only_read_traffic_for_assigned_nodes() {
        let (_dir, storage, assigned) = configured_storage();
        let unassigned = crate::control_tests::enroll_node(&storage);
        let now = crate::storage::unix_time_ms().unwrap();
        storage
            .ingest(
                &crate::storage::hash_token(&unassigned.agent_token),
                &crate::control_tests::sample(now, 0, 0),
                now,
            )
            .unwrap();
        for id in [&assigned, &unassigned.node_id] {
            storage
                .save_node_options(
                    id,
                    &mut NodeOptions {
                        name: "node".into(),
                        currency: "USD".into(),
                        traffic_limit_bytes: 100,
                        traffic_limit_type: "sum".into(),
                        traffic_reset_day: 1,
                        ..NodeOptions::default()
                    },
                )
                .unwrap();
            set_local_traffic(&storage, id, 95, now);
        }
        let mut cpu = rule("cpu");
        cpu.id.clear();
        cpu.threshold = 5.0;
        cpu.duration_seconds = 0;
        storage.save_alert_rule(&mut cpu).unwrap();
        let mut traffic = rule("traffic");
        traffic.id.clear();
        traffic.duration_seconds = 0;
        traffic.node_ids.push(assigned.clone());
        storage.save_alert_rule(&mut traffic).unwrap();
        storage.evaluate_alerts(now, 90_000).unwrap();
        assert_eq!(incident_flags(&storage, &traffic.id).0, "firing");
        assert_eq!(incident_flags(&storage, &cpu.id).0, "firing");
        let main_r = storage.main_reader().unwrap();
        let metrics_r = storage.metrics_reader().unwrap();
        let nodes = load_nodes(&main_r, &metrics_r, now, &[cpu, traffic]).unwrap();
        assert_eq!(nodes[&unassigned.node_id].traffic, None);
        assert_eq!(nodes[&assigned].traffic, Some(95.0));
    }

    #[test]
    fn offline_traffic_rolls_over_on_the_configured_billing_day() {
        let (_directory, storage, node_id) = configured_storage();
        let mut options = NodeOptions {
            id: node_id.clone(),
            name: "test-node".into(),
            currency: "USD".into(),
            traffic_limit_bytes: 100,
            traffic_limit_type: "sum".into(),
            traffic_reset_day: 15,
            ..NodeOptions::default()
        };
        storage.save_node_options(&node_id, &mut options).unwrap();
        let billing_boundary = u64::try_from(
            time::Date::from_calendar_date(2026, time::Month::September, 15)
                .unwrap()
                .midnight()
                .assume_utc()
                .unix_timestamp(),
        )
        .unwrap()
            * 1000;
        let old_cycle =
            crate::control::period_start(billing_boundary - 1, options.traffic_reset_day);
        // This fixture represents a pre-existing UTC schedule.
        storage
            .main_writer_raw()
            .unwrap()
            .execute(
                "UPDATE node_options
                 SET traffic_reset_prev_day=NULL, traffic_reset_effective_at_ms=NULL
                 WHERE node_id=?1",
                [&node_id],
            )
            .unwrap();
        storage
            .metrics_writer_raw()
            .unwrap()
            .execute(
                "INSERT INTO traffic_periods(
                     node_id,cycle_start_ms,counter_epoch,last_raw_up,last_raw_down,
                     accumulated_up,accumulated_down,updated_at_ms
                 ) VALUES(?1,?2,0,40,50,40,50,?3)",
                params![node_id, integer(old_cycle), integer(billing_boundary - 1)],
            )
            .unwrap();
        let main_r = storage.main_reader().unwrap();
        let metrics_r = storage.metrics_reader().unwrap();
        assert_eq!(
            load_nodes(
                &main_r,
                &metrics_r,
                billing_boundary - 1,
                &[rule("traffic")]
            )
            .unwrap()[&node_id]
                .traffic,
            Some(90.0)
        );
        assert_eq!(
            load_nodes(&main_r, &metrics_r, billing_boundary, &[rule("traffic")]).unwrap()
                [&node_id]
                .traffic,
            Some(0.0)
        );
        let retained: i64 = metrics_r
            .query_row(
                "SELECT accumulated_up+accumulated_down FROM traffic_periods WHERE node_id=?1",
                [node_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(retained, 90);
    }

    #[test]
    fn traffic_period_alert_fires_and_recovers_on_the_next_approximate_cycle() {
        let (_directory, storage, node) = crate::control_tests::fixture();
        let mut options = NodeOptions {
            id: node.node_id.clone(),
            name: "test-node".into(),
            currency: "USD".into(),
            traffic_limit_bytes: 100,
            traffic_limit_type: "sum".into(),
            traffic_reset_day: 29,
            ..NodeOptions::default()
        };
        storage
            .save_node_options(&node.node_id, &mut options)
            .unwrap();
        let state = storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap();
        let boundary = state["nodes"][0]["traffic_next_reset_unix_ms"]
            .as_u64()
            .unwrap();
        let mut traffic = rule("traffic");
        traffic.id.clear();
        traffic.node_ids = vec![node.node_id.clone()];
        traffic.threshold = 50.0;
        traffic.duration_seconds = 0;
        storage.save_alert_rule(&mut traffic).unwrap();
        let token = crate::storage::hash_token(&node.agent_token);
        storage
            .ingest(
                &token,
                &crate::control_tests::sample(boundary - 2000, 1000, 2000),
                boundary - 2000,
            )
            .unwrap();
        storage
            .ingest(
                &token,
                &crate::control_tests::sample(boundary + 1000, 1060, 2000),
                boundary + 1000,
            )
            .unwrap();
        storage.evaluate_alerts(boundary + 1000, 90_000).unwrap();
        let status = || -> String {
            storage
                .main_reader()
                .unwrap()
                .query_row(
                    "SELECT status FROM alert_incidents WHERE node_id=?1 AND rule_id=?2",
                    params![node.node_id, traffic.id],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_eq!(status(), "firing");

        let next = crate::control::period_start(boundary + 35 * 86_400_000, 29);
        storage.evaluate_alerts(next, 90_000).unwrap();
        assert_eq!(
            status(),
            "firing",
            "absence of a new sample is not recovery"
        );
        storage
            .ingest(
                &token,
                &crate::control_tests::sample(next + 1000, 1070, 2000),
                next + 1000,
            )
            .unwrap();
        storage.evaluate_alerts(next + 1000, 90_000).unwrap();
        assert_eq!(
            status(),
            "resolved",
            "a lower new-cycle count recovers automatically"
        );
    }

    fn configured_storage() -> (tempfile::TempDir, Storage, String) {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        let secret = storage.create_enrollment(600, 1000).unwrap();
        let enrolled = storage
            .enroll(
                &senlun_protocol::EnrollmentRequest {
                    protocol_version: senlun_protocol::PROTOCOL_VERSION,
                    node_name: "test-node".into(),
                    agent_version: "test".into(),
                    region: String::new(),
                    group: String::new(),
                },
                &crate::storage::hash_token(&secret.token),
                100,
                1000,
            )
            .unwrap();
        let mut channel = Channel {
            id: String::new(),
            name: "test-channel".into(),
            kind: "webhook".into(),
            url: "https://example.invalid/senlun-test".into(),
            enabled: true,
        };
        storage.save_channel(&mut channel).unwrap();
        let mut offline = rule("offline");
        offline.id = String::new();
        offline.channel_ids = vec![channel.id];
        storage.save_alert_rule(&mut offline).unwrap();
        (directory, storage, enrolled.node_id)
    }

    fn incident_status(storage: &Storage) -> String {
        storage
            .main_reader()
            .unwrap()
            .query_row("SELECT status FROM alert_incidents", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn duration_and_recovery_replace_an_in_flight_firing_message() {
        let (_directory, storage, node_id) = configured_storage();
        storage.evaluate_alerts(100_000, 90_000).unwrap();
        assert_eq!(incident_status(&storage), "pending");
        assert!(storage.pending_deliveries(100_000).unwrap().is_empty());
        storage.evaluate_alerts(109_999, 90_000).unwrap();
        assert_eq!(incident_status(&storage), "pending");
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        assert_eq!(incident_status(&storage), "firing");
        let firing = storage.pending_deliveries(110_000).unwrap().pop().unwrap();
        let body: serde_json::Value = serde_json::from_str(&firing.payload).unwrap();
        assert_eq!(body["status"], "firing");
        for forbidden in ["ip", "token", "snapshot", "value", "threshold"] {
            assert!(body.get(forbidden).is_none());
        }
        set_node_seen(&storage, &node_id, 110_001);
        storage.evaluate_alerts(110_001, 90_000).unwrap();
        assert_eq!(incident_status(&storage), "resolved");
        storage
            .delivery_result(&firing.id, firing.lease_generation, true, 110_002)
            .unwrap();
        let recovery = storage.pending_deliveries(110_002).unwrap().pop().unwrap();
        assert_ne!(recovery.id, firing.id);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&recovery.payload).unwrap()["status"],
            "resolved"
        );
    }

    #[test]
    fn delivery_attempts_survive_restart_and_stop_after_five_failures() {
        let (directory, storage, _node_id) = configured_storage();
        storage.evaluate_alerts(100_000, 90_000).unwrap();
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        let delivery = storage.pending_deliveries(110_000).unwrap().pop().unwrap();
        storage
            .delivery_result(&delivery.id, delivery.lease_generation, false, 110_000)
            .unwrap();
        drop(storage);
        let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        assert!(storage.pending_deliveries(114_999).unwrap().is_empty());
        for now in [115_000, 125_000, 145_000, 185_000] {
            let retry = storage.pending_deliveries(now).unwrap().pop().unwrap();
            assert_eq!(retry.id, delivery.id);
            storage
                .delivery_result(&retry.id, retry.lease_generation, false, now)
                .unwrap();
        }
        assert!(storage.pending_deliveries(1_000_000).unwrap().is_empty());
        let failures: Vec<_> = storage
            .audit_events(100)
            .unwrap()
            .into_iter()
            .filter(|event| event.action == "notification.failed")
            .collect();
        assert_eq!(failures.len(), 1);
        assert!(failures[0].subject.ends_with(&delivery.id));
        assert!(!failures[0].subject.contains("https://"));
    }

    fn incident_flags(storage: &Storage, rule_id: &str) -> (String, i64, i64, i64) {
        storage
            .main_reader()
            .unwrap()
            .query_row(
                "SELECT status,last_sent_at_ms,firing_notified,recovery_pending
                 FROM alert_incidents WHERE rule_id=?1",
                [rule_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap()
    }

    fn set_node_seen(storage: &Storage, node_id: &str, seen_ms: u64) {
        storage
            .metrics_writer_raw()
            .unwrap()
            .execute(
                "INSERT INTO node_live_state(
                     node_id,last_seen_at_ms,last_collected_at_ms,last_sample_id,
                     host_name,agent_version,uptime_seconds,cpu_usage_percent,
                     load_one,load_five,load_fifteen,memory_total_bytes,memory_used_bytes,
                     swap_total_bytes,swap_used_bytes,disk_total_bytes,disk_used_bytes,
                     net_rx_bps,net_tx_bps,net_total_rx_bytes,net_total_tx_bytes
                 ) VALUES(?1,?2,?2,'seen-sample','test-node','test',1,0,0,0,0,100,0,0,0,100,0,0,0,0,0)
                 ON CONFLICT(node_id) DO UPDATE SET last_seen_at_ms=excluded.last_seen_at_ms",
                params![node_id, integer(seen_ms)],
            )
            .unwrap();
    }

    #[test]
    fn in_app_only_and_disabled_channel_alerts_do_not_emit_spurious_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        let secret = storage.create_enrollment(600, 1_000).unwrap();
        let enrolled = storage
            .enroll(
                &senlun_protocol::EnrollmentRequest {
                    protocol_version: senlun_protocol::PROTOCOL_VERSION,
                    node_name: "in-app-node".into(),
                    agent_version: "test".into(),
                    region: String::new(),
                    group: String::new(),
                },
                &crate::storage::hash_token(&secret.token),
                100,
                1_000,
            )
            .unwrap();
        let mut disabled_channel = Channel {
            id: String::new(),
            name: "disabled-channel".into(),
            kind: "webhook".into(),
            url: "https://example.invalid/disabled".into(),
            enabled: false,
        };
        storage.save_channel(&mut disabled_channel).unwrap();
        let mut in_app_rule = rule("offline");
        in_app_rule.id.clear();
        in_app_rule.name = "in-app-offline".into();
        storage.save_alert_rule(&mut in_app_rule).unwrap();
        let mut disabled_rule = rule("offline");
        disabled_rule.id.clear();
        disabled_rule.name = "disabled-channel-offline".into();
        disabled_rule.channel_ids = vec![disabled_channel.id.clone()];
        storage.save_alert_rule(&mut disabled_rule).unwrap();

        storage.evaluate_alerts(100_000, 90_000).unwrap();
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        for rule_id in [&in_app_rule.id, &disabled_rule.id] {
            assert_eq!(
                incident_flags(&storage, rule_id),
                ("firing".into(), 0, 0, 0)
            );
        }
        assert!(storage.pending_deliveries(110_000).unwrap().is_empty());

        set_node_seen(&storage, &enrolled.node_id, 110_001);
        storage.evaluate_alerts(110_001, 90_000).unwrap();
        for rule_id in [&in_app_rule.id, &disabled_rule.id] {
            assert_eq!(
                incident_flags(&storage, rule_id),
                ("resolved".into(), 0, 0, 0)
            );
        }
        disabled_channel.enabled = true;
        storage.save_channel(&mut disabled_channel).unwrap();
        storage.evaluate_alerts(110_002, 90_000).unwrap();
        assert!(storage.pending_deliveries(110_002).unwrap().is_empty());
    }

    #[test]
    fn cooldown_suppressed_firing_skips_recovery_and_recovery_preserves_cooldown() {
        let (_directory, storage, node_id) = configured_storage();
        let rule_id: String = storage
            .main_reader()
            .unwrap()
            .query_row("SELECT id FROM alert_rules", [], |row| row.get(0))
            .unwrap();

        // Episode 1 fires at 110_000 and recovers at 150_000 (cooldown is 60_000 ms).
        storage.evaluate_alerts(100_000, 90_000).unwrap();
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("firing".into(), 110_000, 1, 0)
        );
        let firing = storage.pending_deliveries(110_000).unwrap().pop().unwrap();
        storage
            .delivery_result(&firing.id, firing.lease_generation, true, 110_001)
            .unwrap();

        set_node_seen(&storage, &node_id, 150_000);
        storage.evaluate_alerts(150_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("resolved".into(), 110_000, 0, 0)
        );
        let recovery = storage.pending_deliveries(150_000).unwrap().pop().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&recovery.payload).unwrap()["status"],
            "resolved"
        );
        storage
            .delivery_result(&recovery.id, recovery.lease_generation, true, 150_001)
            .unwrap();

        // Episode 2 breaches and recovers while still within firing cooldown (until 170_000).
        set_node_seen(&storage, &node_id, 50_000);
        storage.evaluate_alerts(155_000, 90_000).unwrap();
        storage.evaluate_alerts(165_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("firing".into(), 110_000, 0, 0)
        );
        assert!(storage.pending_deliveries(165_000).unwrap().is_empty());

        set_node_seen(&storage, &node_id, 166_000);
        storage.evaluate_alerts(166_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("resolved".into(), 110_000, 0, 0)
        );
        assert!(storage.pending_deliveries(166_000).unwrap().is_empty());

        // Episode 3 fires at 177_000: >60s after firing (110_000), <60s after recovery (150_000).
        set_node_seen(&storage, &node_id, 60_000);
        storage.evaluate_alerts(167_000, 90_000).unwrap();
        storage.evaluate_alerts(177_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("firing".into(), 177_000, 1, 0)
        );
        let next_firing = storage.pending_deliveries(177_000).unwrap().pop().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&next_firing.payload).unwrap()["status"],
            "firing"
        );
    }

    fn fill_outbox(storage: &Storage, total: usize) {
        let pad_nodes: Vec<String> = (0..8)
            .map(|index| format!("00000000-0000-4000-8000-00000000000{index}"))
            .collect();
        let pad_channels: Vec<String> = (0..4)
            .map(|index| format!("10000000-0000-4000-8000-00000000000{index}"))
            .collect();
        let pad_rules: Vec<String> = (0..8)
            .map(|index| format!("20000000-0000-4000-8000-00000000000{index}"))
            .collect();
        {
            let db = storage.main_writer_raw().unwrap();
            for (index, node_id) in pad_nodes.iter().enumerate() {
                db.execute(
                    "INSERT OR IGNORE INTO nodes(
                         id,token_hash,enrolled_name,enrolled_agent_version,created_at_ms,updated_at_ms
                     ) VALUES(?1,?2,?1,'test',1,1)",
                    params![node_id, format!("{index:064x}")],
                )
                .unwrap();
            }
            for (index, channel_id) in pad_channels.iter().enumerate() {
                db.execute(
                    "INSERT OR IGNORE INTO alert_channels(id,name,kind,url,enabled,created_at_ms,updated_at_ms)
                     VALUES(?1,?2,'webhook','https://example.invalid/pad',1,1,1)",
                    params![channel_id, format!("pad-{index}")],
                )
                .unwrap();
            }
            for (index, rule_id) in pad_rules.iter().enumerate() {
                db.execute(
                    "INSERT OR IGNORE INTO alert_rules(
                         id,name,metric,threshold,duration_seconds,cooldown_seconds,
                         scope_mode,enabled,created_at_ms,updated_at_ms
                     ) VALUES(?1,?2,'disk',85.0,10,60,'selected',1,1,1)",
                    params![rule_id, format!("pad-rule-{index}")],
                )
                .unwrap();
                for node_id in &pad_nodes {
                    db.execute(
                        "INSERT OR IGNORE INTO alert_rule_nodes(rule_id,node_id) VALUES(?1,?2)",
                        params![rule_id, node_id],
                    )
                    .unwrap();
                }
            }
            let mut inserted = 0;
            for (rule_index, rule_id) in pad_rules.iter().enumerate() {
                for (node_index, node_id) in pad_nodes.iter().enumerate() {
                    let incident_id =
                        format!("30000000-0000-4000-8000-00000000{rule_index:02}{node_index:02}");
                    db.execute(
                        "INSERT OR IGNORE INTO alert_incidents(
                             id,node_id,rule_id,status,message,opened_at_ms,updated_at_ms,
                             last_sent_at_ms,firing_notified,recovery_pending
                         ) VALUES(?1,?2,?3,'firing','pad',1,1,1,1,0)",
                        params![incident_id, node_id, rule_id],
                    )
                    .unwrap();
                    for channel_id in &pad_channels {
                        if inserted >= total {
                            break;
                        }
                        db.execute(
                            "INSERT OR IGNORE INTO alert_deliveries(
                                 id,incident_id,channel_id,payload,attempts,lease_generation,next_attempt_ms,created_at_ms
                             ) VALUES(?1,?2,?3,'{\"status\":\"firing\"}',0,0,999999999,1)",
                            params![
                                format!("40000000-0000-4000-8000-{inserted:012}"),
                                incident_id,
                                channel_id
                            ],
                        )
                        .unwrap();
                        inserted += 1;
                    }
                    if inserted >= total {
                        break;
                    }
                }
                if inserted >= total {
                    break;
                }
            }
        }
        for node_id in &pad_nodes {
            set_node_seen(storage, node_id, 999_999_999);
        }
    }

    #[test]
    fn outbox_full_recovery_retries_and_disabling_clears_stale_recovery_marker() {
        let (_directory, storage, node_id) = configured_storage();
        let mut stored_rule = {
            let db = storage.main_reader().unwrap();
            crate::control::list_alert_rules(&db)
                .unwrap()
                .pop()
                .unwrap()
        };
        let rule_id = stored_rule.id.clone();

        // Fire Episode 1 and deliver it so recovery needs a fresh outbox slot.
        storage.evaluate_alerts(100_000, 90_000).unwrap();
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        let firing = storage.pending_deliveries(110_000).unwrap().pop().unwrap();
        storage
            .delivery_result(&firing.id, firing.lease_generation, true, 110_001)
            .unwrap();

        fill_outbox(&storage, MAX_DELIVERIES);
        set_node_seen(&storage, &node_id, 120_000);
        storage.evaluate_alerts(120_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("resolved".into(), 110_000, 0, 1)
        );

        // Free one slot and confirm recovery retries without altering firing cooldown.
        storage
            .main_writer_raw()
            .unwrap()
            .execute(
                "DELETE FROM alert_deliveries WHERE id='40000000-0000-4000-8000-000000000000'",
                [],
            )
            .unwrap();
        storage.evaluate_alerts(121_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("resolved".into(), 110_000, 0, 0)
        );
        let recovery = storage.pending_deliveries(121_000).unwrap().pop().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&recovery.payload).unwrap()["status"],
            "resolved"
        );
        storage
            .delivery_result(&recovery.id, recovery.lease_generation, true, 121_001)
            .unwrap();

        // Fire Episode 2, fill outbox before recovery, then disable the rule.
        set_node_seen(&storage, &node_id, 50_000);
        storage.evaluate_alerts(200_000, 90_000).unwrap();
        storage.evaluate_alerts(210_000, 90_000).unwrap();
        let second = storage.pending_deliveries(210_000).unwrap().pop().unwrap();
        storage
            .delivery_result(&second.id, second.lease_generation, true, 210_001)
            .unwrap();
        fill_outbox(&storage, MAX_DELIVERIES);
        set_node_seen(&storage, &node_id, 220_000);
        storage.evaluate_alerts(220_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("resolved".into(), 210_000, 0, 1)
        );

        stored_rule.enabled = false;
        storage.save_alert_rule(&mut stored_rule).unwrap();
        storage.evaluate_alerts(225_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("resolved".into(), 210_000, 0, 0)
        );

        stored_rule.enabled = true;
        storage.save_alert_rule(&mut stored_rule).unwrap();
        storage.evaluate_alerts(226_000, 90_000).unwrap();
        assert!(storage.pending_deliveries(226_000).unwrap().is_empty());
    }

    fn set_local_traffic(storage: &Storage, node_id: &str, used_bytes: u64, ts: u64) {
        let cycle = crate::control::period_start(ts, 1);
        let up = used_bytes / 2;
        let down = used_bytes - up;
        storage
            .metrics_writer_raw()
            .unwrap()
            .execute(
                "INSERT INTO traffic_periods(
                     node_id,cycle_start_ms,counter_epoch,last_raw_up,last_raw_down,
                     accumulated_up,accumulated_down,updated_at_ms
                 ) VALUES(?1,?2,0,?3,?4,?3,?4,?5)
                 ON CONFLICT(node_id) DO UPDATE SET
                     cycle_start_ms=excluded.cycle_start_ms,
                     last_raw_up=excluded.last_raw_up,last_raw_down=excluded.last_raw_down,
                     accumulated_up=excluded.accumulated_up,accumulated_down=excluded.accumulated_down,
                     updated_at_ms=excluded.updated_at_ms",
                params![
                    node_id,
                    integer(cycle),
                    integer(up),
                    integer(down),
                    integer(ts)
                ],
            )
            .unwrap();
    }

    #[test]
    fn traffic_temporary_unknown_preserves_firing_evidence_for_recovery() {
        let (_directory, storage, node_id) = configured_storage();
        let channel_id: String = storage
            .main_reader()
            .unwrap()
            .query_row("SELECT id FROM alert_channels", [], |row| row.get(0))
            .unwrap();
        let mut options = NodeOptions {
            id: node_id.clone(),
            name: "traffic-node".into(),
            currency: "USD".into(),
            traffic_limit_bytes: 100,
            traffic_limit_type: "sum".into(),
            traffic_reset_day: 1,
            ..NodeOptions::default()
        };
        storage.save_node_options(&node_id, &mut options).unwrap();
        let mut traffic_rule = rule("traffic");
        traffic_rule.id.clear();
        traffic_rule.name = "local-quota".into();
        traffic_rule.node_ids = vec![node_id.clone()];
        traffic_rule.threshold = 50.0;
        traffic_rule.duration_seconds = 0;
        traffic_rule.cooldown_seconds = 60;
        traffic_rule.channel_ids = vec![channel_id];
        storage.save_alert_rule(&mut traffic_rule).unwrap();

        // Fire and deliver initial firing notification, then enqueue a cooldown reminder.
        set_node_seen(&storage, &node_id, 100_000);
        set_local_traffic(&storage, &node_id, 90, 100_000);
        storage.evaluate_alerts(100_000, 90_000).unwrap();
        let first = storage.pending_deliveries(100_000).unwrap().pop().unwrap();
        storage
            .delivery_result(&first.id, first.lease_generation, true, 100_001)
            .unwrap();

        set_node_seen(&storage, &node_id, 161_000);
        set_local_traffic(&storage, &node_id, 90, 161_000);
        storage.evaluate_alerts(161_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &traffic_rule.id),
            ("firing".into(), 161_000, 1, 0)
        );

        // Temporary unknown state (no quota configured) cancels the queued reminder
        // while preserving firing_notified.
        options.traffic_limit_bytes = 0;
        storage.save_node_options(&node_id, &mut options).unwrap();
        storage.evaluate_alerts(162_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &traffic_rule.id),
            ("firing".into(), 0, 1, 0)
        );
        assert!(storage.pending_deliveries(162_000).unwrap().is_empty());

        // Returning to a known healthy percentage must still send recovery.
        options.traffic_limit_bytes = 100;
        storage.save_node_options(&node_id, &mut options).unwrap();
        set_local_traffic(&storage, &node_id, 10, 163_000);
        storage.evaluate_alerts(163_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &traffic_rule.id),
            ("resolved".into(), 0, 0, 0)
        );
        let recovery = storage.pending_deliveries(163_000).unwrap().pop().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&recovery.payload).unwrap()["status"],
            "resolved"
        );
    }

    #[test]
    fn stale_prior_episode_delivery_is_replaced_and_already_pending_preserves_cooldown() {
        let (_directory, storage, node_id) = configured_storage();
        let (mut stored_rule, ch1): (AlertRule, Channel) = {
            let db = storage.main_reader().unwrap();
            (
                crate::control::list_alert_rules(&db)
                    .unwrap()
                    .pop()
                    .unwrap(),
                crate::control::list_channels(&db).unwrap().pop().unwrap(),
            )
        };
        let rule_id = stored_rule.id.clone();
        let mut ch2 = Channel {
            id: String::new(),
            name: "second-channel".into(),
            kind: "webhook".into(),
            url: "https://example.invalid/second".into(),
            enabled: true,
        };
        storage.save_channel(&mut ch2).unwrap();
        stored_rule.channel_ids = vec![ch1.id.clone(), ch2.id.clone()];
        storage.save_alert_rule(&mut stored_rule).unwrap();

        // Episode 1 fires at 110_000; ch2 succeeds while ch1 stays retrying in the outbox.
        storage.evaluate_alerts(100_000, 90_000).unwrap();
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        let claimed = storage.pending_deliveries(110_000).unwrap();
        assert_eq!(claimed.len(), 2);
        for item in claimed {
            let succeeded = item.url == ch2.url;
            storage
                .delivery_result(&item.id, item.lease_generation, succeeded, 110_001)
                .unwrap();
        }

        // While ch1 still has the current episode's pending firing delivery, a cooldown tick
        // returns AlreadyPending and must neither reset attempts nor advance last_sent_at_ms.
        ch2.enabled = false;
        storage.save_channel(&mut ch2).unwrap();
        storage.evaluate_alerts(175_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("firing".into(), 110_000, 1, 0)
        );
        let attempts: u32 = storage
            .main_reader()
            .unwrap()
            .query_row(
                "SELECT attempts FROM alert_deliveries WHERE channel_id=?1",
                [&ch1.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attempts, 1);

        // Fill outbox to exact MAX_DELIVERIES (255 pad rows + ch1's row = 256) so Episode 1
        // recovery fails with OutboxFull for ch2 while leaving ch1's Episode 1 firing row.
        ch2.enabled = true;
        storage.save_channel(&mut ch2).unwrap();
        fill_outbox(&storage, MAX_DELIVERIES - 1);
        set_node_seen(&storage, &node_id, 180_000);
        storage.evaluate_alerts(180_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("resolved".into(), 110_000, 0, 1)
        );

        // Episode 2 opens at 200_000 and fires at 210_000 targeting only ch1 (0 new slots).
        // Stale Episode 1 firing row must be replaced, not treated as AlreadyPending.
        ch2.enabled = false;
        storage.save_channel(&mut ch2).unwrap();
        set_node_seen(&storage, &node_id, 50_000);
        storage.evaluate_alerts(200_000, 90_000).unwrap();
        storage.evaluate_alerts(210_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("firing".into(), 210_000, 1, 0)
        );
        let payload: String = storage
            .main_reader()
            .unwrap()
            .query_row(
                "SELECT payload FROM alert_deliveries WHERE channel_id=?1",
                [&ch1.id],
                |row| row.get(0),
            )
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(body["status"], "firing");
        assert_eq!(body["occurred_at_unix_ms"], 210_000);
    }
}
