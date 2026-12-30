//! Typed monitoring configuration, probe assignments, traffic accounting,
//! expiry estimation, and alert rule storage.

use std::collections::{HashMap, HashSet};

use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, named_params, params,
};
use senlun_protocol::{AgentRuntimeConfig, ProbeKind, ProbeTask, SystemSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, Month, OffsetDateTime, UtcOffset};
use uuid::Uuid;

use crate::storage::{Storage, StorageError, audit, hash_token, metrics, to_i64, unix_time_ms};

const MAX_CONFIG_ROWS: usize = 128;
const MAX_CHANNELS: usize = 16;
const MAX_NODE_ASSIGNMENTS: usize = 10_000;
const MAX_INCIDENTS: usize = 1_000;
const MAX_EXPIRY_MS: u64 = 32_503_680_000_000;

pub(crate) const DASHBOARD_PROBE_WINDOW_MS: u64 = 3_600_000;
pub(crate) const DASHBOARD_PROBE_ROW_COUNT: usize = 6;

pub(crate) fn dashboard_probe_window(now: u64) -> (u64, u64) {
    (
        now.saturating_sub(DASHBOARD_PROBE_WINDOW_MS),
        DASHBOARD_PROBE_WINDOW_MS / 10,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ScopeMode {
    All,
    Selected,
}

impl ScopeMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Selected => "selected",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "all" => Ok(Self::All),
            "selected" => Ok(Self::Selected),
            _ => Err(StorageError::InvalidInput("invalid scope_mode")),
        }
    }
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
    #[serde(default)]
    pub counter_epoch: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Settings {
    pub site_name: String,
    pub private_site: bool,
    pub agent_interval_seconds: u64,
    pub ip_info_enabled: bool,
    pub daily_exchange_rates: bool,
    pub earth_view_mode: EarthViewMode,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum EarthViewMode {
    #[default]
    Maps,
    Cards,
    Hide,
}

impl EarthViewMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Maps => "maps",
            Self::Cards => "cards",
            Self::Hide => "hide",
        }
    }

    fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "maps" => Ok(Self::Maps),
            "cards" => Ok(Self::Cards),
            "hide" => Ok(Self::Hide),
            _ => Err(StorageError::InvalidInput("invalid earth_view_mode")),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            site_name: "Senlun".into(),
            private_site: true,
            agent_interval_seconds: 3,
            ip_info_enabled: false,
            daily_exchange_rates: false,
            earth_view_mode: EarthViewMode::Maps,
        }
    }
}

impl Settings {
    pub(crate) fn offline_ms(&self, configured: u64) -> u64 {
        configured.max(self.agent_interval_seconds.saturating_mul(3000))
    }
}

#[derive(Serialize)]
pub(crate) struct SelectedTraffic {
    pub source: &'static str,
    pub status: &'static str,
    pub used_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
    pub up_bytes: Option<u64>,
    pub down_bytes: Option<u64>,
    pub percentage: Option<f64>,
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
    pub ip_unlocks: Vec<crate::ip_unlock::UnlockReport>,
    pub public_remark: String,
    pub ipv4: String,
    pub ipv6: String,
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
    pub previous_day: u8,
    pub effective_at_ms: u64,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_mode: Option<ScopeMode>,
    pub node_ids: Vec<String>,
}

impl ProbeDefinition {
    pub(crate) fn effective_scope_mode(&self) -> ScopeMode {
        self.scope_mode.unwrap_or(if self.node_ids.is_empty() {
            ScopeMode::All
        } else {
            ScopeMode::Selected
        })
    }

    pub(crate) fn applies_to(&self, node_id: &str) -> bool {
        match self.effective_scope_mode() {
            ScopeMode::All => true,
            ScopeMode::Selected => self.node_ids.iter().any(|id| id == node_id),
        }
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_mode: Option<ScopeMode>,
    pub node_ids: Vec<String>,
    pub metric: String,
    pub threshold: f64,
    pub duration_seconds: u64,
    pub cooldown_seconds: u64,
    pub channel_ids: Vec<String>,
    pub enabled: bool,
}

impl AlertRule {
    pub(crate) fn effective_scope_mode(&self) -> ScopeMode {
        self.scope_mode.unwrap_or(if self.node_ids.is_empty() {
            ScopeMode::All
        } else {
            ScopeMode::Selected
        })
    }
}

fn text(value: &str, max_bytes: usize) -> bool {
    value.len() <= max_bytes && !value.chars().any(char::is_control)
}

fn normalize_multiline_text(value: &mut String) {
    if value.contains("\r\n") {
        *value = value.replace("\r\n", "\n");
    }
}

fn multiline_text(value: &str, max_bytes: usize) -> bool {
    value.len() <= max_bytes && !value.chars().any(|ch| ch.is_control() && ch != '\n')
}

pub(crate) fn integer(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub(crate) fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn probe_kind_str(kind: ProbeKind) -> &'static str {
    match kind {
        ProbeKind::Icmp => "icmp",
        ProbeKind::Tcp => "tcp",
        ProbeKind::Http => "http",
    }
}

fn parse_probe_kind(raw: &str) -> Result<ProbeKind, StorageError> {
    match raw {
        "icmp" => Ok(ProbeKind::Icmp),
        "tcp" => Ok(ProbeKind::Tcp),
        "http" => Ok(ProbeKind::Http),
        _ => Err(StorageError::InvalidInput("invalid probe kind")),
    }
}

pub(crate) fn list_probe_tasks(main_db: &Connection) -> Result<Vec<ProbeDefinition>, StorageError> {
    // Deterministic creation ordering even within the same millisecond via `rowid ASC`.
    let mut stmt = main_db.prepare_cached(
        "SELECT id, name, weight, kind, target, interval_seconds, timeout_seconds,
                enabled, scope_mode
         FROM probe_tasks
         ORDER BY weight ASC, created_at_ms ASC, rowid ASC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map([i64::try_from(MAX_CONFIG_ROWS).unwrap_or(128)], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, i64>(7)?,
            row.get::<_, String>(8)?,
        ))
    })?;

    let mut nodes_stmt = main_db.prepare_cached(
        "SELECT node_id FROM probe_task_nodes WHERE task_id = ?1 ORDER BY node_id",
    )?;
    let mut tasks = Vec::new();
    for row in rows {
        let (id, name, weight, kind, target, interval_seconds, timeout_seconds, enabled, scope) =
            row?;
        let scope_mode = ScopeMode::parse(&scope)?;
        let node_ids: Vec<String> = if scope_mode == ScopeMode::Selected {
            nodes_stmt
                .query_map([&id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        tasks.push(ProbeDefinition {
            id,
            name,
            weight,
            kind: parse_probe_kind(&kind)?,
            target,
            interval_seconds: unsigned(interval_seconds),
            timeout_seconds: unsigned(timeout_seconds),
            enabled: enabled != 0,
            scope_mode: Some(scope_mode),
            node_ids,
        });
    }
    Ok(tasks)
}

pub(crate) fn list_channels(main_db: &Connection) -> Result<Vec<Channel>, StorageError> {
    let mut stmt = main_db.prepare_cached(
        "SELECT id, name, kind, url, enabled FROM alert_channels ORDER BY id LIMIT ?1",
    )?;
    let rows = stmt.query_map([i64::try_from(MAX_CHANNELS).unwrap_or(16)], |row| {
        Ok(Channel {
            id: row.get(0)?,
            name: row.get(1)?,
            kind: row.get(2)?,
            url: row.get(3)?,
            enabled: row.get::<_, i64>(4)? != 0,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub(crate) fn list_alert_rules(main_db: &Connection) -> Result<Vec<AlertRule>, StorageError> {
    let mut stmt = main_db.prepare_cached(
        "SELECT id, name, metric, threshold, duration_seconds, cooldown_seconds, enabled, scope_mode
         FROM alert_rules ORDER BY id LIMIT ?1",
    )?;
    let rows = stmt.query_map([i64::try_from(MAX_CONFIG_ROWS).unwrap_or(128)], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, f64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, String>(7)?,
        ))
    })?;

    let mut nodes_stmt = main_db.prepare_cached(
        "SELECT node_id FROM alert_rule_nodes WHERE rule_id = ?1 ORDER BY node_id",
    )?;
    let mut channels_stmt = main_db.prepare_cached(
        "SELECT channel_id FROM alert_rule_channels WHERE rule_id = ?1 ORDER BY channel_id",
    )?;

    let mut rules = Vec::new();
    for row in rows {
        let (id, name, metric, threshold, duration, cooldown, enabled, scope) = row?;
        let scope_mode = ScopeMode::parse(&scope)?;
        let node_ids: Vec<String> = if scope_mode == ScopeMode::Selected {
            nodes_stmt
                .query_map([&id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let channel_ids: Vec<String> = channels_stmt
            .query_map([&id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rules.push(AlertRule {
            id,
            name,
            scope_mode: Some(scope_mode),
            node_ids,
            metric,
            threshold,
            duration_seconds: unsigned(duration),
            cooldown_seconds: unsigned(cooldown),
            channel_ids,
            enabled: enabled != 0,
        });
    }
    Ok(rules)
}

pub(crate) fn configuration_audit(
    tx: &Transaction<'_>,
    action: &str,
    subject_type: &str,
    subject_id: &str,
) -> Result<(), StorageError> {
    audit::insert_audit_structured(
        tx,
        unix_time_ms()?,
        action,
        "administrator",
        subject_type,
        subject_id,
        &json!({}),
    )
}

pub(crate) fn load_ip_unlock_reports(
    main_db: &Connection,
    node_id: &str,
) -> Result<Vec<crate::ip_unlock::UnlockReport>, StorageError> {
    let mut stmt = main_db.prepare_cached(
        "SELECT report_json FROM node_ip_unlock_reports WHERE node_id = ?1 ORDER BY family ASC",
    )?;
    let rows = stmt.query_map([node_id], |row| row.get::<_, String>(0))?;
    let mut reports = Vec::new();
    for row in rows {
        let raw = row?;
        let parsed: crate::ip_unlock::UnlockReport = serde_json::from_str(&raw)
            .map_err(|_| StorageError::InvalidInput("invalid stored IP unlock report"))?;
        reports.push(parsed);
    }
    Ok(reports)
}

pub(crate) fn options_or_none(
    main_db: &Connection,
    id: &str,
) -> Result<Option<NodeOptions>, StorageError> {
    let row = main_db
        .prepare_cached(
            "SELECT display_name, manual_region, manual_group, weight, hidden, tags,
                    public_remark, ipv4, ipv6, price, currency, billing_cycle_days,
                    expired_at_ms, auto_renewal, auto_extend_expiry, billing_utc_offset_minutes,
                    estimated_expiry_ms, traffic_limit_bytes, traffic_limit_type,
                    traffic_reset_day, traffic_reset_prev_day, traffic_reset_effective_at_ms
             FROM node_options WHERE node_id = ?1",
        )?
        .query_row([id], |row| {
            let prev_day: Option<i64> = row.get(20)?;
            let eff_ms: Option<i64> = row.get(21)?;
            let transition = prev_day
                .zip(eff_ms)
                .map(|(day, ms)| TrafficResetTransition {
                    previous_day: u8::try_from(day).unwrap_or(1),
                    effective_at_ms: unsigned(ms),
                });
            Ok(NodeOptions {
                id: id.to_owned(),
                name: row.get(0)?,
                region: row.get(1)?,
                group: row.get(2)?,
                weight: row.get(3)?,
                hidden: row.get::<_, i64>(4)? != 0,
                tags: row.get(5)?,
                ip_unlocks: Vec::new(),
                public_remark: row.get(6)?,
                ipv4: row.get(7)?,
                ipv6: row.get(8)?,
                price: row.get(9)?,
                currency: row.get(10)?,
                billing_cycle_days: row.get(11)?,
                expired_at_unix_ms: row.get::<_, Option<i64>>(12)?.map(unsigned),
                auto_renewal: row.get::<_, i64>(13)? != 0,
                auto_extend_expiry: row.get::<_, Option<i64>>(14)?.map(|v| v != 0),
                billing_utc_offset_minutes: row
                    .get::<_, Option<i64>>(15)?
                    .and_then(|v| i16::try_from(v).ok()),
                estimated_expiry_unix_ms: row.get::<_, Option<i64>>(16)?.map(unsigned),
                traffic_limit_bytes: unsigned(row.get(17)?),
                traffic_limit_type: row.get(18)?,
                traffic_reset_day: u8::try_from(row.get::<_, i64>(19)?).unwrap_or(1),
                traffic_reset_transition: transition,
            })
        })
        .optional()?;
    match row {
        Some(mut opts) => {
            opts.ip_unlocks = load_ip_unlock_reports(main_db, id)?;
            Ok(Some(opts))
        }
        None => Ok(None),
    }
}

pub(crate) fn verify_nodes(main_db: &Connection, ids: &[String]) -> Result<(), StorageError> {
    if ids.len() > MAX_NODE_ASSIGNMENTS || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(StorageError::InvalidInput("invalid node selection"));
    }
    for id in ids {
        let exists: bool = main_db.query_row(
            "SELECT EXISTS(SELECT 1 FROM nodes WHERE id = ?1 AND disabled_at_ms IS NULL)",
            [id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(StorageError::NotFound);
        }
    }
    Ok(())
}

/// Resolves the authoritative `ScopeMode` for a probe task or alert rule save, preventing
/// silent `selected -> all` escalation when `scope_mode` is omitted with an empty `node_ids`.
fn resolve_scope_mode(
    existing: Option<ScopeMode>,
    requested: Option<ScopeMode>,
    node_ids: &[String],
    enabled: bool,
) -> Result<ScopeMode, StorageError> {
    let mode = match requested {
        Some(ScopeMode::All) => {
            if !node_ids.is_empty() {
                return Err(StorageError::InvalidInput(
                    "all scope cannot include explicit node_ids",
                ));
            }
            ScopeMode::All
        }
        Some(ScopeMode::Selected) => ScopeMode::Selected,
        None => {
            if !node_ids.is_empty() || existing == Some(ScopeMode::Selected) {
                ScopeMode::Selected
            } else {
                ScopeMode::All
            }
        }
    };
    if mode == ScopeMode::Selected && enabled && node_ids.is_empty() {
        return Err(StorageError::InvalidInput(
            "selected scope requires at least one node when enabled",
        ));
    }
    Ok(mode)
}

impl Storage {
    pub(crate) fn settings(&self) -> Result<Settings, StorageError> {
        let db = self.main_reader()?;
        read_settings(&db)
    }

    pub(crate) fn save_settings(&self, value: &Settings) -> Result<(), StorageError> {
        if value.site_name.trim().is_empty()
            || !text(&value.site_name, 512)
            || value.site_name.chars().count() > 128
            || !(1..=300).contains(&value.agent_interval_seconds)
        {
            return Err(StorageError::InvalidInput("invalid site settings"));
        }
        let lock = self.acquire_shared_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = to_i64(unix_time_ms()?)?;
        tx.execute(
            "UPDATE monitoring_settings
             SET site_name = ?1,
                 private_site = ?2,
                 agent_interval_seconds = ?3,
                 ip_info_enabled = ?4,
                 daily_exchange_rates = ?5,
                 earth_view_mode = ?6,
                 updated_at_ms = ?7
             WHERE id = 1",
            params![
                value.site_name,
                i64::from(value.private_site),
                integer(value.agent_interval_seconds),
                i64::from(value.ip_info_enabled),
                i64::from(value.daily_exchange_rates),
                value.earth_view_mode.as_str(),
                now
            ],
        )?;
        configuration_audit(&tx, "settings.update", "settings", "site")?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn admin_state(&self, offline_after_seconds: u64) -> Result<Value, StorageError> {
        let now = unix_time_ms()?;
        let main_r = self.main_reader()?;
        let settings = read_settings(&main_r)?;
        let offline_ms = settings.offline_ms(offline_after_seconds.saturating_mul(1000));

        let mut stmt = main_r.prepare_cached(
            "SELECT id, enrolled_name, enrolled_region, enrolled_group, disabled_at_ms
             FROM nodes ORDER BY created_at_ms ASC, id ASC LIMIT 10000",
        )?;
        let node_rows: Vec<(String, String, String, String, Option<i64>)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let metrics_r = self.metrics_reader()?;
        let live_map =
            load_live_admin_summaries(&metrics_r, node_rows.iter().map(|(id, ..)| id.as_str()))?;
        let mut traffic = TrafficBatch::load(
            &main_r,
            &metrics_r,
            node_rows.iter().map(|(id, ..)| id.as_str()),
        )?;

        let mut nodes = Vec::with_capacity(node_rows.len());
        for (id, enrolled_name, enrolled_region, enrolled_group, disabled) in node_rows {
            let live = live_map.get(&id);
            let options = options_or_none(&main_r, &id)?.unwrap_or_else(|| NodeOptions {
                id: id.clone(),
                name: live.map_or(enrolled_name, |l| l.host_name.clone()),
                region: live.map_or(enrolled_region, |l| l.region.clone()),
                group: live.map_or(enrolled_group, |l| l.node_group.clone()),
                currency: "USD".into(),
                traffic_limit_type: "sum".into(),
                traffic_reset_day: 1,
                ..NodeOptions::default()
            });
            let mut value = serde_json::to_value(&options)
                .map_err(|_| StorageError::InvalidInput("invalid node metadata"))?;
            value["disabled"] = json!(disabled.is_some());
            value["online"] = json!(
                disabled.is_none()
                    && live.is_some_and(|l| now.saturating_sub(l.last_seen_at_ms) <= offline_ms)
            );
            let meta = traffic.take(&id, Some(&options), now);
            value["selected_traffic"] = json!(meta.selected);
            value["traffic_next_reset_unix_ms"] =
                json!(next_period_start(now, options.traffic_reset_day));
            nodes.push(value);
        }

        let failures =
            audit::query_by_action_cursor(&main_r, "notification.failed", i64::MAX, 100)?
                .into_iter()
                .map(|row| {
                    json!({
                        "happened_at_unix_ms": row.happened_at_unix_ms,
                        "subject": audit::map_audit_subject(&row.subject_id, &row.detail_json)
                    })
                })
                .collect::<Vec<_>>();

        Ok(json!({
            "settings": settings,
            "nodes": nodes,
            "probes": list_probe_tasks(&main_r)?,
            "channels": list_channels(&main_r)?,
            "alert_rules": list_alert_rules(&main_r)?,
            "incidents": incidents(&main_r)?,
            "notification_failures": failures
        }))
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn save_node_options(
        &self,
        id: &str,
        options: &mut NodeOptions,
    ) -> Result<(), StorageError> {
        id.clone_into(&mut options.id);
        normalize_multiline_text(&mut options.public_remark);
        if options.name.trim().is_empty()
            || !text(&options.name, 512)
            || options.name.chars().count() > 128
            || !text(&options.region, 256)
            || options.region.chars().count() > 64
            || !text(&options.group, 512)
            || options.group.chars().count() > 128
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

        // `LOCK_EX` eliminates TOCTOU between traffic-cycle config writes and concurrent heartbeats.
        let lock = self.acquire_exclusive_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_nodes(&tx, &[id.to_owned()])?;
        let previous = options_or_none(&tx, id)?;
        if options.auto_extend_expiry.is_none() {
            options.auto_extend_expiry = previous.as_ref().and_then(|old| old.auto_extend_expiry);
        }
        let same_expiry = previous
            .as_ref()
            .filter(|old| old.expired_at_unix_ms == options.expired_at_unix_ms);
        if options.expired_at_unix_ms.is_none() {
            options.billing_utc_offset_minutes = None;
        } else if let Some(old) = same_expiry.filter(|old| {
            old.auto_extend_expiry == Some(true) || old.billing_utc_offset_minutes.is_some()
        }) {
            options.billing_utc_offset_minutes = old.billing_utc_offset_minutes;
        }
        options.estimated_expiry_unix_ms = same_expiry
            .filter(|_| options.auto_extend_expiry == Some(true))
            .and_then(|old| old.estimated_expiry_unix_ms);
        options.ip_unlocks = previous
            .as_ref()
            .map_or_else(Vec::new, |old| old.ip_unlocks.clone());
        options.traffic_reset_transition = previous
            .as_ref()
            .and_then(|old| old.traffic_reset_transition.clone());
        let now_ms = unix_time_ms()?;
        if options.traffic_reset_day != previous.as_ref().map_or(1, |old| old.traffic_reset_day) {
            options.traffic_reset_transition = Some(TrafficResetTransition {
                previous_day: reset_day(previous.as_ref()),
                effective_at_ms: next_period_start(now_ms, options.traffic_reset_day)
                    .ok_or(StorageError::InvalidInput("cannot calculate traffic reset"))?,
            });
        }

        let (prev_day, eff_ms) = match &options.traffic_reset_transition {
            Some(t) => (
                Some(i64::from(t.previous_day)),
                Some(to_i64(t.effective_at_ms)?),
            ),
            None => (None, None),
        };
        tx.execute(
            "INSERT INTO node_options (
                node_id, display_name, manual_region, manual_group, weight, hidden,
                tags, public_remark, ipv4, ipv6, price, currency, billing_cycle_days,
                expired_at_ms, auto_renewal, auto_extend_expiry, billing_utc_offset_minutes,
                estimated_expiry_ms, traffic_limit_bytes, traffic_limit_type,
                traffic_reset_day, traffic_reset_prev_day, traffic_reset_effective_at_ms,
                updated_at_ms
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24
             )
             ON CONFLICT(node_id) DO UPDATE SET
                display_name = excluded.display_name,
                manual_region = excluded.manual_region,
                manual_group = excluded.manual_group,
                weight = excluded.weight,
                hidden = excluded.hidden,
                tags = excluded.tags,
                public_remark = excluded.public_remark,
                ipv4 = excluded.ipv4,
                ipv6 = excluded.ipv6,
                price = excluded.price,
                currency = excluded.currency,
                billing_cycle_days = excluded.billing_cycle_days,
                expired_at_ms = excluded.expired_at_ms,
                auto_renewal = excluded.auto_renewal,
                auto_extend_expiry = excluded.auto_extend_expiry,
                billing_utc_offset_minutes = excluded.billing_utc_offset_minutes,
                estimated_expiry_ms = excluded.estimated_expiry_ms,
                traffic_limit_bytes = excluded.traffic_limit_bytes,
                traffic_limit_type = excluded.traffic_limit_type,
                traffic_reset_day = excluded.traffic_reset_day,
                traffic_reset_prev_day = excluded.traffic_reset_prev_day,
                traffic_reset_effective_at_ms = excluded.traffic_reset_effective_at_ms,
                updated_at_ms = excluded.updated_at_ms",
            params![
                id,
                options.name,
                options.region,
                options.group,
                options.weight,
                i64::from(options.hidden),
                options.tags,
                options.public_remark,
                options.ipv4,
                options.ipv6,
                options.price,
                options.currency,
                options.billing_cycle_days,
                options.expired_at_unix_ms.map(to_i64).transpose()?,
                i64::from(options.auto_renewal),
                options.auto_extend_expiry.map(i64::from),
                options.billing_utc_offset_minutes.map(i64::from),
                options.estimated_expiry_unix_ms.map(to_i64).transpose()?,
                to_i64(options.traffic_limit_bytes)?,
                options.traffic_limit_type,
                i64::from(options.traffic_reset_day),
                prev_day,
                eff_ms,
                to_i64(now_ms)?,
            ],
        )?;
        tx.execute(
            "UPDATE nodes SET config_revision = config_revision + 1, updated_at_ms = ?2 WHERE id = ?1",
            params![id, to_i64(now_ms)?],
        )?;
        configuration_audit(&tx, "node.metadata.update", "node", id)?;
        tx.commit()?;
        Ok(())
    }

    /// Atomic single-DB traffic reset in `main.node_traffic_adjustments` + `audit_events`.
    pub(crate) fn reset_traffic(&self, id: &str) -> Result<(), StorageError> {
        let now_ms = unix_time_ms()?;
        let lock = self.acquire_exclusive_lock()?;
        // Read stable metrics period while `LOCK_EX` freezes heartbeat writes.
        let period = {
            let metrics_r = self.metrics_reader()?;
            read_traffic_period(&metrics_r, id)?
        };
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_nodes(&tx, &[id.to_owned()])?;
        if let Some(period) = period {
            tx.execute(
                "INSERT INTO node_traffic_adjustments (
                    node_id, cycle_start_ms, kind, anchor_sample_id, anchor_sampled_at_ms,
                    anchor_accumulated_up, anchor_accumulated_down,
                    target_used_up, target_used_down, actor, reason, updated_at_ms
                 ) VALUES (?1, ?2, 'reset', NULL, NULL, ?3, ?4, 0, 0, 'administrator', 'Manual reset', ?5)
                 ON CONFLICT(node_id) DO UPDATE SET
                    cycle_start_ms = excluded.cycle_start_ms,
                    kind = 'reset',
                    anchor_sample_id = NULL,
                    anchor_sampled_at_ms = NULL,
                    anchor_accumulated_up = excluded.anchor_accumulated_up,
                    anchor_accumulated_down = excluded.anchor_accumulated_down,
                    target_used_up = 0,
                    target_used_down = 0,
                    actor = excluded.actor,
                    reason = excluded.reason,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    id,
                    period.cycle_start_ms,
                    period.accumulated_up,
                    period.accumulated_down,
                    to_i64(now_ms)?
                ],
            )?;
        }
        tx.execute(
            "UPDATE nodes SET config_revision = config_revision + 1, updated_at_ms = ?2 WHERE id = ?1",
            params![id, to_i64(now_ms)?],
        )?;
        configuration_audit(&tx, "node.traffic.reset", "node", id)?;
        tx.commit()?;
        Ok(())
    }

    /// CLI `node correct-traffic` (single-DB atomic adjustment in `main` under `LOCK_EX`).
    #[allow(clippy::too_many_lines)]
    pub(crate) fn correct_traffic(
        &self,
        id: &str,
        value: &TrafficCorrection,
        now_ms: u64,
    ) -> Result<(), StorageError> {
        if value.sampled_at_ms > now_ms
            || now_ms - value.sampled_at_ms > 120_000
            || [value.raw_up, value.raw_down, value.used_up, value.used_down]
                .iter()
                .any(|v| *v > i64::MAX as u64)
        {
            return Err(StorageError::InvalidInput(
                "invalid or stale traffic correction",
            ));
        }
        let lock = self.acquire_exclusive_lock()?;
        let raw_up = integer(value.raw_up);
        let raw_down = integer(value.raw_down);
        let sampled_at = integer(value.sampled_at_ms);
        let period = {
            let metrics_r = self.metrics_reader()?;
            crate::storage::with_read_snapshot(&metrics_r, |metrics_db| {
                let period = read_traffic_period(metrics_db, id)?.ok_or(StorageError::NotFound)?;
                if let Some(expected_epoch) = value.counter_epoch
                    && integer(expected_epoch) != period.counter_epoch
                {
                    return Err(StorageError::InvalidInput("traffic baseline has changed"));
                }
                if period.last_raw_up < raw_up || period.last_raw_down < raw_down {
                    return Err(StorageError::InvalidInput("traffic baseline has changed"));
                }
                // Verify monotonic raw-counter continuity in exact commit order (`hot_snapshots.id`)
                // from a real anchor snapshot through every subsequent committed snapshot to
                // `period.last_raw_*`.
                // - When `counter_epoch` is supplied and already matched `period.counter_epoch`,
                //   pick the latest matching anchor (`ORDER BY id DESC LIMIT 1`).
                // - When `counter_epoch` is omitted (CLI input without counter_epoch), pick the EARLIEST matching
                //   anchor (`ORDER BY id ASC LIMIT 1`) in `[sampled_at - 120s, sampled_at]` so any
                //   counter drop between equal-count candidates (`1000 -> 50 -> 1000 -> 1100`) is
                //   deterministically detected and rejected instead of skipped.
                let anchor_window_start = sampled_at.saturating_sub(120_000);
                let anchor_sql = if value.counter_epoch.is_some() {
                    "SELECT id FROM hot_snapshots
                     WHERE node_id = ?1
                       AND received_at_ms BETWEEN ?2 AND ?3
                       AND net_total_tx_bytes = ?4
                       AND net_total_rx_bytes = ?5
                     ORDER BY id DESC
                     LIMIT 1"
                } else {
                    "SELECT id FROM hot_snapshots
                     WHERE node_id = ?1
                       AND received_at_ms BETWEEN ?2 AND ?3
                       AND net_total_tx_bytes = ?4
                       AND net_total_rx_bytes = ?5
                     ORDER BY id ASC
                     LIMIT 1"
                };
                let anchor_id: Option<i64> = metrics_db
                    .prepare_cached(anchor_sql)?
                    .query_row(
                        params![id, anchor_window_start, sampled_at, raw_up, raw_down],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(anchor_id) = anchor_id else {
                    return Err(StorageError::InvalidInput("traffic baseline has changed"));
                };
                let mut stmt = metrics_db.prepare_cached(
                    "SELECT net_total_tx_bytes, net_total_rx_bytes
                     FROM hot_snapshots
                     WHERE node_id = ?1 AND id > ?2
                     ORDER BY id ASC",
                )?;
                let mut rows = stmt.query(params![id, anchor_id])?;
                let mut prev_up = raw_up;
                let mut prev_down = raw_down;
                while let Some(row) = rows.next()? {
                    let cur_up: i64 = row.get(0)?;
                    let cur_down: i64 = row.get(1)?;
                    if cur_up < prev_up || cur_down < prev_down {
                        return Err(StorageError::InvalidInput("traffic baseline has changed"));
                    }
                    prev_up = cur_up;
                    prev_down = cur_down;
                }
                if prev_up != period.last_raw_up || prev_down != period.last_raw_down {
                    return Err(StorageError::InvalidInput("traffic baseline has changed"));
                }
                Ok(period)
            })?
        };

        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_nodes(&tx, &[id.to_owned()])?;
        let options = options_or_none(&tx, id)?;
        let day = reset_day(options.as_ref());
        let expected_cycle = if carry_existing_traffic(options.as_ref(), now_ms) {
            period.cycle_start_ms
        } else {
            integer(period_start(now_ms, day))
        };
        if integer(value.cycle_start_ms) != expected_cycle
            || period.cycle_start_ms != integer(value.cycle_start_ms)
        {
            return Err(StorageError::InvalidInput("traffic cycle has changed"));
        }
        let delta_since_sample_up = period.last_raw_up - raw_up;
        let delta_since_sample_down = period.last_raw_down - raw_down;
        if period.accumulated_up < delta_since_sample_up
            || period.accumulated_down < delta_since_sample_down
        {
            return Err(StorageError::InvalidInput("traffic baseline has changed"));
        }
        let anchor_acc_up = period.accumulated_up - delta_since_sample_up;
        let anchor_acc_down = period.accumulated_down - delta_since_sample_down;
        let target_up = integer(value.used_up);
        let target_down = integer(value.used_down);
        // Verify resulting effective usage does not overflow i64.
        let effective_up = target_up
            .checked_add(delta_since_sample_up)
            .ok_or(StorageError::InvalidInput("traffic correction overflow"))?;
        let effective_down = target_down
            .checked_add(delta_since_sample_down)
            .ok_or(StorageError::InvalidInput("traffic correction overflow"))?;

        let existing_adj = read_traffic_adjustment(&tx, id)?;
        let (old_up, old_down) = existing_adj
            .as_ref()
            .filter(|a| a.cycle_start_ms == period.cycle_start_ms)
            .map_or((period.accumulated_up, period.accumulated_down), |a| {
                (
                    a.target_used_up.saturating_add(
                        period
                            .accumulated_up
                            .saturating_sub(a.anchor_accumulated_up),
                    ),
                    a.target_used_down.saturating_add(
                        period
                            .accumulated_down
                            .saturating_sub(a.anchor_accumulated_down),
                    ),
                )
            });

        // Idempotent replay check: if adjustment already produces identical anchor & target,
        // keep balance & config_revision stable.
        let unchanged = existing_adj.as_ref().is_some_and(|a| {
            a.cycle_start_ms == period.cycle_start_ms
                && a.anchor_accumulated_up == anchor_acc_up
                && a.anchor_accumulated_down == anchor_acc_down
                && a.target_used_up == target_up
                && a.target_used_down == target_down
        });

        tx.execute(
            "INSERT INTO node_traffic_adjustments (
                node_id, cycle_start_ms, kind, anchor_sample_id, anchor_sampled_at_ms,
                anchor_accumulated_up, anchor_accumulated_down,
                target_used_up, target_used_down, actor, reason, updated_at_ms
             ) VALUES (?1, ?2, 'correction', NULL, ?3, ?4, ?5, ?6, ?7, 'local-cli', 'Local administrator correction', ?8)
             ON CONFLICT(node_id) DO UPDATE SET
                cycle_start_ms = excluded.cycle_start_ms,
                kind = 'correction',
                anchor_sample_id = NULL,
                anchor_sampled_at_ms = excluded.anchor_sampled_at_ms,
                anchor_accumulated_up = excluded.anchor_accumulated_up,
                anchor_accumulated_down = excluded.anchor_accumulated_down,
                target_used_up = excluded.target_used_up,
                target_used_down = excluded.target_used_down,
                actor = excluded.actor,
                reason = excluded.reason,
                updated_at_ms = excluded.updated_at_ms",
            params![
                id,
                period.cycle_start_ms,
                integer(value.sampled_at_ms),
                anchor_acc_up,
                anchor_acc_down,
                target_up,
                target_down,
                to_i64(now_ms)?
            ],
        )?;
        if !unchanged {
            tx.execute(
                "UPDATE nodes SET config_revision = config_revision + 1, updated_at_ms = ?2 WHERE id = ?1",
                params![id, to_i64(now_ms)?],
            )?;
        }
        let evidence = json!({
            "node_id": id,
            "cycle_start_ms": period.cycle_start_ms,
            "actor": "local-cli",
            "reason": "Local administrator correction",
            "previous_up": old_up,
            "previous_down": old_down,
            "used_up": effective_up,
            "used_down": effective_down,
            "sampled_at_ms": value.sampled_at_ms
        });
        audit::insert_audit_structured(
            &tx,
            now_ms,
            "node.traffic.correct",
            "local-cli",
            "node",
            id,
            &evidence,
        )?;
        crate::storage::crash_sync("correct_traffic_before_commit");
        tx.commit()?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn save_probe(&self, task: &mut ProbeDefinition) -> Result<(), StorageError> {
        if task.id.is_empty() {
            task.id = Uuid::new_v4().to_string();
        }
        if Uuid::parse_str(&task.id).is_err()
            || task.name.trim().is_empty()
            || !text(&task.name, 512)
            || task.name.chars().count() > 128
            || !(-100_000..=100_000).contains(&task.weight)
            || !text(&task.target, 2048)
            || !(5..=3600).contains(&task.interval_seconds)
            || !(1..=30).contains(&task.timeout_seconds)
            || task.timeout_seconds > task.interval_seconds
        {
            return Err(StorageError::InvalidInput("invalid probe task"));
        }
        validate_target(task.kind, &task.target)?;

        // `LOCK_EX` eliminates TOCTOU between probe assignment updates and concurrent probe ingest.
        let lock = self.acquire_exclusive_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_nodes(&tx, &task.node_ids)?;

        let existing_scope: Option<ScopeMode> = tx
            .query_row(
                "SELECT scope_mode FROM probe_tasks WHERE id = ?1",
                [&task.id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|s| ScopeMode::parse(&s))
            .transpose()?;
        let mode = resolve_scope_mode(
            existing_scope,
            task.scope_mode,
            &task.node_ids,
            task.enabled,
        )?;
        task.scope_mode = Some(mode);
        if mode == ScopeMode::All {
            task.node_ids.clear();
        }

        let count: i64 = tx.query_row(
            "SELECT count(*) FROM probe_tasks WHERE id != ?1",
            [&task.id],
            |r| r.get(0),
        )?;
        if count >= i64::try_from(MAX_CONFIG_ROWS).unwrap_or(i64::MAX) {
            return Err(StorageError::InvalidInput("configuration limit reached"));
        }

        let tasks = list_probe_tasks(&tx)?;
        let mut nodes = HashSet::new();
        for t in tasks.iter().chain(std::iter::once(&*task)) {
            nodes.extend(t.node_ids.iter().cloned());
        }
        nodes.insert(String::new());
        for node_id in nodes {
            let applicable = tasks
                .iter()
                .filter(|t| t.id != task.id && t.enabled && t.applies_to(&node_id))
                .count()
                + usize::from(task.enabled && task.applies_to(&node_id));
            if applicable > senlun_protocol::MAX_PROBE_TASKS {
                return Err(StorageError::InvalidInput(
                    "at most 16 probes may apply to one node",
                ));
            }
        }

        let now = to_i64(unix_time_ms()?)?;
        // Delete child links BEFORE updating parent `scope_mode` so the `BEFORE UPDATE` trigger passes.
        tx.execute(
            "DELETE FROM probe_task_nodes WHERE task_id = ?1",
            [&task.id],
        )?;
        tx.execute(
            "INSERT INTO probe_tasks (
                id, name, weight, kind, target, interval_seconds, timeout_seconds,
                enabled, scope_mode, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                weight = excluded.weight,
                kind = excluded.kind,
                target = excluded.target,
                interval_seconds = excluded.interval_seconds,
                timeout_seconds = excluded.timeout_seconds,
                enabled = excluded.enabled,
                scope_mode = excluded.scope_mode,
                updated_at_ms = excluded.updated_at_ms",
            params![
                task.id,
                task.name,
                task.weight,
                probe_kind_str(task.kind),
                task.target,
                integer(task.interval_seconds),
                integer(task.timeout_seconds),
                i64::from(task.enabled),
                mode.as_str(),
                now
            ],
        )?;
        if mode == ScopeMode::Selected {
            let mut ins =
                tx.prepare_cached("INSERT INTO probe_task_nodes(task_id, node_id) VALUES(?1, ?2)")?;
            for node_id in &task.node_ids {
                ins.execute(params![task.id, node_id])?;
            }
        }
        configuration_audit(
            &tx,
            "configuration.save",
            "config",
            &format!("probe_tasks:{}", task.id),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn save_channel(&self, channel: &mut Channel) -> Result<(), StorageError> {
        if channel.id.is_empty() {
            channel.id = Uuid::new_v4().to_string();
        }
        if Uuid::parse_str(&channel.id).is_err()
            || channel.name.trim().is_empty()
            || !text(&channel.name, 512)
            || channel.name.chars().count() > 128
            || channel.kind != "webhook"
        {
            return Err(StorageError::InvalidInput("invalid notification channel"));
        }
        validate_webhook(&channel.url)?;

        let lock = self.acquire_shared_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 = tx.query_row(
            "SELECT count(*) FROM alert_channels WHERE id != ?1",
            [&channel.id],
            |r| r.get(0),
        )?;
        if count >= i64::try_from(MAX_CHANNELS).unwrap_or(i64::MAX) {
            return Err(StorageError::InvalidInput("configuration limit reached"));
        }
        let now = to_i64(unix_time_ms()?)?;
        tx.execute(
            "INSERT INTO alert_channels(id, name, kind, url, enabled, created_at_ms, updated_at_ms)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?6)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                kind = excluded.kind,
                url = excluded.url,
                enabled = excluded.enabled,
                updated_at_ms = excluded.updated_at_ms",
            params![
                channel.id,
                channel.name,
                channel.kind,
                channel.url,
                i64::from(channel.enabled),
                now
            ],
        )?;
        configuration_audit(
            &tx,
            "configuration.save",
            "config",
            &format!("alert_channels:{}", channel.id),
        )?;
        tx.commit()?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn save_alert_rule(&self, rule: &mut AlertRule) -> Result<(), StorageError> {
        if rule.id.is_empty() {
            rule.id = Uuid::new_v4().to_string();
        }
        if Uuid::parse_str(&rule.id).is_err()
            || rule.name.trim().is_empty()
            || !text(&rule.name, 512)
            || rule.name.chars().count() > 128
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

        let lock = self.acquire_shared_lock()?;
        let mut conn = self.main_writer(&lock)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_nodes(&tx, &rule.node_ids)?;
        for cid in &rule.channel_ids {
            let found: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM alert_channels WHERE id = ?1)",
                [cid],
                |row| row.get(0),
            )?;
            if !found {
                return Err(StorageError::InvalidInput("unknown alert channel"));
            }
        }
        let existing_scope: Option<ScopeMode> = tx
            .query_row(
                "SELECT scope_mode FROM alert_rules WHERE id = ?1",
                [&rule.id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|s| ScopeMode::parse(&s))
            .transpose()?;
        let mode = resolve_scope_mode(
            existing_scope,
            rule.scope_mode,
            &rule.node_ids,
            rule.enabled,
        )?;
        rule.scope_mode = Some(mode);
        if mode == ScopeMode::All {
            rule.node_ids.clear();
        }

        let count: i64 = tx.query_row(
            "SELECT count(*) FROM alert_rules WHERE id != ?1",
            [&rule.id],
            |r| r.get(0),
        )?;
        if count >= i64::try_from(MAX_CONFIG_ROWS).unwrap_or(i64::MAX) {
            return Err(StorageError::InvalidInput("configuration limit reached"));
        }

        let now = to_i64(unix_time_ms()?)?;
        tx.execute(
            "DELETE FROM alert_rule_nodes WHERE rule_id = ?1",
            [&rule.id],
        )?;
        tx.execute(
            "DELETE FROM alert_rule_channels WHERE rule_id = ?1",
            [&rule.id],
        )?;
        tx.execute(
            "INSERT INTO alert_rules (
                id, name, metric, threshold, duration_seconds, cooldown_seconds,
                enabled, scope_mode, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                metric = excluded.metric,
                threshold = excluded.threshold,
                duration_seconds = excluded.duration_seconds,
                cooldown_seconds = excluded.cooldown_seconds,
                enabled = excluded.enabled,
                scope_mode = excluded.scope_mode,
                updated_at_ms = excluded.updated_at_ms",
            params![
                rule.id,
                rule.name,
                rule.metric,
                rule.threshold,
                integer(rule.duration_seconds),
                integer(rule.cooldown_seconds),
                i64::from(rule.enabled),
                mode.as_str(),
                now
            ],
        )?;
        if mode == ScopeMode::Selected {
            let mut ins_n =
                tx.prepare_cached("INSERT INTO alert_rule_nodes(rule_id, node_id) VALUES(?1, ?2)")?;
            for node_id in &rule.node_ids {
                ins_n.execute(params![rule.id, node_id])?;
            }
        }
        {
            let mut ins_c = tx.prepare_cached(
                "INSERT INTO alert_rule_channels(rule_id, channel_id) VALUES(?1, ?2)",
            )?;
            for cid in &rule.channel_ids {
                ins_c.execute(params![rule.id, cid])?;
            }
        }
        configuration_audit(
            &tx,
            "configuration.save",
            "config",
            &format!("alert_rules:{}", rule.id),
        )?;
        tx.commit()?;
        Ok(())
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
        if kind == "probes" {
            let lock = self.acquire_exclusive_lock()?;
            {
                let mut main_w = self.main_writer(&lock)?;
                let tx = main_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let changed = tx.execute("DELETE FROM probe_tasks WHERE id = ?1", [id])?;
                if changed == 0 {
                    return Err(StorageError::NotFound);
                }
                configuration_audit(
                    &tx,
                    "configuration.delete",
                    "config",
                    &format!("probe_tasks:{id}"),
                )?;
                tx.commit()?;
            }
            {
                let mut metrics_w = self.metrics_writer(&lock)?;
                metrics::delete_probe_metrics(&mut metrics_w, id)?;
            }
            return Ok(());
        }

        let lock = self.acquire_shared_lock()?;
        let mut main_w = self.main_writer(&lock)?;
        let tx = main_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        // Foreign keys automatically cascade `alert_rule_channels`, `alert_rule_nodes`,
        // `alert_incidents`, and `alert_deliveries`.
        configuration_audit(
            &tx,
            "configuration.delete",
            "config",
            &format!("{table}:{id}"),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn agent_runtime_config(
        &self,
        token: &str,
    ) -> Result<AgentRuntimeConfig, StorageError> {
        let main_r = self.main_reader()?;
        let settings = read_settings(&main_r)?;
        let id = authenticated_node(&main_r, token)?;
        let probes = list_probe_tasks(&main_r)?
            .into_iter()
            .filter(|t| t.enabled && t.applies_to(&id))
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

    pub(crate) fn probe_history(
        &self,
        node: &str,
        hours: u32,
        retention_days: u32,
        now: u64,
    ) -> Result<Value, StorageError> {
        let tasks: Vec<ProbeDefinition> = {
            let main_r = self.main_reader()?;
            if !visible(&main_r, node)? {
                return Err(StorageError::NotFound);
            }
            list_probe_tasks(&main_r)?
                .into_iter()
                .filter(|t| t.enabled && t.applies_to(node))
                .collect()
        };
        let max_hours = retention_days.saturating_mul(24).max(1);
        let metrics_r = self.metrics_reader()?;
        crate::storage::rollups::probe_history(
            &metrics_r,
            node,
            &tasks,
            now.saturating_sub(u64::from(hours.clamp(1, max_hours)) * 3_600_000),
            now,
        )
    }
}

pub(crate) fn authenticated_node(
    main_db: &Connection,
    token: &str,
) -> Result<String, StorageError> {
    authenticated_node_hash(main_db, &hash_token(token))
}

pub(crate) fn authenticated_node_hash(
    main_db: &Connection,
    token_hash: &str,
) -> Result<String, StorageError> {
    main_db
        .prepare_cached("SELECT id FROM nodes WHERE token_hash = ?1 AND disabled_at_ms IS NULL")?
        .query_row([token_hash], |row| row.get(0))
        .optional()?
        .ok_or(StorageError::Unauthorized)
}

pub(crate) fn visible(main_db: &Connection, node: &str) -> Result<bool, StorageError> {
    let active: bool = main_db.query_row(
        "SELECT EXISTS(SELECT 1 FROM nodes WHERE id = ?1 AND disabled_at_ms IS NULL)",
        [node],
        |row| row.get(0),
    )?;
    if !active {
        return Ok(false);
    }
    let hidden: i64 = main_db.query_row(
        "SELECT coalesce((SELECT hidden FROM node_options WHERE node_id = ?1), 0)",
        [node],
        |row| row.get(0),
    )?;
    Ok(hidden == 0)
}

pub(crate) fn read_settings(main_db: &Connection) -> Result<Settings, StorageError> {
    main_db
        .prepare_cached(
            "SELECT site_name, private_site, agent_interval_seconds,
                    ip_info_enabled, daily_exchange_rates, earth_view_mode
             FROM monitoring_settings WHERE id = 1",
        )?
        .query_row([], |row| {
            let mode: String = row.get(5)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? != 0,
                unsigned(row.get::<_, i64>(2)?),
                row.get::<_, i64>(3)? != 0,
                row.get::<_, i64>(4)? != 0,
                mode,
            ))
        })
        .map_err(StorageError::from)
        .and_then(
            |(
                site_name,
                private_site,
                agent_interval_seconds,
                ip_info_enabled,
                daily_exchange_rates,
                mode,
            )| {
                Ok(Settings {
                    site_name,
                    private_site,
                    agent_interval_seconds,
                    ip_info_enabled,
                    daily_exchange_rates,
                    earth_view_mode: EarthViewMode::parse(&mode)?,
                })
            },
        )
}

pub(crate) fn effective_offline_ms(
    main_db: &Connection,
    configured: u64,
) -> Result<u64, StorageError> {
    let settings = read_settings(main_db)?;
    Ok(settings.offline_ms(configured))
}

/// After `DELETE FROM nodes` cascades `probe_task_nodes` and `alert_rule_nodes`, disable any
/// `scope_mode = 'selected'` tasks/rules whose last explicit target was just deleted.
/// Never widens `scope_mode` to `'all'`.
pub(crate) fn disable_empty_selected_scopes(
    tx: &Transaction<'_>,
    now_ms: u64,
) -> Result<(), StorageError> {
    let now = to_i64(now_ms)?;
    tx.execute(
        "UPDATE probe_tasks
         SET enabled = 0, updated_at_ms = ?1
         WHERE scope_mode = 'selected'
           AND enabled = 1
           AND NOT EXISTS (SELECT 1 FROM probe_task_nodes n WHERE n.task_id = probe_tasks.id)",
        [now],
    )?;
    tx.execute(
        "UPDATE alert_rules
         SET enabled = 0, updated_at_ms = ?1
         WHERE scope_mode = 'selected'
           AND enabled = 1
           AND NOT EXISTS (SELECT 1 FROM alert_rule_nodes n WHERE n.rule_id = alert_rules.id)",
        [now],
    )?;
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
    let month_index = i32::from(u8::from(expiry.month())) - 1 + months;
    let year = expiry.year() + month_index / 12;
    let month = Month::try_from(u8::try_from(month_index % 12 + 1).ok()?).ok()?;
    let date = clamped_date(year, month, anchor.day())?;
    u64::try_from(expiry.replace_date(date).unix_timestamp_nanos() / 1_000_000).ok()
}

pub(crate) fn advance_expiry_estimates(
    main_tx: &Transaction<'_>,
    metrics_r: &Connection,
    now_ms: u64,
    offline_after_ms: u64,
) -> Result<(), StorageError> {
    let candidates: Vec<(String, i64, i64, u32, i16)> = {
        let mut stmt = main_tx.prepare_cached(
            "SELECT o.node_id,
                    o.expired_at_ms,
                    coalesce(o.estimated_expiry_ms, o.expired_at_ms),
                    o.billing_cycle_days,
                    coalesce(o.billing_utc_offset_minutes, 0)
             FROM node_options o JOIN nodes n ON n.id = o.node_id
             WHERE n.disabled_at_ms IS NULL
               AND o.auto_extend_expiry = 1
               AND o.expired_at_ms IS NOT NULL
               AND o.billing_cycle_days BETWEEN 1 AND 36500
             LIMIT 1000",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, u32>(3)?,
                row.get::<_, i16>(4)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if candidates.is_empty() {
        return Ok(());
    }
    let min_seen = integer(now_ms.saturating_sub(offline_after_ms));
    let max_seen = integer(now_ms);
    let mut seen_stmt = metrics_r
        .prepare_cached("SELECT last_seen_at_ms FROM node_live_state WHERE node_id = ?1")?;

    for (id, baseline, expiry, days, offset_minutes) in candidates {
        let Some(last_seen) = seen_stmt
            .query_row([&id], |r| r.get::<_, i64>(0))
            .optional()?
        else {
            continue;
        };
        if last_seen < min_seen || last_seen > max_seen || last_seen <= expiry {
            continue;
        }
        let expiry_u64 = unsigned(expiry);
        let Some(next) = next_expiry(unsigned(baseline), expiry_u64, days, offset_minutes)
            .filter(|next| *next > now_ms && *next <= MAX_EXPIRY_MS)
        else {
            continue;
        };
        main_tx.execute(
            "UPDATE node_options
             SET estimated_expiry_ms = ?2, updated_at_ms = ?3
             WHERE node_id = ?1 AND auto_extend_expiry = 1",
            params![id, integer(next), integer(now_ms)],
        )?;
        configuration_audit(
            main_tx,
            "node.expiry.estimated",
            "node",
            &format!(
                "{id}: {} -> {}",
                crate::storage::format_timestamp(expiry_u64),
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

pub(crate) fn carry_existing_traffic(options: Option<&NodeOptions>, now: u64) -> bool {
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

#[derive(Clone, Copy, Debug)]
pub(crate) struct TrafficPeriodRow {
    pub cycle_start_ms: i64,
    pub counter_epoch: i64,
    pub last_raw_up: i64,
    pub last_raw_down: i64,
    pub accumulated_up: i64,
    pub accumulated_down: i64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TrafficAdjustmentRow {
    pub cycle_start_ms: i64,
    pub anchor_accumulated_up: i64,
    pub anchor_accumulated_down: i64,
    pub target_used_up: i64,
    pub target_used_down: i64,
}

pub(crate) fn read_traffic_period(
    metrics_db: &Connection,
    node_id: &str,
) -> Result<Option<TrafficPeriodRow>, StorageError> {
    metrics_db
        .prepare_cached(
            "SELECT cycle_start_ms, counter_epoch, last_raw_up, last_raw_down,
                    accumulated_up, accumulated_down
             FROM traffic_periods WHERE node_id = ?1",
        )?
        .query_row([node_id], |r| {
            Ok(TrafficPeriodRow {
                cycle_start_ms: r.get(0)?,
                counter_epoch: r.get(1)?,
                last_raw_up: r.get(2)?,
                last_raw_down: r.get(3)?,
                accumulated_up: r.get(4)?,
                accumulated_down: r.get(5)?,
            })
        })
        .optional()
        .map_err(Into::into)
}

pub(crate) fn read_traffic_adjustment(
    main_db: &Connection,
    node_id: &str,
) -> Result<Option<TrafficAdjustmentRow>, StorageError> {
    main_db
        .prepare_cached(
            "SELECT cycle_start_ms, anchor_accumulated_up, anchor_accumulated_down,
                    target_used_up, target_used_down
             FROM node_traffic_adjustments WHERE node_id = ?1",
        )?
        .query_row([node_id], |r| {
            Ok(TrafficAdjustmentRow {
                cycle_start_ms: r.get(0)?,
                anchor_accumulated_up: r.get(1)?,
                anchor_accumulated_down: r.get(2)?,
                target_used_up: r.get(3)?,
                target_used_down: r.get(4)?,
            })
        })
        .optional()
        .map_err(Into::into)
}

/// Three-branch raw monotonic traffic ledger update inside `senlun.metrics.db`:
/// - Branch A (no prior ledger): `accumulated = 0`, `last_raw = cur_raw`, `counter_epoch = 0`.
/// - Branch B (same cycle or `carry = true` transition): per-direction `delta = max(0, cur - prev)`;
///   if either direction drops, `delta = 0` and `counter_epoch += 1`; `cycle_start_ms` stays unchanged.
/// - Branch C (existing ledger entering new cycle): per-direction `delta = max(0, cur - prev)`,
///   `accumulated = delta` (retaining first cycle-crossing increment!), `cycle_start_ms = new_cycle`,
///   `counter_epoch = 0`.
pub(crate) fn update_traffic(
    metrics_tx: &Connection,
    node: &str,
    snapshot: &SystemSnapshot,
    now: u64,
    options: Option<&NodeOptions>,
) -> Result<(), StorageError> {
    let day = reset_day(options);
    let new_cycle = integer(period_start(now, day));
    let carry = carry_existing_traffic(options, now);
    let old = read_traffic_period(metrics_tx, node)?;
    let up = integer(snapshot.network_total_transmitted_bytes);
    let down = integer(snapshot.network_total_received_bytes);

    let (cycle_start_ms, counter_epoch, accumulated_up, accumulated_down) = match old {
        None => (new_cycle, 0_i64, 0_i64, 0_i64),
        Some(prev) => {
            let dropped = up < prev.last_raw_up || down < prev.last_raw_down;
            let delta_up = (up - prev.last_raw_up).max(0);
            let delta_down = (down - prev.last_raw_down).max(0);
            if new_cycle <= prev.cycle_start_ms || carry {
                // Branch B: stay in existing cycle (preserving `prev.cycle_start_ms` during
                // `carry=true` or NTP rollback across reset day so active usage & adjustments
                // are never wiped backwards).
                let next_epoch = if dropped {
                    prev.counter_epoch.saturating_add(1)
                } else {
                    prev.counter_epoch
                };
                (
                    prev.cycle_start_ms,
                    next_epoch,
                    prev.accumulated_up.saturating_add(delta_up),
                    prev.accumulated_down.saturating_add(delta_down),
                )
            } else {
                // Branch C: cross into new cycle, keeping the first cycle-crossing delta.
                (new_cycle, 0_i64, delta_up, delta_down)
            }
        }
    };

    metrics_tx
        .prepare_cached(
            "INSERT INTO traffic_periods(
                node_id, cycle_start_ms, counter_epoch, last_raw_up, last_raw_down,
                accumulated_up, accumulated_down, updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(node_id) DO UPDATE SET
                cycle_start_ms = excluded.cycle_start_ms,
                counter_epoch = excluded.counter_epoch,
                last_raw_up = excluded.last_raw_up,
                last_raw_down = excluded.last_raw_down,
                accumulated_up = excluded.accumulated_up,
                accumulated_down = excluded.accumulated_down,
                updated_at_ms = excluded.updated_at_ms",
        )?
        .execute(params![
            node,
            cycle_start_ms,
            counter_epoch,
            up,
            down,
            accumulated_up,
            accumulated_down,
            integer(now)
        ])?;
    Ok(())
}

/// Evaluates effective `(up, down)` usage by first checking cycle ownership and then
/// overlaying any matching `main.node_traffic_adjustments` row.
pub(crate) fn usage_for_cycle(
    period: TrafficPeriodRow,
    adjustment: Option<TrafficAdjustmentRow>,
    options: Option<&NodeOptions>,
    now: u64,
) -> Option<(u64, u64)> {
    let expected = integer(period_start(now, reset_day(options)));
    let in_active_cycle = period.cycle_start_ms == expected || carry_existing_traffic(options, now);
    if !in_active_cycle {
        if options.is_some_and(|o| o.traffic_reset_transition.is_some()) {
            return None;
        }
        return Some((0, 0));
    }
    let (up, down) = match adjustment.filter(|a| a.cycle_start_ms == period.cycle_start_ms) {
        Some(adj) => {
            let eff_up = unsigned(adj.target_used_up)
                .saturating_add(unsigned(
                    period
                        .accumulated_up
                        .saturating_sub(adj.anchor_accumulated_up),
                ))
                .min(i64::MAX as u64);
            let eff_down = unsigned(adj.target_used_down)
                .saturating_add(unsigned(
                    period
                        .accumulated_down
                        .saturating_sub(adj.anchor_accumulated_down),
                ))
                .min(i64::MAX as u64);
            (eff_up, eff_down)
        }
        None => (
            unsigned(period.accumulated_up),
            unsigned(period.accumulated_down),
        ),
    };
    Some((up, down))
}

#[cfg(test)]
pub(crate) fn selected_traffic(
    main_db: &Connection,
    metrics_db: &Connection,
    node: &str,
    options: Option<&NodeOptions>,
    now: u64,
) -> Result<SelectedTraffic, StorageError> {
    let period = read_traffic_period(metrics_db, node)?;
    let adjustment = read_traffic_adjustment(main_db, node)?;
    let local = period.and_then(|p| usage_for_cycle(p, adjustment, options, now));
    Ok(select_traffic(options, local))
}

#[allow(clippy::cast_precision_loss)]
fn select_traffic(options: Option<&NodeOptions>, local: Option<(u64, u64)>) -> SelectedTraffic {
    let limit = options.map_or(0, |options| options.traffic_limit_bytes);
    let mut result = SelectedTraffic {
        source: "local",
        status: "no_data",
        used_bytes: None,
        limit_bytes: Some(limit),
        up_bytes: None,
        down_bytes: None,
        percentage: None,
    };
    let Some((up, down)) = local else {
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
    if result.status == "ready" {
        result.percentage = Some(used as f64 / limit as f64 * 100.0);
    }
    result
}

fn selected_tasks<'a>(node: &str, tasks: &'a [ProbeDefinition]) -> Vec<&'a ProbeDefinition> {
    tasks
        .iter()
        .filter(|t| t.enabled && t.applies_to(node))
        .take(DASHBOARD_PROBE_ROW_COUNT)
        .collect()
}

pub(crate) fn dashboard_probes<'a>(
    metrics_db: &Connection,
    nodes: impl Iterator<Item = &'a str>,
    tasks: &[ProbeDefinition],
    now: u64,
) -> Result<HashMap<&'a str, Vec<Value>>, StorageError> {
    let (start, width) = dashboard_probe_window(now);
    let mut pairs = Vec::new();
    let mut selections = Vec::new();
    for node in nodes {
        let mut indices = HashMap::new();
        let mut selected = Vec::new();
        for task in selected_tasks(node, tasks) {
            let index = *indices.entry(task.id.as_str()).or_insert_with(|| {
                let index = pairs.len();
                pairs.push((node, task.id.as_str()));
                index
            });
            selected.push((task, index));
        }
        selections.push((node, selected));
    }
    let windows =
        crate::storage::rollups::dashboard_probe_windows(metrics_db, &pairs, start, now, width)?;
    Ok(selections
        .into_iter()
        .map(|(node, selected)| {
            let values = selected
                .into_iter()
                .map(|(task, index)| probe_preview(task, &windows[index]))
                .collect();
            (node, values)
        })
        .collect())
}

fn probe_preview(task: &ProbeDefinition, window: &crate::storage::rollups::ProbeWindow) -> Value {
    let crate::storage::rollups::ProbeWindow { total, buckets } = window;
    let points: Vec<_> = buckets
        .iter()
        .map(|bucket| {
            json!([
                bucket.average(),
                bucket.loss().unwrap_or(0.0),
                bucket.samples
            ])
        })
        .collect();
    json!({
        "id": task.id,
        "name": task.name,
        "kind": task.kind,
        "samples": total.samples,
        "avg_latency_ms": total.average(),
        "loss_percent": total.loss(),
        "points": points,
    })
}

struct LiveAdminSummary {
    host_name: String,
    region: String,
    node_group: String,
    last_seen_at_ms: u64,
}

fn load_live_admin_summaries<'a>(
    metrics_db: &Connection,
    node_ids: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, LiveAdminSummary>, StorageError> {
    let ids: Vec<&str> = node_ids.collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut stmt = metrics_db.prepare_cached(
        "SELECT node_id, host_name, region, node_group, last_seen_at_ms
         FROM node_live_state
         WHERE node_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = stmt.query_map([json!(ids).to_string()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            LiveAdminSummary {
                host_name: row.get(1)?,
                region: row.get(2)?,
                node_group: row.get(3)?,
                last_seen_at_ms: unsigned(row.get(4)?),
            },
        ))
    })?;
    rows.collect::<rusqlite::Result<HashMap<_, _>>>()
        .map_err(Into::into)
}

pub(crate) struct NodeMetadata {
    local: Option<(u64, u64)>,
    pub(crate) selected: SelectedTraffic,
}

pub(crate) struct TrafficBatch {
    periods: HashMap<String, TrafficPeriodRow>,
    adjustments: HashMap<String, TrafficAdjustmentRow>,
}

impl TrafficBatch {
    pub(crate) fn load<'a>(
        main_db: &Connection,
        metrics_db: &Connection,
        node_ids: impl Iterator<Item = &'a str>,
    ) -> Result<Self, StorageError> {
        let local_ids: Vec<&str> = node_ids.collect();
        if local_ids.is_empty() {
            return Ok(Self {
                periods: HashMap::new(),
                adjustments: HashMap::new(),
            });
        }
        let ids_json = json!(local_ids).to_string();
        let periods = {
            let mut stmt = metrics_db.prepare_cached(
                "SELECT node_id, cycle_start_ms, counter_epoch, last_raw_up, last_raw_down,
                        accumulated_up, accumulated_down
                 FROM traffic_periods
                 WHERE node_id IN (SELECT value FROM json_each(?1))",
            )?;
            let rows = stmt.query_map([&ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    TrafficPeriodRow {
                        cycle_start_ms: row.get(1)?,
                        counter_epoch: row.get(2)?,
                        last_raw_up: row.get(3)?,
                        last_raw_down: row.get(4)?,
                        accumulated_up: row.get(5)?,
                        accumulated_down: row.get(6)?,
                    },
                ))
            })?;
            rows.collect::<rusqlite::Result<HashMap<_, _>>>()?
        };
        let adjustments = {
            let mut stmt = main_db.prepare_cached(
                "SELECT node_id, cycle_start_ms, anchor_accumulated_up, anchor_accumulated_down,
                        target_used_up, target_used_down
                 FROM node_traffic_adjustments
                 WHERE node_id IN (SELECT value FROM json_each(?1))",
            )?;
            let rows = stmt.query_map([&ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    TrafficAdjustmentRow {
                        cycle_start_ms: row.get(1)?,
                        anchor_accumulated_up: row.get(2)?,
                        anchor_accumulated_down: row.get(3)?,
                        target_used_up: row.get(4)?,
                        target_used_down: row.get(5)?,
                    },
                ))
            })?;
            rows.collect::<rusqlite::Result<HashMap<_, _>>>()?
        };
        Ok(Self {
            periods,
            adjustments,
        })
    }

    pub(crate) fn take(
        &mut self,
        id: &str,
        options: Option<&NodeOptions>,
        now: u64,
    ) -> NodeMetadata {
        let period = self.periods.remove(id);
        let adj = self.adjustments.remove(id);
        let local = period.and_then(|p| usage_for_cycle(p, adj, options, now));
        NodeMetadata::new(local, options)
    }
}

impl NodeMetadata {
    fn new(local: Option<(u64, u64)>, options: Option<&NodeOptions>) -> Self {
        let selected = select_traffic(options, local);
        Self { local, selected }
    }

    pub(crate) fn decorate_client(
        &self,
        value: &mut Value,
        options: Option<&NodeOptions>,
        extensions: Option<&Value>,
        include_selected: bool,
    ) {
        if include_selected {
            value["selected_traffic"] = json!(self.selected);
        }
        if let Some(o) = options {
            crate::ip_unlock::decorate(o, value);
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

    pub(crate) fn decorate_status(&self, value: &mut Value, extensions: &Value) {
        let (up, down) = self.local.unwrap_or_default();
        value["net_total_up"] = json!(up);
        value["net_total_down"] = json!(down);
        value["selected_traffic"] = json!(self.selected);
        apply_extensions(extensions, value);
    }
}

pub(crate) fn apply_extensions(data: &Value, value: &mut Value) {
    value["connections"] = data["tcp_connection_count"].clone();
    value["connections_udp"] = data["udp_connection_count"].clone();
    value["gpu"] = Value::Null;
    value["temp"] = Value::Null;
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

fn incidents(main_db: &Connection) -> Result<Vec<Value>, StorageError> {
    let mut statement = main_db.prepare_cached(
        "SELECT id, node_id, rule_id, message, status, opened_at_ms, updated_at_ms
         FROM alert_incidents
         ORDER BY updated_at_ms DESC, id DESC
         LIMIT :limit",
    )?;
    let rows = statement.query_map(
        named_params! { ":limit": i64::try_from(MAX_INCIDENTS).expect("incident limit fits SQLite") },
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "node_id": r.get::<_, String>(1)?,
                "rule_id": r.get::<_, String>(2)?,
                "message": r.get::<_, String>(3)?,
                "status": r.get::<_, String>(4)?,
                "opened_at_unix_ms": r.get::<_, i64>(5)?,
                "updated_at_unix_ms": r.get::<_, i64>(6)?
            }))
        },
    )?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}
