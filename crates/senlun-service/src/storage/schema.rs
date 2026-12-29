//! Authoritative SQLite DDL for the control (`senlun.db`) and metrics
//! (`senlun.metrics.db`) databases.

use rusqlite::{Connection, TransactionBehavior};
use uuid::Uuid;

pub(crate) const CONTROL_SCHEMA_VERSION: i64 = 1;
pub(crate) const METRICS_SCHEMA_VERSION: i64 = 1;

pub(crate) const CONTROL_SCHEMA_SQL: &str = r"
CREATE TABLE storage_identity (
    id            INTEGER PRIMARY KEY CHECK (id = 1),
    store_id      TEXT    NOT NULL CHECK (length(store_id) = 36),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT;

CREATE TABLE monitoring_settings (
    id                     INTEGER PRIMARY KEY CHECK (id = 1),
    site_name              TEXT    NOT NULL CHECK (length(site_name) BETWEEN 1 AND 128 AND length(CAST(site_name AS BLOB)) <= 512),
    private_site           INTEGER NOT NULL DEFAULT 1 CHECK (private_site IN (0, 1)),
    agent_interval_seconds INTEGER NOT NULL DEFAULT 3 CHECK (agent_interval_seconds BETWEEN 1 AND 300),
    ip_info_enabled        INTEGER NOT NULL DEFAULT 0 CHECK (ip_info_enabled IN (0, 1)),
    daily_exchange_rates   INTEGER NOT NULL DEFAULT 0 CHECK (daily_exchange_rates IN (0, 1)),
    earth_view_mode        TEXT    NOT NULL DEFAULT 'maps' CHECK (earth_view_mode IN ('maps', 'cards', 'hide')),
    updated_at_ms          INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;

CREATE TABLE auth_admin (
    id                         INTEGER PRIMARY KEY CHECK (id = 1),
    username                   TEXT    NOT NULL CHECK (length(username) BETWEEN 1 AND 64),
    password_hash              TEXT    NOT NULL CHECK (length(password_hash) >= 16),
    auth_version               INTEGER NOT NULL DEFAULT 1 CHECK (auth_version >= 1),
    totp_secret                BLOB,
    totp_last_step             INTEGER NOT NULL DEFAULT -1 CHECK (totp_last_step >= -1),
    pending_totp_secret        BLOB,
    pending_totp_expires_at_ms INTEGER CHECK (pending_totp_expires_at_ms IS NULL OR pending_totp_expires_at_ms >= 0),
    pending_totp_session_hash  TEXT    CHECK (pending_totp_session_hash IS NULL OR length(pending_totp_session_hash) = 64),
    created_at_ms              INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms              INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    CHECK (totp_secret IS NOT NULL OR totp_last_step = -1),
    CHECK (
        (pending_totp_secret IS NULL AND pending_totp_expires_at_ms IS NULL AND pending_totp_session_hash IS NULL)
        OR (pending_totp_secret IS NOT NULL AND pending_totp_expires_at_ms IS NOT NULL AND pending_totp_session_hash IS NOT NULL)
    )
) STRICT;

CREATE TABLE auth_sessions (
    token_hash    TEXT    PRIMARY KEY CHECK (length(token_hash) = 64),
    admin_id      INTEGER NOT NULL REFERENCES auth_admin(id) ON DELETE CASCADE,
    auth_version  INTEGER NOT NULL CHECK (auth_version >= 1),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    expires_at_ms INTEGER NOT NULL CHECK (expires_at_ms >= created_at_ms),
    mfa_complete  INTEGER NOT NULL CHECK (mfa_complete IN (0, 1))
) STRICT;

CREATE INDEX auth_sessions_expiry ON auth_sessions(expires_at_ms);

CREATE TABLE auth_oauth_flows (
    state_hash    TEXT    PRIMARY KEY CHECK (length(state_hash) = 64),
    binding_hash  TEXT    NOT NULL CHECK (length(binding_hash) = 64),
    verifier      TEXT    NOT NULL CHECK (length(verifier) BETWEEN 32 AND 256),
    auth_version  INTEGER NOT NULL CHECK (auth_version >= 1),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    expires_at_ms INTEGER NOT NULL CHECK (expires_at_ms >= created_at_ms)
) WITHOUT ROWID, STRICT;

CREATE INDEX auth_oauth_flows_expiry ON auth_oauth_flows(expires_at_ms);

CREATE TABLE nodes (
    id                     TEXT    PRIMARY KEY CHECK (length(id) = 36),
    token_hash             TEXT    NOT NULL UNIQUE CHECK (length(token_hash) = 64),
    enrolled_name          TEXT    NOT NULL CHECK (length(enrolled_name) BETWEEN 1 AND 128 AND length(CAST(enrolled_name AS BLOB)) <= 512),
    enrolled_agent_version TEXT    NOT NULL CHECK (length(enrolled_agent_version) <= 64),
    enrolled_region        TEXT    NOT NULL DEFAULT '' CHECK (length(enrolled_region) <= 64 AND length(CAST(enrolled_region AS BLOB)) <= 256),
    enrolled_group         TEXT    NOT NULL DEFAULT '' CHECK (length(enrolled_group) <= 128 AND length(CAST(enrolled_group AS BLOB)) <= 512),
    config_revision        INTEGER NOT NULL DEFAULT 0 CHECK (config_revision >= 0),
    token_rotated_at_ms    INTEGER CHECK (token_rotated_at_ms IS NULL OR token_rotated_at_ms >= 0),
    created_at_ms          INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms          INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    disabled_at_ms         INTEGER CHECK (disabled_at_ms IS NULL OR disabled_at_ms >= 0)
) STRICT;

CREATE INDEX nodes_active_created ON nodes(created_at_ms ASC, id ASC) WHERE disabled_at_ms IS NULL;

CREATE TABLE node_options (
    node_id                       TEXT    PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    display_name                  TEXT    NOT NULL DEFAULT '' CHECK (length(display_name) <= 128 AND length(CAST(display_name AS BLOB)) <= 512),
    manual_region                 TEXT    NOT NULL DEFAULT '' CHECK (length(manual_region) <= 64 AND length(CAST(manual_region AS BLOB)) <= 256),
    manual_group                  TEXT    NOT NULL DEFAULT '' CHECK (length(manual_group) <= 128 AND length(CAST(manual_group AS BLOB)) <= 512),
    weight                        INTEGER NOT NULL DEFAULT 0 CHECK (weight BETWEEN -2147483648 AND 2147483647),
    hidden                        INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
    tags                          TEXT    NOT NULL DEFAULT '' CHECK (length(CAST(tags AS BLOB)) <= 512),
    public_remark                 TEXT    NOT NULL DEFAULT '' CHECK (length(CAST(public_remark AS BLOB)) <= 2048),
    ipv4                          TEXT    NOT NULL DEFAULT '' CHECK (length(ipv4) <= 45),
    ipv6                          TEXT    NOT NULL DEFAULT '' CHECK (length(ipv6) <= 45),
    price                         REAL    NOT NULL DEFAULT 0.0 CHECK (price >= 0.0 AND price <= 1000000000.0),
    currency                      TEXT    NOT NULL DEFAULT 'USD' CHECK (
        currency = '' OR (length(currency) = 3 AND currency GLOB '[A-Z][A-Z][A-Z]')
    ),
    billing_cycle_days            INTEGER NOT NULL DEFAULT 0 CHECK (billing_cycle_days BETWEEN 0 AND 36500),
    expired_at_ms                 INTEGER CHECK (expired_at_ms IS NULL OR (expired_at_ms >= 0 AND expired_at_ms <= 32503680000000)),
    auto_renewal                  INTEGER NOT NULL DEFAULT 0 CHECK (auto_renewal IN (0, 1)),
    auto_extend_expiry            INTEGER CHECK (auto_extend_expiry IS NULL OR auto_extend_expiry IN (0, 1)),
    billing_utc_offset_minutes    INTEGER CHECK (billing_utc_offset_minutes IS NULL OR billing_utc_offset_minutes BETWEEN -840 AND 840),
    estimated_expiry_ms           INTEGER CHECK (estimated_expiry_ms IS NULL OR (estimated_expiry_ms >= 0 AND estimated_expiry_ms <= 32503680000000)),
    traffic_limit_bytes           INTEGER NOT NULL DEFAULT 0 CHECK (traffic_limit_bytes >= 0),
    traffic_limit_type            TEXT    NOT NULL DEFAULT 'sum' CHECK (traffic_limit_type IN ('sum', 'up', 'down', 'min', 'max')),
    traffic_reset_day             INTEGER NOT NULL DEFAULT 1 CHECK (traffic_reset_day BETWEEN 1 AND 31),
    traffic_reset_prev_day        INTEGER CHECK (traffic_reset_prev_day IS NULL OR traffic_reset_prev_day BETWEEN 1 AND 31),
    traffic_reset_effective_at_ms INTEGER CHECK (traffic_reset_effective_at_ms IS NULL OR traffic_reset_effective_at_ms >= 0),
    updated_at_ms                 INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    CHECK (
        (traffic_reset_prev_day IS NULL AND traffic_reset_effective_at_ms IS NULL)
        OR (traffic_reset_prev_day IS NOT NULL AND traffic_reset_effective_at_ms IS NOT NULL)
    )
) WITHOUT ROWID, STRICT;

CREATE INDEX node_options_visible_weight ON node_options(hidden, weight DESC, node_id);

CREATE TABLE node_traffic_adjustments (
    node_id                 TEXT    PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    cycle_start_ms          INTEGER NOT NULL CHECK (cycle_start_ms >= 0),
    kind                    TEXT    NOT NULL CHECK (kind IN ('correction', 'reset')),
    anchor_sample_id        TEXT    CHECK (anchor_sample_id IS NULL OR length(anchor_sample_id) BETWEEN 1 AND 64),
    anchor_sampled_at_ms    INTEGER CHECK (anchor_sampled_at_ms IS NULL OR anchor_sampled_at_ms >= 0),
    anchor_accumulated_up   INTEGER NOT NULL CHECK (anchor_accumulated_up >= 0),
    anchor_accumulated_down INTEGER NOT NULL CHECK (anchor_accumulated_down >= 0),
    target_used_up          INTEGER NOT NULL CHECK (target_used_up >= 0),
    target_used_down        INTEGER NOT NULL CHECK (target_used_down >= 0),
    actor                   TEXT    NOT NULL CHECK (length(actor) BETWEEN 1 AND 64),
    reason                  TEXT    NOT NULL DEFAULT '' CHECK (length(CAST(reason AS BLOB)) <= 512),
    updated_at_ms           INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) WITHOUT ROWID, STRICT;

CREATE TABLE node_ip_unlock_reports (
    node_id       TEXT    NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    family        INTEGER NOT NULL CHECK (family IN (4, 6)),
    address       TEXT    NOT NULL CHECK (length(address) BETWEEN 3 AND 45),
    checked_at_ms INTEGER NOT NULL CHECK (checked_at_ms > 0),
    report_json   TEXT    NOT NULL CHECK (json_valid(report_json) AND length(CAST(report_json AS BLOB)) <= 16384),
    PRIMARY KEY (node_id, family)
) WITHOUT ROWID, STRICT;

CREATE TABLE enrollment_tokens (
    id             TEXT    PRIMARY KEY CHECK (length(id) = 36),
    token_hash     TEXT    NOT NULL UNIQUE CHECK (length(token_hash) = 64),
    created_at_ms  INTEGER NOT NULL CHECK (created_at_ms >= 0),
    expires_at_ms  INTEGER NOT NULL CHECK (expires_at_ms >= created_at_ms),
    revoked_at_ms  INTEGER CHECK (revoked_at_ms IS NULL OR revoked_at_ms >= 0),
    consumed_at_ms INTEGER CHECK (consumed_at_ms IS NULL OR consumed_at_ms >= 0),
    node_id        TEXT    UNIQUE REFERENCES nodes(id) ON DELETE SET NULL,
    CHECK (NOT (consumed_at_ms IS NULL AND node_id IS NOT NULL)),
    CHECK (NOT (consumed_at_ms IS NOT NULL AND revoked_at_ms IS NOT NULL))
) STRICT;

CREATE INDEX enrollment_tokens_active ON enrollment_tokens(expires_at_ms)
    WHERE consumed_at_ms IS NULL AND revoked_at_ms IS NULL;

CREATE TABLE probe_tasks (
    id               TEXT    PRIMARY KEY CHECK (length(id) = 36),
    name             TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 128 AND length(CAST(name AS BLOB)) <= 512),
    weight           INTEGER NOT NULL DEFAULT 0 CHECK (weight BETWEEN -100000 AND 100000),
    kind             TEXT    NOT NULL CHECK (kind IN ('icmp', 'tcp', 'http')),
    target           TEXT    NOT NULL CHECK (length(CAST(target AS BLOB)) BETWEEN 1 AND 2048),
    interval_seconds INTEGER NOT NULL CHECK (interval_seconds BETWEEN 5 AND 3600),
    timeout_seconds  INTEGER NOT NULL CHECK (timeout_seconds BETWEEN 1 AND 30 AND timeout_seconds <= interval_seconds),
    enabled          INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    scope_mode       TEXT    NOT NULL DEFAULT 'all' CHECK (scope_mode IN ('all', 'selected')),
    created_at_ms    INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms    INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;

CREATE INDEX probe_tasks_order ON probe_tasks(enabled, weight ASC, created_at_ms ASC, id ASC);

CREATE TABLE probe_task_nodes (
    task_id TEXT NOT NULL REFERENCES probe_tasks(id) ON DELETE CASCADE,
    node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    PRIMARY KEY (task_id, node_id)
) WITHOUT ROWID, STRICT;

CREATE INDEX probe_task_nodes_node ON probe_task_nodes(node_id, task_id);

CREATE TRIGGER probe_task_nodes_require_selected_ins
BEFORE INSERT ON probe_task_nodes
BEGIN
    SELECT CASE
        WHEN (SELECT scope_mode FROM probe_tasks WHERE id = NEW.task_id) != 'selected'
        THEN RAISE(ABORT, 'probe_task_nodes requires scope_mode=selected')
    END;
END;

CREATE TRIGGER probe_task_nodes_require_selected_upd
BEFORE UPDATE OF task_id ON probe_task_nodes
BEGIN
    SELECT CASE
        WHEN (SELECT scope_mode FROM probe_tasks WHERE id = NEW.task_id) != 'selected'
        THEN RAISE(ABORT, 'probe_task_nodes requires scope_mode=selected')
    END;
END;

CREATE TRIGGER probe_tasks_forbid_all_with_nodes
BEFORE UPDATE OF scope_mode ON probe_tasks
WHEN NEW.scope_mode = 'all'
BEGIN
    SELECT CASE
        WHEN EXISTS (SELECT 1 FROM probe_task_nodes WHERE task_id = NEW.id)
        THEN RAISE(ABORT, 'cannot switch probe_tasks.scope_mode to all while probe_task_nodes exist')
    END;
END;

CREATE TABLE alert_channels (
    id            TEXT    PRIMARY KEY CHECK (length(id) = 36),
    name          TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 128 AND length(CAST(name AS BLOB)) <= 512),
    kind          TEXT    NOT NULL CHECK (kind IN ('webhook')),
    url           TEXT    NOT NULL CHECK (length(CAST(url AS BLOB)) BETWEEN 8 AND 2048),
    enabled       INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;

CREATE TABLE alert_rules (
    id               TEXT    PRIMARY KEY CHECK (length(id) = 36),
    name             TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 128 AND length(CAST(name AS BLOB)) <= 512),
    metric           TEXT    NOT NULL CHECK (metric IN ('offline', 'cpu', 'memory', 'disk', 'traffic', 'expiry')),
    threshold        REAL    NOT NULL CHECK (
        threshold >= 0.0 AND threshold <= 3650.0
        AND (metric NOT IN ('cpu', 'memory', 'disk', 'traffic') OR threshold <= 100.0)
    ),
    duration_seconds INTEGER NOT NULL CHECK (duration_seconds BETWEEN 0 AND 86400),
    cooldown_seconds INTEGER NOT NULL CHECK (cooldown_seconds BETWEEN 60 AND 604800),
    enabled          INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    scope_mode       TEXT    NOT NULL DEFAULT 'all' CHECK (scope_mode IN ('all', 'selected')),
    created_at_ms    INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms    INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;

CREATE INDEX alert_rules_enabled ON alert_rules(enabled, id);

CREATE TABLE alert_rule_nodes (
    rule_id TEXT NOT NULL REFERENCES alert_rules(id) ON DELETE CASCADE,
    node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    PRIMARY KEY (rule_id, node_id)
) WITHOUT ROWID, STRICT;

CREATE INDEX alert_rule_nodes_node ON alert_rule_nodes(node_id, rule_id);

CREATE TRIGGER alert_rule_nodes_require_selected_ins
BEFORE INSERT ON alert_rule_nodes
BEGIN
    SELECT CASE
        WHEN (SELECT scope_mode FROM alert_rules WHERE id = NEW.rule_id) != 'selected'
        THEN RAISE(ABORT, 'alert_rule_nodes requires scope_mode=selected')
    END;
END;

CREATE TRIGGER alert_rule_nodes_require_selected_upd
BEFORE UPDATE OF rule_id ON alert_rule_nodes
BEGIN
    SELECT CASE
        WHEN (SELECT scope_mode FROM alert_rules WHERE id = NEW.rule_id) != 'selected'
        THEN RAISE(ABORT, 'alert_rule_nodes requires scope_mode=selected')
    END;
END;

CREATE TRIGGER alert_rules_forbid_all_with_nodes
BEFORE UPDATE OF scope_mode ON alert_rules
WHEN NEW.scope_mode = 'all'
BEGIN
    SELECT CASE
        WHEN EXISTS (SELECT 1 FROM alert_rule_nodes WHERE rule_id = NEW.id)
        THEN RAISE(ABORT, 'cannot switch alert_rules.scope_mode to all while alert_rule_nodes exist')
    END;
END;

CREATE TABLE alert_rule_channels (
    rule_id    TEXT NOT NULL REFERENCES alert_rules(id) ON DELETE CASCADE,
    channel_id TEXT NOT NULL REFERENCES alert_channels(id) ON DELETE CASCADE,
    PRIMARY KEY (rule_id, channel_id)
) WITHOUT ROWID, STRICT;

CREATE INDEX alert_rule_channels_channel ON alert_rule_channels(channel_id, rule_id);

CREATE TABLE alert_incidents (
    id               TEXT    PRIMARY KEY CHECK (length(id) = 36),
    node_id          TEXT    NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    rule_id          TEXT    NOT NULL REFERENCES alert_rules(id) ON DELETE CASCADE,
    status           TEXT    NOT NULL CHECK (status IN ('pending', 'firing', 'resolved', 'superseded')),
    message          TEXT    NOT NULL CHECK (length(CAST(message AS BLOB)) <= 1024),
    opened_at_ms     INTEGER NOT NULL CHECK (opened_at_ms >= 0),
    updated_at_ms    INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    last_sent_at_ms  INTEGER NOT NULL DEFAULT 0 CHECK (last_sent_at_ms >= 0),
    firing_notified  INTEGER NOT NULL DEFAULT 0 CHECK (firing_notified IN (0, 1)),
    recovery_pending INTEGER NOT NULL DEFAULT 0 CHECK (recovery_pending IN (0, 1)),
    UNIQUE (node_id, rule_id)
) STRICT;

CREATE INDEX alert_incidents_rule ON alert_incidents(rule_id, node_id);
CREATE INDEX alert_incidents_updated ON alert_incidents(updated_at_ms DESC, id DESC);
CREATE INDEX alert_incidents_active ON alert_incidents(status, updated_at_ms DESC)
    WHERE status IN ('pending', 'firing');

CREATE TABLE alert_deliveries (
    id               TEXT    PRIMARY KEY CHECK (length(id) = 36),
    incident_id      TEXT    NOT NULL REFERENCES alert_incidents(id) ON DELETE CASCADE,
    channel_id       TEXT    NOT NULL REFERENCES alert_channels(id) ON DELETE CASCADE,
    payload          TEXT    NOT NULL CHECK (json_valid(payload) AND length(CAST(payload AS BLOB)) <= 8192),
    attempts         INTEGER NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
    lease_generation INTEGER NOT NULL DEFAULT 0 CHECK (lease_generation >= 0),
    next_attempt_ms  INTEGER NOT NULL CHECK (next_attempt_ms >= 0),
    created_at_ms    INTEGER NOT NULL CHECK (created_at_ms >= 0),
    UNIQUE (incident_id, channel_id)
) STRICT;

CREATE INDEX alert_deliveries_due ON alert_deliveries(next_attempt_ms ASC, created_at_ms ASC, id ASC);
CREATE INDEX alert_deliveries_channel ON alert_deliveries(channel_id);

CREATE TABLE ip_unlock_collectors (
    node_id       TEXT    PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    agent_version TEXT    NOT NULL CHECK (length(agent_version) <= 64),
    available     INTEGER NOT NULL CHECK (available IN (0, 1)),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) WITHOUT ROWID, STRICT;

CREATE TABLE ip_unlock_checks (
    node_id        TEXT    NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    family         INTEGER NOT NULL CHECK (family IN (4, 6)),
    id             TEXT    NOT NULL UNIQUE CHECK (length(id) = 36),
    address        TEXT    NOT NULL CHECK (length(address) BETWEEN 3 AND 45),
    state          TEXT    NOT NULL CHECK (state IN ('pending', 'running', 'succeeded', 'failed')),
    error          TEXT    NOT NULL DEFAULT '' CHECK (length(CAST(error AS BLOB)) <= 512),
    created_at_ms  INTEGER NOT NULL CHECK (created_at_ms >= 0),
    started_at_ms  INTEGER NOT NULL DEFAULT 0 CHECK (started_at_ms >= 0),
    finished_at_ms INTEGER NOT NULL DEFAULT 0 CHECK (finished_at_ms >= 0),
    expires_at_ms  INTEGER NOT NULL CHECK (expires_at_ms >= 0),
    PRIMARY KEY (node_id, family)
) WITHOUT ROWID, STRICT;

CREATE INDEX ip_unlock_checks_active ON ip_unlock_checks(state, expires_at_ms ASC, created_at_ms ASC)
    WHERE state IN ('pending', 'running');

CREATE TABLE ip_info_cache (
    cache_key      TEXT    PRIMARY KEY CHECK (length(cache_key) BETWEEN 3 AND 45),
    schema_version INTEGER NOT NULL DEFAULT 1 CHECK (schema_version = 1),
    data           TEXT    NOT NULL CHECK (json_valid(data) AND length(CAST(data AS BLOB)) <= 16384),
    updated_at_ms  INTEGER NOT NULL CHECK (updated_at_ms > 0 AND updated_at_ms <= 253402127999000)
) WITHOUT ROWID, STRICT;

CREATE INDEX ip_info_cache_updated ON ip_info_cache(updated_at_ms DESC, cache_key DESC);

CREATE TABLE audit_events (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    happened_at_ms INTEGER NOT NULL CHECK (happened_at_ms >= 0),
    action         TEXT    NOT NULL CHECK (length(action) BETWEEN 1 AND 64),
    actor          TEXT    NOT NULL DEFAULT 'system' CHECK (length(actor) BETWEEN 1 AND 64),
    subject_type   TEXT    NOT NULL DEFAULT '' CHECK (length(subject_type) <= 32),
    subject_id     TEXT    NOT NULL DEFAULT '' CHECK (length(subject_id) <= 128),
    detail_json    TEXT    NOT NULL DEFAULT '{}' CHECK (
        json_valid(detail_json) AND length(CAST(detail_json AS BLOB)) <= 4096
    )
) STRICT;

CREATE INDEX audit_events_time_id ON audit_events(happened_at_ms DESC, id DESC);
CREATE INDEX audit_events_action_id ON audit_events(action, id DESC);
CREATE INDEX audit_events_subject_id ON audit_events(subject_id, id DESC)
    WHERE subject_id != '';
";

pub(crate) const METRICS_SCHEMA_SQL: &str = r"
CREATE TABLE storage_identity (
    id            INTEGER PRIMARY KEY CHECK (id = 1),
    store_id      TEXT    NOT NULL CHECK (length(store_id) = 36),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT;

CREATE TABLE node_live_state (
    node_id               TEXT    PRIMARY KEY CHECK (length(node_id) = 36),
    last_seen_at_ms       INTEGER NOT NULL CHECK (last_seen_at_ms >= 0),
    last_collected_at_ms  INTEGER NOT NULL CHECK (last_collected_at_ms >= 0),
    last_sample_id        TEXT    NOT NULL CHECK (length(last_sample_id) BETWEEN 1 AND 64),
    snapshot_bucket_ms    INTEGER NOT NULL DEFAULT 0 CHECK (snapshot_bucket_ms >= 0 AND snapshot_bucket_ms % 60000 = 0),
    snapshot_bucket_count INTEGER NOT NULL DEFAULT 0 CHECK (snapshot_bucket_count BETWEEN 0 AND 64),
    host_profile_hash     TEXT    CHECK (host_profile_hash IS NULL OR length(host_profile_hash) = 64),
    host_name             TEXT    NOT NULL CHECK (length(host_name) BETWEEN 1 AND 128 AND length(CAST(host_name AS BLOB)) <= 512),
    agent_version         TEXT    NOT NULL CHECK (length(agent_version) <= 64),
    operating_system      TEXT    NOT NULL DEFAULT '' CHECK (length(operating_system) <= 128),
    kernel_version        TEXT    NOT NULL DEFAULT '' CHECK (length(kernel_version) <= 128),
    architecture          TEXT    NOT NULL DEFAULT '' CHECK (length(architecture) <= 64),
    cpu_name              TEXT    NOT NULL DEFAULT '' CHECK (length(cpu_name) <= 256),
    cpu_cores             INTEGER NOT NULL DEFAULT 1 CHECK (cpu_cores BETWEEN 1 AND 65536),
    virtualization        TEXT    NOT NULL DEFAULT '' CHECK (length(virtualization) <= 64),
    region                TEXT    NOT NULL DEFAULT '' CHECK (length(region) <= 64 AND length(CAST(region AS BLOB)) <= 256),
    node_group            TEXT    NOT NULL DEFAULT '' CHECK (length(node_group) <= 128 AND length(CAST(node_group AS BLOB)) <= 512),
    uptime_seconds        INTEGER NOT NULL CHECK (uptime_seconds >= 0),
    cpu_usage_percent     REAL    NOT NULL CHECK (cpu_usage_percent >= 0.0 AND cpu_usage_percent <= 100.0),
    load_one              REAL    NOT NULL CHECK (load_one >= 0.0 AND load_one <= 1000000.0),
    load_five             REAL    NOT NULL CHECK (load_five >= 0.0 AND load_five <= 1000000.0),
    load_fifteen          REAL    NOT NULL CHECK (load_fifteen >= 0.0 AND load_fifteen <= 1000000.0),
    memory_total_bytes    INTEGER NOT NULL CHECK (memory_total_bytes >= 0),
    memory_used_bytes     INTEGER NOT NULL CHECK (memory_used_bytes >= 0 AND memory_used_bytes <= memory_total_bytes),
    swap_total_bytes      INTEGER NOT NULL CHECK (swap_total_bytes >= 0),
    swap_used_bytes       INTEGER NOT NULL CHECK (swap_used_bytes >= 0 AND swap_used_bytes <= swap_total_bytes),
    disk_total_bytes      INTEGER NOT NULL CHECK (disk_total_bytes >= 0),
    disk_used_bytes       INTEGER NOT NULL CHECK (disk_used_bytes >= 0 AND disk_used_bytes <= disk_total_bytes),
    net_rx_bps            INTEGER NOT NULL CHECK (net_rx_bps >= 0),
    net_tx_bps            INTEGER NOT NULL CHECK (net_tx_bps >= 0),
    net_total_rx_bytes    INTEGER NOT NULL CHECK (net_total_rx_bytes >= 0),
    net_total_tx_bytes    INTEGER NOT NULL CHECK (net_total_tx_bytes >= 0),
    process_count         INTEGER CHECK (process_count IS NULL OR (process_count >= 0 AND process_count <= 10000000)),
    extensions_json       TEXT    NOT NULL DEFAULT '{}' CHECK (
        json_valid(extensions_json) AND length(CAST(extensions_json AS BLOB)) <= 32768
    )
) WITHOUT ROWID, STRICT;

CREATE TABLE traffic_periods (
    node_id          TEXT    PRIMARY KEY CHECK (length(node_id) = 36),
    cycle_start_ms   INTEGER NOT NULL CHECK (cycle_start_ms >= 0),
    counter_epoch    INTEGER NOT NULL DEFAULT 0 CHECK (counter_epoch >= 0),
    last_raw_up      INTEGER NOT NULL CHECK (last_raw_up >= 0),
    last_raw_down    INTEGER NOT NULL CHECK (last_raw_down >= 0),
    accumulated_up   INTEGER NOT NULL CHECK (accumulated_up >= 0),
    accumulated_down INTEGER NOT NULL CHECK (accumulated_down >= 0),
    updated_at_ms    INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) WITHOUT ROWID, STRICT;

CREATE TABLE probe_last_received (
    node_id             TEXT    NOT NULL CHECK (length(node_id) = 36),
    task_id             TEXT    NOT NULL CHECK (length(task_id) = 36),
    prev_received_at_ms INTEGER CHECK (prev_received_at_ms IS NULL OR prev_received_at_ms >= 0),
    last_received_at_ms INTEGER NOT NULL CHECK (last_received_at_ms >= 0),
    bucket_ms           INTEGER NOT NULL CHECK (bucket_ms >= 0 AND bucket_ms % 60000 = 0),
    bucket_count        INTEGER NOT NULL CHECK (bucket_count BETWEEN 0 AND 32),
    PRIMARY KEY (node_id, task_id)
) WITHOUT ROWID, STRICT;

CREATE INDEX probe_last_received_task ON probe_last_received(task_id, node_id);

CREATE TABLE recent_sample_ids (
    node_id       TEXT    NOT NULL CHECK (length(node_id) = 36),
    kind          INTEGER NOT NULL CHECK (kind IN (1, 2)),
    task_id       TEXT    NOT NULL DEFAULT '' CHECK (task_id = '' OR length(task_id) = 36),
    sample_id     TEXT    NOT NULL CHECK (length(sample_id) BETWEEN 1 AND 64),
    expires_at_ms INTEGER NOT NULL CHECK (expires_at_ms >= 0),
    PRIMARY KEY (node_id, kind, task_id, sample_id)
) WITHOUT ROWID, STRICT;

CREATE INDEX recent_sample_ids_expiry ON recent_sample_ids(expires_at_ms);

CREATE TABLE hot_snapshots (
    id                 INTEGER PRIMARY KEY,
    node_id            TEXT    NOT NULL CHECK (length(node_id) = 36),
    sample_id          TEXT    NOT NULL CHECK (length(sample_id) BETWEEN 1 AND 64),
    collected_at_ms    INTEGER NOT NULL CHECK (collected_at_ms >= 0),
    received_at_ms     INTEGER NOT NULL CHECK (received_at_ms >= 0),
    uptime_seconds     INTEGER NOT NULL CHECK (uptime_seconds >= 0),
    cpu_usage_percent  REAL    NOT NULL CHECK (cpu_usage_percent >= 0.0 AND cpu_usage_percent <= 100.0),
    load_one           REAL    NOT NULL CHECK (load_one >= 0.0 AND load_one <= 1000000.0),
    load_five          REAL    NOT NULL CHECK (load_five >= 0.0 AND load_five <= 1000000.0),
    load_fifteen       REAL    NOT NULL CHECK (load_fifteen >= 0.0 AND load_fifteen <= 1000000.0),
    memory_total_bytes INTEGER NOT NULL CHECK (memory_total_bytes >= 0),
    memory_used_bytes  INTEGER NOT NULL CHECK (memory_used_bytes >= 0 AND memory_used_bytes <= memory_total_bytes),
    swap_total_bytes   INTEGER NOT NULL CHECK (swap_total_bytes >= 0),
    swap_used_bytes    INTEGER NOT NULL CHECK (swap_used_bytes >= 0 AND swap_used_bytes <= swap_total_bytes),
    disk_total_bytes   INTEGER NOT NULL CHECK (disk_total_bytes >= 0),
    disk_used_bytes    INTEGER NOT NULL CHECK (disk_used_bytes >= 0 AND disk_used_bytes <= disk_total_bytes),
    net_rx_bps         INTEGER NOT NULL CHECK (net_rx_bps >= 0),
    net_tx_bps         INTEGER NOT NULL CHECK (net_tx_bps >= 0),
    net_total_rx_bytes INTEGER NOT NULL CHECK (net_total_rx_bytes >= 0),
    net_total_tx_bytes INTEGER NOT NULL CHECK (net_total_tx_bytes >= 0),
    process_count      INTEGER CHECK (process_count IS NULL OR (process_count >= 0 AND process_count <= 10000000)),
    extensions_json    TEXT    NOT NULL DEFAULT '{}' CHECK (
        json_valid(extensions_json) AND length(CAST(extensions_json AS BLOB)) <= 32768
    ),
    persisted          INTEGER NOT NULL DEFAULT 0 CHECK (persisted IN (0, 1)),
    UNIQUE (node_id, sample_id)
) STRICT;

CREATE INDEX hot_snapshots_node_time ON hot_snapshots(node_id, received_at_ms DESC, id DESC);
CREATE INDEX hot_snapshots_pending ON hot_snapshots(received_at_ms ASC, id ASC) WHERE persisted = 0;
CREATE INDEX hot_snapshots_prune ON hot_snapshots(received_at_ms ASC) WHERE persisted = 1;

CREATE TABLE hot_probe_results (
    id              INTEGER PRIMARY KEY,
    node_id         TEXT    NOT NULL CHECK (length(node_id) = 36),
    task_id         TEXT    NOT NULL CHECK (length(task_id) = 36),
    sample_id       TEXT    NOT NULL CHECK (length(sample_id) BETWEEN 1 AND 64),
    collected_at_ms INTEGER NOT NULL CHECK (collected_at_ms >= 0),
    received_at_ms  INTEGER NOT NULL CHECK (received_at_ms >= 0),
    latency_ms      REAL    CHECK (latency_ms IS NULL OR (latency_ms >= 0.0 AND latency_ms <= 30000.0)),
    success         INTEGER NOT NULL CHECK (success IN (0, 1)),
    error           TEXT    CHECK (error IS NULL OR length(CAST(error AS BLOB)) <= 512),
    persisted       INTEGER NOT NULL DEFAULT 0 CHECK (persisted IN (0, 1)),
    UNIQUE (node_id, task_id, sample_id),
    CHECK (
        (success = 1 AND latency_ms IS NOT NULL AND error IS NULL)
        OR (success = 0 AND latency_ms IS NULL)
    )
) STRICT;

CREATE INDEX hot_probe_node_task_time ON hot_probe_results(node_id, task_id, received_at_ms DESC, id DESC);
CREATE INDEX hot_probe_node_time ON hot_probe_results(node_id, received_at_ms DESC, id DESC);
CREATE INDEX hot_probe_task ON hot_probe_results(task_id, id);
CREATE INDEX hot_probe_pending ON hot_probe_results(received_at_ms ASC, id ASC) WHERE persisted = 0;
CREATE INDEX hot_probe_prune ON hot_probe_results(received_at_ms ASC) WHERE persisted = 1;

CREATE TABLE snapshot_minutes (
    id        INTEGER PRIMARY KEY,
    node_id   TEXT    NOT NULL CHECK (length(node_id) = 36),
    bucket_ms INTEGER NOT NULL CHECK (bucket_ms >= 0 AND bucket_ms % 60000 = 0),
    samples   INTEGER NOT NULL CHECK (samples BETWEEN 1 AND 64),
    data      TEXT    NOT NULL CHECK (json_valid(data)),
    UNIQUE (node_id, bucket_ms)
) STRICT;

CREATE INDEX snapshot_minutes_time ON snapshot_minutes(bucket_ms);

CREATE TABLE probe_minutes (
    id        INTEGER PRIMARY KEY,
    node_id   TEXT    NOT NULL CHECK (length(node_id) = 36),
    task_id   TEXT    NOT NULL CHECK (length(task_id) = 36),
    bucket_ms INTEGER NOT NULL CHECK (bucket_ms >= 0 AND bucket_ms % 60000 = 0),
    samples   INTEGER NOT NULL CHECK (samples BETWEEN 1 AND 32),
    data      TEXT    NOT NULL CHECK (json_valid(data)),
    UNIQUE (node_id, task_id, bucket_ms)
) STRICT;

CREATE INDEX probe_minutes_time ON probe_minutes(bucket_ms);
CREATE INDEX probe_minutes_node_time ON probe_minutes(node_id, bucket_ms);
CREATE INDEX probe_minutes_task ON probe_minutes(task_id, id);

CREATE TABLE snapshot_rollups (
    id            INTEGER PRIMARY KEY,
    node_id       TEXT    NOT NULL CHECK (length(node_id) = 36),
    resolution_ms INTEGER NOT NULL CHECK (resolution_ms IN (300000, 3600000, 86400000)),
    bucket_ms     INTEGER NOT NULL CHECK (bucket_ms >= 0 AND bucket_ms % resolution_ms = 0),
    samples       INTEGER NOT NULL CHECK (samples > 0),
    data          TEXT    NOT NULL CHECK (json_valid(data)),
    UNIQUE (node_id, resolution_ms, bucket_ms)
) STRICT;

CREATE INDEX snapshot_rollups_node_time ON snapshot_rollups(node_id, bucket_ms);
CREATE INDEX snapshot_rollups_time ON snapshot_rollups(resolution_ms, bucket_ms);

CREATE TABLE probe_rollups (
    id            INTEGER PRIMARY KEY,
    node_id       TEXT    NOT NULL CHECK (length(node_id) = 36),
    task_id       TEXT    NOT NULL CHECK (length(task_id) = 36),
    resolution_ms INTEGER NOT NULL CHECK (resolution_ms IN (300000, 3600000, 86400000)),
    bucket_ms     INTEGER NOT NULL CHECK (bucket_ms >= 0 AND bucket_ms % resolution_ms = 0),
    samples       INTEGER NOT NULL CHECK (samples > 0),
    data          TEXT    NOT NULL CHECK (json_valid(data)),
    UNIQUE (node_id, task_id, resolution_ms, bucket_ms)
) STRICT;

CREATE INDEX probe_rollups_node_time ON probe_rollups(node_id, resolution_ms, bucket_ms);
CREATE INDEX probe_rollups_time ON probe_rollups(resolution_ms, bucket_ms);
CREATE INDEX probe_rollups_task ON probe_rollups(task_id, id);
";

/// Initializes a fresh control database and an independent fresh metrics database
/// with identical `store_id` and `user_version = 1`.
pub(crate) fn initialize_fresh_pair(
    control: &mut Connection,
    metrics: &mut Connection,
    now_ms: i64,
) -> rusqlite::Result<String> {
    let store_id = Uuid::new_v4().to_string();
    {
        let tx = control.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(CONTROL_SCHEMA_SQL)?;
        tx.execute(
            "INSERT INTO storage_identity(id, store_id, created_at_ms) VALUES(1, ?1, ?2)",
            rusqlite::params![&store_id, now_ms],
        )?;
        tx.execute(
            "INSERT INTO monitoring_settings(
                id, site_name, private_site, agent_interval_seconds,
                ip_info_enabled, daily_exchange_rates, earth_view_mode, updated_at_ms
             ) VALUES(1, 'Senlun', 1, 3, 0, 0, 'maps', ?1)",
            [now_ms],
        )?;
        tx.pragma_update(None, "user_version", CONTROL_SCHEMA_VERSION)?;
        tx.commit()?;
    }
    {
        let tx = metrics.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(METRICS_SCHEMA_SQL)?;
        tx.execute(
            "INSERT INTO storage_identity(id, store_id, created_at_ms) VALUES(1, ?1, ?2)",
            rusqlite::params![&store_id, now_ms],
        )?;
        tx.pragma_update(None, "user_version", METRICS_SCHEMA_VERSION)?;
        tx.commit()?;
    }
    Ok(store_id)
}
