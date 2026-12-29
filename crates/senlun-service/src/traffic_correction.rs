//! Browser correction of local billing usage.
//! Writes atomically to `main.node_traffic_adjustments` + `main.audit_events` under `LOCK_EX`
//! without mutating `senlun.metrics.db` or Agent raw counters.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    control::{
        carry_existing_traffic, integer, options_or_none, period_start, read_traffic_adjustment,
        read_traffic_period, reset_day, unsigned, usage_for_cycle, verify_nodes,
    },
    storage::{Storage, StorageError, audit, to_i64, with_read_snapshot},
};

const BASELINE_MAX_AGE_MS: u64 = 120_000;
const MAX_CURSOR_LEN: usize = 160;

// Byte counts and the opaque audit cursor cross JavaScript as strings, never f64.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TrafficBaseline {
    pub sample_id: String,
    pub cycle_start_ms: u64,
    pub used_up_bytes: String,
    pub used_down_bytes: String,
    pub audit_cursor: String,
    pub traffic_limit_type: String,
    pub traffic_reset_day: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserTrafficCorrection {
    pub baseline: TrafficBaseline,
    pub used_up_bytes: String,
    pub used_down_bytes: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy)]
struct ParsedCursor {
    config_revision: i64,
    cycle_start_ms: i64,
    counter_epoch: i64,
    anchor_acc_up: i64,
    anchor_acc_down: i64,
}

impl ParsedCursor {
    fn encode(self) -> String {
        format!(
            "c1:{}:{}:{}:{}:{}",
            self.config_revision,
            self.cycle_start_ms,
            self.counter_epoch,
            self.anchor_acc_up,
            self.anchor_acc_down
        )
    }

    fn decode(raw: &str) -> Result<Self, StorageError> {
        if raw.is_empty() || raw.len() > MAX_CURSOR_LEN {
            return Err(StorageError::InvalidInput("预览基准无效"));
        }
        let mut parts = raw.split(':');
        if parts.next() != Some("c1") {
            return Err(StorageError::InvalidInput("预览基准无效"));
        }
        let parse_nonneg = |p: Option<&str>| -> Result<i64, StorageError> {
            let s = p.ok_or(StorageError::InvalidInput("预览基准无效"))?;
            let val = s
                .parse::<i64>()
                .map_err(|_| StorageError::InvalidInput("预览基准无效"))?;
            if val < 0 {
                return Err(StorageError::InvalidInput("预览基准无效"));
            }
            Ok(val)
        };
        let config_revision = parse_nonneg(parts.next())?;
        let cycle_start_ms = parse_nonneg(parts.next())?;
        let counter_epoch = parse_nonneg(parts.next())?;
        let anchor_acc_up = parse_nonneg(parts.next())?;
        let anchor_acc_down = parse_nonneg(parts.next())?;
        if parts.next().is_some() {
            return Err(StorageError::InvalidInput("预览基准无效"));
        }
        Ok(Self {
            config_revision,
            cycle_start_ms,
            counter_epoch,
            anchor_acc_up,
            anchor_acc_down,
        })
    }
}

fn bytes(raw: &str) -> Result<u64, StorageError> {
    if raw.is_empty() || raw.len() > 19 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(StorageError::InvalidInput("流量必须是非负的整数字节数"));
    }
    raw.parse::<u64>()
        .ok()
        .filter(|value| *value <= 9_223_372_036_854_775_807)
        .ok_or(StorageError::InvalidInput("流量数值超出可保存范围"))
}

fn counter(value: i64) -> Result<u64, StorageError> {
    u64::try_from(value).map_err(|_| StorageError::InvalidInput("本地流量基准无效"))
}

fn fresh_sample(sampled: u64, now: u64, offline_after_seconds: u64) -> Result<(), StorageError> {
    if sampled > now
        || now - sampled > BASELINE_MAX_AGE_MS.min(offline_after_seconds.saturating_mul(1000))
    {
        return Err(StorageError::Conflict(
            "节点离线或采样已过期，请等待新上报后重新预览",
        ));
    }
    Ok(())
}

fn build_context(
    main_db: &Connection,
    metrics_db: &Connection,
    id: &str,
    now: u64,
    offline: u64,
) -> Result<Value, StorageError> {
    verify_nodes(main_db, &[id.to_owned()])?;
    let (enrolled_name, config_revision): (String, i64) = main_db.query_row(
        "SELECT enrolled_name, config_revision FROM nodes WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let options = options_or_none(main_db, id)?;
    let reset_day = reset_day(options.as_ref());
    let direction = options
        .as_ref()
        .map_or("sum", |value| value.traffic_limit_type.as_str());

    let period = read_traffic_period(metrics_db, id)?
        .ok_or(StorageError::Conflict("节点尚无本地流量采样"))?;
    let (sample_id, sampled): (String, i64) = metrics_db
        .query_row(
            "SELECT sample_id, received_at_ms FROM hot_snapshots
             WHERE node_id = ?1 ORDER BY id DESC LIMIT 1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(StorageError::Conflict("节点尚无本地流量采样"))?;

    let sampled = counter(sampled)?;
    fresh_sample(sampled, now, offline)?;

    let expected_cycle = if carry_existing_traffic(options.as_ref(), now) {
        period.cycle_start_ms
    } else {
        integer(period_start(now, reset_day))
    };
    if period.cycle_start_ms != expected_cycle {
        return Err(StorageError::Conflict(
            "计费周期已切换，请等待新上报后重新预览",
        ));
    }

    let adjustment = read_traffic_adjustment(main_db, id)?;
    let (eff_up, eff_down) = usage_for_cycle(period, adjustment, options.as_ref(), now).ok_or(
        StorageError::Conflict("计费周期已切换，请等待新上报后重新预览"),
    )?;

    let cursor = ParsedCursor {
        config_revision,
        cycle_start_ms: period.cycle_start_ms,
        counter_epoch: period.counter_epoch,
        anchor_acc_up: period.accumulated_up,
        anchor_acc_down: period.accumulated_down,
    }
    .encode();

    let baseline = TrafficBaseline {
        sample_id,
        cycle_start_ms: counter(period.cycle_start_ms)?,
        used_up_bytes: eff_up.to_string(),
        used_down_bytes: eff_down.to_string(),
        audit_cursor: cursor,
        traffic_limit_type: direction.to_owned(),
        traffic_reset_day: reset_day,
    };
    let display_name = options
        .as_ref()
        .map(|v| v.name.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&enrolled_name);
    Ok(json!({
        "node_id": id,
        "name": display_name,
        "baseline": baseline,
        "sampled_at_ms": sampled,
        "traffic_limit_bytes": options.as_ref().map_or(0, |v| v.traffic_limit_bytes).to_string()
    }))
}

impl Storage {
    pub(crate) fn traffic_correction_context(
        &self,
        id: &str,
        now: u64,
        offline: u64,
    ) -> Result<Value, StorageError> {
        let lock = self.acquire_shared_lock()?;
        let main_r = self.main_reader()?;
        let metrics_r = self.metrics_reader()?;
        let result = with_read_snapshot(&main_r, |main_db| {
            with_read_snapshot(&metrics_r, |metrics_db| {
                build_context(main_db, metrics_db, id, now, offline)
            })
        })?;
        drop(metrics_r);
        drop(main_r);
        drop(lock);
        Ok(result)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn correct_browser_traffic(
        &self,
        id: &str,
        input: &BrowserTrafficCorrection,
        actor: &str,
        now: u64,
        offline: u64,
    ) -> Result<Value, StorageError> {
        let reason = input.reason.trim();
        if reason.is_empty() || reason.len() > 512 || reason.chars().any(char::is_control) {
            return Err(StorageError::InvalidInput(
                "请填写校正原因（最多 512 字节，不含控制字符）",
            ));
        }
        if input.baseline.sample_id.is_empty() || input.baseline.sample_id.len() > 64 {
            return Err(StorageError::InvalidInput("采样标识无效"));
        }
        let target_up = bytes(&input.used_up_bytes)?;
        let target_down = bytes(&input.used_down_bytes)?;
        let expected_up = bytes(&input.baseline.used_up_bytes)?;
        let expected_down = bytes(&input.baseline.used_down_bytes)?;
        let cursor = ParsedCursor::decode(&input.baseline.audit_cursor)?;

        // Hold `LOCK_EX` so `metrics` cannot advance `counter_epoch` or switch cycles
        // between anchor verification and `main` commit.
        let lock = self.acquire_exclusive_lock()?;
        let metrics_r = self.metrics_reader()?;

        // 1. Read frozen metrics anchor & latest period inside a single read snapshot.
        let (period, (sampled_ms, sample_raw_up, sample_raw_down), latest_seen) =
            with_read_snapshot(&metrics_r, |metrics_db| {
                let period = read_traffic_period(metrics_db, id)?
                    .ok_or(StorageError::Conflict("节点尚无本地流量采样"))?;
                let sample: (i64, i64, i64) = metrics_db
                    .query_row(
                        "SELECT received_at_ms, net_total_tx_bytes, net_total_rx_bytes
                         FROM hot_snapshots WHERE node_id = ?1 AND sample_id = ?2",
                        params![id, input.baseline.sample_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?
                    .ok_or(StorageError::Conflict("原始采样已不可用，请重新预览"))?;
                let latest_seen: i64 = metrics_db
                    .query_row(
                        "SELECT last_seen_at_ms FROM node_live_state WHERE node_id = ?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .ok_or(StorageError::Conflict("节点尚无本地流量采样"))?;
                Ok((period, sample, latest_seen))
            })?;

        let sampled_u64 = counter(sampled_ms)?;
        fresh_sample(sampled_u64, now, BASELINE_MAX_AGE_MS / 1000)?;
        fresh_sample(counter(latest_seen)?, now, offline)?;

        // 2. Verify counter continuity (`counter_epoch` catches `1000 -> 50 -> 1100` rebound!).
        if period.cycle_start_ms != cursor.cycle_start_ms
            || period.cycle_start_ms != integer(input.baseline.cycle_start_ms)
        {
            return Err(StorageError::Conflict(
                "计费周期或计数方式已变化，请重新预览",
            ));
        }
        if period.counter_epoch != cursor.counter_epoch
            || period.last_raw_up < sample_raw_up
            || period.last_raw_down < sample_raw_down
            || i128::from(period.accumulated_up) - i128::from(period.last_raw_up)
                != i128::from(cursor.anchor_acc_up) - i128::from(sample_raw_up)
            || i128::from(period.accumulated_down) - i128::from(period.last_raw_down)
                != i128::from(cursor.anchor_acc_down) - i128::from(sample_raw_down)
        {
            return Err(StorageError::Conflict(
                "计数器已回落或流量基准已变化，请重新预览",
            ));
        }

        // Check resulting effective usage does not overflow i64.
        let delta_up = period.accumulated_up.saturating_sub(cursor.anchor_acc_up);
        let delta_down = period
            .accumulated_down
            .saturating_sub(cursor.anchor_acc_down);
        let new_eff_up = integer(target_up)
            .checked_add(delta_up)
            .ok_or(StorageError::InvalidInput("流量数值超出可保存范围"))?;
        let new_eff_down = integer(target_down)
            .checked_add(delta_down)
            .ok_or(StorageError::InvalidInput("流量数值超出可保存范围"))?;

        // 3. Single-DB atomic commit in `main_writer`: verify config_revision + upsert adjustment + audit.
        let mut main_w = self.main_writer(&lock)?;
        let tx = main_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_nodes(&tx, &[id.to_owned()])?;
        let current_revision: i64 = tx.query_row(
            "SELECT config_revision FROM nodes WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?;
        if current_revision != cursor.config_revision {
            return Err(StorageError::Conflict(
                "该节点已被修改或本次请求已执行，请刷新确认后重新预览",
            ));
        }
        let options = options_or_none(&tx, id)?;
        let cur_reset_day = reset_day(options.as_ref());
        let cur_limit_type = options
            .as_ref()
            .map_or("sum", |v| v.traffic_limit_type.as_str());
        let expected_cycle = if carry_existing_traffic(options.as_ref(), now) {
            period.cycle_start_ms
        } else {
            integer(period_start(now, cur_reset_day))
        };
        if period.cycle_start_ms != expected_cycle
            || cur_reset_day != input.baseline.traffic_reset_day
            || cur_limit_type != input.baseline.traffic_limit_type
        {
            return Err(StorageError::Conflict(
                "计费周期或计数方式已变化，请重新预览",
            ));
        }

        let prev_adj = read_traffic_adjustment(&tx, id)?;
        let (anchor_eff_up, anchor_eff_down) = match prev_adj
            .as_ref()
            .filter(|a| a.cycle_start_ms == period.cycle_start_ms)
        {
            Some(adj) => (
                unsigned(adj.target_used_up)
                    .saturating_add(unsigned(
                        cursor
                            .anchor_acc_up
                            .saturating_sub(adj.anchor_accumulated_up),
                    ))
                    .min(i64::MAX as u64),
                unsigned(adj.target_used_down)
                    .saturating_add(unsigned(
                        cursor
                            .anchor_acc_down
                            .saturating_sub(adj.anchor_accumulated_down),
                    ))
                    .min(i64::MAX as u64),
            ),
            None => (
                unsigned(cursor.anchor_acc_up),
                unsigned(cursor.anchor_acc_down),
            ),
        };
        if anchor_eff_up != expected_up || anchor_eff_down != expected_down {
            return Err(StorageError::Conflict("流量基准已变化，请重新预览"));
        }

        let (prev_up, prev_down) = usage_for_cycle(period, prev_adj, options.as_ref(), now)
            .unwrap_or((
                unsigned(period.accumulated_up),
                unsigned(period.accumulated_down),
            ));

        tx.execute(
            "INSERT INTO node_traffic_adjustments (
                node_id, cycle_start_ms, kind, anchor_sample_id, anchor_sampled_at_ms,
                anchor_accumulated_up, anchor_accumulated_down,
                target_used_up, target_used_down, actor, reason, updated_at_ms
             ) VALUES (?1, ?2, 'correction', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(node_id) DO UPDATE SET
                cycle_start_ms = excluded.cycle_start_ms,
                kind = 'correction',
                anchor_sample_id = excluded.anchor_sample_id,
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
                input.baseline.sample_id,
                sampled_ms,
                cursor.anchor_acc_up,
                cursor.anchor_acc_down,
                integer(target_up),
                integer(target_down),
                actor,
                reason,
                to_i64(now)?
            ],
        )?;
        tx.execute(
            "UPDATE nodes SET config_revision = config_revision + 1, updated_at_ms = ?2 WHERE id = ?1",
            params![id, to_i64(now)?],
        )?;
        let evidence = json!({
            "node_id": id,
            "cycle_start_ms": period.cycle_start_ms,
            "actor": actor,
            "reason": reason,
            "previous_up": prev_up,
            "previous_down": prev_down,
            "used_up": new_eff_up,
            "used_down": new_eff_down,
            "sampled_at_ms": sampled_u64
        });
        audit::insert_audit_structured(
            &tx,
            now,
            "node.traffic.correct",
            actor,
            "node",
            id,
            &evidence,
        )?;
        let result = build_context(&tx, &metrics_r, id, now, offline)?;
        tx.commit()?;
        Ok(result)
    }
}
