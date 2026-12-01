//! Bounded monitoring configuration, probe history, asset metadata and alerts.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use senlun_protocol::{
    AgentRuntimeConfig, DEFAULT_PEER_PROBE_INTERVAL_SECONDS, MAX_PEER_PROBE_INTERVAL_SECONDS,
    MIN_PEER_PROBE_INTERVAL_SECONDS, ProbeBatch, ProbeKind, ProbeTask, SystemSnapshot,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use time::{Date, Month, OffsetDateTime, UtcOffset};
use uuid::Uuid;

use crate::storage::{DashboardView, Storage, StorageError, hash_token};

const MAX_CONFIG_ROWS: usize = 128;
const MAX_CHANNELS: usize = 16;
const MAX_NODE_ASSIGNMENTS: usize = 10_000;
const MAX_INCIDENTS: usize = 1_000;
const MAX_EXPIRY_MS: u64 = 32_503_680_000_000;

const PROBE_DUPLICATE_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM probe_results WHERE node_id=?1 AND sample_id=?2)
         OR EXISTS(SELECT 1 FROM probe_minutes m,json_each(m.data,'$.recent_ids') i
             WHERE m.node_id=?1 AND m.dedup_until_ms>?3 AND m.bucket_ms>=?3-660000 AND i.value=?2)";
pub(crate) const PROBE_BUCKET_COUNT_SQL: &str = "SELECT
    coalesce((SELECT sum(samples) FROM (SELECT samples FROM probe_minutes
        WHERE node_id=?1 AND task_id=?2 AND bucket_ms=?3 LIMIT 33)),0) +
    (SELECT count(*) FROM hot.probe_results INDEXED BY probe_node_task_time
        WHERE node_id=?1 AND task_id=?2
        AND received_at_ms>=?3 AND received_at_ms<?3+60000 AND persisted=0)";

#[derive(Clone)]
pub(crate) struct DashboardProbeConfig {
    pub hours: u32,
    pub row_count: usize,
    pub tasks_by_node: HashMap<String, Vec<String>>,
}

impl DashboardProbeConfig {
    pub(crate) fn window(&self, now: u64) -> (u64, u64) {
        let range_ms = u64::from(self.hours) * 3_600_000;
        (now.saturating_sub(range_ms), range_ms.div_ceil(10).max(1))
    }

    pub(crate) fn from_theme(settings: &Value, retention_days: u32) -> Self {
        let hours = bounded_theme_integer(settings, "homePingHistoryHours", 1, 1, 168)
            .min(retention_days.saturating_mul(24).max(1));
        // Include both carrier families; the theme selects three or six visible rows per node.
        let row_count =
            usize::try_from(bounded_theme_integer(settings, "homePingRowCount", 6, 1, 8))
                .unwrap_or(6);
        let mut tasks_by_node = HashMap::new();
        if let Some(nodes) = settings["homePingTasksByNode"].as_object() {
            for (node, task_ids) in nodes {
                if Uuid::parse_str(node).is_err() {
                    continue;
                }
                let Some(task_ids) = task_ids.as_array() else {
                    continue;
                };
                let mut seen = HashSet::new();
                let ids = task_ids
                    .iter()
                    .filter_map(|id| {
                        id.as_str()
                            .map(str::to_owned)
                            .or_else(|| id.as_u64().map(|id| id.to_string()))
                    })
                    .filter(|id| !id.is_empty() && seen.insert(id.clone()))
                    .take(8)
                    .collect();
                tasks_by_node.insert(node.clone(), ids);
            }
        }
        Self {
            hours,
            row_count,
            tasks_by_node,
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "finite theme value is clamped to the nonnegative u32 range before conversion"
)]
fn bounded_theme_integer(settings: &Value, key: &str, default: u32, min: u32, max: u32) -> u32 {
    settings[key]
        .as_f64()
        .filter(|value| value.is_finite())
        .map_or(default, |value| {
            value.clamp(f64::from(min), f64::from(max)).round() as u32
        })
}

impl Default for DashboardProbeConfig {
    fn default() -> Self {
        Self {
            hours: 1,
            row_count: 6,
            tasks_by_node: HashMap::new(),
        }
    }
}

#[cfg(test)]
pub(crate) fn probe_percentile(sorted: &[f64], percentile: usize) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (sorted.len() - 1).checked_mul(percentile)?;
    let lower = rank / 100;
    let remainder = rank % 100;
    let upper = lower + usize::from(remainder != 0);
    let weight = f64::from(u32::try_from(remainder).ok()?) / 100.0;
    Some(sorted[lower] + (sorted[upper] - sorted[lower]) * weight)
}

/// A current-cycle correction anchored to the provider-interface counters.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrafficCorrection {
    pub cycle_start_ms: u64,
    pub sampled_at_ms: u64,
    pub raw_up: u64,
    pub raw_down: u64,
    pub used_up: u64,
    pub used_down: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Settings {
    pub site_name: String,
    pub private_site: bool,
    pub agent_interval_seconds: u64,
    pub peer_probe_interval_seconds: Option<u64>,
    pub ip_info_enabled: bool,
    pub daily_exchange_rates: bool,
    pub earth_view_mode: EarthViewMode,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum EarthViewMode {
    #[default]
    Earth,
    EarthStop,
    Maps,
    Cards,
    Hide,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            site_name: "Senlun".into(),
            private_site: true,
            agent_interval_seconds: 3,
            peer_probe_interval_seconds: None,
            ip_info_enabled: false,
            daily_exchange_rates: false,
            earth_view_mode: EarthViewMode::Earth,
        }
    }
}

impl Settings {
    pub(crate) fn offline_ms(&self, configured: u64) -> u64 {
        configured.max(self.agent_interval_seconds.saturating_mul(3000))
    }

    pub(crate) fn peer_probe_interval(&self) -> u64 {
        self.peer_probe_interval_seconds
            .unwrap_or(DEFAULT_PEER_PROBE_INTERVAL_SECONDS)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TrafficSource {
    #[default]
    Local,
    Provider,
}

#[derive(Serialize)]
pub(crate) struct SelectedTraffic {
    pub source: TrafficSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provider_name: Option<String>,
    pub status: &'static str,
    pub used_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
    pub up_bytes: Option<u64>,
    pub down_bytes: Option<u64>,
    pub percentage: Option<f64>,
    pub last_success_unix_ms: Option<u64>,
    pub reset_at: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct NodeOptions {
    pub id: String,
    pub name: String,
    pub region: String,
    pub group: String,
    pub weight: i32,
    pub hidden: bool,
    pub tags: String,
    #[serde(default)]
    pub return_routes: Vec<crate::return_routes::RouteReport>,
    #[serde(default)]
    pub ip_unlocks: Vec<crate::ip_unlock::UnlockReport>,
    pub public_remark: String,
    pub ipv4: String,
    pub ipv6: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_probe: Option<crate::peer_latency::PeerProbeSettings>,
    pub price: f64,
    pub currency: String,
    pub billing_cycle_days: u32,
    pub expired_at_unix_ms: Option<u64>,
    pub auto_renewal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_extend_expiry: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billing_utc_offset_minutes: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_expiry_unix_ms: Option<u64>,
    pub traffic_source: TrafficSource,
    pub traffic_limit_bytes: u64,
    pub traffic_limit_type: String,
    pub traffic_reset_day: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) traffic_reset_transition: Option<TrafficResetTransition>,
}

impl NodeOptions {
    pub(crate) fn effective_expiry(&self) -> Option<u64> {
        self.estimated_expiry_unix_ms.or(self.expired_at_unix_ms)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TrafficResetTransition {
    previous_day: u8,
    effective_at_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProbeDefinition {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub weight: i64,
    pub kind: ProbeKind,
    pub target: String,
    pub interval_seconds: u64,
    pub timeout_seconds: u64,
    pub enabled: bool,
    pub node_ids: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Channel {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub kind: String,
    pub url: String,
    pub enabled: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AlertRule {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub node_ids: Vec<String>,
    pub metric: String,
    pub threshold: f64,
    pub duration_seconds: u64,
    pub cooldown_seconds: u64,
    pub channel_ids: Vec<String>,
    pub enabled: bool,
}

pub(crate) fn migrate(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE monitoring_settings (id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
         INSERT INTO monitoring_settings VALUES(1, '{\"site_name\":\"Pulse\",\"private_site\":true,\"agent_interval_seconds\":3}');
         CREATE TABLE node_options (node_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE, data TEXT NOT NULL);
         CREATE TABLE traffic_periods (node_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
             cycle_start_ms INTEGER NOT NULL, raw_up INTEGER NOT NULL, raw_down INTEGER NOT NULL,
             used_up INTEGER NOT NULL, used_down INTEGER NOT NULL);
         CREATE TABLE probe_tasks (id TEXT PRIMARY KEY, data TEXT NOT NULL);
         CREATE TABLE probe_results (id INTEGER PRIMARY KEY, node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
             task_id TEXT NOT NULL REFERENCES probe_tasks(id) ON DELETE CASCADE, sample_id TEXT NOT NULL,
             collected_at_ms INTEGER NOT NULL, received_at_ms INTEGER NOT NULL, latency_ms REAL,
             success INTEGER NOT NULL, error TEXT, UNIQUE(node_id, sample_id));
         CREATE INDEX probe_node_task_time ON probe_results(node_id,task_id,received_at_ms DESC);
         CREATE INDEX probe_received ON probe_results(received_at_ms);
         CREATE TABLE alert_channels (id TEXT PRIMARY KEY, data TEXT NOT NULL);
         CREATE TABLE alert_rules (id TEXT PRIMARY KEY, data TEXT NOT NULL);
         CREATE TABLE alert_incidents (id TEXT PRIMARY KEY, node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
             rule_id TEXT NOT NULL REFERENCES alert_rules(id) ON DELETE CASCADE, status TEXT NOT NULL,
             message TEXT NOT NULL, opened_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL,
             last_sent_at_ms INTEGER NOT NULL DEFAULT 0, UNIQUE(node_id,rule_id));
         CREATE INDEX alert_incidents_rule ON alert_incidents(rule_id,node_id);
         CREATE INDEX alert_incidents_updated ON alert_incidents(updated_at_ms DESC);
         CREATE TABLE alert_deliveries (id TEXT PRIMARY KEY, incident_id TEXT NOT NULL REFERENCES alert_incidents(id) ON DELETE CASCADE,
             channel_id TEXT NOT NULL REFERENCES alert_channels(id) ON DELETE CASCADE, payload TEXT NOT NULL,
             attempts INTEGER NOT NULL DEFAULT 0, next_attempt_ms INTEGER NOT NULL, created_at_ms INTEGER NOT NULL,
             UNIQUE(incident_id,channel_id));
         ALTER TABLE snapshots ADD COLUMN extensions TEXT NOT NULL DEFAULT '{}';",
    )
}

fn encode<T: Serialize>(value: &T) -> Result<String, StorageError> {
    serde_json::to_string(value).map_err(|_| StorageError::InvalidInput("invalid configuration"))
}

fn decode<T: DeserializeOwned>(value: &str) -> Result<T, StorageError> {
    serde_json::from_str(value)
        .map_err(|_| StorageError::InvalidInput("stored configuration is invalid"))
}

fn text(value: &str, max: usize) -> bool {
    value.len() <= max && !value.chars().any(char::is_control)
}

fn normalize_multiline_text(value: &mut String) {
    if value.contains("\r\n") {
        *value = value.replace("\r\n", "\n");
    }
}

fn multiline_text(value: &str, max: usize) -> bool {
    value.len() <= max && !value.chars().any(|ch| ch.is_control() && ch != '\n')
}

pub(crate) fn integer(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
pub(crate) fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn list<T: DeserializeOwned>(
    db: &Connection,
    table: &str,
    limit: usize,
) -> Result<Vec<T>, StorageError> {
    // Table names are static internal constants, never request values.
    let mut statement = db.prepare(&format!("SELECT data FROM {table} ORDER BY id LIMIT ?1"))?;
    let rows = statement.query_map([i64::try_from(limit).unwrap_or(128)], |row| {
        row.get::<_, String>(0)
    })?;
    rows.map(|row| decode(&row?)).collect()
}

fn list_probe_tasks(db: &Connection) -> Result<Vec<ProbeDefinition>, StorageError> {
    let mut statement =
        db.prepare_cached("SELECT rowid,data FROM probe_tasks ORDER BY rowid LIMIT ?1")?;
    let rows = statement.query_map([i64::try_from(MAX_CONFIG_ROWS).unwrap_or(128)], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut tasks = rows
        .map(|row| {
            let (rowid, data) = row?;
            Ok((rowid, decode::<ProbeDefinition>(&data)?))
        })
        .collect::<Result<Vec<_>, StorageError>>()?;
    tasks.sort_by_key(|(rowid, task)| (task.weight, *rowid));
    Ok(tasks.into_iter().map(|(_, task)| task).collect())
}

fn save<T: Serialize>(
    db: &Connection,
    table: &str,
    id: &str,
    data: &T,
    limit: usize,
) -> Result<(), StorageError> {
    let tx = db.unchecked_transaction()?;
    let count: i64 = db.query_row(
        &format!("SELECT count(*) FROM {table} WHERE id != ?1"),
        [id],
        |row| row.get(0),
    )?;
    if count >= i64::try_from(limit).unwrap_or(i64::MAX) {
        return Err(StorageError::InvalidInput("configuration limit reached"));
    }
    tx.execute(&format!("INSERT INTO {table}(id,data) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET data=excluded.data"), params![id,encode(data)?])?;
    configuration_audit(&tx, "configuration.save", &format!("{table}:{id}"))?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn configuration_audit(
    tx: &Transaction<'_>,
    action: &str,
    subject: &str,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO audit_events(happened_at_ms,action,subject) VALUES(?1,?2,?3)",
        params![integer(crate::storage::unix_time_ms()?), action, subject],
    )?;
    tx.execute("DELETE FROM audit_events WHERE id IN (SELECT id FROM audit_events ORDER BY id DESC LIMIT 10000 OFFSET 10000)",[])?;
    Ok(())
}

pub(crate) fn options_or_none(
    db: &Connection,
    id: &str,
) -> Result<Option<NodeOptions>, StorageError> {
    let value: Option<String> = db
        .prepare_cached("SELECT data FROM node_options WHERE node_id=?1")?
        .query_row([id], |row| row.get(0))
        .optional()?;
    value.map(|value| decode(&value)).transpose()
}

pub(crate) fn verify_nodes(db: &Connection, ids: &[String]) -> Result<(), StorageError> {
    if ids.len() > MAX_NODE_ASSIGNMENTS || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(StorageError::InvalidInput("invalid node selection"));
    }
    for id in ids {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM nodes WHERE id=?1 AND disabled_at_ms IS NULL)",
            [id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(StorageError::NotFound);
        }
    }
    Ok(())
}

impl Storage {
    pub(crate) fn settings(&self) -> Result<Settings, StorageError> {
        let db = self.connection()?;
        let mut settings = read_settings(&db)?;
        settings.peer_probe_interval_seconds = Some(settings.peer_probe_interval());
        Ok(settings)
    }

    pub(crate) fn save_settings(&self, value: &Settings) -> Result<(), StorageError> {
        if value.site_name.trim().is_empty()
            || !text(&value.site_name, 128)
            || !(1..=300).contains(&value.agent_interval_seconds)
            || value.peer_probe_interval_seconds.is_some_and(|seconds| {
                !(MIN_PEER_PROBE_INTERVAL_SECONDS..=MAX_PEER_PROBE_INTERVAL_SECONDS)
                    .contains(&seconds)
            })
        {
            return Err(StorageError::InvalidInput("invalid site settings"));
        }
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        let mut value = value.clone();
        if value.peer_probe_interval_seconds.is_none() {
            value.peer_probe_interval_seconds = Some(read_settings(&tx)?.peer_probe_interval());
        }
        tx.execute(
            "UPDATE monitoring_settings SET data=?1 WHERE id=1",
            [encode(&value)?],
        )?;
        configuration_audit(&tx, "settings.update", "site")?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn record_configuration_audit(
        &self,
        action: &str,
        subject: &str,
    ) -> Result<(), StorageError> {
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        configuration_audit(&tx, action, subject)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn admin_state(&self) -> Result<Value, StorageError> {
        let now = crate::storage::unix_time_ms()?;
        let settings = self.settings()?;
        let db = self.connection()?;
        let mut statement = db.prepare("SELECT id,name,region,node_group,disabled_at_ms FROM nodes ORDER BY created_at_ms LIMIT 10000")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<i64>>(4)?,
            ))
        })?;
        let mut nodes = Vec::new();
        for row in rows {
            let (id, name, region, group, disabled) = row?;
            let options = options_or_none(&db, &id)?.unwrap_or(NodeOptions {
                id: id.clone(),
                name,
                region,
                group,
                currency: "USD".into(),
                traffic_limit_type: "sum".into(),
                traffic_reset_day: 1,
                ..NodeOptions::default()
            });
            let mut value = serde_json::to_value(&options)
                .map_err(|_| StorageError::InvalidInput("invalid node metadata"))?;
            value["disabled"] = json!(disabled.is_some());
            let metadata = NodeMetadata::admin(&db, &id, &options, now)?;
            let (up, down) = metadata.local.unwrap_or_default();
            value["traffic_used_up"] = json!(up);
            value["traffic_used_down"] = json!(down);
            value["selected_traffic"] = json!(metadata.selected);
            value["traffic_next_reset_unix_ms"] =
                json!(next_period_start(now, options.traffic_reset_day));
            nodes.push(value);
        }
        let mut failure_query=db.prepare("SELECT happened_at_ms,subject FROM audit_events WHERE action='notification.failed' ORDER BY id DESC LIMIT 100")?;
        let failures=failure_query.query_map([],|r|Ok(json!({"happened_at_unix_ms":r.get::<_,i64>(0)?,"subject":r.get::<_,String>(1)?})))?.collect::<Result<Vec<_>,_>>()?;
        Ok(json!({"settings":settings,"nodes":nodes,
            "probes":list_probe_tasks(&db)?,
            "channels":list::<Channel>(&db,"alert_channels",MAX_CHANNELS)?,
            "alert_rules":list::<AlertRule>(&db,"alert_rules",MAX_CONFIG_ROWS)?,
            "incidents":incidents(&db)?,"notification_failures":failures}))
    }

    pub(crate) fn save_node_options(
        &self,
        id: &str,
        options: &mut NodeOptions,
    ) -> Result<(), StorageError> {
        id.clone_into(&mut options.id);
        normalize_multiline_text(&mut options.public_remark);
        if options.name.trim().is_empty()
            || !text(&options.name, 128)
            || !text(&options.region, 16)
            || !text(&options.group, 128)
            || !text(&options.tags, 512)
            || !multiline_text(&options.public_remark, 2048)
            || !crate::ip_info::valid_address(&options.ipv4, false)
            || !crate::ip_info::valid_address(&options.ipv6, true)
            || !options.price.is_finite()
            || !(0.0..=1_000_000_000.0).contains(&options.price)
            || options.currency.len() != 3
            || !options.currency.bytes().all(|c| c.is_ascii_uppercase())
            || options.billing_cycle_days > 36500
            || options.traffic_limit_bytes > i64::MAX as u64
            || !(1..=31).contains(&options.traffic_reset_day)
            || !["sum", "up", "down", "min", "max"].contains(&options.traffic_limit_type.as_str())
            || options
                .expired_at_unix_ms
                .is_some_and(|v| v > MAX_EXPIRY_MS)
            || options
                .billing_utc_offset_minutes
                .is_some_and(|minutes| !(-840..=840).contains(&minutes))
        {
            return Err(StorageError::InvalidInput("invalid node metadata"));
        }
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        verify_nodes(&tx, &[id.to_owned()])?;
        let previous = options_or_none(&tx, id)?;
        if options.auto_extend_expiry.is_none() {
            options.auto_extend_expiry = previous.as_ref().and_then(|old| old.auto_extend_expiry);
        }
        let same_expiry = previous
            .as_ref()
            .filter(|old| old.expired_at_unix_ms == options.expired_at_unix_ms);
        // Once recorded, keep the calendar offset across unrelated edits.
        if options.expired_at_unix_ms.is_none() {
            options.billing_utc_offset_minutes = None;
        } else if let Some(old) = same_expiry.filter(|old| {
            old.auto_extend_expiry == Some(true) || old.billing_utc_offset_minutes.is_some()
        }) {
            options.billing_utc_offset_minutes = old.billing_utc_offset_minutes;
        }
        // Client metadata saves cannot replace a computed date. Disabling
        // extension or editing the recorded due date restores the manual date.
        options.estimated_expiry_unix_ms = same_expiry
            .filter(|_| options.auto_extend_expiry == Some(true))
            .and_then(|old| old.estimated_expiry_unix_ms);
        if options.peer_probe.is_none() {
            options.peer_probe = previous.as_ref().and_then(|old| old.peer_probe);
        }
        let invalidate_peer_latency = previous.as_ref().is_some_and(|old| {
            old.hidden != options.hidden
                || old.ipv4 != options.ipv4
                || old.ipv6 != options.ipv6
                || old.peer_probe.unwrap_or_default() != options.peer_probe.unwrap_or_default()
        });
        // Route and unlock reports are read-only metadata here; only an authenticated,
        // matching one-shot result may replace them. Preserve them on unrelated editor saves.
        options.return_routes = previous
            .as_ref()
            .map_or_else(Vec::new, |old| old.return_routes.clone());
        options.ip_unlocks = previous
            .as_ref()
            .map_or_else(Vec::new, |old| old.ip_unlocks.clone());
        let old_source = previous
            .as_ref()
            .map_or(TrafficSource::Local, |old| old.traffic_source);
        // Use stored transition state, never client-supplied internal fields.
        options.traffic_reset_transition = previous
            .as_ref()
            .and_then(|old| old.traffic_reset_transition.clone());
        if options.traffic_reset_day != previous.as_ref().map_or(1, |old| old.traffic_reset_day) {
            let now = crate::storage::unix_time_ms()?;
            options.traffic_reset_transition = Some(TrafficResetTransition {
                previous_day: reset_day(previous.as_ref()),
                effective_at_ms: next_period_start(now, options.traffic_reset_day)
                    .ok_or(StorageError::InvalidInput("cannot calculate traffic reset"))?,
            });
        }
        if old_source != options.traffic_source {
            crate::notifications::retire_traffic_evaluation(
                &tx,
                id,
                crate::storage::unix_time_ms()?,
            )?;
        }
        tx.execute("INSERT INTO node_options(node_id,data) VALUES(?1,?2) ON CONFLICT(node_id) DO UPDATE SET data=excluded.data",params![id,encode(options)?])?;
        configuration_audit(&tx, "node.metadata.update", id)?;
        tx.commit()?;
        if invalidate_peer_latency {
            crate::peer_latency::invalidate_node(&db, id);
        }
        Ok(())
    }

    pub(crate) fn reset_traffic(&self, id: &str) -> Result<(), StorageError> {
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        verify_nodes(&tx, &[id.to_owned()])?;
        tx.execute(
            "UPDATE traffic_periods SET used_up=0,used_down=0 WHERE node_id=?1",
            [id],
        )?;
        configuration_audit(&tx, "node.traffic.reset", id)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn correct_traffic(
        &self,
        id: &str,
        value: &TrafficCorrection,
        now: u64,
    ) -> Result<(), StorageError> {
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        Self::correct_traffic_in_transaction(
            &tx,
            id,
            value,
            now,
            "local-cli",
            "Local administrator correction",
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn correct_traffic_in_transaction(
        tx: &Transaction<'_>,
        id: &str,
        value: &TrafficCorrection,
        now: u64,
        actor: &str,
        reason: &str,
    ) -> Result<(u64, u64), StorageError> {
        if value.sampled_at_ms > now
            || now - value.sampled_at_ms > 120_000
            || [value.raw_up, value.raw_down, value.used_up, value.used_down]
                .iter()
                .any(|v| *v > i64::MAX as u64)
        {
            return Err(StorageError::InvalidInput(
                "invalid or stale traffic correction",
            ));
        }
        verify_nodes(tx, &[id.to_owned()])?;
        let options = options_or_none(tx, id)?;
        let day = reset_day(options.as_ref());
        if value.cycle_start_ms != period_start(now, day) {
            return Err(StorageError::InvalidInput("traffic cycle has changed"));
        }
        let (cycle, up, down, old_up, old_down): (i64, i64, i64, i64, i64) = tx
            .query_row(
                "SELECT cycle_start_ms,raw_up,raw_down,used_up,used_down FROM traffic_periods WHERE node_id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?
            .ok_or(StorageError::NotFound)?;
        if cycle != integer(value.cycle_start_ms)
            || up < integer(value.raw_up)
            || down < integer(value.raw_down)
        {
            return Err(StorageError::InvalidInput("traffic baseline has changed"));
        }
        let used_up = integer(value.used_up)
            .checked_add(up - integer(value.raw_up))
            .ok_or(StorageError::InvalidInput("traffic correction overflow"))?;
        let used_down = integer(value.used_down)
            .checked_add(down - integer(value.raw_down))
            .ok_or(StorageError::InvalidInput("traffic correction overflow"))?;
        tx.execute(
            "UPDATE traffic_periods SET used_up=?2,used_down=?3 WHERE node_id=?1",
            params![id, used_up, used_down],
        )?;
        let evidence = json!({"node_id":id,"cycle_start_ms":cycle,"actor":actor,"reason":reason,
            "previous_up":old_up,"previous_down":old_down,
            "used_up":used_up,"used_down":used_down,"sampled_at_ms":value.sampled_at_ms});
        configuration_audit(tx, "node.traffic.correct", &evidence.to_string())?;
        Ok((unsigned(used_up), unsigned(used_down)))
    }

    pub(crate) fn save_probe(&self, task: &mut ProbeDefinition) -> Result<(), StorageError> {
        if task.id.is_empty() {
            task.id = Uuid::new_v4().to_string();
        }
        if Uuid::parse_str(&task.id).is_err()
            || task.name.trim().is_empty()
            || !text(&task.name, 128)
            || !(-100_000..=100_000).contains(&task.weight)
            || !text(&task.target, 2048)
            || !(5..=3600).contains(&task.interval_seconds)
            || !(1..=30).contains(&task.timeout_seconds)
            || task.timeout_seconds > task.interval_seconds
        {
            return Err(StorageError::InvalidInput("invalid probe task"));
        }
        validate_target(task.kind, &task.target)?;
        let db = self.connection()?;
        verify_nodes(&db, &task.node_ids)?;
        let tasks = list_probe_tasks(&db)?;
        // Empty node selection applies to every node; never silently truncate assignments.
        let mut nodes = HashSet::new();
        for t in tasks.iter().chain(std::iter::once(&*task)) {
            nodes.extend(t.node_ids.iter().cloned());
        }
        nodes.insert(String::new());
        for id in nodes {
            let count = tasks
                .iter()
                .filter(|t| {
                    t.id != task.id
                        && t.enabled
                        && (t.node_ids.is_empty() || t.node_ids.contains(&id))
                })
                .count()
                + usize::from(
                    task.enabled && (task.node_ids.is_empty() || task.node_ids.contains(&id)),
                );
            if count > senlun_protocol::MAX_PROBE_TASKS {
                return Err(StorageError::InvalidInput(
                    "at most 16 probes may apply to one node",
                ));
            }
        }
        save(&db, "probe_tasks", &task.id, task, MAX_CONFIG_ROWS)
    }

    pub(crate) fn save_channel(&self, channel: &mut Channel) -> Result<(), StorageError> {
        if channel.id.is_empty() {
            channel.id = Uuid::new_v4().to_string();
        }
        if Uuid::parse_str(&channel.id).is_err()
            || channel.name.trim().is_empty()
            || !text(&channel.name, 128)
            || channel.kind != "webhook"
        {
            return Err(StorageError::InvalidInput("invalid notification channel"));
        }
        validate_webhook(&channel.url)?;
        let db = self.connection()?;
        save(&db, "alert_channels", &channel.id, channel, MAX_CHANNELS)
    }

    pub(crate) fn save_alert_rule(&self, rule: &mut AlertRule) -> Result<(), StorageError> {
        if rule.id.is_empty() {
            rule.id = Uuid::new_v4().to_string();
        }
        if Uuid::parse_str(&rule.id).is_err()
            || rule.name.trim().is_empty()
            || !text(&rule.name, 128)
            || !["offline", "cpu", "memory", "disk", "traffic", "expiry"]
                .contains(&rule.metric.as_str())
            || !rule.threshold.is_finite()
            || !(0.0..=3650.0).contains(&rule.threshold)
            || rule.duration_seconds > 86400
            || !(60..=604_800).contains(&rule.cooldown_seconds)
            || rule.channel_ids.len() > MAX_CHANNELS
            || rule.channel_ids.iter().collect::<HashSet<_>>().len() != rule.channel_ids.len()
        {
            return Err(StorageError::InvalidInput("invalid alert rule"));
        }
        if ["cpu", "memory", "disk", "traffic"].contains(&rule.metric.as_str())
            && rule.threshold > 100.0
        {
            return Err(StorageError::InvalidInput(
                "percentage threshold must be between 0 and 100",
            ));
        }
        let db = self.connection()?;
        verify_nodes(&db, &rule.node_ids)?;
        for id in &rule.channel_ids {
            let found: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM alert_channels WHERE id=?1)",
                [id],
                |row| row.get(0),
            )?;
            if !found {
                return Err(StorageError::InvalidInput("unknown alert channel"));
            }
        }
        save(&db, "alert_rules", &rule.id, rule, MAX_CONFIG_ROWS)
    }

    pub(crate) fn delete_monitoring_config(
        &self,
        kind: &str,
        id: &str,
    ) -> Result<(), StorageError> {
        let table = match kind {
            "probes" => "probe_tasks",
            "channels" => "alert_channels",
            "alert-rules" => "alert_rules",
            _ => return Err(StorageError::NotFound),
        };
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        let changed = tx.execute(&format!("DELETE FROM {table} WHERE id=?1"), [id])?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        if kind == "channels" {
            for mut rule in list::<AlertRule>(&tx, "alert_rules", MAX_CONFIG_ROWS)? {
                if rule.channel_ids.iter().any(|channel| channel == id) {
                    rule.channel_ids.retain(|channel| channel != id);
                    tx.execute(
                        "UPDATE alert_rules SET data=?2 WHERE id=?1",
                        params![rule.id, encode(&rule)?],
                    )?;
                }
            }
        }
        configuration_audit(&tx, "configuration.delete", &format!("{table}:{id}"))?;
        tx.commit()?;
        // The control deletion is authoritative if cleanup is interrupted.
        // Startup also removes results whose task no longer exists.
        if kind == "probes" {
            db.execute("DELETE FROM metrics.probe_minutes WHERE task_id=?1", [id])?;
            db.execute("DELETE FROM metrics.probe_rollups WHERE task_id=?1", [id])?;
            db.execute("DELETE FROM hot.probe_results WHERE task_id=?1", [id])?;
        }
        Ok(())
    }

    pub(crate) fn agent_runtime_config(
        &self,
        token: &str,
    ) -> Result<AgentRuntimeConfig, StorageError> {
        let settings = self.settings()?;
        let db = self.connection()?;
        let id = authenticated_node(&db, token)?;
        let probes = list_probe_tasks(&db)?
            .into_iter()
            .filter(|t| t.enabled && (t.node_ids.is_empty() || t.node_ids.contains(&id)))
            .map(|t| ProbeTask {
                id: t.id,
                name: t.name,
                kind: t.kind,
                target: t.target,
                interval_seconds: t.interval_seconds,
                timeout_seconds: t.timeout_seconds,
                enabled: t.enabled,
            })
            .collect();
        Ok(AgentRuntimeConfig {
            schema_version: 1,
            interval_seconds: settings.agent_interval_seconds,
            probes,
        })
    }

    pub(crate) fn ingest_probes_tx(
        tx: &Connection,
        token: &str,
        batch: &ProbeBatch,
        now: u64,
    ) -> Result<(), StorageError> {
        Self::ingest_probes_with_tasks(tx, token, batch, now, &mut None)
    }

    pub(crate) fn ingest_probes_with_tasks(
        tx: &Connection,
        token: &str,
        batch: &ProbeBatch,
        now: u64,
        cached: &mut Option<Result<Vec<ProbeDefinition>, &'static str>>,
    ) -> Result<(), StorageError> {
        if batch.schema_version != 1 || batch.results.len() > 16 {
            return Err(StorageError::InvalidInput("invalid probe batch"));
        }
        let node = authenticated_node(tx, token)?;
        // Configuration is immutable during ingestion. Share decode failures too,
        // while propagating database errors to abort the entire transaction.
        let tasks = match cached {
            Some(tasks) => tasks,
            None => cached.insert(match list_probe_tasks(tx) {
                Ok(tasks) => Ok(tasks),
                Err(StorageError::InvalidInput(message)) => Err(message),
                Err(error) => return Err(error),
            }),
        };
        let tasks = tasks
            .as_ref()
            .map_err(|&message| StorageError::InvalidInput(message))?;
        Self::record_probes_with_tasks(tx, &node, batch, now, tasks)
    }

    fn record_probes_with_tasks(
        tx: &Connection,
        node: &str,
        batch: &ProbeBatch,
        now: u64,
        tasks: &[ProbeDefinition],
    ) -> Result<(), StorageError> {
        for result in &batch.results {
            let task = tasks
                .iter()
                .find(|t| {
                    t.id == result.task_id
                        && t.enabled
                        && (t.node_ids.is_empty() || t.node_ids.iter().any(|id| id == node))
                })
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
                .prepare_cached(PROBE_DUPLICATE_SQL)?
                .query_row(params![node, result.sample_id, integer(now)], |r| r.get(0))?;
            if duplicate {
                continue;
            }
            // A slow probe followed by a fast one may legitimately arrive together.
            // Bound the receive-time window without trusting the Agent clock.
            let cutoff = integer(now.saturating_sub(task.interval_seconds * 1000));
            let recent: u32 = tx
                .prepare_cached(
                    "SELECT count(*) FROM probe_results
                     WHERE node_id=?1 AND task_id=?2 AND received_at_ms>?3",
                )?
                .query_row(params![node, task.id, cutoff], |row| row.get(0))?;
            if recent >= 2 {
                return Err(StorageError::RateLimited);
            }
            let bucket = integer(now / 60_000 * 60_000);
            let in_bucket: i64 = tx
                .prepare_cached(PROBE_BUCKET_COUNT_SQL)?
                .query_row(params![node, task.id, bucket], |r| r.get(0))?;
            if in_bucket >= 32 {
                return Err(StorageError::RateLimited);
            }
            tx.prepare_cached("INSERT INTO probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success,error) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)")?.execute(params![node,result.task_id,result.sample_id,integer(result.collected_at_unix_ms),integer(now),result.latency_ms,result.success,result.error])?;
        }
        Ok(())
    }

    pub(crate) fn public_ping_tasks(&self) -> Result<Vec<Value>, StorageError> {
        let db = self.connection()?;
        let mut tasks = Vec::new();
        for task in list_probe_tasks(&db)? {
            if !task.enabled {
                continue;
            }
            let mut clients = Vec::new();
            for node in &task.node_ids {
                if visible(&db, node)? {
                    clients.push(node.clone());
                }
            }
            // Targets and hidden node assignments are private, even for public sites.
            tasks.push(json!({
                "id": task.id,
                "name": task.name,
                "type": task.kind,
                "interval": task.interval_seconds,
                "weight": task.weight,
                "clients": clients,
                "default_on": task.node_ids.is_empty()
            }));
        }
        Ok(tasks)
    }

    pub(crate) fn probe_history(
        &self,
        node: &str,
        task_id: Option<&str>,
        hours: u32,
        now: u64,
    ) -> Result<Value, StorageError> {
        self.projected_probe_history(node, task_id, hours, now, true)
    }

    pub(crate) fn projected_probe_history(
        &self,
        node: &str,
        task_id: Option<&str>,
        hours: u32,
        now: u64,
        include_chart: bool,
    ) -> Result<Value, StorageError> {
        let db = self.connection()?;
        if !visible(&db, node)? {
            return Err(StorageError::NotFound);
        }
        let tasks: Vec<_> = list_probe_tasks(&db)?
            .into_iter()
            .filter(|t| {
                t.enabled
                    && (t.node_ids.is_empty() || t.node_ids.iter().any(|id| id == node))
                    && task_id.is_none_or(|id| t.id == id)
            })
            .collect();
        if task_id.is_some() && tasks.is_empty() {
            return Err(StorageError::NotFound);
        }
        crate::storage::rollups::probe_history(
            &db,
            node,
            &tasks,
            now.saturating_sub(u64::from(hours.clamp(1, 8760)) * 3_600_000),
            now,
            include_chart,
        )
    }
    pub(crate) fn probe_overview(
        &self,
        hours: u32,
        now: u64,
        task_id: Option<&str>,
    ) -> Result<Vec<Value>, StorageError> {
        let db = self.connection()?;
        crate::storage::rollups::probe_overview(
            &db,
            task_id,
            now.saturating_sub(u64::from(hours.clamp(1, 8760)) * 3_600_000),
            now,
        )
    }
}

pub(crate) fn authenticated_node(db: &Connection, token: &str) -> Result<String, StorageError> {
    authenticated_node_hash(db, &hash_token(token))
}

pub(crate) fn authenticated_node_hash(
    db: &Connection,
    token_hash: &str,
) -> Result<String, StorageError> {
    db.prepare_cached("SELECT id FROM nodes WHERE token_hash=?1 AND disabled_at_ms IS NULL")?
        .query_row([token_hash], |row| row.get(0))
        .optional()?
        .ok_or(StorageError::Unauthorized)
}

pub(crate) fn visible(db: &Connection, node: &str) -> Result<bool, StorageError> {
    let active: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM nodes WHERE id=?1 AND disabled_at_ms IS NULL)",
        [node],
        |row| row.get(0),
    )?;
    Ok(active && !options_or_none(db, node)?.is_some_and(|o| o.hidden))
}

pub(crate) fn read_settings(db: &Connection) -> Result<Settings, StorageError> {
    let raw: String = db.query_row("SELECT data FROM monitoring_settings WHERE id=1", [], |r| {
        r.get(0)
    })?;
    decode(&raw)
}

/// A configured slow reporting interval must not manufacture offline flapping.
pub(crate) fn effective_offline_ms(db: &Connection, configured: u64) -> Result<u64, StorageError> {
    let settings = read_settings(db)?;
    Ok(settings.offline_ms(configured))
}

pub(crate) fn remove_node_assignments(
    tx: &Transaction<'_>,
    node: &str,
) -> Result<(), StorageError> {
    for mut task in list_probe_tasks(tx)? {
        if task.node_ids.iter().any(|id| id == node) {
            task.node_ids.retain(|id| id != node);
            // Empty means global; deleting the last explicit target must never widen scope.
            if task.node_ids.is_empty() {
                task.enabled = false;
            }
            tx.execute(
                "UPDATE probe_tasks SET data=?2 WHERE id=?1",
                params![task.id, encode(&task)?],
            )?;
        }
    }
    for mut rule in list::<AlertRule>(tx, "alert_rules", MAX_CONFIG_ROWS)? {
        if rule.node_ids.iter().any(|id| id == node) {
            rule.node_ids.retain(|id| id != node);
            if rule.node_ids.is_empty() {
                rule.enabled = false;
            }
            tx.execute(
                "UPDATE alert_rules SET data=?2 WHERE id=?1",
                params![rule.id, encode(&rule)?],
            )?;
        }
    }
    Ok(())
}

fn validate_target(kind: ProbeKind, target: &str) -> Result<(), StorageError> {
    if target.trim() != target || target.is_empty() {
        return Err(StorageError::InvalidInput("invalid probe target"));
    }
    match kind {
        ProbeKind::Http => {
            let url = reqwest::Url::parse(target)
                .map_err(|_| StorageError::InvalidInput("invalid HTTP probe URL"))?;
            if !["http", "https"].contains(&url.scheme())
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err(StorageError::InvalidInput("invalid HTTP probe URL"));
            }
        }
        ProbeKind::Tcp => {
            let url = reqwest::Url::parse(&format!("tcp://{target}"))
                .map_err(|_| StorageError::InvalidInput("TCP target must be host:port"))?;
            if url.host_str().is_none()
                || url.port().is_none_or(|port| port == 0)
                || !url.username().is_empty()
                || url.password().is_some()
                || !url.path().is_empty()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(StorageError::InvalidInput("TCP target must be host:port"));
            }
            validate_host(url.host_str().unwrap_or("").trim_matches(['[', ']']))?;
        }
        ProbeKind::Icmp => validate_host(target)?,
    }
    Ok(())
}

fn validate_host(host: &str) -> Result<(), StorageError> {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(());
    }
    if host.is_empty()
        || host.len() > 253
        || host.trim_end_matches('.').split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(StorageError::InvalidInput(
            "target must be a valid hostname or IP",
        ));
    }
    Ok(())
}

pub(crate) fn validate_webhook(raw: &str) -> Result<reqwest::Url, StorageError> {
    if raw.len() > 2048 {
        return Err(StorageError::InvalidInput("webhook URL too long"));
    }
    let url =
        reqwest::Url::parse(raw).map_err(|_| StorageError::InvalidInput("invalid webhook URL"))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(StorageError::InvalidInput(
            "webhook must be HTTPS without user information",
        ));
    }
    Ok(url)
}

fn clamped_date(year: i32, month: Month, day: u8) -> Option<Date> {
    (1..=day.clamp(1, 31))
        .rev()
        .find_map(|candidate| Date::from_calendar_date(year, month, candidate).ok())
}

fn monthly_boundary(year: i32, month: Month, day: u8) -> Option<u64> {
    let date = clamped_date(year, month, day)?;
    u64::try_from(date.midnight().assume_utc().unix_timestamp())
        .ok()?
        .checked_mul(1000)
}

pub(crate) fn next_expiry(
    baseline_ms: u64,
    expiry_ms: u64,
    days: u32,
    offset_minutes: i16,
) -> Option<u64> {
    // Interpret existing billing periods like Komari.
    let months = match days {
        0 => return None,
        27..=32 => 1,
        87..=95 => 3,
        175..=185 => 6,
        360..=370 => 12,
        720..=750 => 24,
        1080..=1150 => 36,
        1800..=1850 => 60,
        _ => return expiry_ms.checked_add(u64::from(days) * 86_400_000),
    };
    let offset = UtcOffset::from_whole_seconds(i32::from(offset_minutes) * 60).ok()?;
    let expiry = OffsetDateTime::from_unix_timestamp_nanos(i128::from(expiry_ms) * 1_000_000)
        .ok()?
        .to_offset(offset);
    let anchor = OffsetDateTime::from_unix_timestamp(integer(baseline_ms / 1000))
        .ok()?
        .to_offset(offset);
    // Keep the original billing day after a short month clamps a date to its end.
    let month_index = i32::from(u8::from(expiry.month())) - 1 + months;
    let year = expiry.year() + month_index / 12;
    let month = Month::try_from(u8::try_from(month_index % 12 + 1).ok()?).ok()?;
    let date = clamped_date(year, month, anchor.day())?;
    u64::try_from(expiry.replace_date(date).unix_timestamp_nanos() / 1_000_000).ok()
}

pub(crate) fn advance_expiry_estimates(
    tx: &Transaction<'_>,
    now_ms: u64,
    offline_after_ms: u64,
) -> Result<(), StorageError> {
    let due = {
        let mut query = tx.prepare_cached(
            "SELECT o.node_id,
                    json_extract(o.data,'$.expired_at_unix_ms'),
                    coalesce(json_extract(o.data,'$.estimated_expiry_unix_ms'),
                             json_extract(o.data,'$.expired_at_unix_ms')),
                    json_extract(o.data,'$.billing_cycle_days'),
                    coalesce(json_extract(o.data,'$.billing_utc_offset_minutes'),0)
             FROM node_options o JOIN nodes n ON n.id=o.node_id
             JOIN metrics.node_state s ON s.node_id=o.node_id
             WHERE n.disabled_at_ms IS NULL
               AND json_extract(o.data,'$.auto_extend_expiry')=1
               AND json_extract(o.data,'$.expired_at_unix_ms') IS NOT NULL
               AND json_extract(o.data,'$.billing_cycle_days') BETWEEN 1 AND 36500
               AND s.last_seen_at_ms BETWEEN ?1 AND ?2
               AND s.last_seen_at_ms > coalesce(json_extract(o.data,'$.estimated_expiry_unix_ms'),
                                                json_extract(o.data,'$.expired_at_unix_ms'))
             LIMIT 1000",
        )?;
        let rows = query.query_map(
            params![
                integer(now_ms.saturating_sub(offline_after_ms)),
                integer(now_ms)
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, u32>(3)?,
                    row.get::<_, i16>(4)?,
                ))
            },
        )?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for (id, baseline, expiry, days, offset_minutes) in due {
        let expiry = unsigned(expiry);
        let Some(next) = next_expiry(unsigned(baseline), expiry, days, offset_minutes)
            .filter(|next| *next > now_ms && *next <= MAX_EXPIRY_MS)
        else {
            continue;
        };
        tx.execute(
            "UPDATE node_options SET data=json_set(data,'$.estimated_expiry_unix_ms',?2)
             WHERE node_id=?1",
            params![id, integer(next)],
        )?;
        configuration_audit(
            tx,
            "node.expiry.estimated",
            &format!(
                "{id}: {} -> {}",
                crate::storage::format_timestamp(expiry),
                crate::storage::format_timestamp(next)
            ),
        )?;
    }
    Ok(())
}

pub(crate) fn period_start(now: u64, day: u8) -> u64 {
    let Ok(date) = OffsetDateTime::from_unix_timestamp(integer(now / 1000)) else {
        return now;
    };
    let (year, month) = (date.year(), date.month());
    let Some(this_month) = monthly_boundary(year, month, day) else {
        return now;
    };
    if this_month <= now {
        return this_month;
    }
    let previous_year = if month == Month::January {
        year - 1
    } else {
        year
    };
    monthly_boundary(previous_year, month.previous(), day).unwrap_or(now)
}

fn next_period_start(now: u64, day: u8) -> Option<u64> {
    let date = OffsetDateTime::from_unix_timestamp(integer(now / 1000)).ok()?;
    let (year, month) = (date.year(), date.month());
    let this_month = monthly_boundary(year, month, day)?;
    if this_month > now {
        return Some(this_month);
    }
    let next_year = if month == Month::December {
        year + 1
    } else {
        year
    };
    monthly_boundary(next_year, month.next(), day)
}

pub(crate) fn reset_day(options: Option<&NodeOptions>) -> u8 {
    options.map_or(1, |options| options.traffic_reset_day)
}

// Keep the existing cycle's totals until the first boundary of the new
// schedule. This also applies to transitions saved by the previous release.
fn carry_existing_traffic(options: Option<&NodeOptions>, now: u64) -> bool {
    options.is_some_and(|options| {
        options
            .traffic_reset_transition
            .as_ref()
            .is_some_and(|transition| {
                transition.previous_day != options.traffic_reset_day
                    && now < transition.effective_at_ms
            })
    })
}

const TRAFFIC_PERIOD_SQL: &str =
    "SELECT cycle_start_ms,used_up,used_down,raw_up,raw_down FROM traffic_periods WHERE node_id=?1";

pub(crate) fn update_traffic(
    tx: &Connection,
    node: &str,
    snapshot: &SystemSnapshot,
    now: u64,
    options: Option<&NodeOptions>,
) -> Result<(), StorageError> {
    let day = reset_day(options);
    let cycle = integer(period_start(now, day));
    let carry = carry_existing_traffic(options, now);
    let old: Option<(i64, i64, i64, i64, i64)> = tx
        .prepare_cached(TRAFFIC_PERIOD_SQL)?
        .query_row([node], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    let up = integer(snapshot.network_total_transmitted_bytes);
    let down = integer(snapshot.network_total_received_bytes);
    let (used_up, used_down) = old.map_or(
        (0, 0),
        |(previous, total_up, total_down, raw_up, raw_down)| {
            // A lower aggregate can mean an interface disappeared, not a reboot.
            // Rebaseline that direction without counting its entire remaining
            // lifetime total again. Bytes across the discontinuity are unknown.
            let delta_up = (up - raw_up).max(0);
            let delta_down = (down - raw_down).max(0);
            (
                (if previous == cycle || carry {
                    total_up
                } else {
                    0_i64
                })
                .saturating_add(delta_up),
                (if previous == cycle || carry {
                    total_down
                } else {
                    0_i64
                })
                .saturating_add(delta_down),
            )
        },
    );
    tx.prepare_cached("INSERT INTO traffic_periods VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(node_id) DO UPDATE SET cycle_start_ms=excluded.cycle_start_ms,raw_up=excluded.raw_up,raw_down=excluded.raw_down,used_up=excluded.used_up,used_down=excluded.used_down WHERE cycle_start_ms IS NOT excluded.cycle_start_ms OR raw_up IS NOT excluded.raw_up OR raw_down IS NOT excluded.raw_down OR used_up IS NOT excluded.used_up OR used_down IS NOT excluded.used_down")?.execute(params![node,cycle,up,down,used_up,used_down])?;
    Ok(())
}

fn local_usage(
    db: &Connection,
    node: &str,
    options: Option<&NodeOptions>,
    now: u64,
) -> Result<Option<(u64, u64)>, StorageError> {
    let totals: Option<(i64, i64, i64)> = db
        .prepare_cached(TRAFFIC_PERIOD_SQL)?
        .query_row([node], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .optional()?;
    Ok(totals.and_then(|row| usage_for_cycle(row, options, now)))
}

// A mismatched ledger can mean zero, unknown, or a carried balance.
fn usage_for_cycle(
    (cycle, up, down): (i64, i64, i64),
    options: Option<&NodeOptions>,
    now: u64,
) -> Option<(u64, u64)> {
    if cycle == integer(period_start(now, reset_day(options)))
        || carry_existing_traffic(options, now)
    {
        Some((unsigned(up), unsigned(down)))
    } else if options.is_some_and(|o| o.traffic_reset_transition.is_some()) {
        None
    } else {
        Some((0, 0))
    }
}

#[cfg(test)]
pub(crate) fn selected_traffic(
    db: &Connection,
    node: &str,
    options: Option<&NodeOptions>,
    now: u64,
) -> Result<SelectedTraffic, StorageError> {
    let (local, external) = if options.is_some_and(|o| o.traffic_source == TrafficSource::Provider)
    {
        (
            None,
            crate::external_traffic::read_node_traffic_summary(db, node)?,
        )
    } else {
        (local_usage(db, node, options, now)?, None)
    };
    Ok(select_traffic(options, now, local, external.as_ref()))
}

#[allow(clippy::cast_precision_loss)]
fn select_traffic(
    options: Option<&NodeOptions>,
    now: u64,
    local: Option<(u64, u64)>,
    external: Option<&crate::external_traffic::StoredTrafficSummary>,
) -> SelectedTraffic {
    let source = options.map_or(TrafficSource::Local, |options| options.traffic_source);
    let mut result = SelectedTraffic {
        source,
        provider_name: None,
        status: "unconfigured",
        used_bytes: None,
        limit_bytes: None,
        up_bytes: None,
        down_bytes: None,
        percentage: None,
        last_success_unix_ms: None,
        reset_at: None,
    };
    if source == TrafficSource::Local {
        let limit = options.map_or(0, |options| options.traffic_limit_bytes);
        result.limit_bytes = Some(limit);
        let Some((up, down)) = local else {
            result.status = "no_data";
            return result;
        };
        let used = match options.map_or("sum", |options| options.traffic_limit_type.as_str()) {
            "up" => up,
            "down" => down,
            "min" => up.min(down),
            "max" => up.max(down),
            _ => up.saturating_add(down),
        };
        result.used_bytes = Some(used);
        result.up_bytes = Some(up);
        result.down_bytes = Some(down);
        result.status = if limit > 0 { "ready" } else { "unlimited" };
    } else {
        let Some(summary) = external else {
            return result;
        };
        apply_provider_traffic(&mut result, summary, now);
    }
    if result.status == "ready" {
        result.percentage = result
            .used_bytes
            .zip(result.limit_bytes)
            .map(|(used, limit)| used as f64 / limit as f64 * 100.0);
    }
    result
}

fn apply_provider_traffic(
    result: &mut SelectedTraffic,
    summary: &crate::external_traffic::StoredTrafficSummary,
    now: u64,
) {
    if !summary.config_corrupt && summary.enabled && !summary.name.is_empty() {
        result.provider_name = Some(summary.name.clone());
    }
    if !summary.snapshot_corrupt {
        result.last_success_unix_ms =
            (summary.last_success_ms > 0).then_some(unsigned(summary.last_success_ms));
        if let Some(snapshot) = &summary.snapshot {
            result.used_bytes = Some(snapshot.used_bytes);
            result.limit_bytes = snapshot.limit_bytes;
            result.up_bytes = Some(snapshot.up_bytes);
            result.down_bytes = Some(snapshot.down_bytes);
            result.reset_at.clone_from(&snapshot.reset_at);
        }
    }
    let failed_status = summary.status != "ok" && summary.status != "pending";
    result.status = if summary.config_corrupt {
        "sync_failed"
    } else if !summary.enabled {
        "disabled"
    } else if summary.status == "authentication_required"
        || summary.status == "credential_unavailable"
    {
        "authentication_required"
    } else if summary.snapshot_corrupt || failed_status {
        "sync_failed"
    } else if result.used_bytes.is_none() {
        "no_data"
    } else if summary.status != "ok"
        || summary.last_success_ms <= 0
        || unsigned(summary.last_success_ms) > now
        || now.saturating_sub(unsigned(summary.last_success_ms)) > 90 * 60 * 1_000
    {
        "stale"
    } else if result.limit_bytes.is_none_or(|limit| limit == 0) {
        "quota_missing"
    } else {
        "ready"
    };
}

fn selected_tasks<'a>(
    node: &str,
    tasks: &'a [ProbeDefinition],
    config: &DashboardProbeConfig,
) -> Vec<&'a ProbeDefinition> {
    let available: Vec<_> = tasks
        .iter()
        .filter(|t| t.enabled && (t.node_ids.is_empty() || t.node_ids.iter().any(|id| id == node)))
        .collect();
    if let Some(ids) = config.tasks_by_node.get(node) {
        ids.iter()
            .take(config.row_count)
            .filter_map(|id| available.iter().find(|t| t.id == *id).copied())
            .collect()
    } else {
        available.into_iter().take(config.row_count).collect()
    }
}

pub(crate) fn dashboard_probes<'a>(
    db: &Connection,
    nodes: impl Iterator<Item = &'a str>,
    tasks: &[ProbeDefinition],
    now: u64,
    config: &DashboardProbeConfig,
    view: DashboardView,
) -> Result<HashMap<&'a str, Vec<Value>>, StorageError> {
    let (start, width) = config.window(now);
    let mut pairs = Vec::new();
    let mut selections = Vec::new();
    for node in nodes {
        let mut indices = HashMap::new();
        let mut selected = Vec::new();
        for task in selected_tasks(node, tasks, config) {
            let index = *indices.entry(task.id.as_str()).or_insert_with(|| {
                let index = pairs.len();
                pairs.push((node, task.id.as_str()));
                index
            });
            selected.push((task, index));
        }
        selections.push((node, selected));
    }
    let windows = crate::storage::rollups::dashboard_probe_windows(db, &pairs, start, now, width)?;
    Ok(selections
        .into_iter()
        .map(|(node, selected)| {
            let values = selected
                .into_iter()
                .map(|(task, index)| probe_preview(task, &windows[index], start, width, view))
                .collect();
            (node, values)
        })
        .collect())
}

fn probe_preview(
    task: &ProbeDefinition,
    window: &crate::storage::rollups::ProbeWindow,
    start: u64,
    width: u64,
    view: DashboardView,
) -> Value {
    let crate::storage::rollups::ProbeWindow {
        total,
        hour,
        buckets,
    } = window;
    let points: Vec<_> = buckets
        .iter()
        .enumerate()
        .map(|(index, bucket)| {
            if view == DashboardView::Emerald {
                let loss = bucket.loss().unwrap_or(0.0);
                return json!([bucket.average(), loss, bucket.samples]);
            }
            json!({
                "time": start.saturating_add((index as u64).saturating_mul(width)),
                "latency": bucket.average(),
                "loss": bucket.loss().unwrap_or(0.0),
                "samples": bucket.samples,
                "successful_samples": bucket.successful,
                "bucket": index,
            })
        })
        .collect();
    let mut result = json!({
        "id": task.id, "name": task.name, "kind": task.kind,
        "samples": total.samples, "avg_latency_ms": total.average(),
        "loss_percent": total.loss(), "points": points,
    });
    if view == DashboardView::Full {
        result["interval_seconds"] = json!(task.interval_seconds);
        result["hour_loss_percent"] = json!(if hour.samples >= 2 { hour.loss() } else { None });
    }
    result
}

pub(crate) fn dashboard_probe_tasks(db: &Connection) -> Result<Vec<ProbeDefinition>, StorageError> {
    list_probe_tasks(db)
}

pub(crate) struct NodeMetadata {
    local: Option<(u64, u64)>,
    external: Option<crate::external_traffic::StoredTrafficSummary>,
    pub(crate) selected: SelectedTraffic,
}

pub(crate) struct TrafficBatch {
    periods: HashMap<String, (i64, i64, i64)>,
    external: HashMap<String, crate::external_traffic::StoredTrafficSummary>,
}

impl TrafficBatch {
    // Statuses expose local counters even when the selected source is a provider.
    // Clients expose configured external summaries even for locally billed nodes.
    pub(crate) fn load<'a>(
        db: &Connection,
        nodes: impl Iterator<Item = (&'a str, Option<&'a NodeOptions>, bool)>,
        clients: bool,
    ) -> Result<Self, StorageError> {
        let mut local_ids = Vec::new();
        let mut external_ids = Vec::new();
        for (id, options, status) in nodes {
            let provider = options.is_some_and(|o| o.traffic_source == TrafficSource::Provider);
            if status || !provider {
                local_ids.push(id);
            }
            if clients || provider {
                external_ids.push(id);
            }
        }
        let mut periods = HashMap::new();
        if !local_ids.is_empty() {
            let mut statement = db.prepare_cached(
                "SELECT node_id,cycle_start_ms,used_up,used_down FROM metrics.traffic_periods
                 WHERE node_id IN (SELECT value FROM json_each(?1))",
            )?;
            let rows = statement.query_map([json!(local_ids).to_string()], |row| {
                Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
            })?;
            periods = rows.collect::<Result<_, _>>()?;
        }
        Ok(Self {
            periods,
            external: crate::external_traffic::traffic_summaries(db, &external_ids)?,
        })
    }

    pub(crate) fn take(
        &mut self,
        id: &str,
        options: Option<&NodeOptions>,
        now: u64,
    ) -> NodeMetadata {
        let local = self
            .periods
            .remove(id)
            .and_then(|row| usage_for_cycle(row, options, now));
        NodeMetadata::new(local, self.external.remove(id), options, now)
    }
}

impl NodeMetadata {
    fn admin(
        db: &Connection,
        id: &str,
        options: &NodeOptions,
        now: u64,
    ) -> Result<Self, StorageError> {
        let local = local_usage(db, id, Some(options), now)?;
        let external = if options.traffic_source == TrafficSource::Provider {
            crate::external_traffic::read_node_traffic_summary(db, id)?
        } else {
            None
        };
        Ok(Self::new(local, external, Some(options), now))
    }

    fn new(
        local: Option<(u64, u64)>,
        external: Option<crate::external_traffic::StoredTrafficSummary>,
        options: Option<&NodeOptions>,
        now: u64,
    ) -> Self {
        let selected = select_traffic(options, now, local, external.as_ref());
        Self {
            local,
            external,
            selected,
        }
    }

    pub(crate) fn decorate_client(
        &self,
        value: &mut Value,
        options: Option<&NodeOptions>,
        extensions: Option<&Value>,
        include_selected: bool,
    ) {
        if let Some(summary) = self.external.as_ref().filter(|s| s.enabled) {
            let last_success = if summary.snapshot_corrupt {
                0
            } else {
                unsigned(summary.last_success_ms)
            };
            value["external_traffic"] = json!({
                "snapshot": summary.snapshot,
                "name": summary.name,
                "status": summary.status,
                "last_success_unix_ms": last_success,
            });
        }
        if include_selected {
            value["selected_traffic"] = json!(self.selected);
        }
        if let Some(o) = options {
            crate::return_routes::decorate(o, value);
            crate::ip_unlock::decorate(o, value);
            value["traffic_source"] = json!(o.traffic_source);
            value["name"] = json!(o.name);
            if !o.region.is_empty() {
                value["region"] = json!(o.region);
            }
            value["group"] = json!(o.group);
            value["weight"] = json!(o.weight);
            value["hidden"] = json!(o.hidden);
            value["tags"] = json!(o.tags);
            value["public_remark"] = json!(o.public_remark);
            value["price"] = json!(o.price);
            value["currency"] = json!(o.currency);
            value["billing_cycle"] = json!(o.billing_cycle_days);
            value["auto_renewal"] = json!(o.auto_renewal);
            value["expired_at"] = json!(
                o.effective_expiry()
                    .map(crate::storage::format_timestamp)
                    .unwrap_or_default()
            );
            if o.estimated_expiry_unix_ms.is_some() {
                value["expiry_estimated"] = json!(true);
            }
            value["traffic_limit"] = json!(o.traffic_limit_bytes);
            value["traffic_limit_type"] = json!(o.traffic_limit_type);
        }
        if let Some(data) = extensions {
            value["gpu_name"] = json!(
                data["gpus"]
                    .as_array()
                    .map(|gpus| gpus
                        .iter()
                        .filter_map(|g| g["name"].as_str())
                        .collect::<Vec<_>>()
                        .join(", "))
                    .unwrap_or_default()
            );
        }
    }

    pub(crate) fn decorate_status(
        &self,
        value: &mut Value,
        extensions: &Value,
        view: DashboardView,
    ) {
        let (up, down) = self.local.unwrap_or_default();
        value["net_total_up"] = json!(up);
        value["net_total_down"] = json!(down);
        value["selected_traffic"] = json!(self.selected);
        apply_extensions(extensions, value, view == DashboardView::Full);
    }
}

pub(crate) fn apply_extensions(data: &Value, value: &mut Value, full: bool) {
    if full {
        value["tcp_connection_count"] = data["tcp_connection_count"].clone();
        value["udp_connection_count"] = data["udp_connection_count"].clone();
        value["gpus"] = data["gpus"].clone();
    }
    value["connections"] = data["tcp_connection_count"].clone();
    value["connections_udp"] = data["udp_connection_count"].clone();
    value["gpu"] = data["gpu"].clone();
    value["temp"] = data["temp"].clone();
    if let Some(gpus) = data["gpus"].as_array() {
        let (usage_sum, usage_count) = gpus
            .iter()
            .filter_map(|g| g["usage_percent"].as_f64())
            .fold((0.0, 0_u32), |(sum, count), usage| (sum + usage, count + 1));
        value["gpu"] = if usage_count == 0 {
            Value::Null
        } else {
            json!(usage_sum / f64::from(usage_count))
        };
        value["temp"] = gpus
            .iter()
            .filter_map(|g| g["temperature_celsius"].as_f64())
            .reduce(f64::max)
            .map_or(Value::Null, |t| json!(t));
    }
}

fn incidents(db: &Connection) -> Result<Vec<Value>, StorageError> {
    let mut statement=db.prepare("SELECT id,node_id,rule_id,message,status,opened_at_ms,updated_at_ms FROM alert_incidents ORDER BY updated_at_ms DESC LIMIT ?1")?;
    Ok(statement.query_map([i64::try_from(MAX_INCIDENTS).expect("incident limit fits SQLite")],|r|Ok(json!({"id":r.get::<_,String>(0)?,"node_id":r.get::<_,String>(1)?,"rule_id":r.get::<_,String>(2)?,"message":r.get::<_,String>(3)?,"status":r.get::<_,String>(4)?,"opened_at_unix_ms":r.get::<_,i64>(5)?,"updated_at_unix_ms":r.get::<_,i64>(6)?})))?.collect::<Result<Vec<_>,_>>()?)
}
