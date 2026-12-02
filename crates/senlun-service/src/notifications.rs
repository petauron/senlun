//! Bounded alert evaluation and a durable webhook outbox. No network operation
//! runs while holding the SQLite connection; the Service owns one sender worker.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::json;
use uuid::Uuid;

use crate::{
    control::{AlertRule, Channel, NodeOptions, TrafficBatch, TrafficSource, validate_webhook},
    storage::{Storage, StorageError},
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
    traffic_source: TrafficSource,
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

pub(crate) fn migrate(db: &Connection) -> rusqlite::Result<()> {
    // Legacy v10 rows whose outbox entries were already cleared cannot distinguish
    // an in-app-only alert or suppressed firing from a delivered notification.
    // Backfill firing_notified / recovery_pending only when a durable outbox row
    // proves a current-episode firing delivery was enqueued; future firing
    // evaluations rebuild evidence cleanly without emitting phantom recoveries.
    db.execute_batch(
        "ALTER TABLE alert_incidents
             ADD COLUMN firing_notified INTEGER NOT NULL DEFAULT 0 CHECK(firing_notified IN (0,1));
         ALTER TABLE alert_incidents
             ADD COLUMN recovery_pending INTEGER NOT NULL DEFAULT 0 CHECK(recovery_pending IN (0,1));
         UPDATE alert_incidents
             SET firing_notified = 1
             WHERE status = 'firing'
               AND EXISTS (
                   SELECT 1
                   FROM alert_deliveries d
                   WHERE d.incident_id = alert_incidents.id
                     AND CASE
                         WHEN json_valid(d.payload) THEN
                             json_extract(d.payload, '$.status') = 'firing'
                             AND typeof(json_extract(d.payload, '$.occurred_at_unix_ms')) = 'integer'
                             AND json_extract(d.payload, '$.occurred_at_unix_ms') >= alert_incidents.opened_at_ms
                         ELSE 0
                     END = 1
               );
         UPDATE alert_incidents
             SET recovery_pending = 1
             WHERE status = 'resolved'
               AND last_sent_at_ms < 0
               AND EXISTS (
                   SELECT 1
                   FROM alert_deliveries d
                   WHERE d.incident_id = alert_incidents.id
                     AND CASE
                         WHEN json_valid(d.payload) THEN
                             json_extract(d.payload, '$.status') = 'firing'
                             AND typeof(json_extract(d.payload, '$.occurred_at_unix_ms')) = 'integer'
                             AND json_extract(d.payload, '$.occurred_at_unix_ms') >= alert_incidents.opened_at_ms
                         ELSE 0
                     END = 1
               );
         UPDATE alert_incidents
             SET last_sent_at_ms = 0
             WHERE last_sent_at_ms < 0;",
    )
}

impl Storage {
    pub(crate) fn evaluate_alerts(
        &self,
        now_ms: u64,
        offline_after_ms: u64,
    ) -> Result<(), StorageError> {
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        let offline_after_ms = crate::control::effective_offline_ms(&tx, offline_after_ms)?;
        crate::control::advance_expiry_estimates(&tx, now_ms, offline_after_ms)?;
        let enabled: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM alert_rules WHERE json_extract(data,'$.enabled')=1)",
            [],
            |row| row.get(0),
        )?;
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
        let mut rules = Vec::new();
        {
            let mut statement =
                tx.prepare_cached("SELECT data FROM alert_rules ORDER BY id LIMIT ?1")?;
            let records = statement.query_map(
                [i64::try_from(MAX_RULES).expect("rule limit fits SQLite")],
                |row| row.get::<_, String>(0),
            )?;
            for record in records {
                rules.push(decode::<AlertRule>(&record?)?);
            }
        }
        let nodes = load_nodes(&tx, now_ms, &rules)?;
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
            if rule.node_ids.is_empty() {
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

    /// Claim up to four messages with a bounded lease. A restart makes them
    /// eligible again after 30 seconds, without losing persisted attempt counts.
    pub(crate) fn pending_deliveries(&self, now_ms: u64) -> Result<Vec<Delivery>, StorageError> {
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        let mut statement = tx.prepare(
            "SELECT d.id,d.payload,c.data FROM alert_deliveries d
             JOIN alert_channels c ON c.id=d.channel_id
             WHERE d.next_attempt_ms<=?1 AND d.attempts<?2
             ORDER BY d.next_attempt_ms,d.created_at_ms,d.id LIMIT ?3",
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
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        let mut deliveries = Vec::with_capacity(DELIVERY_BATCH);
        for row in rows {
            let (id, payload, raw) = row?;
            let channel: Channel = decode(&raw)?;
            if !channel.enabled {
                tx.execute("DELETE FROM alert_deliveries WHERE id=?1", [&id])?;
                continue;
            }
            validate_webhook(&channel.url)?;
            if channel.kind != "webhook" || payload.len() > MAX_PAYLOAD_BYTES {
                return Err(StorageError::InvalidInput("invalid stored alert delivery"));
            }
            tx.execute(
                "UPDATE alert_deliveries SET next_attempt_ms=?2 WHERE id=?1",
                params![id, integer(now_ms.saturating_add(DELIVERY_LEASE_MS))],
            )?;
            deliveries.push(Delivery {
                id,
                url: channel.url,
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
        success: bool,
        now_ms: u64,
    ) -> Result<(), StorageError> {
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        let delivery: Option<(u32, String, String)> = tx
            .query_row(
                "SELECT attempts,incident_id,channel_id FROM alert_deliveries WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((attempts, incident_id, channel_id)) = delivery else {
            // A newer firing/resolved transition may have replaced this item.
            return Ok(());
        };
        if success || attempts + 1 >= MAX_ATTEMPTS {
            if !success {
                // Keep durable failure evidence while freeing the bounded
                // outbox. Only identifiers enter the audit, never the URL.
                let subject = format!("{incident_id}/{channel_id}/{id}");
                tx.execute("INSERT INTO audit_events(happened_at_ms,action,subject) VALUES(?1,'notification.failed',?2)", params![integer(now_ms),subject])?;
                tx.execute("DELETE FROM audit_events WHERE id IN (SELECT id FROM audit_events WHERE action='notification.failed' ORDER BY id DESC LIMIT -1 OFFSET 1000)", [])?;
                tracing::warn!("alert delivery exhausted its five attempts");
            }
            tx.execute("DELETE FROM alert_deliveries WHERE id=?1", [id])?;
        } else {
            let retry_ms = retry_delay_ms(attempts);
            tx.execute(
                "UPDATE alert_deliveries SET attempts=attempts+1,next_attempt_ms=?2 WHERE id=?1",
                params![id, integer(now_ms.saturating_add(retry_ms))],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

// Source/resource edits end only current traffic evaluations, never monitoring history.
pub(crate) fn retire_traffic_evaluation(
    tx: &Transaction<'_>,
    node_id: &str,
    now: u64,
) -> Result<(), StorageError> {
    tx.execute("DELETE FROM alert_deliveries WHERE incident_id IN (SELECT i.id FROM alert_incidents i JOIN alert_rules r ON r.id=i.rule_id WHERE i.node_id=?1 AND json_extract(r.data,'$.metric')='traffic')", [node_id])?;
    tx.execute(
        "UPDATE alert_incidents
         SET status='superseded',
             message=message || ' [Traffic source changed; previous evaluation ended without recovery]',
             updated_at_ms=?2,last_sent_at_ms=0,firing_notified=0,recovery_pending=0
         WHERE node_id=?1 AND (status IN ('pending','firing') OR recovery_pending!=0)
           AND rule_id IN (SELECT id FROM alert_rules WHERE json_extract(data,'$.metric')='traffic')",
        params![node_id, integer(now)],
    )?;
    Ok(())
}

// Percentages are approximate display/threshold values; byte counters stay exact in storage.
#[allow(clippy::cast_precision_loss)]
fn load_nodes(
    db: &Connection,
    now_ms: u64,
    rules: &[AlertRule],
) -> Result<HashMap<String, NodeState>, StorageError> {
    let mut all_traffic = false;
    let mut target_ids = HashSet::new();
    for rule in rules
        .iter()
        .filter(|rule| rule.enabled && rule.metric == "traffic")
    {
        if rule.node_ids.is_empty() {
            all_traffic = true;
            break;
        }
        target_ids.extend(rule.node_ids.iter().map(String::as_str));
    }
    let mut targets = Vec::new();
    let mut statement = db.prepare(
        "SELECT n.id,n.name,n.created_at_ms,ns.last_seen_at_ms,o.data,
                coalesce(s.cpu_usage_percent,json_extract(coalesce(m.data,a.data),'$.last.cpu')),
                coalesce(s.memory_used_bytes,json_extract(coalesce(m.data,a.data),'$.last.ram')),
                coalesce(s.memory_total_bytes,json_extract(coalesce(m.data,a.data),'$.last.ram_total')),
                coalesce(s.disk_used_bytes,json_extract(coalesce(m.data,a.data),'$.last.disk')),
                coalesce(s.disk_total_bytes,json_extract(coalesce(m.data,a.data),'$.last.disk_total'))
         FROM nodes n LEFT JOIN node_options o ON o.node_id=n.id
         LEFT JOIN node_state ns ON ns.node_id=n.id
         LEFT JOIN snapshots s ON s.id=(SELECT latest.id FROM snapshots latest
             WHERE latest.node_id=n.id ORDER BY latest.received_at_ms DESC,latest.id DESC LIMIT 1)
         LEFT JOIN snapshot_minutes m ON s.id IS NULL AND m.id=(SELECT id FROM snapshot_minutes WHERE node_id=n.id
             ORDER BY bucket_ms DESC,json_extract(data,'$.last_received') DESC,id DESC LIMIT 1)
         LEFT JOIN snapshot_rollups a ON s.id IS NULL AND m.id IS NULL AND a.id=(
             SELECT id FROM snapshot_rollups WHERE node_id=n.id
             ORDER BY bucket_ms DESC,json_extract(data,'$.last_received') DESC,id DESC LIMIT 1)
         WHERE n.disabled_at_ms IS NULL ORDER BY n.id LIMIT ?1",
    )?;
    let mut rows = statement.query([i64::try_from(MAX_NODES).expect("node limit fits SQLite")])?;
    let mut nodes = HashMap::new();
    while let Some(row) = rows.next()? {
        let options: Option<NodeOptions> = row
            .get::<_, Option<String>>(4)?
            .map(|raw| decode(&raw))
            .transpose()?;
        let id: String = row.get(0)?;
        let needs_traffic = all_traffic || target_ids.contains(id.as_str());
        nodes.insert(
            id.clone(),
            NodeState {
                name: options
                    .as_ref()
                    .map(|options| options.name.clone())
                    .unwrap_or(row.get(1)?),
                created_at: unsigned(row.get(2)?),
                last_seen: row.get::<_, Option<i64>>(3)?.map(unsigned),
                cpu: row.get(5)?,
                memory: percentage(row.get(6)?, row.get(7)?),
                disk: percentage(row.get(8)?, row.get(9)?),
                traffic: None,
                traffic_source: options
                    .as_ref()
                    .map_or(TrafficSource::Local, |o| o.traffic_source),
                expiry: options.as_ref().and_then(NodeOptions::effective_expiry),
            },
        );
        if needs_traffic {
            targets.push((id, options));
        }
    }
    let mut batch = TrafficBatch::load(
        db,
        targets
            .iter()
            .map(|(id, o)| (id.as_str(), o.as_ref(), false)),
        false,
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
            // confirmed healthy sample still sends recovery. Source changes, disables,
            // and retirements clear firing_notified explicitly.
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
    let message = format!("{}: {} recovered", node.name, rule.name);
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
    let (breached, _) = condition(rule, node, now, offline_after);
    let Some(breached) = breached else {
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
    let reason = alert_reason(&rule.metric, node.traffic_source);
    let message = format!("{}: {}: {reason}", node.name, rule.name);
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

fn alert_reason(metric: &str, source: TrafficSource) -> &'static str {
    match metric {
        "offline" => "node is offline",
        "cpu" => "CPU usage exceeded the configured threshold",
        "memory" => "memory usage exceeded the configured threshold",
        "disk" => "disk usage exceeded the configured threshold",
        "traffic" if source == TrafficSource::Provider => {
            "provider traffic usage exceeded the configured threshold"
        }
        "traffic" => "local traffic usage exceeded the configured threshold",
        "expiry" => "node expiry is within the configured warning window",
        _ => "monitoring rule triggered",
    }
}

// Elapsed seconds and fractional days are presentation/threshold values, not stored counters.
#[allow(clippy::cast_precision_loss)]
fn condition(
    rule: &AlertRule,
    node: &NodeState,
    now: u64,
    offline_after: u64,
) -> (Option<bool>, Option<f64>) {
    let online = node
        .last_seen
        .is_some_and(|seen| now.saturating_sub(seen) <= offline_after);
    let value = match rule.metric.as_str() {
        "offline" => {
            let elapsed = now.saturating_sub(node.last_seen.unwrap_or(node.created_at));
            return (Some(elapsed > offline_after), Some(elapsed as f64 / 1000.0));
        }
        "cpu" if online => node.cpu,
        "memory" if online => node.memory,
        "disk" if online => node.disk,
        "traffic" => node.traffic,
        "expiry" => {
            let days = node
                .expiry
                .map(|expiry| (expiry as f64 - now as f64) / 86_400_000.0);
            return (days.map(|days| days <= rule.threshold), days);
        }
        _ => None,
    };
    (value.map(|value| value >= rule.threshold), value)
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
        let raw: Option<String> = tx
            .query_row(
                "SELECT data FROM alert_channels WHERE id=?1",
                [channel_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            continue;
        };
        let channel: Channel = decode(&raw)?;
        if !channel.enabled {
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
        tx.execute("INSERT INTO alert_deliveries(id,incident_id,channel_id,payload,attempts,next_attempt_ms,created_at_ms) VALUES(?1,?2,?3,?4,0,?5,?5) ON CONFLICT(incident_id,channel_id) DO UPDATE SET id=excluded.id,payload=excluded.payload,attempts=0,next_attempt_ms=excluded.next_attempt_ms,created_at_ms=excluded.created_at_ms", params![Uuid::new_v4().to_string(), incident.id, channel_id, payload, integer(now)])?;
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
            || (!rule.node_ids.is_empty() && !rule.node_ids.contains(&node_id))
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

fn decode<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, StorageError> {
    serde_json::from_str(raw)
        .map_err(|_| StorageError::InvalidInput("stored alert configuration is invalid"))
}

fn integer(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node() -> NodeState {
        NodeState {
            name: "example".into(),
            created_at: 1,
            last_seen: Some(1000),
            cpu: Some(90.0),
            memory: Some(80.0),
            disk: None,
            traffic: Some(99.0),
            traffic_source: TrafficSource::Local,
            expiry: Some(86_400_000),
        }
    }

    fn rule(metric: &str) -> AlertRule {
        AlertRule {
            id: "rule".into(),
            name: "example".into(),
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
        assert_eq!(condition(&rule("cpu"), &node(), 1000, 90_000).0, Some(true));
        assert_eq!(condition(&rule("cpu"), &node(), 100_000, 90_000).0, None);
        assert_eq!(condition(&rule("disk"), &node(), 1000, 90_000).0, None);
        assert_eq!(
            condition(&rule("offline"), &node(), 100_000, 90_000).0,
            Some(true)
        );
    }

    #[test]
    fn expiry_uses_days_remaining_and_percentages_require_a_denominator() {
        let mut expiry = rule("expiry");
        expiry.threshold = 1.0;
        assert_eq!(condition(&expiry, &node(), 0, 90_000).0, Some(true));
        assert_eq!(percentage(Some(50.0), Some(100.0)), Some(50.0));
        assert_eq!(percentage(Some(0.0), Some(0.0)), None);
        assert_eq!(percentage(None, Some(100.0)), None);
    }

    #[test]
    fn retries_are_bounded_exponential_delays() {
        assert_eq!(
            (0..4).map(retry_delay_ms).collect::<Vec<_>>(),
            vec![5000, 10_000, 20_000, 40_000]
        );
    }

    #[test]
    fn nontraffic_rules_do_not_require_either_traffic_table() {
        let (_dir, storage, _) = configured_storage();
        let mut disabled = rule("traffic");
        disabled.id.clear();
        disabled.enabled = false;
        storage.save_alert_rule(&mut disabled).unwrap();
        storage
            .connection()
            .unwrap()
            .execute_batch(
                "DROP TABLE metrics.traffic_periods;
                 DROP TABLE external_traffic_sources",
            )
            .unwrap();
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        assert_eq!(incident_status(&storage), "pending");
    }

    #[test]
    fn mixed_rules_only_read_traffic_for_assigned_nodes() {
        let (_dir, storage, provider) = configured_storage();
        let local = crate::control_tests::enroll_node(&storage);
        let now = crate::storage::unix_time_ms().unwrap();
        storage
            .ingest(
                &crate::storage::hash_token(&local.agent_token),
                &crate::control_tests::sample(now, 0, 0),
                now,
            )
            .unwrap();
        storage
            .save_node_options(
                &provider,
                &mut NodeOptions {
                    name: "provider".into(),
                    currency: "USD".into(),
                    traffic_source: TrafficSource::Provider,
                    traffic_limit_type: "sum".into(),
                    traffic_reset_day: 1,
                    ..NodeOptions::default()
                },
            )
            .unwrap();
        set_provider_traffic(&storage, &provider, 95, now, "ok");
        let mut cpu = rule("cpu");
        cpu.id.clear();
        cpu.threshold = 5.0;
        cpu.duration_seconds = 0;
        storage.save_alert_rule(&mut cpu).unwrap();
        let mut traffic = rule("traffic");
        traffic.id.clear();
        traffic.duration_seconds = 0;
        traffic.node_ids.push(provider.clone());
        storage.save_alert_rule(&mut traffic).unwrap();
        // The unassigned local ledger must never be opened, even with a site-wide CPU rule.
        storage
            .connection()
            .unwrap()
            .execute("DROP TABLE metrics.traffic_periods", [])
            .unwrap();
        storage.evaluate_alerts(now, 90_000).unwrap();
        assert_eq!(incident_flags(&storage, &traffic.id).0, "firing");
        assert_eq!(incident_flags(&storage, &cpu.id).0, "firing");
        let db = storage.connection().unwrap();
        let usage = |time| {
            let nodes = load_nodes(&db, time, &[cpu.clone(), traffic.clone()]).unwrap();
            assert_eq!(nodes[&local.node_id].traffic, None);
            nodes[&provider].traffic
        };
        assert_eq!(usage(now + 90 * 60 * 1000), Some(95.0));
        assert_eq!(usage(now + 90 * 60 * 1000 + 1), None);
        db.execute(
            "UPDATE external_traffic_sources SET snapshot='broken' WHERE node_id=?1",
            [&provider],
        )
        .unwrap();
        assert_eq!(usage(now), None);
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
        let db = storage.connection().unwrap();
        // This fixture represents a pre-existing UTC schedule.
        db.execute(
            "UPDATE node_options SET data=json_remove(data,'$.traffic_reset_transition') WHERE node_id=?1",
            [&node_id],
        ).unwrap();
        db.execute(
            "INSERT INTO traffic_periods(node_id,cycle_start_ms,raw_up,raw_down,used_up,used_down) VALUES(?1,?2,40,50,40,50)",
            params![node_id, integer(old_cycle)],
        )
        .unwrap();
        assert_eq!(
            load_nodes(&db, billing_boundary - 1, &[rule("traffic")]).unwrap()[&node_id].traffic,
            Some(90.0)
        );
        assert_eq!(
            load_nodes(&db, billing_boundary, &[rule("traffic")]).unwrap()[&node_id].traffic,
            Some(0.0)
        );
        let retained: i64 = db
            .query_row(
                "SELECT used_up+used_down FROM traffic_periods WHERE node_id=?1",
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
        let state = storage.admin_state().unwrap();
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
                .connection()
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
            .connection()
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
        storage
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO node_state(node_id,last_seen_at_ms) VALUES(?1,110001) ON CONFLICT(node_id) DO UPDATE SET last_seen_at_ms=110001",
                [node_id],
            )
            .unwrap();
        storage.evaluate_alerts(110_001, 90_000).unwrap();
        assert_eq!(incident_status(&storage), "resolved");
        storage.delivery_result(&firing.id, true, 110_002).unwrap();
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
            .delivery_result(&delivery.id, false, 110_000)
            .unwrap();
        drop(storage);
        let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        assert!(storage.pending_deliveries(114_999).unwrap().is_empty());
        for now in [115_000, 125_000, 145_000, 185_000] {
            let retry = storage.pending_deliveries(now).unwrap().pop().unwrap();
            assert_eq!(retry.id, delivery.id);
            storage.delivery_result(&retry.id, false, now).unwrap();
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
            .connection()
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
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO node_state(node_id,last_seen_at_ms) VALUES(?1,?2)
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
            .connection()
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
        storage.delivery_result(&firing.id, true, 110_001).unwrap();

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
            .delivery_result(&recovery.id, true, 150_001)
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
        let db = storage.connection().unwrap();
        let pad_nodes: Vec<String> = (0..8).map(|index| format!("pad-node-{index}")).collect();
        for (index, node_id) in pad_nodes.iter().enumerate() {
            db.execute(
                "INSERT OR IGNORE INTO nodes(
                     id,token_hash,name,agent_version,created_at_ms,updated_at_ms
                 ) VALUES(?1,?2,?1,'test',1,1)",
                params![node_id, format!("pad-token-hash-{index}")],
            )
            .unwrap();
            db.execute(
                "INSERT OR IGNORE INTO node_state(node_id,last_seen_at_ms)
                 VALUES(?1,999999999)",
                [node_id],
            )
            .unwrap();
        }
        for index in 0..4 {
            let channel_id = format!("pad-channel-{index}");
            let channel_json = json!({
                "id": channel_id,
                "name": format!("pad-{index}"),
                "kind": "webhook",
                "url": "https://example.invalid/pad",
                "enabled": true,
            })
            .to_string();
            db.execute(
                "INSERT OR IGNORE INTO alert_channels(id,data) VALUES(?1,?2)",
                params![channel_id, channel_json],
            )
            .unwrap();
        }
        for index in 0..8 {
            let rule_id = format!("pad-rule-{index}");
            let mut pad_rule = rule("disk");
            pad_rule.id.clone_from(&rule_id);
            pad_rule.node_ids.clone_from(&pad_nodes);
            db.execute(
                "INSERT OR IGNORE INTO alert_rules(id,data) VALUES(?1,?2)",
                params![rule_id, serde_json::to_string(&pad_rule).unwrap()],
            )
            .unwrap();
        }
        let mut inserted = 0;
        for rule_index in 0..8 {
            for (node_index, node_id) in pad_nodes.iter().enumerate() {
                let incident_id = format!("pad-inc-{rule_index}-{node_index}");
                db.execute(
                    "INSERT OR IGNORE INTO alert_incidents(
                         id,node_id,rule_id,status,message,opened_at_ms,updated_at_ms,
                         last_sent_at_ms,firing_notified,recovery_pending
                     ) VALUES(?1,?2,?3,'firing','pad',1,1,1,1,0)",
                    params![incident_id, node_id, format!("pad-rule-{rule_index}")],
                )
                .unwrap();
                for ch_index in 0..4 {
                    if inserted >= total {
                        return;
                    }
                    db.execute(
                        "INSERT OR IGNORE INTO alert_deliveries(
                             id,incident_id,channel_id,payload,attempts,next_attempt_ms,created_at_ms
                         ) VALUES(?1,?2,?3,'{\"status\":\"firing\"}',0,999999999,1)",
                        params![
                            format!("pad-delivery-{inserted}"),
                            incident_id,
                            format!("pad-channel-{ch_index}")
                        ],
                    )
                    .unwrap();
                    inserted += 1;
                }
            }
        }
    }

    #[test]
    fn outbox_full_recovery_retries_and_disabling_clears_stale_recovery_marker() {
        let (_directory, storage, node_id) = configured_storage();
        let (rule_id, mut stored_rule): (String, AlertRule) = {
            let db = storage.connection().unwrap();
            let (id, raw): (String, String) = db
                .query_row("SELECT id,data FROM alert_rules", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .unwrap();
            (id, serde_json::from_str(&raw).unwrap())
        };

        // Fire Episode 1 and deliver it so recovery needs a fresh outbox slot.
        storage.evaluate_alerts(100_000, 90_000).unwrap();
        storage.evaluate_alerts(110_000, 90_000).unwrap();
        let firing = storage.pending_deliveries(110_000).unwrap().pop().unwrap();
        storage.delivery_result(&firing.id, true, 110_001).unwrap();

        fill_outbox(&storage, MAX_DELIVERIES);
        set_node_seen(&storage, &node_id, 120_000);
        storage.evaluate_alerts(120_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &rule_id),
            ("resolved".into(), 110_000, 0, 1)
        );

        // Free one slot and confirm recovery retries without altering firing cooldown.
        storage
            .connection()
            .unwrap()
            .execute("DELETE FROM alert_deliveries WHERE id='pad-delivery-0'", [])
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
            .delivery_result(&recovery.id, true, 121_001)
            .unwrap();

        // Fire Episode 2, fill outbox before recovery, then disable the rule.
        set_node_seen(&storage, &node_id, 50_000);
        storage.evaluate_alerts(200_000, 90_000).unwrap();
        storage.evaluate_alerts(210_000, 90_000).unwrap();
        let second = storage.pending_deliveries(210_000).unwrap().pop().unwrap();
        storage.delivery_result(&second.id, true, 210_001).unwrap();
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

    fn seed_v10_incident_fixture(db: &Connection, channel_id: &str) {
        let disabled = Channel {
            id: channel_id.into(),
            name: "legacy-channel".into(),
            kind: "webhook".into(),
            url: "https://example.invalid/legacy".into(),
            enabled: false,
        };
        db.execute(
            "INSERT INTO alert_channels(id,data) VALUES(?1,?2)",
            params![channel_id, serde_json::to_string(&disabled).unwrap()],
        )
        .unwrap();
        for id in [
            "rule-no-channel",
            "rule-legacy-neg",
            "rule-bad-payload",
            "rule-stale-outbox",
            "rule-live-outbox",
            "rule-live-recovery",
        ] {
            let mut item = rule("offline");
            item.id = id.into();
            item.channel_ids = vec![channel_id.into()];
            db.execute(
                "INSERT INTO alert_rules(id,data) VALUES(?1,?2)",
                params![id, serde_json::to_string(&item).unwrap()],
            )
            .unwrap();
        }
        db.execute_batch(
            "INSERT INTO alert_incidents(
                 id,node_id,rule_id,status,message,opened_at_ms,updated_at_ms,last_sent_at_ms
             ) VALUES
                 ('inc-no-channel','node-a','rule-no-channel','firing','m',100,110,110),
                 ('inc-legacy-neg','node-a','rule-legacy-neg','resolved','m',100,150,-1),
                 ('inc-bad-payload','node-a','rule-bad-payload','firing','m',100,110,110),
                 ('inc-stale-outbox','node-a','rule-stale-outbox','firing','m',200,210,210),
                 ('inc-live-outbox','node-a','rule-live-outbox','firing','m',100,110,110),
                 ('inc-live-recovery','node-a','rule-live-recovery','resolved','m',100,150,-1);
             INSERT INTO alert_deliveries(
                 id,incident_id,channel_id,payload,attempts,next_attempt_ms,created_at_ms
             ) VALUES
                 ('del-bad','inc-bad-payload','legacy-ch','{broken',0,110,110),
                 ('del-stale','inc-stale-outbox','legacy-ch',
                  '{\"status\":\"firing\",\"occurred_at_unix_ms\":110}',0,110,110),
                 ('del-live','inc-live-outbox','legacy-ch',
                  '{\"status\":\"firing\",\"occurred_at_unix_ms\":110}',0,110,110),
                 ('del-live-rec','inc-live-recovery','legacy-ch',
                  '{\"status\":\"firing\",\"occurred_at_unix_ms\":110}',0,110,110);",
        )
        .unwrap();
    }

    #[test]
    fn schema_v11_migration_requires_current_episode_outbox_evidence() {
        let (_directory, path, db) = crate::storage::version_six_store();
        seed_v10_incident_fixture(&db, "legacy-ch");
        drop(db);

        let storage = Storage::open(&path, 64 * 1024 * 1024).unwrap();
        let version: i64 = storage
            .connection()
            .unwrap()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, crate::storage::SCHEMA_VERSION);
        assert_eq!(
            incident_flags(&storage, "rule-no-channel"),
            ("firing".into(), 110, 0, 0)
        );
        assert_eq!(
            incident_flags(&storage, "rule-legacy-neg"),
            ("resolved".into(), 0, 0, 0)
        );
        assert_eq!(
            incident_flags(&storage, "rule-bad-payload"),
            ("firing".into(), 110, 0, 0)
        );
        assert_eq!(
            incident_flags(&storage, "rule-stale-outbox"),
            ("firing".into(), 210, 0, 0)
        );
        assert_eq!(
            incident_flags(&storage, "rule-live-outbox"),
            ("firing".into(), 110, 1, 0)
        );
        assert_eq!(
            incident_flags(&storage, "rule-live-recovery"),
            ("resolved".into(), 0, 0, 1)
        );

        // Enable the channel after upgrade and recover node-a: only incidents with
        // provable current-episode firing outbox evidence replace their rows with resolved.
        let enabled = Channel {
            id: "legacy-ch".into(),
            name: "legacy-channel".into(),
            kind: "webhook".into(),
            url: "https://example.invalid/legacy".into(),
            enabled: true,
        };
        storage
            .connection()
            .unwrap()
            .execute(
                "UPDATE alert_channels SET data=?2 WHERE id=?1",
                params![&enabled.id, serde_json::to_string(&enabled).unwrap()],
            )
            .unwrap();
        set_node_seen(&storage, "node-a", 300);
        storage.evaluate_alerts(300, 90_000).unwrap();

        let deliveries = storage.pending_deliveries(300).unwrap();
        let mut resolved_rules: Vec<String> = deliveries
            .iter()
            .filter_map(|item| {
                let body: serde_json::Value = serde_json::from_str(&item.payload).ok()?;
                (body["status"].as_str() == Some("resolved"))
                    .then(|| body["rule_id"].as_str().unwrap_or_default().to_owned())
            })
            .collect();
        resolved_rules.sort();
        assert_eq!(
            resolved_rules,
            vec![
                "rule-live-outbox".to_owned(),
                "rule-live-recovery".to_owned(),
            ]
        );
        assert_eq!(
            incident_flags(&storage, "rule-live-recovery"),
            ("resolved".into(), 0, 0, 0)
        );
    }

    fn set_provider_traffic(
        storage: &Storage,
        node_id: &str,
        used_bytes: u64,
        ts: u64,
        status: &str,
    ) {
        let config_json = json!({
            "name": "provider-a",
            "enabled": true,
            "auth_mode": "none",
            "traffic_url": "https://example.invalid/usage",
            "login_url": "",
            "refresh_url": "",
            "username_field": "",
            "password_field": "",
            "refresh_token_field": "",
            "access_pointer": "",
            "refresh_pointer": "",
            "up_pointer": "/up",
            "down_pointer": "/down",
            "used_pointer": "/used",
            "limit_pointer": "/limit",
            "limit_unit": "bytes",
            "reset_pointer": "",
        })
        .to_string();
        let snapshot_json = json!({
            "up_bytes": used_bytes / 2,
            "down_bytes": used_bytes - used_bytes / 2,
            "used_bytes": used_bytes,
            "limit_bytes": 100,
            "reset_at": null,
            "fetched_at_unix_ms": ts,
        })
        .to_string();
        storage
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO external_traffic_sources(
                     node_id,config,credential,snapshot,last_attempt_ms,last_success_ms,generation,status
                 ) VALUES(?1,?2,X'',?3,?4,?4,'gen-1',?5)
                 ON CONFLICT(node_id) DO UPDATE SET
                     snapshot=excluded.snapshot,last_attempt_ms=excluded.last_attempt_ms,
                     last_success_ms=excluded.last_success_ms,status=excluded.status",
                params![node_id, config_json, snapshot_json, integer(ts), status],
            )
            .unwrap();
    }

    #[test]
    fn traffic_temporary_unknown_preserves_firing_evidence_for_recovery() {
        let (_directory, storage, node_id) = configured_storage();
        let channel_id: String = storage
            .connection()
            .unwrap()
            .query_row("SELECT id FROM alert_channels", [], |row| row.get(0))
            .unwrap();
        let mut options = NodeOptions {
            id: node_id.clone(),
            name: "traffic-node".into(),
            currency: "USD".into(),
            traffic_source: TrafficSource::Provider,
            traffic_limit_type: "sum".into(),
            traffic_reset_day: 1,
            ..NodeOptions::default()
        };
        storage.save_node_options(&node_id, &mut options).unwrap();
        let mut traffic_rule = rule("traffic");
        traffic_rule.id.clear();
        traffic_rule.name = "provider-quota".into();
        traffic_rule.node_ids = vec![node_id.clone()];
        traffic_rule.threshold = 50.0;
        traffic_rule.duration_seconds = 0;
        traffic_rule.cooldown_seconds = 60;
        traffic_rule.channel_ids = vec![channel_id];
        storage.save_alert_rule(&mut traffic_rule).unwrap();

        // Fire and deliver initial firing notification, then enqueue a cooldown reminder.
        set_node_seen(&storage, &node_id, 100_000);
        set_provider_traffic(&storage, &node_id, 90, 100_000, "ok");
        storage.evaluate_alerts(100_000, 90_000).unwrap();
        let first = storage.pending_deliveries(100_000).unwrap().pop().unwrap();
        storage.delivery_result(&first.id, true, 100_001).unwrap();

        set_node_seen(&storage, &node_id, 161_000);
        set_provider_traffic(&storage, &node_id, 90, 161_000, "ok");
        storage.evaluate_alerts(161_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &traffic_rule.id),
            ("firing".into(), 161_000, 1, 0)
        );

        // Temporary unknown state cancels the queued reminder but preserves firing_notified.
        set_provider_traffic(&storage, &node_id, 90, 161_000, "provider_unavailable");
        storage.evaluate_alerts(162_000, 90_000).unwrap();
        assert_eq!(
            incident_flags(&storage, &traffic_rule.id),
            ("firing".into(), 0, 1, 0)
        );
        assert!(storage.pending_deliveries(162_000).unwrap().is_empty());

        // Returning to a known healthy percentage must still send recovery.
        set_provider_traffic(&storage, &node_id, 10, 163_000, "ok");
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
        let (rule_id, mut stored_rule, ch1): (String, AlertRule, Channel) = {
            let db = storage.connection().unwrap();
            let (id, raw_rule): (String, String) = db
                .query_row("SELECT id,data FROM alert_rules", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .unwrap();
            let raw_ch: String = db
                .query_row("SELECT data FROM alert_channels", [], |row| row.get(0))
                .unwrap();
            (
                id,
                serde_json::from_str(&raw_rule).unwrap(),
                serde_json::from_str(&raw_ch).unwrap(),
            )
        };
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
                .delivery_result(&item.id, succeeded, 110_001)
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
            .connection()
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
            .connection()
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
