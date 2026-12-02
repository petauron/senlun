use crate::{
    control::{NodeOptions, ProbeDefinition, probe_percentile},
    storage::{DashboardView, HistoryView, Storage, StorageError, unix_time_ms},
};

pub(crate) fn sample(now: u64, up: u64, down: u64) -> senlun_protocol::SystemSnapshot {
    senlun_protocol::SystemSnapshot {
        protocol_version: PROTOCOL_VERSION,
        sample_id: Uuid::new_v4().to_string(),
        collected_at_unix_ms: now,
        host_name: Some("agent-name".into()),
        agent_version: "test".into(),
        operating_system: "Linux".into(),
        kernel_version: "6".into(),
        architecture: "x86_64".into(),
        cpu_name: "test".into(),
        cpu_cores: 1,
        virtualization: String::new(),
        region: "SG".into(),
        group: "agent-group".into(),
        uptime_seconds: 10,
        cpu_usage_percent: 10.0,
        load_one: 0.1,
        load_five: 0.1,
        load_fifteen: 0.1,
        memory_total_bytes: 1024,
        memory_used_bytes: 512,
        swap_total_bytes: 0,
        swap_used_bytes: 0,
        disk_total_bytes: 1024,
        disk_used_bytes: 512,
        network_receive_bytes_per_second: 1,
        network_transmit_bytes_per_second: 1,
        network_total_received_bytes: down,
        network_total_transmitted_bytes: up,
        process_count: Some(10),
        tcp_connection_count: Some(5),
        udp_connection_count: Some(3),
        gpus: Some(vec![senlun_protocol::GpuSnapshot {
            name: "test GPU".into(),
            usage_percent: Some(20.0),
            memory_total_bytes: Some(1024),
            memory_used_bytes: Some(128),
            temperature_celsius: Some(40.0),
        }]),
    }
}

#[test]
fn admin_node_availability_uses_the_configured_offline_window() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    assert_eq!(
        storage.admin_state(300).unwrap()["nodes"][0]["online"],
        false
    );

    let seen = now - 120_000;
    let token_hash = crate::storage::hash_token(&node.agent_token);
    storage
        .ingest(&token_hash, &sample(seen, 0, 0), seen)
        .unwrap();
    assert_eq!(
        storage.admin_state(90).unwrap()["nodes"][0]["online"],
        false
    );
    assert_eq!(
        storage.admin_state(300).unwrap()["nodes"][0]["online"],
        true
    );

    storage.revoke_node(&node.node_id, now).unwrap();
    assert_eq!(
        storage.admin_state(300).unwrap()["nodes"][0]["online"],
        false
    );
}

#[test]
fn billing_deltas_reset_and_extended_history_survive_new_snapshots() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let token_hash = crate::storage::hash_token(&node.agent_token);
    storage
        .ingest(&token_hash, &sample(now, 1000, 2000), now)
        .unwrap();
    storage
        .ingest(&token_hash, &sample(now + 2000, 1100, 2200), now + 2000)
        .unwrap();
    let current = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(current["nodes"][0]["traffic_used_up"], 100);
    assert_eq!(current["nodes"][0]["traffic_used_down"], 200);
    storage.reset_traffic(&node.node_id).unwrap();
    storage
        .ingest(&token_hash, &sample(now + 4000, 1150, 2300), now + 4000)
        .unwrap();
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["traffic_used_up"],
        50
    );
    storage
        .ingest(&token_hash, &sample(now + 6000, 20, 30), now + 6000)
        .unwrap();
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["traffic_used_up"],
        50
    );
    let history = storage
        .history(&node.node_id, 1, 100, now + 7000, HistoryView::Full)
        .unwrap();
    assert_eq!(history.records[0]["connections"], 5);
    assert_eq!(history.records[0]["gpus"][0]["name"], "test GPU");
    assert_eq!(history.records[0]["gpu"], 20.0);
    let aggregate = storage
        .history(&node.node_id, 1, 1, now + 7000, HistoryView::Full)
        .unwrap();
    assert_eq!(aggregate.records.len(), 1);
    assert_eq!(aggregate.records[0]["gpu"], 20.0);
    assert_eq!(aggregate.records[0]["temp"], 40.0);
}

#[test]
fn traffic_correction_preserves_deltas_and_rejects_stale_baselines() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let hash = crate::storage::hash_token(&node.agent_token);
    storage
        .ingest(&hash, &sample(now, 1000, 2000), now)
        .unwrap();
    let mut correction = crate::control::TrafficCorrection {
        cycle_start_ms: crate::control::period_start(now, 1),
        sampled_at_ms: now,
        raw_up: 1000,
        raw_down: 2000,
        used_up: 500,
        used_down: 800,
    };
    storage
        .ingest(&hash, &sample(now + 1000, 1100, 2200), now + 1000)
        .unwrap();
    storage
        .correct_traffic(&node.node_id, &correction, now + 1000)
        .unwrap();
    storage
        .correct_traffic(&node.node_id, &correction, now + 1000)
        .unwrap();
    let state = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(state["nodes"][0]["traffic_used_up"], 600);
    assert_eq!(state["nodes"][0]["traffic_used_down"], 1000);
    storage
        .ingest(&hash, &sample(now + 2000, 1150, 2300), now + 2000)
        .unwrap();
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["traffic_used_up"],
        650
    );
    assert!(
        storage
            .correct_traffic(&node.node_id, &correction, now + 120_001)
            .is_err()
    );
    correction.cycle_start_ms = 0;
    assert!(
        storage
            .correct_traffic(&node.node_id, &correction, now + 2000)
            .is_err()
    );
    correction.cycle_start_ms = crate::control::period_start(now, 1);
    correction.raw_up = 2000;
    assert!(
        storage
            .correct_traffic(&node.node_id, &correction, now + 2000)
            .is_err()
    );
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["traffic_used_up"],
        650
    );
    assert!(
        storage
            .audit_events(10)
            .unwrap()
            .iter()
            .any(|event| event.action == "node.traffic.correct")
    );
}

#[test]
fn traffic_counter_decreases_rebaseline_each_direction_without_recounting() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let token_hash = crate::storage::hash_token(&node.agent_token);
    for (offset, up, down) in [
        (0, 1000, 2000),
        (1000, 1100, 2200),
        (2000, 1090, 2250),
        (3000, 1110, 2240),
        (4000, 1130, 2270),
        (5000, 5, 10),
        (6000, 15, 30),
    ] {
        storage
            .ingest(&token_hash, &sample(now + offset, up, down), now + offset)
            .unwrap();
    }
    let current = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(current["nodes"][0]["traffic_used_up"], 150);
    assert_eq!(current["nodes"][0]["traffic_used_down"], 300);
}

fn browser_traffic_request(
    storage: &Storage,
    id: &str,
    now: u64,
) -> crate::traffic_correction::BrowserTrafficCorrection {
    let context = storage.traffic_correction_context(id, now, 90).unwrap();
    serde_json::from_value(json!({
        "baseline":context["baseline"],"used_up_bytes":"500","used_down_bytes":"800",
        "reason":"Correct a synthetic imported baseline"
    }))
    .unwrap()
}

#[test]
fn browser_traffic_correction_retains_increments_and_fences_replays_and_other_admins() {
    let (_directory, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let hash = crate::storage::hash_token(&node.agent_token);
    storage
        .ingest(&hash, &sample(now, 1000, 2000), now)
        .unwrap();
    let input = browser_traffic_request(&storage, &node.node_id, now);
    let mut competing = browser_traffic_request(&storage, &node.node_id, now);
    competing.used_up_bytes = "900".into();
    storage
        .ingest(&hash, &sample(now + 1000, 1100, 2200), now + 1000)
        .unwrap();
    let result = storage
        .correct_browser_traffic(&node.node_id, &input, "test-admin", now + 1000, 90)
        .unwrap();
    assert_eq!(result["baseline"]["used_up_bytes"], "600");
    assert_eq!(result["baseline"]["used_down_bytes"], "1000");
    for request in [&input, &competing] {
        assert!(matches!(
            storage.correct_browser_traffic(&node.node_id, request, "other-admin", now + 1000, 90),
            Err(StorageError::Conflict(_))
        ));
    }
    storage
        .ingest(&hash, &sample(now + 2000, 1150, 2300), now + 2000)
        .unwrap();
    let next = storage
        .traffic_correction_context(&node.node_id, now + 2000, 90)
        .unwrap();
    assert_eq!(next["baseline"]["used_up_bytes"], "650");
    assert_eq!(next["baseline"]["used_down_bytes"], "1100");
    let events = storage.audit_events(100).unwrap();
    let corrections: Vec<_> = events
        .iter()
        .filter(|event| event.action == "node.traffic.correct")
        .collect();
    assert_eq!(corrections.len(), 1);
    let evidence: serde_json::Value = serde_json::from_str(&corrections[0].subject).unwrap();
    assert_eq!(evidence["actor"], "test-admin");
    assert_eq!(evidence["reason"], input.reason);
    assert_eq!(evidence["previous_up"], 100);
    assert_eq!(evidence["used_up"], 600);
    let db = storage.connection().unwrap();
    let (raw_up, raw_down): (i64, i64) = db
        .query_row(
            "SELECT raw_up,raw_down FROM traffic_periods WHERE node_id=?1",
            [&node.node_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((raw_up, raw_down), (1150, 2300));
    let history_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM snapshots WHERE node_id=?1",
            [&node.node_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(history_count, 3);
    let options_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM node_options WHERE node_id=?1",
            [&node.node_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        options_count, 0,
        "correction created or changed quota/reset-day settings"
    );
}

#[test]
fn browser_traffic_correction_rejects_reset_counter_decrease_and_period_changes() {
    for scenario in [
        "reset",
        "counter-rebound",
        "metadata",
        "cycle",
        "stale-baseline",
        "pruned-audit",
    ] {
        let (_directory, storage, node) = fixture();
        let now = unix_time_ms().unwrap();
        let hash = crate::storage::hash_token(&node.agent_token);
        storage
            .ingest(&hash, &sample(now, 1000, 2000), now)
            .unwrap();
        let mut input = browser_traffic_request(&storage, &node.node_id, now);
        let mut later = now + 2000;
        match scenario {
            "reset" => storage.reset_traffic(&node.node_id).unwrap(),
            "counter-rebound" => {
                storage
                    .ingest(&hash, &sample(now + 1000, 50, 100), now + 1000)
                    .unwrap();
                storage
                    .ingest(&hash, &sample(later, 1100, 2200), later)
                    .unwrap();
            }
            "metadata" => {
                let mut options = NodeOptions {
                    name: "example".into(),
                    currency: "USD".into(),
                    traffic_reset_day: 2,
                    traffic_limit_type: "up".into(),
                    ..NodeOptions::default()
                };
                storage
                    .save_node_options(&node.node_id, &mut options)
                    .unwrap();
            }
            "cycle" => input.baseline.cycle_start_ms = 0,
            "stale-baseline" => {
                later = now + 121_000;
                storage
                    .ingest(&hash, &sample(later, 1100, 2200), later)
                    .unwrap();
            }
            "pruned-audit" => input.baseline.audit_cursor = "9223372036854775807".into(),
            _ => unreachable!(),
        }
        assert!(
            matches!(
                storage.correct_browser_traffic(&node.node_id, &input, "test-admin", later, 90),
                Err(StorageError::Conflict(_))
            ),
            "{scenario}"
        );
        assert!(
            !storage
                .audit_events(100)
                .unwrap()
                .iter()
                .any(|event| event.action == "node.traffic.correct")
        );
    }
}

#[test]
fn browser_traffic_correction_rejects_offline_overflow_and_rolls_back_audit_failure() {
    let (_directory, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let hash = crate::storage::hash_token(&node.agent_token);
    storage
        .ingest(&hash, &sample(now, 1000, 2000), now)
        .unwrap();
    let mut input = browser_traffic_request(&storage, &node.node_id, now);
    assert!(matches!(
        storage.correct_browser_traffic(&node.node_id, &input, "test-admin", now + 91_000, 90),
        Err(StorageError::Conflict(_))
    ));
    input.used_up_bytes = "9223372036854775808".into();
    assert!(matches!(
        storage.correct_browser_traffic(&node.node_id, &input, "test-admin", now, 90),
        Err(StorageError::InvalidInput(_))
    ));
    input.used_up_bytes = "500".into();
    storage.connection().unwrap().execute_batch("CREATE TEMP TRIGGER fail_correction_audit BEFORE INSERT ON main.audit_events WHEN NEW.action='node.traffic.correct' BEGIN SELECT RAISE(ABORT,'synthetic audit failure'); END;").unwrap();
    assert!(
        storage
            .correct_browser_traffic(&node.node_id, &input, "test-admin", now, 90)
            .is_err()
    );
    let result = storage
        .traffic_correction_context(&node.node_id, now, 90)
        .unwrap();
    assert_eq!(result["baseline"]["used_up_bytes"], "0");
    assert_eq!(result["baseline"]["used_down_bytes"], "0");
}
use senlun_protocol::{EnrollmentRequest, PROTOCOL_VERSION, ProbeBatch, ProbeKind, ProbeResult};
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;

pub(crate) fn fixture() -> (TempDir, Storage, senlun_protocol::EnrollmentResponse) {
    let directory = tempfile::tempdir().unwrap();
    let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    let credentials = enroll_node(&storage);
    (directory, storage, credentials)
}

pub(crate) fn enroll_node(storage: &Storage) -> senlun_protocol::EnrollmentResponse {
    let now = unix_time_ms().unwrap();
    let token = storage.create_enrollment(600, now).unwrap();
    storage
        .enroll(
            &EnrollmentRequest {
                protocol_version: PROTOCOL_VERSION,
                node_name: "example".into(),
                agent_version: "test".into(),
                region: "SG".into(),
                group: "test".into(),
            },
            &crate::storage::hash_token(&token.token),
            100,
            now,
        )
        .unwrap()
}

fn utc_midnight(year: i32, month: time::Month, day: u8) -> u64 {
    u64::try_from(
        time::Date::from_calendar_date(year, month, day)
            .unwrap()
            .midnight()
            .assume_utc()
            .unix_timestamp(),
    )
    .unwrap()
        * 1000
}

#[test]
fn expiry_cycles_use_calendar_months_and_keep_the_original_billing_day() {
    use time::Month::{April, August, December, February, January, March};
    let cases = [
        (30, (2027, January, 1), (2027, February, 1)),
        (31, (2027, January, 31), (2027, February, 28)),
        (28, (2028, January, 31), (2028, February, 29)),
        (90, (2027, January, 31), (2027, April, 30)),
        (180, (2027, August, 31), (2028, February, 29)),
        (365, (2028, February, 29), (2029, February, 28)),
        (30, (2027, December, 1), (2028, January, 1)),
        (12, (2027, January, 31), (2027, February, 12)),
    ];
    for (days, (year, month, day), (next_year, next_month, next_day)) in cases {
        let expiry = utc_midnight(year, month, day) + 3_600_123;
        let expected = utc_midnight(next_year, next_month, next_day) + 3_600_123;
        assert_eq!(
            crate::control::next_expiry(expiry, expiry, days, 0),
            Some(expected)
        );
    }
    let baseline = utc_midnight(2028, January, 31);
    let short_month = utc_midnight(2028, February, 29);
    assert_eq!(
        crate::control::next_expiry(baseline, short_month, 30, 0),
        Some(utc_midnight(2028, March, 31))
    );
    assert_eq!(crate::control::next_expiry(baseline, baseline, 0, 0), None);

    // A midnight on the 30th in UTC+08:00 is still the previous day in UTC.
    let offset_ms = 8 * 3_600_000;
    let baseline = utc_midnight(2028, January, 30) - offset_ms;
    let short_month = utc_midnight(2028, February, 29) - offset_ms;
    assert_eq!(
        crate::control::next_expiry(baseline, baseline, 30, 480),
        Some(short_month)
    );
    assert_eq!(
        crate::control::next_expiry(baseline, short_month, 30, 480),
        Some(utc_midnight(2028, March, 30) - offset_ms)
    );
}

#[test]
fn expiry_extension_uses_fresh_reports_preserves_stale_edits_and_audits_once() {
    use time::Month::{February, January, March};
    let (_dir, storage, node) = fixture();
    let expiry = utc_midnight(2028, January, 31);
    let expected = utc_midnight(2028, February, 29);
    let mut options = NodeOptions {
        name: "example".into(),
        currency: "USD".into(),
        billing_cycle_days: 30,
        expired_at_unix_ms: Some(expiry),
        auto_renewal: true,
        auto_extend_expiry: Some(true),
        billing_utc_offset_minutes: Some(480),
        traffic_limit_type: "sum".into(),
        traffic_reset_day: 1,
        ..NodeOptions::default()
    };
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    let mut rule = crate::control::AlertRule {
        id: String::new(),
        name: "Expiry reminder".into(),
        metric: "expiry".into(),
        threshold: 1.0,
        duration_seconds: 0,
        cooldown_seconds: 60,
        node_ids: vec![node.node_id.clone()],
        channel_ids: Vec::new(),
        enabled: true,
    };
    storage.save_alert_rule(&mut rule).unwrap();
    let token = crate::storage::hash_token(&node.agent_token);
    storage
        .ingest(&token, &sample(expiry, 0, 0), expiry)
        .unwrap();
    storage.evaluate_alerts(expiry, 90_000).unwrap();
    let state = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert!(state["nodes"][0]["estimated_expiry_unix_ms"].is_null());
    assert_eq!(state["incidents"][0]["status"], "firing");

    let now = expiry + 3000;
    storage.ingest(&token, &sample(now, 0, 0), now).unwrap();
    storage.evaluate_alerts(now, 90_000).unwrap();
    storage.evaluate_alerts(now + 1000, 90_000).unwrap();
    let state = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(state["nodes"][0]["expired_at_unix_ms"], expiry);
    assert_eq!(state["nodes"][0]["estimated_expiry_unix_ms"], expected);
    assert_eq!(state["incidents"][0]["status"], "resolved");
    let dashboard = storage
        .emerald_dashboard(
            90,
            100,
            &crate::control::DashboardProbeConfig::default(),
            None,
            DashboardView::Emerald,
        )
        .unwrap();
    let client = &dashboard.clients[&node.node_id];
    assert_eq!(
        client["expired_at"],
        crate::storage::format_timestamp(expected)
    );
    assert_eq!(client["expiry_estimated"], true);

    options.public_remark = "Updated separately".into();
    options.auto_extend_expiry = None;
    options.billing_utc_offset_minutes = Some(0);
    options.estimated_expiry_unix_ms = Some(expiry + 100);
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    assert_eq!(options.auto_extend_expiry, Some(true));
    assert_eq!(options.billing_utc_offset_minutes, Some(480));
    assert_eq!(options.estimated_expiry_unix_ms, Some(expected));
    let audits: Vec<_> = storage
        .audit_events(20)
        .unwrap()
        .into_iter()
        .filter(|event| event.action == "node.expiry.estimated")
        .collect();
    assert_eq!(audits.len(), 1);
    assert!(audits[0].subject.contains("2028-01-31"));
    assert!(audits[0].subject.contains("2028-02-29"));

    options.auto_extend_expiry = Some(false);
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    storage.evaluate_alerts(now + 2000, 90_000).unwrap();
    assert_eq!(options.effective_expiry(), Some(expiry));
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["incidents"][0]["status"],
        "firing"
    );

    let manual = utc_midnight(2028, March, 1);
    options.expired_at_unix_ms = Some(manual);
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    assert_eq!(options.effective_expiry(), Some(manual));
    assert_eq!(options.estimated_expiry_unix_ms, None);
}

#[test]
fn expiry_extension_skips_legacy_flags_offline_reports_and_missed_cycles() {
    use time::Month::{April, February, January, March};
    let (_dir, storage, node) = fixture();
    let expiry = utc_midnight(2028, January, 31);
    let mut options = NodeOptions {
        name: "example".into(),
        currency: "USD".into(),
        billing_cycle_days: 30,
        expired_at_unix_ms: Some(expiry),
        auto_renewal: true,
        traffic_limit_type: "sum".into(),
        traffic_reset_day: 1,
        ..NodeOptions::default()
    };
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    let token = crate::storage::hash_token(&node.agent_token);
    let first_report = utc_midnight(2028, February, 1);
    storage
        .ingest(&token, &sample(first_report, 0, 0), first_report)
        .unwrap();
    storage.evaluate_alerts(first_report, 90_000).unwrap();
    assert!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["estimated_expiry_unix_ms"]
            .is_null()
    );

    options.auto_extend_expiry = Some(true);
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    storage
        .evaluate_alerts(first_report + 120_000, 90_000)
        .unwrap();
    assert!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["estimated_expiry_unix_ms"]
            .is_null()
    );

    let late = utc_midnight(2028, March, 1);
    storage.ingest(&token, &sample(late, 0, 0), late).unwrap();
    storage.evaluate_alerts(late, 90_000).unwrap();
    assert!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["estimated_expiry_unix_ms"]
            .is_null()
    );

    // Renewal also runs with no expiry alert rules configured.
    options.expired_at_unix_ms = Some(late);
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    let fresh = late + 3_000;
    storage.ingest(&token, &sample(fresh, 0, 0), fresh).unwrap();
    storage.evaluate_alerts(fresh, 90_000).unwrap();
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["estimated_expiry_unix_ms"],
        utc_midnight(2028, April, 1)
    );
}

#[test]
fn traffic_period_utc_boundaries_cover_short_months_leap_year_and_new_year() {
    use time::Month::{April, December, February, January, March, May};
    let cases = [
        (1, (2027, May, 1), (2027, May, 1)),
        (28, (2027, May, 27), (2027, April, 28)),
        (28, (2027, May, 28), (2027, May, 28)),
        (29, (2027, February, 28), (2027, February, 28)),
        (29, (2028, February, 29), (2028, February, 29)),
        (29, (2027, March, 28), (2027, February, 28)),
        (29, (2027, March, 29), (2027, March, 29)),
        (30, (2027, February, 28), (2027, February, 28)),
        (30, (2027, April, 30), (2027, April, 30)),
        (31, (2027, February, 28), (2027, February, 28)),
        (31, (2028, February, 29), (2028, February, 29)),
        (31, (2027, April, 30), (2027, April, 30)),
        (31, (2027, May, 30), (2027, April, 30)),
        (31, (2027, May, 31), (2027, May, 31)),
        (31, (2028, January, 1), (2027, December, 31)),
    ];
    for (day, (year, month, date), (expected_year, expected_month, expected_date)) in cases {
        let now = utc_midnight(year, month, date);
        let expected = utc_midnight(expected_year, expected_month, expected_date);
        assert_eq!(crate::control::period_start(now, day), expected);
    }
    let boundary = utc_midnight(2028, February, 29);
    assert_eq!(
        crate::control::period_start(boundary - 1, 31),
        utc_midnight(2028, January, 31)
    );
    assert_eq!(crate::control::period_start(boundary, 31), boundary);
}

fn local_traffic(storage: &Storage, id: &str, now: u64) -> crate::control::SelectedTraffic {
    let db = storage.connection().unwrap();
    let options = crate::control::options_or_none(&db, id).unwrap();
    crate::control::selected_traffic(&db, id, options.as_ref(), now).unwrap()
}

#[test]
fn traffic_period_changed_reset_preserves_ledger_and_handles_retries_and_correction() {
    let (directory, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let first_at = crate::control::period_start(now, 1) + 1000;
    let hash = crate::storage::hash_token(&node.agent_token);
    storage
        .ingest(&hash, &sample(first_at, 1000, 2000), first_at)
        .unwrap();
    storage
        .ingest(&hash, &sample(first_at + 2000, 1100, 2200), first_at + 2000)
        .unwrap();
    let before: (i64, i64, i64, i64, i64) = storage.connection().unwrap().query_row(
        "SELECT cycle_start_ms,raw_up,raw_down,used_up,used_down FROM traffic_periods WHERE node_id=?1",
        [&node.node_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    ).unwrap();
    let samples_before: i64 = storage
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM snapshots WHERE node_id=?1",
            [&node.node_id],
            |row| row.get(0),
        )
        .unwrap();

    let mut options = NodeOptions {
        id: node.node_id.clone(),
        name: "example".into(),
        currency: "USD".into(),
        traffic_limit_bytes: 1000,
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
    assert!(boundary > now);
    assert_eq!(state["nodes"][0]["id"], node.node_id);
    assert_eq!(crate::control::reset_day(Some(&options)), 29);
    let retained = local_traffic(&storage, &node.node_id, now);
    assert_eq!(
        (retained.up_bytes, retained.down_bytes),
        (Some(100), Some(200))
    );
    let mut invalid = options.clone();
    invalid.traffic_reset_day = 32;
    assert!(matches!(
        storage.save_node_options(&node.node_id, &mut invalid),
        Err(StorageError::InvalidInput(_))
    ));
    let after: (i64, i64, i64, i64, i64) = storage.connection().unwrap().query_row(
        "SELECT cycle_start_ms,raw_up,raw_down,used_up,used_down FROM traffic_periods WHERE node_id=?1",
        [&node.node_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    ).unwrap();
    let samples_after: i64 = storage
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM snapshots WHERE node_id=?1",
            [&node.node_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        after, before,
        "saving a future schedule must not rewrite the ledger"
    );
    assert_eq!(
        samples_after, samples_before,
        "saving a schedule must retain samples"
    );

    assert_traffic_after_reset(
        storage,
        &directory.path().join("senlun.db"),
        &hash,
        &node.node_id,
        boundary,
    );
}

fn assert_traffic_after_reset(
    storage: Storage,
    db_path: &std::path::Path,
    hash: &str,
    node_id: &str,
    boundary: u64,
) {
    storage
        .ingest(hash, &sample(boundary - 2000, 1200, 2300), boundary - 2000)
        .unwrap();
    let waiting = local_traffic(&storage, node_id, boundary);
    assert_eq!(waiting.status, "no_data");
    assert!(waiting.used_bytes.is_none());
    storage
        .ingest(hash, &sample(boundary + 1000, 1300, 2400), boundary + 1000)
        .unwrap();
    let next = sample(boundary + 2000, 1350, 2450);
    storage.ingest(hash, &next, boundary + 2000).unwrap();
    storage.ingest(hash, &next, boundary + 3000).unwrap();
    let selection = local_traffic(&storage, node_id, boundary + 3000);
    assert_eq!(selection.status, "ready");
    assert_eq!(
        (selection.up_bytes, selection.down_bytes),
        (Some(150), Some(150))
    );
    assert_eq!(selection.percentage, Some(30.0));

    storage
        .ingest(hash, &sample(boundary + 4000, 25, 30), boundary + 4000)
        .unwrap();
    let before_restart = sample(boundary + 5000, 35, 40);
    storage
        .ingest(hash, &before_restart, boundary + 5000)
        .unwrap();
    let current = local_traffic(&storage, node_id, boundary + 5000);
    assert_eq!(
        (current.up_bytes, current.down_bytes),
        (Some(160), Some(160))
    );
    storage.flush_monitoring(boundary + 5500, true).unwrap();
    drop(storage);
    let storage = Storage::open(db_path, 64 * 1024 * 1024).unwrap();
    storage
        .ingest(hash, &before_restart, boundary + 5500)
        .unwrap();
    let after_restart = local_traffic(&storage, node_id, boundary + 5500);
    assert_eq!(after_restart.status, "ready");
    assert_eq!(
        (after_restart.up_bytes, after_restart.down_bytes),
        (Some(160), Some(160))
    );
    storage
        .ingest(hash, &sample(boundary + 6000, 45, 50), boundary + 6000)
        .unwrap();
    let correction = browser_traffic_request(&storage, node_id, boundary + 6000);
    let latest = sample(boundary + 7000, 55, 60);
    storage.ingest(hash, &latest, boundary + 7000).unwrap();
    storage
        .correct_browser_traffic(node_id, &correction, "test-admin", boundary + 7000, 90)
        .unwrap();
    let corrected = local_traffic(&storage, node_id, boundary + 7000);
    assert_eq!(corrected.status, "ready");
    assert_eq!(
        (corrected.up_bytes, corrected.down_bytes),
        (Some(510), Some(810))
    );
    storage.flush_monitoring(boundary + 8000, true).unwrap();
    drop(storage);

    let storage = Storage::open(db_path, 64 * 1024 * 1024).unwrap();
    storage.ingest(hash, &latest, boundary + 9000).unwrap();
    let restored = local_traffic(&storage, node_id, boundary + 9000);
    assert_eq!(restored.status, "ready");
    assert_eq!(
        (restored.up_bytes, restored.down_bytes),
        (Some(510), Some(810))
    );
}

#[test]
fn existing_transition_skips_old_boundary_and_preserves_usage_until_new_boundary() {
    use time::Month::{November, October};

    let (directory, storage, node) = fixture();
    let token = crate::storage::hash_token(&node.agent_token);
    let first = utc_midnight(2027, October, 28);
    let old_boundary = utc_midnight(2027, November, 1);
    let new_boundary = utc_midnight(2027, November, 29);
    storage
        .ingest(&token, &sample(first, 1000, 2000), first)
        .unwrap();
    storage
        .ingest(&token, &sample(first + 1000, 1100, 2200), first + 1000)
        .unwrap();

    // Match the pending transition already persisted by the previous release.
    let options = NodeOptions {
        id: node.node_id.clone(),
        name: "example".into(),
        currency: "USD".into(),
        traffic_limit_bytes: 1000,
        traffic_limit_type: "sum".into(),
        traffic_reset_day: 29,
        ..NodeOptions::default()
    };
    let mut data = serde_json::to_value(options).unwrap();
    data["traffic_reset_transition"] = json!({"previous_day": 1, "effective_at_ms": new_boundary});
    storage
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO node_options(node_id,data) VALUES(?1,?2)",
            rusqlite::params![node.node_id, data.to_string()],
        )
        .unwrap();

    let before_old_boundary = local_traffic(&storage, &node.node_id, old_boundary - 1);
    assert_eq!(
        (before_old_boundary.up_bytes, before_old_boundary.down_bytes),
        (Some(100), Some(200))
    );
    storage
        .ingest(
            &token,
            &sample(old_boundary + 1000, 1150, 2250),
            old_boundary + 1000,
        )
        .unwrap();
    let after_old_boundary = local_traffic(&storage, &node.node_id, old_boundary + 1000);
    assert_eq!(
        (after_old_boundary.up_bytes, after_old_boundary.down_bytes),
        (Some(150), Some(250))
    );
    storage.flush_monitoring(old_boundary + 2000, true).unwrap();
    drop(storage);

    let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    let after_restart = local_traffic(&storage, &node.node_id, old_boundary + 2000);
    assert_eq!(
        (after_restart.up_bytes, after_restart.down_bytes),
        (Some(150), Some(250))
    );
    let waiting = local_traffic(&storage, &node.node_id, new_boundary);
    assert_eq!(waiting.status, "no_data");
    storage
        .ingest(
            &token,
            &sample(new_boundary + 1000, 1250, 2350),
            new_boundary + 1000,
        )
        .unwrap();
    let next_cycle = local_traffic(&storage, &node.node_id, new_boundary + 1000);
    assert_eq!(
        (next_cycle.up_bytes, next_cycle.down_bytes),
        (Some(100), Some(100))
    );
}

#[test]
fn hidden_metadata_applies_to_all_public_read_models() {
    let (_dir, storage, node) = fixture();
    let mut options = NodeOptions {
        id: node.node_id.clone(),
        name: "managed-name".into(),
        currency: "USD".into(),
        traffic_limit_type: "sum".into(),
        traffic_reset_day: 1,
        price: 5.0,
        ..NodeOptions::default()
    };
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    let nodes = storage.native_nodes(0, 100, 90).unwrap();
    assert_eq!(nodes.1[0]["client"]["name"], "managed-name");
    assert_eq!(nodes.1[0]["client"]["price"], 5.0);
    options.hidden = true;
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    assert_eq!(storage.native_nodes(0, 100, 90).unwrap().0, 0);
    assert!(
        storage
            .emerald_dashboard(
                90,
                100,
                &crate::control::DashboardProbeConfig::default(),
                None,
                DashboardView::Full,
            )
            .unwrap()
            .dashboard()["clients"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        storage.history(
            &node.node_id,
            1,
            10,
            unix_time_ms().unwrap(),
            HistoryView::Full
        ),
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        storage.probe_history(&node.node_id, None, 1, unix_time_ms().unwrap()),
        Err(StorageError::NotFound)
    ));
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn probes_are_assigned_idempotent_bounded_and_revocable() {
    let (_dir, storage, node) = fixture();
    let mut task = ProbeDefinition {
        id: String::new(),
        name: "local test".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "127.0.0.1:8080".into(),
        interval_seconds: 5,
        timeout_seconds: 1,
        enabled: true,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let config = storage.agent_runtime_config(&node.agent_token).unwrap();
    assert_eq!(config.probes.len(), 1);
    assert_eq!(config.interval_seconds, 3);
    let now = unix_time_ms().unwrap();
    let mut batch = ProbeBatch {
        schema_version: 1,
        results: vec![ProbeResult {
            task_id: task.id.clone(),
            sample_id: Uuid::new_v4().to_string(),
            collected_at_unix_ms: now,
            latency_ms: Some(1.0),
            success: true,
            error: None,
        }],
    };
    storage
        .ingest_probes(&node.agent_token, &batch, now)
        .unwrap();
    storage
        .ingest_probes(&node.agent_token, &batch, now)
        .unwrap();
    batch.results[0].sample_id = Uuid::new_v4().to_string();
    storage
        .ingest_probes(&node.agent_token, &batch, now + 100)
        .unwrap();
    batch.results[0].sample_id = Uuid::new_v4().to_string();
    assert!(matches!(
        storage.ingest_probes(&node.agent_token, &batch, now + 200),
        Err(StorageError::RateLimited)
    ));
    let history = storage
        .probe_history(&node.node_id, None, 1, now + 200)
        .unwrap();
    assert_eq!(history["summary"][0]["samples"], 2);
    assert_eq!(history["summary"][0]["loss_percent"], 0.0);
    assert!(history["tasks"][0].get("target").is_none());
    let selected = storage
        .probe_history(&node.node_id, Some(&task.id), 1, now + 200)
        .unwrap();
    assert_eq!(selected["records"].as_array().unwrap().len(), 2);
    assert_eq!(selected["summary"][0]["samples"], 2);
    assert!(matches!(
        storage.probe_history(&node.node_id, Some("unknown"), 1, now + 200),
        Err(StorageError::NotFound)
    ));
    assert_eq!(selected["summary"][0]["avg_latency_ms"], 1.0);
    let later = now + 2 * 3_600_000;
    assert_eq!(
        storage
            .probe_history(&node.node_id, Some(&task.id), 1, later)
            .unwrap()["summary"],
        json!([])
    );
    assert_eq!(
        storage
            .probe_history(&node.node_id, Some(&task.id), 3, later)
            .unwrap()["summary"][0]["samples"],
        2
    );
    storage.revoke_node(&node.node_id, now + 1000).unwrap();
    assert!(matches!(
        storage.probe_history(&node.node_id, Some(&task.id), 1, now + 1000),
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        storage.agent_runtime_config(&node.agent_token),
        Err(StorageError::Unauthorized)
    ));
    assert!(matches!(
        storage.ingest_probes(&node.agent_token, &batch, now + 10000),
        Err(StorageError::Unauthorized)
    ));
}

#[test]
fn probe_history_statistics_cover_samples_outside_chart_limit() {
    let (_dir, storage, node) = fixture();
    let mut task = ProbeDefinition {
        id: String::new(),
        name: "percentiles".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "127.0.0.1:8080".into(),
        interval_seconds: 5,
        timeout_seconds: 1,
        enabled: true,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let now = unix_time_ms().unwrap();
    {
        let mut db = storage.connection().unwrap();
        let tx = db.transaction().unwrap();
        for index in 0..1_002 {
            let latency = if index == 0 {
                Some(1_000.0)
            } else if index == 1 {
                None
            } else {
                Some(10.0)
            };
            tx.execute(
                "INSERT INTO hot.probe_results (node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success,error) VALUES (?1,?2,?3,?4,?4,?5,?6,NULL)",
                rusqlite::params![node.node_id, task.id, index.to_string(), i64::try_from(now).unwrap() - 3_003_000 + index * 3_000, latency, latency.is_some()],
            ).unwrap();
        }
        tx.commit().unwrap();
    }
    storage.flush_monitoring(now, false).unwrap();
    let history = storage.probe_history(&node.node_id, None, 1, now).unwrap();
    let summary = &history["summary"][0];
    let recent = history["records"].as_array().unwrap();
    let chart = history["chart"].as_array().unwrap();
    assert_eq!(recent.len(), 100);
    assert!(chart.len() <= 1_000);
    assert_eq!(history["chart_source_points"], 1_002);
    assert!(history["chart_bucket_ms"].as_u64().unwrap() > 1);
    assert_eq!(history["range_end_unix_ms"], now);
    assert!(
        chart[0]["received_at_unix_ms"].as_i64().unwrap()
            < recent[99]["received_at_unix_ms"].as_i64().unwrap()
    );
    assert_eq!(
        chart
            .iter()
            .map(|point| point["samples"].as_u64().unwrap())
            .sum::<u64>(),
        1_002
    );
    assert_eq!(
        chart
            .iter()
            .map(|point| point["failed_samples"].as_u64().unwrap())
            .sum::<u64>(),
        1
    );
    assert_eq!(summary["samples"], 1_002);
    assert_eq!(summary["min_latency_ms"], 10.0);
    assert_eq!(summary["max_latency_ms"], 1_000.0);
    assert_eq!(summary["latest_latency_ms"], 10.0);
    assert_eq!(summary["p50_latency_ms"], 10.0);
    assert_eq!(summary["p95_latency_ms"], 10.0);
    assert_eq!(summary["p99_latency_ms"], 10.0);
    assert_eq!(summary["p99_p50_ratio"], 0.0);
    assert!((summary["loss_percent"].as_f64().unwrap() - 100.0 / 1_002.0).abs() < 0.001);
}

#[test]
fn probe_percentile_interpolates_and_preserves_empty_sample_state() {
    assert_eq!(probe_percentile(&[], 50), None);
    assert_eq!(probe_percentile(&[10.0], 99), Some(10.0));
    assert_eq!(probe_percentile(&[10.0, 20.0, 30.0, 40.0], 50), Some(25.0));
    assert_eq!(probe_percentile(&[10.0, 20.0, 30.0, 40.0], 95), Some(38.5));
    assert!((probe_percentile(&[10.0, 20.0, 30.0, 40.0], 99).unwrap() - 39.7).abs() < 1e-9);
}

#[test]
fn dashboard_probe_preview_is_bounded_assigned_and_private() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let mut task = ProbeDefinition {
        id: String::new(),
        name: "carrier".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "private-probe.example:80".into(),
        interval_seconds: 30,
        timeout_seconds: 5,
        enabled: true,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let db = storage.connection().unwrap();
    for i in 0..25_i64 {
        db.execute(
            "INSERT INTO probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
             VALUES(?1,?2,?3,?4,?4,?5,?6)",
            rusqlite::params![node.node_id, task.id, format!("point-{i}"), i64::try_from(now).unwrap() - 25000 + i * 1000, if i == 24 { None } else { Some(20.0) }, i != 24],
        ).unwrap();
    }
    // Exclude samples at the left boundary and in the future from the hour.
    for (id, time) in [("outside-hour", now - 3_600_000), ("future", now + 1)] {
        db.execute(
            "INSERT INTO probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success) VALUES(?1,?2,?3,?4,?4,NULL,0)",
            rusqlite::params![node.node_id, task.id, id, i64::try_from(time).unwrap()],
        ).unwrap();
    }
    let tasks = vec![task.clone(); 5];
    let config = crate::control::DashboardProbeConfig {
        row_count: 3,
        ..Default::default()
    };
    let preview = single_node_probes(&db, &node.node_id, &tasks, now, &config).unwrap();
    assert_eq!(preview.len(), 3);
    assert_eq!(preview[0]["points"].as_array().unwrap().len(), 10);
    assert_eq!(preview[0]["kind"], "tcp");
    assert_eq!(preview[0]["samples"], 25);
    assert_eq!(preview[0]["avg_latency_ms"], 20.0);
    assert_eq!(preview[0]["loss_percent"], 4.0);
    assert_eq!(preview[0]["points"][0]["samples"], 0);
    assert_eq!(
        preview[0]["points"][0]["time"],
        i64::try_from(now - 3_600_000).unwrap()
    );
    assert_eq!(preview[0]["points"][9]["samples"], 25);
    assert_eq!(preview[0]["points"][9]["successful_samples"], 24);
    assert_eq!(preview[0]["points"][9]["loss"], 4.0);
    assert_eq!(preview[0]["points"][9]["latency"], 20.0);
    assert_eq!(preview[0]["points"][9]["bucket"], 9);
    assert_eq!(
        preview[0]["points"][9]["time"],
        i64::try_from(now - 360_000).unwrap()
    );
    assert!(preview[0].get("target").is_none());
    assert!(preview[0].get("node_ids").is_none());
    task.enabled = false;
    assert_eq!(
        single_node_probes(&db, &node.node_id, &[task.clone()], now, &config)
            .unwrap()
            .len(),
        0
    );
    task.enabled = true;
    task.node_ids = vec!["another-node".into()];
    assert_eq!(
        single_node_probes(&db, &node.node_id, &[task], now, &config)
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn dashboard_probe_summary_uses_full_window_not_unweighted_bucket_means() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let mut task = ProbeDefinition {
        id: String::new(),
        name: "carrier".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "private-probe.example:80".into(),
        interval_seconds: 30,
        timeout_seconds: 5,
        enabled: true,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let db = storage.connection().unwrap();
    for index in 0..12 {
        db.execute(
            "INSERT INTO probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
             VALUES(?1,?2,?3,?4,?4,100,1)",
            rusqlite::params![node.node_id, task.id, format!("early-{index}"), i64::try_from(now - 3_500_000 + index * 1000).unwrap()],
        ).unwrap();
    }
    db.execute(
        "INSERT INTO probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
         VALUES(?1,?2,'late',?3,?3,200,1)",
        rusqlite::params![node.node_id, task.id, i64::try_from(now - 1000).unwrap()],
    ).unwrap();
    let preview = single_node_probes(
        &db,
        &node.node_id,
        &[task],
        now,
        &crate::control::DashboardProbeConfig::default(),
    )
    .unwrap();
    assert_eq!(preview[0]["samples"], 13);
    assert!((preview[0]["avg_latency_ms"].as_f64().unwrap() - 1400.0 / 13.0).abs() < 0.001);
    assert_eq!(preview[0]["loss_percent"], 0.0);
    assert_eq!(preview[0]["points"][0]["latency"], 100.0);
    assert_eq!(preview[0]["points"][9]["latency"], 200.0);
}

#[test]
fn probe_tasks_keep_creation_order_across_admin_public_and_dashboard_views() {
    let (_dir, storage, node) = fixture();
    let mut first = ProbeDefinition {
        id: String::new(),
        name: "z-first".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "127.0.0.1:8080".into(),
        interval_seconds: 60,
        timeout_seconds: 5,
        enabled: true,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut first).unwrap();
    let mut legacy = serde_json::to_value(&first).unwrap();
    legacy.as_object_mut().unwrap().remove("weight");
    let restored: ProbeDefinition = serde_json::from_value(legacy).unwrap();
    assert_eq!(restored.weight, 0);
    let mut second = ProbeDefinition {
        id: String::new(),
        name: "a-second".into(),
        ..first.clone()
    };
    storage.save_probe(&mut second).unwrap();

    let admin = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(admin["probes"][0]["id"], first.id);
    assert_eq!(admin["probes"][1]["id"], second.id);
    let public = storage.public_ping_tasks().unwrap();
    assert_eq!(public[0]["id"], first.id);
    assert_eq!(public[1]["id"], second.id);

    let db = storage.connection().unwrap();
    let tasks = crate::control::dashboard_probe_tasks(&db).unwrap();
    let preview = single_node_probes(
        &db,
        &node.node_id,
        &tasks,
        unix_time_ms().unwrap(),
        &crate::control::DashboardProbeConfig::default(),
    )
    .unwrap();
    assert_eq!(preview[0]["id"], first.id);
    assert_eq!(preview[1]["id"], second.id);
    drop(db);

    second.weight = 100_001;
    assert!(storage.save_probe(&mut second).is_err());
    second.weight = -1;
    storage.save_probe(&mut second).unwrap();
    let admin = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(admin["probes"][0]["id"], second.id);
    let public = storage.public_ping_tasks().unwrap();
    assert_eq!(public[0]["id"], second.id);
    assert_eq!(public[0]["weight"], -1);
    let db = storage.connection().unwrap();
    let tasks = crate::control::dashboard_probe_tasks(&db).unwrap();
    let preview = single_node_probes(
        &db,
        &node.node_id,
        &tasks,
        unix_time_ms().unwrap(),
        &crate::control::DashboardProbeConfig::default(),
    )
    .unwrap();
    assert_eq!(preview[0]["id"], second.id);
}

#[test]
fn dashboard_probe_preview_honors_history_task_selection_and_row_limit() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let mut task = ProbeDefinition {
        id: String::new(),
        name: "carrier".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "private-probe.example:80".into(),
        interval_seconds: 30,
        timeout_seconds: 5,
        enabled: true,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let db = storage.connection().unwrap();
    db.execute(
        "INSERT INTO probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success) VALUES(?1,?2,'older',?3,?3,30,1)",
        rusqlite::params![node.node_id, task.id, i64::try_from(now - 5_400_000).unwrap()],
    ).unwrap();
    let other = ProbeDefinition {
        id: uuid::Uuid::new_v4().to_string(),
        name: "other".into(),
        ..task.clone()
    };
    let configured = crate::control::DashboardProbeConfig {
        hours: 2,
        row_count: 2,
        tasks_by_node: std::collections::HashMap::from([(
            node.node_id.clone(),
            vec![other.id.clone(), task.id.clone()],
        )]),
    };
    let custom = single_node_probes(
        &db,
        &node.node_id,
        &[task.clone(), other.clone()],
        now,
        &configured,
    )
    .unwrap();
    assert_eq!(custom.len(), 2);
    assert_eq!(custom[0]["id"], other.id);
    assert_eq!(custom[0]["samples"], 0);
    assert!(custom[0]["avg_latency_ms"].is_null());
    assert!(custom[0]["loss_percent"].is_null());
    assert_eq!(custom[1]["id"], task.id);
    assert_eq!(custom[1]["points"].as_array().unwrap().len(), 10);
    assert_eq!(custom[1]["points"][2]["bucket"], 2);
    assert_eq!(custom[1]["points"][2]["latency"], 30.0);
    let eight_tasks = (0..8)
        .map(|index| ProbeDefinition {
            id: uuid::Uuid::new_v4().to_string(),
            name: format!("task-{index}"),
            ..task.clone()
        })
        .collect::<Vec<_>>();
    let eight_rows = crate::control::DashboardProbeConfig {
        row_count: 8,
        ..Default::default()
    };
    assert_eq!(
        single_node_probes(&db, &node.node_id, &eight_tasks, now, &eight_rows)
            .unwrap()
            .len(),
        8
    );
}

#[test]
fn dashboard_probe_theme_limits_match_retention_and_eight_rows() {
    let node = uuid::Uuid::new_v4().to_string();
    assert_eq!(crate::control::DashboardProbeConfig::default().row_count, 6);
    assert_eq!(
        crate::control::DashboardProbeConfig::from_theme(&serde_json::json!({}), 7).row_count,
        6
    );
    let settings = serde_json::json!({
        "homePingHistoryHours": 168,
        "homePingRowCount": 99,
        "homePingTasksByNode": { (node.clone()): ["task-8", "task-8", "task-1"] }
    });
    let config = crate::control::DashboardProbeConfig::from_theme(&settings, 1);
    assert_eq!(config.hours, 24);
    assert_eq!(config.row_count, 8);
    assert_eq!(
        config.tasks_by_node[&node],
        vec!["task-8".to_owned(), "task-1".to_owned()]
    );
}

#[test]
fn migration_from_released_schema_creates_backup_and_privacy_default() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("senlun.db");
    // Build the complete released v2 baseline with the same historical migration.
    let mut db = rusqlite::Connection::open(&path).unwrap();
    crate::storage::create_schema_v2(&mut db).unwrap();
    drop(db);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let storage = Storage::open(&path, 64 * 1024 * 1024).unwrap();
    assert!(storage.settings().unwrap().private_site);
    let db = storage.connection().unwrap();
    assert_eq!(
        db.query_row::<i64, _, _>("PRAGMA user_version", [], |r| r.get(0))
            .unwrap(),
        crate::storage::SCHEMA_VERSION
    );
    assert!(
        directory
            .path()
            .read_dir()
            .unwrap()
            .filter_map(Result::ok)
            .any(|f| f.file_name().to_string_lossy().contains("backup"))
    );
}

#[test]
fn configuration_errors_cannot_create_arbitrary_probe_commands() {
    let (_dir, storage, node) = fixture();
    assert!(serde_json::from_value::<ProbeDefinition>(json!({"name":"shell","kind":"exec","target":"sh","interval_seconds":5,"timeout_seconds":1,"enabled":true,"node_ids":[]})).is_err());
    let mut task = ProbeDefinition {
        id: String::new(),
        name: "invalid".into(),
        weight: 0,
        kind: ProbeKind::Icmp,
        target: "-c 1 example.test".into(),
        interval_seconds: 5,
        timeout_seconds: 1,
        enabled: true,
        node_ids: vec![node.node_id],
    };
    assert!(storage.save_probe(&mut task).is_err());
    task.kind = ProbeKind::Tcp;
    task.target = "localhost:0".into();
    assert!(storage.save_probe(&mut task).is_err());
    task.kind = ProbeKind::Http;
    task.target = "https://secret:password@example.test/".into();
    assert!(storage.save_probe(&mut task).is_err());
}

#[test]
fn emerald_header_mode_defaults_for_existing_settings_and_rejects_unknown_modes() {
    let old_settings = serde_json::json!({
        "site_name": "Senlun",
        "private_site": true,
        "agent_interval_seconds": 3
    });
    let settings: crate::control::Settings = serde_json::from_value(old_settings).unwrap();
    assert_eq!(
        serde_json::to_value(settings.earth_view_mode).unwrap(),
        serde_json::json!("earth")
    );
    for mode in ["earth", "earth-stop", "maps", "cards", "hide"] {
        let settings: crate::control::Settings = serde_json::from_value(serde_json::json!({
            "earth_view_mode": mode
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(settings.earth_view_mode).unwrap(),
            serde_json::json!(mode)
        );
    }
    assert!(
        serde_json::from_value::<crate::control::Settings>(serde_json::json!({
            "earth_view_mode": "unsupported"
        }))
        .is_err()
    );
}

#[test]
fn slow_reporting_extends_the_offline_window_consistently() {
    let (_dir, storage, _node) = fixture();
    storage
        .save_settings(&crate::control::Settings {
            site_name: "Senlun".into(),
            private_site: true,
            agent_interval_seconds: 300,
            ip_info_enabled: false,
            daily_exchange_rates: false,
            earth_view_mode: crate::control::EarthViewMode::Earth,
        })
        .unwrap();
    let db = storage.connection().unwrap();
    assert_eq!(
        crate::control::effective_offline_ms(&db, 90_000).unwrap(),
        900_000
    );
    assert_eq!(
        crate::control::effective_offline_ms(&db, 1_000_000).unwrap(),
        1_000_000
    );
}

#[test]
fn deleting_the_last_assigned_node_never_turns_a_task_into_global_monitoring() {
    let (_dir, storage, node) = fixture();
    let mut probe = ProbeDefinition {
        id: String::new(),
        name: "scoped".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "127.0.0.1:8080".into(),
        interval_seconds: 5,
        timeout_seconds: 1,
        enabled: true,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut probe).unwrap();
    let mut channel = crate::control::Channel {
        id: String::new(),
        name: "disabled".into(),
        kind: "webhook".into(),
        url: "https://example.invalid/".into(),
        enabled: false,
    };
    storage.save_channel(&mut channel).unwrap();
    let mut rule = crate::control::AlertRule {
        id: String::new(),
        name: "scoped rule".into(),
        node_ids: vec![node.node_id.clone()],
        metric: "offline".into(),
        threshold: 0.0,
        duration_seconds: 0,
        cooldown_seconds: 60,
        channel_ids: vec![channel.id.clone()],
        enabled: true,
    };
    storage.save_alert_rule(&mut rule).unwrap();
    storage
        .delete_node(&node.node_id, unix_time_ms().unwrap())
        .unwrap();
    let state = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(state["probes"][0]["enabled"], false);
    assert_eq!(state["alert_rules"][0]["enabled"], false);
    storage
        .delete_monitoring_config("channels", &channel.id)
        .unwrap();
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["alert_rules"][0]["channel_ids"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn public_remark_allows_newlines_and_rejects_other_control_characters() {
    let (_dir, storage, node) = fixture();
    let base = || crate::control::NodeOptions {
        id: node.node_id.clone(),
        name: "remark-node".into(),
        currency: "USD".into(),
        traffic_limit_type: "sum".into(),
        traffic_reset_day: 1,
        ..crate::control::NodeOptions::default()
    };

    let mut multiline = base();
    multiline.public_remark = "line one\r\nline two\nline three".into();
    storage
        .save_node_options(&node.node_id, &mut multiline)
        .unwrap();
    assert_eq!(multiline.public_remark, "line one\nline two\nline three");
    let state = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(
        state["nodes"][0]["public_remark"],
        "line one\nline two\nline three"
    );

    let oversized = "x".repeat(2049);
    for invalid in [
        "bare\rcarriage",
        "double\r\r\nreturn",
        "has\ttab",
        "has\0nul",
        "ansi\x1b[31m",
        "c1\u{0085}nel",
        oversized.as_str(),
    ] {
        let mut rejected = base();
        rejected.public_remark = invalid.into();
        assert!(
            storage
                .save_node_options(&node.node_id, &mut rejected)
                .is_err(),
            "remark must reject {invalid:?}"
        );
    }
}

#[test]
fn revoked_node_can_be_manually_removed_from_probe_and_alert_rule() {
    let (_dir, storage, first) = fixture();
    let now = unix_time_ms().unwrap();
    let secret = storage.create_enrollment(600, now).unwrap();
    let second = storage
        .enroll(
            &senlun_protocol::EnrollmentRequest {
                protocol_version: senlun_protocol::PROTOCOL_VERSION,
                node_name: "second-node".into(),
                agent_version: "test".into(),
                region: "SG".into(),
                group: String::new(),
            },
            &crate::storage::hash_token(&secret.token),
            100,
            now,
        )
        .unwrap();

    let mut probe = ProbeDefinition {
        id: String::new(),
        name: "multi-node-probe".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "127.0.0.1:8080".into(),
        interval_seconds: 5,
        timeout_seconds: 1,
        enabled: true,
        node_ids: vec![first.node_id.clone(), second.node_id.clone()],
    };
    storage.save_probe(&mut probe).unwrap();

    let mut rule = crate::control::AlertRule {
        id: String::new(),
        name: "single-node-rule".into(),
        node_ids: vec![first.node_id.clone()],
        metric: "offline".into(),
        threshold: 0.0,
        duration_seconds: 0,
        cooldown_seconds: 60,
        channel_ids: Vec::new(),
        enabled: true,
    };
    storage.save_alert_rule(&mut rule).unwrap();

    storage.revoke_node(&first.node_id, now + 1_000).unwrap();

    // Still referencing the revoked node fails validation until removed.
    assert!(storage.save_probe(&mut probe).is_err());
    assert!(storage.save_alert_rule(&mut rule).is_err());

    // Removing the revoked node from the probe preserves the remaining active node.
    probe.node_ids.retain(|id| id != &first.node_id);
    storage.save_probe(&mut probe).unwrap();

    // Removing the sole revoked node while disabling the rule saves without widening.
    rule.node_ids.clear();
    rule.enabled = false;
    storage.save_alert_rule(&mut rule).unwrap();

    let state = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(state["probes"][0]["node_ids"], json!([second.node_id]));
    assert_eq!(state["alert_rules"][0]["node_ids"], json!([]));
    assert_eq!(state["alert_rules"][0]["enabled"], false);
}

fn single_node_probes(
    db: &rusqlite::Connection,
    node: &str,
    tasks: &[ProbeDefinition],
    now: u64,
    config: &crate::control::DashboardProbeConfig,
) -> Result<Vec<serde_json::Value>, StorageError> {
    let nodes = std::iter::once(node);
    let mut probes =
        crate::control::dashboard_probes(db, nodes, tasks, now, config, DashboardView::Full)?;
    Ok(probes.remove(node).unwrap())
}

#[test]
fn batched_probe_windows_keep_node_task_and_bucket_boundaries_separate() {
    let (_dir, storage, node) = fixture();
    let db = storage.connection().unwrap();
    let start = 3_600_000;
    let width = 360_000;
    let now = start + 10 * width;
    let first = ProbeDefinition {
        id: "first".into(),
        name: "First".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "localhost:80".into(),
        interval_seconds: 60,
        timeout_seconds: 1,
        enabled: true,
        node_ids: vec![],
    };
    let second = ProbeDefinition {
        id: "second".into(),
        ..first.clone()
    };
    let insert = |id: &str, task: &str, at: u64| {
        db.execute("INSERT INTO hot.probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
            VALUES(?1,?2,?3,?4,?4,10,1)",rusqlite::params![id,task,format!("{task}-{at}"),i64::try_from(at).unwrap()]).unwrap();
    };
    for i in 0..10 {
        insert(&node.node_id, "first", start + i * width + 1);
        insert(&node.node_id, "first", start + (i + 1) * width);
    }
    insert("other", "second", now);
    let result = crate::control::dashboard_probes(
        &db,
        [node.node_id.as_str(), "other"].into_iter(),
        &[first, second],
        now,
        &crate::control::DashboardProbeConfig::default(),
        DashboardView::Full,
    )
    .unwrap();
    let previews = &result[node.node_id.as_str()];
    assert_eq!(previews[0]["samples"], 20);
    for point in previews[0]["points"].as_array().unwrap() {
        assert_eq!(point["samples"], 2);
    }
    assert_eq!(previews[1]["samples"], 0);
    assert_eq!(result["other"][0]["samples"], 0);
    assert_eq!(result["other"][1]["samples"], 1);
    assert!(result["other"][1]["hour_loss_percent"].is_null());
}

#[test]
fn empty_dashboard_probe_selection_needs_no_probe_tables() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let result = crate::control::dashboard_probes(
        &db,
        ["a", "b"].into_iter(),
        &[],
        123,
        &crate::control::DashboardProbeConfig::default(),
        DashboardView::Full,
    )
    .unwrap();
    assert_eq!(result["a"], [] as [serde_json::Value; 0]);
    assert_eq!(result["b"], [] as [serde_json::Value; 0]);
}

fn seed_collector_checks(storage: &Storage, first: &str, second: &str) {
    let db = storage.connection().unwrap();
    for (prefix, version) in [("return_route", "test"), ("ip_unlock", "old")] {
        db.execute(
            &format!("INSERT INTO {prefix}_collectors VALUES(?1,?2,1)"),
            [first, version],
        )
        .unwrap();
        for (family, state, expires) in [(6, "failed", 0), (4, "running", 1)] {
            let sql = format!(
                "INSERT INTO {prefix}_checks
                 VALUES(?1,?2,?3,'addr',?4,'collector_error',10,11,12,?5)"
            );
            db.execute(
                &sql,
                rusqlite::params![first, family, family.to_string(), state, expires],
            )
            .unwrap();
        }
    }
    db.execute(
        "INSERT INTO ip_unlock_checks
         VALUES(?1,6,'active','addr','pending','',15,0,0,?2)",
        rusqlite::params![second, i64::MAX],
    )
    .unwrap();
}

#[test]
fn dashboard_batches_keep_family_order_leases_and_version_scoped_capabilities() {
    let (_dir, storage, first) = fixture();
    let second = enroll_node(&storage);
    let hidden = enroll_node(&storage);
    let now = unix_time_ms().unwrap();
    for node in [&first, &second, &hidden] {
        let options = NodeOptions {
            name: "collector".into(),
            hidden: node.node_id == hidden.node_id,
            traffic_reset_day: if node.node_id == first.node_id { 1 } else { 15 },
            traffic_limit_bytes: 100,
            ..NodeOptions::default()
        };
        let db = storage.connection().unwrap();
        db.execute(
            "INSERT OR REPLACE INTO node_options(node_id,data) VALUES(?1,?2)",
            rusqlite::params![node.node_id, json!(options).to_string()],
        )
        .unwrap();
        let cycle = crate::control::period_start(now, options.traffic_reset_day);
        db.execute(
            "INSERT INTO metrics.traffic_periods VALUES(?1,?2,100,100,30,20)",
            rusqlite::params![node.node_id, crate::control::integer(cycle)],
        )
        .unwrap();
    }
    seed_collector_checks(&storage, &first.node_id, &second.node_id);
    let config = crate::control::DashboardProbeConfig::default();
    let projection = storage
        .emerald_dashboard(60, 100, &config, None, DashboardView::Full)
        .unwrap();
    assert_eq!(projection.clients.len(), 2);
    assert!(!projection.clients.contains_key(&hidden.node_id));
    let client = &projection.clients[&first.node_id];
    assert_eq!(client["selected_traffic"]["used_bytes"], 50);
    assert_eq!(client["return_route_capability"], "ready");
    assert_eq!(client["ip_unlock_capability"], "upgrade_required");
    let second_client = &projection.clients[&second.node_id];
    assert_eq!(second_client["selected_traffic"]["used_bytes"], 50);
    for prefix in ["return_route", "ip_unlock"] {
        let key = format!("{prefix}_checks");
        let expected = json!([
            {
                "family": 4, "state": "failed", "error": "timeout",
                "created_at_unix_ms": 10, "finished_at_unix_ms": 12
            },
            {
                "family": 6, "state": "failed", "error": "collector_error",
                "created_at_unix_ms": 10, "finished_at_unix_ms": 12
            }
        ]);
        assert_eq!(client[&key], expected);
    }
    assert_eq!(second_client["return_route_checks"], json!([]));
    assert_eq!(
        second_client["ip_unlock_checks"],
        json!([{
            "family": 6, "state": "pending", "error": "",
            "created_at_unix_ms": 15, "finished_at_unix_ms": 0
        }])
    );
    for node in [&first, &second] {
        let ids = std::slice::from_ref(&node.node_id);
        let singleton = storage
            .emerald_clients(60, 100, &config, Some(ids))
            .unwrap();
        assert_eq!(singleton.clients.len(), 1);
        assert_eq!(
            singleton.clients[&node.node_id],
            projection.clients[&node.node_id]
        );
        assert_eq!(
            projection.clients[&node.node_id]["selected_traffic"],
            json!(local_traffic(&storage, &node.node_id, now))
        );
    }
}

#[test]
fn batched_local_traffic_uses_each_nodes_schedule_at_rollover() {
    let (_dir, storage, first) = fixture();
    let second = enroll_node(&storage);
    let now = utc_midnight(2026, time::Month::September, 15);
    let options = |day| NodeOptions {
        traffic_limit_bytes: 100,
        traffic_reset_day: day,
        ..NodeOptions::default()
    };
    let first_options = options(1);
    let second_options = options(15);
    let nodes = [
        (first.node_id.as_str(), Some(&first_options)),
        (second.node_id.as_str(), Some(&second_options)),
    ];
    let db = storage.connection().unwrap();
    for (node, opts) in nodes {
        let cycle = crate::control::period_start(now - 1, crate::control::reset_day(opts));
        db.execute(
            "INSERT INTO metrics.traffic_periods VALUES(?1,?2,60,30,60,30)",
            rusqlite::params![node, crate::control::integer(cycle)],
        )
        .unwrap();
    }
    let ids = nodes.iter().map(|(id, _)| *id);
    let mut batch = crate::control::TrafficBatch::load(&db, ids).unwrap();
    for ((node, opts), used) in nodes.into_iter().zip([90, 0]) {
        let selected = batch.take(node, opts, now).selected;
        assert_eq!(selected.used_bytes, Some(used));
        let scalar = crate::control::selected_traffic(&db, node, opts, now).unwrap();
        assert_eq!(json!(selected), json!(scalar));
    }
}
