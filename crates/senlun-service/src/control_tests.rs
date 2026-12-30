use crate::{
    control::{NodeOptions, ProbeDefinition},
    storage::{Storage, StorageError, unix_time_ms},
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
    let current = admin_state(&storage);
    assert_eq!(current["nodes"][0]["selected_traffic"]["up_bytes"], 100);
    assert_eq!(current["nodes"][0]["selected_traffic"]["down_bytes"], 200);
    storage.reset_traffic(&node.node_id).unwrap();
    storage
        .ingest(&token_hash, &sample(now + 4000, 1150, 2300), now + 4000)
        .unwrap();
    assert_eq!(
        admin_state(&storage)["nodes"][0]["selected_traffic"]["up_bytes"],
        50
    );
    storage
        .ingest(&token_hash, &sample(now + 6000, 20, 30), now + 6000)
        .unwrap();
    assert_eq!(
        admin_state(&storage)["nodes"][0]["selected_traffic"]["up_bytes"],
        50
    );
    let history = storage.history(&node.node_id, 1, 100, now + 7000).unwrap();
    assert_eq!(history.records[0]["connections"], 5);
    assert_eq!(history.records[0]["connections_udp"], 3);
    assert_eq!(history.records[0]["gpu"], 20.0);
    let aggregate = storage.history(&node.node_id, 1, 1, now + 7000).unwrap();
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
        counter_epoch: None,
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
    let state = admin_state(&storage);
    assert_eq!(state["nodes"][0]["selected_traffic"]["up_bytes"], 600);
    assert_eq!(state["nodes"][0]["selected_traffic"]["down_bytes"], 1000);
    storage
        .ingest(&hash, &sample(now + 2000, 1150, 2300), now + 2000)
        .unwrap();
    assert_eq!(
        admin_state(&storage)["nodes"][0]["selected_traffic"]["up_bytes"],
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
        admin_state(&storage)["nodes"][0]["selected_traffic"]["up_bytes"],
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
    let current = admin_state(&storage);
    assert_eq!(current["nodes"][0]["selected_traffic"]["up_bytes"], 150);
    assert_eq!(current["nodes"][0]["selected_traffic"]["down_bytes"], 300);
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
    let metrics_db = storage.metrics_reader().unwrap();
    let (raw_up, raw_down): (i64, i64) = metrics_db
        .query_row(
            "SELECT last_raw_up,last_raw_down FROM traffic_periods WHERE node_id=?1",
            [&node.node_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((raw_up, raw_down), (1150, 2300));
    let history_count: i64 = metrics_db
        .query_row(
            "SELECT COUNT(*) FROM hot_snapshots WHERE node_id=?1",
            [&node.node_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(history_count, 3);
    drop(metrics_db);
    let main_db = storage.main_reader().unwrap();
    let options_count: i64 = main_db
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
            "pruned-audit" => input.baseline.audit_cursor = "c1:999999:0:0:0:0".into(),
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
    storage.main_writer_raw().unwrap().execute_batch("CREATE TEMP TRIGGER fail_correction_audit BEFORE INSERT ON main.audit_events WHEN NEW.action='node.traffic.correct' BEGIN SELECT RAISE(ABORT,'synthetic audit failure'); END;").unwrap();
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

fn admin_state(storage: &Storage) -> serde_json::Value {
    storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap()
}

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
        scope_mode: None,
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
    let state = admin_state(&storage);
    assert!(state["nodes"][0]["estimated_expiry_unix_ms"].is_null());
    assert_eq!(state["incidents"][0]["status"], "firing");

    let now = expiry + 3000;
    storage.ingest(&token, &sample(now, 0, 0), now).unwrap();
    storage.evaluate_alerts(now, 90_000).unwrap();
    storage.evaluate_alerts(now + 1000, 90_000).unwrap();
    let state = admin_state(&storage);
    assert_eq!(state["nodes"][0]["expired_at_unix_ms"], expiry);
    assert_eq!(state["nodes"][0]["estimated_expiry_unix_ms"], expected);
    assert_eq!(state["incidents"][0]["status"], "resolved");
    let dashboard = storage.dashboard_projection(90, 100, None).unwrap();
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
    assert_eq!(admin_state(&storage)["incidents"][0]["status"], "firing");

    let manual = utc_midnight(2028, March, 1);
    options.expired_at_unix_ms = Some(manual);
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    assert_eq!(options.effective_expiry(), Some(manual));
    assert_eq!(options.estimated_expiry_unix_ms, None);
}

#[test]
fn expiry_extension_skips_auto_renewal_flags_offline_reports_and_missed_cycles() {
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
    assert!(admin_state(&storage)["nodes"][0]["estimated_expiry_unix_ms"].is_null());

    options.auto_extend_expiry = Some(true);
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    storage
        .evaluate_alerts(first_report + 120_000, 90_000)
        .unwrap();
    assert!(admin_state(&storage)["nodes"][0]["estimated_expiry_unix_ms"].is_null());

    let late = utc_midnight(2028, March, 1);
    storage.ingest(&token, &sample(late, 0, 0), late).unwrap();
    storage.evaluate_alerts(late, 90_000).unwrap();
    assert!(admin_state(&storage)["nodes"][0]["estimated_expiry_unix_ms"].is_null());

    // Renewal also runs with no expiry alert rules configured.
    options.expired_at_unix_ms = Some(late);
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    let fresh = late + 3_000;
    storage.ingest(&token, &sample(fresh, 0, 0), fresh).unwrap();
    storage.evaluate_alerts(fresh, 90_000).unwrap();
    assert_eq!(
        admin_state(&storage)["nodes"][0]["estimated_expiry_unix_ms"],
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
    let main_r = storage.main_reader().unwrap();
    let metrics_r = storage.metrics_reader().unwrap();
    let options = crate::control::options_or_none(&main_r, id).unwrap();
    crate::control::selected_traffic(&main_r, &metrics_r, id, options.as_ref(), now).unwrap()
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
    let before: (i64, i64, i64, i64, i64) = storage.metrics_reader().unwrap().query_row(
        "SELECT cycle_start_ms,last_raw_up,last_raw_down,accumulated_up,accumulated_down FROM traffic_periods WHERE node_id=?1",
        [&node.node_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    ).unwrap();
    let samples_before: i64 = storage
        .metrics_reader()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM hot_snapshots WHERE node_id=?1",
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
    let state = admin_state(&storage);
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
    let after: (i64, i64, i64, i64, i64) = storage.metrics_reader().unwrap().query_row(
        "SELECT cycle_start_ms,last_raw_up,last_raw_down,accumulated_up,accumulated_down FROM traffic_periods WHERE node_id=?1",
        [&node.node_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    ).unwrap();
    let samples_after: i64 = storage
        .metrics_reader()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM hot_snapshots WHERE node_id=?1",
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

    // Seed a pending reset-day transition directly in persisted node options.
    storage
        .main_writer_raw()
        .unwrap()
        .execute(
            "INSERT INTO node_options(
                 node_id,display_name,currency,traffic_limit_bytes,traffic_limit_type,
                 traffic_reset_day,traffic_reset_prev_day,traffic_reset_effective_at_ms,
                 updated_at_ms
             ) VALUES(?1,'example','USD',1000,'sum',29,1,?2,1)",
            rusqlite::params![node.node_id, crate::control::integer(new_boundary)],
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
    let visible = storage.dashboard_projection(90, 100, None).unwrap();
    assert_eq!(visible.clients[&node.node_id]["name"], "managed-name");
    assert_eq!(visible.clients[&node.node_id]["price"], 5.0);
    options.hidden = true;
    storage
        .save_node_options(&node.node_id, &mut options)
        .unwrap();
    assert!(
        storage
            .dashboard_projection(90, 100, None)
            .unwrap()
            .dashboard()["clients"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    let now = unix_time_ms().unwrap();
    assert!(matches!(
        storage.history(&node.node_id, 1, 10, now),
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        storage.probe_history(&node.node_id, 1, crate::DEFAULT_RETENTION_DAYS, now),
        Err(StorageError::NotFound)
    ));
    assert_eq!(admin_state(&storage)["nodes"].as_array().unwrap().len(), 1);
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
        scope_mode: None,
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
        .probe_history(&node.node_id, 1, crate::DEFAULT_RETENTION_DAYS, now + 200)
        .unwrap();
    assert_eq!(history["records"].as_array().unwrap().len(), 2);
    assert_eq!(history["summary"][0]["samples"], 2);
    assert_eq!(history["summary"][0]["loss_percent"], 0.0);
    assert_eq!(history["summary"][0]["avg_latency_ms"], 1.0);
    assert!(history["tasks"][0].get("target").is_none());
    let long_retention = storage
        .probe_history(&node.node_id, 10_000, 400, now + 200)
        .unwrap();
    assert_eq!(
        long_retention["range_start_unix_ms"],
        (now + 200) - 400 * 24 * 3_600_000
    );
    let later = now + 2 * 3_600_000;
    assert_eq!(
        storage
            .probe_history(&node.node_id, 1, crate::DEFAULT_RETENTION_DAYS, later)
            .unwrap()["summary"],
        json!([])
    );
    assert_eq!(
        storage
            .probe_history(&node.node_id, 3, crate::DEFAULT_RETENTION_DAYS, later)
            .unwrap()["summary"][0]["samples"],
        2
    );
    storage.revoke_node(&node.node_id, now + 1000).unwrap();
    assert!(matches!(
        storage.probe_history(&node.node_id, 1, crate::DEFAULT_RETENTION_DAYS, now + 1000),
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
        scope_mode: None,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let now = unix_time_ms().unwrap();
    {
        let mut db = storage.metrics_writer_raw().unwrap();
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
                "INSERT INTO hot_probe_results (node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success,error) VALUES (?1,?2,?3,?4,?4,?5,?6,NULL)",
                rusqlite::params![node.node_id, task.id, index.to_string(), i64::try_from(now).unwrap() - 3_003_000 + index * 3_000, latency, latency.is_some()],
            ).unwrap();
        }
        tx.commit().unwrap();
    }
    storage.flush_monitoring(now, false).unwrap();
    let history = storage
        .probe_history(&node.node_id, 1, crate::DEFAULT_RETENTION_DAYS, now)
        .unwrap();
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
        scope_mode: None,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let db = storage.metrics_writer_raw().unwrap();
    for i in 0..25_i64 {
        db.execute(
            "INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
             VALUES(?1,?2,?3,?4,?4,?5,?6)",
            rusqlite::params![node.node_id, task.id, format!("point-{i}"), i64::try_from(now).unwrap() - 25000 + i * 1000, if i == 24 { None } else { Some(20.0) }, i != 24],
        ).unwrap();
    }
    // Exclude samples at the left boundary and in the future from the hour.
    for (id, time) in [("outside-hour", now - 3_600_000), ("future", now + 1)] {
        db.execute(
            "INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success) VALUES(?1,?2,?3,?4,?4,NULL,0)",
            rusqlite::params![node.node_id, task.id, id, i64::try_from(time).unwrap()],
        ).unwrap();
    }
    let tasks = vec![task.clone(); 8];
    let preview = single_node_probes(&db, &node.node_id, &tasks, now).unwrap();
    assert_eq!(preview.len(), 6);
    assert_eq!(preview[0]["points"].as_array().unwrap().len(), 10);
    assert_eq!(preview[0]["kind"], "tcp");
    assert_eq!(preview[0]["samples"], 25);
    assert_eq!(preview[0]["avg_latency_ms"], 20.0);
    assert_eq!(preview[0]["loss_percent"], 4.0);
    assert_eq!(preview[0]["points"][0], json!([null, 0.0, 0]));
    assert_eq!(preview[0]["points"][9], json!([20.0, 4.0, 25]));
    assert!(preview[0].get("target").is_none());
    assert!(preview[0].get("node_ids").is_none());
    task.enabled = false;
    assert_eq!(
        single_node_probes(&db, &node.node_id, &[task.clone()], now)
            .unwrap()
            .len(),
        0
    );
    task.enabled = true;
    task.node_ids = vec!["another-node".into()];
    assert_eq!(
        single_node_probes(&db, &node.node_id, &[task], now)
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
        scope_mode: None,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let db = storage.metrics_writer_raw().unwrap();
    for index in 0..12 {
        db.execute(
            "INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
             VALUES(?1,?2,?3,?4,?4,100,1)",
            rusqlite::params![node.node_id, task.id, format!("early-{index}"), i64::try_from(now - 3_500_000 + index * 1000).unwrap()],
        ).unwrap();
    }
    db.execute(
        "INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
         VALUES(?1,?2,'late',?3,?3,200,1)",
        rusqlite::params![node.node_id, task.id, i64::try_from(now - 1000).unwrap()],
    ).unwrap();
    let preview = single_node_probes(&db, &node.node_id, &[task], now).unwrap();
    assert_eq!(preview[0]["samples"], 13);
    assert!((preview[0]["avg_latency_ms"].as_f64().unwrap() - 1400.0 / 13.0).abs() < 0.001);
    assert_eq!(preview[0]["loss_percent"], 0.0);
    assert_eq!(preview[0]["points"][0][0], 100.0);
    assert_eq!(preview[0]["points"][9][0], 200.0);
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
        scope_mode: None,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut first).unwrap();
    let mut without_weight = serde_json::to_value(&first).unwrap();
    without_weight.as_object_mut().unwrap().remove("weight");
    let restored: ProbeDefinition = serde_json::from_value(without_weight).unwrap();
    assert_eq!(restored.weight, 0);
    let mut second = ProbeDefinition {
        id: String::new(),
        name: "a-second".into(),
        ..first.clone()
    };
    storage.save_probe(&mut second).unwrap();

    let admin = admin_state(&storage);
    assert_eq!(admin["probes"][0]["id"], first.id);
    assert_eq!(admin["probes"][1]["id"], second.id);

    let main_r = storage.main_reader().unwrap();
    let metrics_r = storage.metrics_reader().unwrap();
    let tasks = crate::control::list_probe_tasks(&main_r).unwrap();
    let preview =
        single_node_probes(&metrics_r, &node.node_id, &tasks, unix_time_ms().unwrap()).unwrap();
    assert_eq!(preview[0]["id"], first.id);
    assert_eq!(preview[1]["id"], second.id);
    drop(metrics_r);
    drop(main_r);

    second.weight = 100_001;
    assert!(storage.save_probe(&mut second).is_err());
    second.weight = -1;
    storage.save_probe(&mut second).unwrap();
    let admin = admin_state(&storage);
    assert_eq!(admin["probes"][0]["id"], second.id);
    assert_eq!(admin["probes"][0]["weight"], -1);
    let main_r = storage.main_reader().unwrap();
    let metrics_r = storage.metrics_reader().unwrap();
    let tasks = crate::control::list_probe_tasks(&main_r).unwrap();
    let preview =
        single_node_probes(&metrics_r, &node.node_id, &tasks, unix_time_ms().unwrap()).unwrap();
    assert_eq!(preview[0]["id"], second.id);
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
        scope_mode: None,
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
fn slow_reporting_extends_the_offline_window_consistently() {
    let (_dir, storage, _node) = fixture();
    storage
        .save_settings(&crate::control::Settings {
            site_name: "Senlun".into(),
            private_site: true,
            agent_interval_seconds: 300,
            ip_info_enabled: false,
            daily_exchange_rates: false,
            earth_view_mode: crate::control::EarthViewMode::Maps,
        })
        .unwrap();
    let db = storage.main_reader().unwrap();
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
        scope_mode: None,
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
        scope_mode: None,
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
    let state = admin_state(&storage);
    assert_eq!(state["probes"][0]["enabled"], false);
    assert_eq!(state["alert_rules"][0]["enabled"], false);
    storage
        .delete_monitoring_config("channels", &channel.id)
        .unwrap();
    assert_eq!(
        admin_state(&storage)["alert_rules"][0]["channel_ids"]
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
    let state = admin_state(&storage);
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
        scope_mode: None,
        node_ids: vec![first.node_id.clone(), second.node_id.clone()],
    };
    storage.save_probe(&mut probe).unwrap();

    let mut rule = crate::control::AlertRule {
        id: String::new(),
        name: "single-node-rule".into(),
        scope_mode: None,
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

    let state = admin_state(&storage);
    assert_eq!(state["probes"][0]["node_ids"], json!([second.node_id]));
    assert_eq!(state["alert_rules"][0]["node_ids"], json!([]));
    assert_eq!(state["alert_rules"][0]["enabled"], false);
}

fn single_node_probes(
    db: &rusqlite::Connection,
    node: &str,
    tasks: &[ProbeDefinition],
    now: u64,
) -> Result<Vec<serde_json::Value>, StorageError> {
    let nodes = std::iter::once(node);
    let mut probes = crate::control::dashboard_probes(db, nodes, tasks, now)?;
    Ok(probes.remove(node).unwrap())
}

#[test]
fn batched_probe_windows_keep_node_task_and_bucket_boundaries_separate() {
    let (_dir, storage, node) = fixture();
    let other_node = Uuid::new_v4().to_string();
    let first_id = Uuid::new_v4().to_string();
    let second_id = Uuid::new_v4().to_string();
    let db = storage.metrics_writer_raw().unwrap();
    let start = 3_600_000;
    let width = 360_000;
    let now = start + 10 * width;
    let first = ProbeDefinition {
        id: first_id.clone(),
        name: "First".into(),
        weight: 0,
        kind: ProbeKind::Tcp,
        target: "localhost:80".into(),
        interval_seconds: 60,
        timeout_seconds: 1,
        enabled: true,
        scope_mode: None,
        node_ids: vec![],
    };
    let second = ProbeDefinition {
        id: second_id.clone(),
        ..first.clone()
    };
    let insert = |id: &str, task: &str, at: u64| {
        db.execute("INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
            VALUES(?1,?2,?3,?4,?4,10,1)",rusqlite::params![id,task,format!("{task}-{at}"),i64::try_from(at).unwrap()]).unwrap();
    };
    for i in 0..10 {
        insert(&node.node_id, &first_id, start + i * width + 1);
        insert(&node.node_id, &first_id, start + (i + 1) * width);
    }
    insert(&other_node, &second_id, now);
    let result = crate::control::dashboard_probes(
        &db,
        [node.node_id.as_str(), other_node.as_str()].into_iter(),
        &[first, second],
        now,
    )
    .unwrap();
    let previews = &result[node.node_id.as_str()];
    assert_eq!(previews[0]["samples"], 20);
    for point in previews[0]["points"].as_array().unwrap() {
        assert_eq!(point[2], 2);
    }
    assert_eq!(previews[1]["samples"], 0);
    assert_eq!(result[other_node.as_str()][0]["samples"], 0);
    assert_eq!(result[other_node.as_str()][1]["samples"], 1);
    assert_eq!(result[other_node.as_str()][1]["loss_percent"], 0.0);
}

#[test]
fn empty_dashboard_probe_selection_needs_no_probe_tables() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let result = crate::control::dashboard_probes(&db, ["a", "b"].into_iter(), &[], 123).unwrap();
    assert_eq!(result["a"], [] as [serde_json::Value; 0]);
    assert_eq!(result["b"], [] as [serde_json::Value; 0]);
}

fn seed_collector_checks(storage: &Storage, first: &str, second: &str) {
    let db = storage.main_writer_raw().unwrap();
    for (node, version) in [(first, "old"), (second, "test")] {
        db.execute(
            "INSERT INTO ip_unlock_collectors(node_id,agent_version,available,updated_at_ms) VALUES(?1,?2,1,1)",
            [node, version],
        )
        .unwrap();
    }
    for (family, state, expires) in [(6, "failed", 0), (4, "running", 1)] {
        db.execute(
            "INSERT INTO ip_unlock_checks(node_id,family,id,address,state,error,created_at_ms,started_at_ms,finished_at_ms,expires_at_ms)
             VALUES(?1,?2,?3,'1.1.1.1',?4,'collector_error',10,11,12,?5)",
            rusqlite::params![first, family, Uuid::new_v4().to_string(), state, expires],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO ip_unlock_checks(node_id,family,id,address,state,error,created_at_ms,started_at_ms,finished_at_ms,expires_at_ms)
         VALUES(?1,6,?2,'2001:db8::1','pending','',15,0,0,?3)",
        rusqlite::params![second, Uuid::new_v4().to_string(), i64::MAX],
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
        let reset_day = if node.node_id == first.node_id { 1 } else { 15 };
        storage
            .main_writer_raw()
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO node_options(
                     node_id,display_name,hidden,traffic_reset_day,traffic_limit_bytes,updated_at_ms
                 ) VALUES(?1,'collector',?2,?3,100,1)",
                rusqlite::params![
                    node.node_id,
                    i64::from(node.node_id == hidden.node_id),
                    i64::from(reset_day),
                ],
            )
            .unwrap();
        let cycle = crate::control::period_start(now, reset_day);
        storage
            .metrics_writer_raw()
            .unwrap()
            .execute(
                "INSERT INTO traffic_periods(
                     node_id,cycle_start_ms,counter_epoch,last_raw_up,last_raw_down,
                     accumulated_up,accumulated_down,updated_at_ms
                 ) VALUES(?1,?2,0,100,100,30,20,?3)",
                rusqlite::params![
                    node.node_id,
                    crate::control::integer(cycle),
                    crate::control::integer(now),
                ],
            )
            .unwrap();
    }
    seed_collector_checks(&storage, &first.node_id, &second.node_id);
    let projection = storage.dashboard_projection(60, 100, None).unwrap();
    assert_eq!(projection.clients.len(), 2);
    assert!(!projection.clients.contains_key(&hidden.node_id));
    let client = &projection.clients[&first.node_id];
    assert_eq!(client["selected_traffic"]["used_bytes"], 50);
    assert_eq!(client["ip_unlock_capability"], "pending");
    let second_client = &projection.clients[&second.node_id];
    assert_eq!(second_client["selected_traffic"]["used_bytes"], 50);
    assert_eq!(second_client["ip_unlock_capability"], "ready");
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
    assert_eq!(client["ip_unlock_checks"], expected);
    assert_eq!(
        second_client["ip_unlock_checks"],
        json!([{
            "family": 6, "state": "pending", "error": "",
            "created_at_unix_ms": 15, "finished_at_unix_ms": 0
        }])
    );
    for node in [&first, &second] {
        let singleton = storage
            .dashboard_projection(60, 100, Some(&node.node_id))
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
    let main_r = storage.main_reader().unwrap();
    let metrics_w = storage.metrics_writer_raw().unwrap();
    for (node, opts) in nodes {
        let cycle = crate::control::period_start(now - 1, crate::control::reset_day(opts));
        metrics_w
            .execute(
                "INSERT INTO traffic_periods(
                     node_id,cycle_start_ms,counter_epoch,last_raw_up,last_raw_down,
                     accumulated_up,accumulated_down,updated_at_ms
                 ) VALUES(?1,?2,0,60,30,60,30,?3)",
                rusqlite::params![
                    node,
                    crate::control::integer(cycle),
                    crate::control::integer(now - 1),
                ],
            )
            .unwrap();
    }
    drop(metrics_w);
    let metrics_r = storage.metrics_reader().unwrap();
    let ids = nodes.iter().map(|(id, _)| *id);
    let mut batch = crate::control::TrafficBatch::load(&main_r, &metrics_r, ids).unwrap();
    for ((node, opts), used) in nodes.into_iter().zip([90, 0]) {
        let selected = batch.take(node, opts, now).selected;
        assert_eq!(selected.used_bytes, Some(used));
        let scalar =
            crate::control::selected_traffic(&main_r, &metrics_r, node, opts, now).unwrap();
        assert_eq!(json!(selected), json!(scalar));
    }
}

#[test]
fn cli_traffic_correction_rejects_counter_rebound_single_drop_and_mismatched_epoch() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let hash = crate::storage::hash_token(&node.agent_token);
    // Initial sample: up=1000, down=2000 (epoch 0).
    storage
        .ingest(&hash, &sample(now, 1000, 2000), now)
        .unwrap();
    // Drop to 50 (epoch -> 1), then rebound to 1100 (accumulated_up = 1050).
    storage
        .ingest(&hash, &sample(now + 1000, 50, 2050), now + 1000)
        .unwrap();
    storage
        .ingest(&hash, &sample(now + 2000, 1100, 2100), now + 2000)
        .unwrap();

    // CLI correction anchored to pre-drop raw_up=1000 MUST fail even without `counter_epoch`!
    let rebound = crate::control::TrafficCorrection {
        cycle_start_ms: crate::control::period_start(now, 1),
        sampled_at_ms: now,
        raw_up: 1000,
        raw_down: 2000,
        used_up: 500,
        used_down: 500,
        counter_epoch: None,
    };
    assert!(
        storage
            .correct_traffic(&node.node_id, &rebound, now + 2500)
            .is_err(),
        "CLI traffic correction must reject counter-rebound sequence 1000->50->1100"
    );

    // Explicit mismatched counter_epoch on a post-drop anchor MUST also fail.
    let bad_epoch = crate::control::TrafficCorrection {
        cycle_start_ms: crate::control::period_start(now, 1),
        sampled_at_ms: now + 2000,
        raw_up: 1100,
        raw_down: 2100,
        used_up: 500,
        used_down: 500,
        counter_epoch: Some(0),
    };
    assert!(
        storage
            .correct_traffic(&node.node_id, &bad_epoch, now + 2500)
            .is_err(),
        "CLI traffic correction must reject mismatched counter_epoch"
    );

    // Post-drop anchor with matching epoch=1 and monotonic progression succeeds.
    let valid = crate::control::TrafficCorrection {
        counter_epoch: Some(1),
        ..bad_epoch
    };
    storage
        .correct_traffic(&node.node_id, &valid, now + 2500)
        .unwrap();

    // Browser correction with tampered baseline used_up_bytes must also be rejected.
    let mut tampered = browser_traffic_request(&storage, &node.node_id, now + 3000);
    tampered.baseline.used_up_bytes = "999999".into();
    assert!(matches!(
        storage.correct_browser_traffic(&node.node_id, &tampered, "admin", now + 3000, 90),
        Err(StorageError::Conflict(_))
    ));
}

#[test]
fn cli_traffic_correction_rejects_wall_clock_rollback_rebound_and_leaves_db_untouched() {
    let (_dir, storage, node) = fixture();
    let now = (unix_time_ms().unwrap() / 60_000) * 60_000;
    let hash = crate::storage::hash_token(&node.agent_token);
    let t_a = now;
    let t_b_rollback = now - 2_000; // Wall clock rolled back 2s before A!
    let t_c = now + 2_000;

    // A (12:05:00): up=1000, down=2000
    storage
        .ingest(&hash, &sample(t_a, 1000, 2000), t_a)
        .unwrap();
    // B (12:04:58, rollback): single-direction upload drop 1000 -> 50 (down rises 2000 -> 2050)
    storage
        .ingest(&hash, &sample(t_b_rollback, 50, 2050), t_b_rollback)
        .unwrap();
    // C (12:05:02): rebound to 1100, down=2100
    storage
        .ingest(&hash, &sample(t_c, 1100, 2100), t_c)
        .unwrap();

    let rev_before: i64 = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT config_revision FROM nodes WHERE id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();

    let rebound = crate::control::TrafficCorrection {
        cycle_start_ms: crate::control::period_start(t_a, 1),
        sampled_at_ms: t_a,
        raw_up: 1000,
        raw_down: 2000,
        used_up: 500,
        used_down: 2100,
        counter_epoch: None,
    };
    assert!(
        storage
            .correct_traffic(&node.node_id, &rebound, t_c + 500)
            .is_err(),
        "CLI traffic correction must reject wall-clock-rollback counter rebound 1000->50->1100"
    );

    let main_r = storage.main_reader().unwrap();
    let rev_after: i64 = main_r
        .query_row(
            "SELECT config_revision FROM nodes WHERE id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    let adj_count: i64 = main_r
        .query_row(
            "SELECT COUNT(*) FROM node_traffic_adjustments WHERE node_id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    let audit_count: i64 = main_r
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'node.traffic.correct'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rev_after, rev_before);
    assert_eq!(adj_count, 0);
    assert_eq!(audit_count, 0);
}

#[test]
fn cli_traffic_correction_rejects_deep_rollback_drop_after_hot_prune() {
    // Independent fresh fixture with NO prior shallow drop: proves the hot-window prune guard
    // preserves the deep-rollback drop row while anchor A remains alive.
    let (_dir, storage, node) = fixture();
    let now = (unix_time_ms().unwrap() / 60_000) * 60_000;
    let hash = crate::storage::hash_token(&node.agent_token);
    let t_a = now;
    let t_deep_rollback = t_a - 12 * 60_000; // >10m hot window ago!
    let t_c = t_a + 2_000;

    storage
        .ingest(&hash, &sample(t_a, 1000, 2000), t_a)
        .unwrap();
    storage
        .ingest(&hash, &sample(t_deep_rollback, 50, 2050), t_deep_rollback)
        .unwrap();
    storage
        .ingest(&hash, &sample(t_c, 1100, 2100), t_c)
        .unwrap();
    // Flush & prune past t_deep_rollback's 10m window while A is still within 2m of now!
    storage.flush_monitoring(t_a + 65_000, false).unwrap();

    let rev_before: i64 = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT config_revision FROM nodes WHERE id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    let rebound = crate::control::TrafficCorrection {
        cycle_start_ms: crate::control::period_start(t_a, 1),
        sampled_at_ms: t_a,
        raw_up: 1000,
        raw_down: 2000,
        used_up: 500,
        used_down: 2100,
        counter_epoch: None,
    };
    assert!(
        storage
            .correct_traffic(&node.node_id, &rebound, t_a + 65_000)
            .is_err(),
        "deep rollback drop must survive hot pruning while anchor A is alive and block correction"
    );

    let main_r = storage.main_reader().unwrap();
    let rev_after: i64 = main_r
        .query_row(
            "SELECT config_revision FROM nodes WHERE id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    let adj_count: i64 = main_r
        .query_row(
            "SELECT COUNT(*) FROM node_traffic_adjustments WHERE node_id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    let audit_count: i64 = main_r
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'node.traffic.correct'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rev_after, rev_before);
    assert_eq!(adj_count, 0);
    assert_eq!(audit_count, 0);
}

#[test]
fn cli_traffic_correction_rejects_duplicate_count_anchor_ambiguity() {
    // Independent fresh fixture reproducing:
    // A (12:05:00): up=1000, down=2000
    // B (12:04:56, rollback + drop): up=50, down=2000
    // C (12:04:58, rebound to exact same counts as A!): up=1000, down=2000
    // D (12:05:02): up=1100, down=2100
    let (_dir, storage, node) = fixture();
    let t_a = (unix_time_ms().unwrap() / 60_000) * 60_000;
    let hash = crate::storage::hash_token(&node.agent_token);
    storage
        .ingest(&hash, &sample(t_a, 1000, 2000), t_a)
        .unwrap();
    storage
        .ingest(&hash, &sample(t_a - 4_000, 50, 2000), t_a - 4_000)
        .unwrap();
    storage
        .ingest(&hash, &sample(t_a - 2_000, 1000, 2000), t_a - 2_000)
        .unwrap();
    storage
        .ingest(&hash, &sample(t_a + 2_000, 1100, 2100), t_a + 2_000)
        .unwrap();

    let rev_before: i64 = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT config_revision FROM nodes WHERE id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();

    // Without `counter_epoch`, ambiguous anchor (A and C both have 1000/2000 across drop B) MUST fail!
    let ambiguous = crate::control::TrafficCorrection {
        cycle_start_ms: crate::control::period_start(t_a, 1),
        sampled_at_ms: t_a,
        raw_up: 1000,
        raw_down: 2000,
        used_up: 500,
        used_down: 2000,
        counter_epoch: None,
    };
    assert!(
        storage
            .correct_traffic(&node.node_id, &ambiguous, t_a + 3_000)
            .is_err(),
        "ambiguous equal-count anchor across counter drop must be rejected when counter_epoch is omitted"
    );

    let main_r = storage.main_reader().unwrap();
    let rev_after: i64 = main_r
        .query_row(
            "SELECT config_revision FROM nodes WHERE id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    let adj_count: i64 = main_r
        .query_row(
            "SELECT COUNT(*) FROM node_traffic_adjustments WHERE node_id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    let audit_count: i64 = main_r
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'node.traffic.correct'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rev_after, rev_before);
    assert_eq!(adj_count, 0);
    assert_eq!(audit_count, 0);
    drop(main_r);

    // Explicit `counter_epoch: Some(1)` anchored cleanly to post-drop C succeeds.
    let explicit_post_drop = crate::control::TrafficCorrection {
        sampled_at_ms: t_a - 2_000,
        counter_epoch: Some(1),
        ..ambiguous
    };
    storage
        .correct_traffic(&node.node_id, &explicit_post_drop, t_a + 3_000)
        .unwrap();
}

#[test]
fn update_traffic_ntp_rollback_across_reset_day_preserves_current_cycle() {
    let (_dir, storage, node) = fixture();
    let hash = crate::storage::hash_token(&node.agent_token);
    let dec1 = utc_midnight(2026, time::Month::December, 1);
    // Heartbeat at Dec 1 00:00:02 and 00:00:04 establishes Dec cycle usage (100 up, 200 down).
    storage
        .ingest(&hash, &sample(dec1 + 2000, 1000, 2000), dec1 + 2000)
        .unwrap();
    storage
        .ingest(&hash, &sample(dec1 + 4000, 1100, 2200), dec1 + 4000)
        .unwrap();
    // NTP rolls back 5 seconds to Nov 30 23:59:57 (`new_cycle < prev.cycle_start_ms`):
    // must stay in Dec 1 cycle and keep accumulated usage rather than wiping!
    storage
        .ingest(&hash, &sample(dec1 - 3000, 1150, 2250), dec1 - 3000)
        .unwrap();
    let metrics_r = storage.metrics_reader().unwrap();
    let period = crate::control::read_traffic_period(&metrics_r, &node.node_id)
        .unwrap()
        .unwrap();
    assert_eq!(period.cycle_start_ms, crate::control::integer(dec1));
    assert_eq!(period.accumulated_up, 150);
    assert_eq!(period.accumulated_down, 250);
}

#[test]
fn alert_incident_message_with_max_utf8_names_truncates_within_schema_check() {
    let (_dir, storage, _first_node) = fixture();
    let now = unix_time_ms().unwrap();
    // Max 128 multi-byte UTF-8 chars (512 bytes each) on enrolled node name + alert rule name,
    // which exceeds 1024 bytes when concatenated with the alert suffix.
    let long_node_name = "🔥".repeat(128);
    let long_rule_name = "🔥".repeat(128);
    let secret = storage.create_enrollment(600, now).unwrap();
    let node = storage
        .enroll(
            &senlun_protocol::EnrollmentRequest {
                protocol_version: senlun_protocol::PROTOCOL_VERSION,
                node_name: long_node_name,
                agent_version: "1.0.0".into(),
                region: "SG".into(),
                group: String::new(),
            },
            &crate::storage::hash_token(&secret.token),
            100,
            now,
        )
        .unwrap();
    let hash = crate::storage::hash_token(&node.agent_token);
    let mut rule = crate::control::AlertRule {
        id: String::new(),
        name: long_rule_name,
        scope_mode: Some(crate::control::ScopeMode::Selected),
        node_ids: vec![node.node_id.clone()],
        metric: "cpu".into(),
        threshold: 50.0,
        duration_seconds: 0,
        cooldown_seconds: 60,
        channel_ids: Vec::new(),
        enabled: true,
    };
    storage.save_alert_rule(&mut rule).unwrap();

    let mut hot = sample(now, 1000, 2000);
    hot.cpu_usage_percent = 95.0;
    storage.ingest(&hash, &hot, now).unwrap();
    storage.evaluate_alerts(now + 1000, 90_000).unwrap();

    let msg: String = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT message FROM alert_incidents WHERE node_id = ?1 AND rule_id = ?2",
            rusqlite::params![node.node_id, rule.id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!msg.is_empty() && msg.len() <= 1024);

    // Recovery path must also truncate safely without violating CHECK.
    let mut cool = sample(now + 2000, 1000, 2000);
    cool.cpu_usage_percent = 10.0;
    storage.ingest(&hash, &cool, now + 2000).unwrap();
    storage.evaluate_alerts(now + 3000, 90_000).unwrap();
    let recovered_msg: String = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT message FROM alert_incidents WHERE node_id = ?1 AND rule_id = ?2",
            rusqlite::params![node.node_id, rule.id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!recovered_msg.is_empty() && recovered_msg.len() <= 1024);
}

#[test]
fn ntp_rollback_allows_enroll_rotate_and_revoke_without_check_failures() {
    let (_dir, storage, node) = fixture();
    let future_ts = unix_time_ms().unwrap() + 60_000;
    let rolled_back_ts = future_ts - 30_000;

    // Create enrollment at `future_ts`, then enroll after NTP rolls clock back 30s (`consumed_at_ms < created_at_ms`).
    let secret = storage.create_enrollment(600, future_ts).unwrap();
    let enrolled = storage
        .enroll(
            &senlun_protocol::EnrollmentRequest {
                protocol_version: senlun_protocol::PROTOCOL_VERSION,
                node_name: "ntp-node".into(),
                agent_version: "1.0.0".into(),
                region: "SG".into(),
                group: String::new(),
            },
            &crate::storage::hash_token(&secret.token),
            100,
            rolled_back_ts,
        )
        .unwrap();
    // Rotate token and revoke node with timestamps earlier than `created_at_ms`!
    let _rotated = storage
        .rotate_node_token(&enrolled.node_id, rolled_back_ts - 5_000)
        .unwrap();
    storage
        .revoke_node(&enrolled.node_id, rolled_back_ts - 10_000)
        .unwrap();
    // Also revoke an enrollment under NTP rollback (`revoked_at_ms < created_at_ms`).
    let secret2 = storage.create_enrollment(600, future_ts).unwrap();
    storage
        .revoke_enrollment(&secret2.id, rolled_back_ts)
        .unwrap();
    let _ = node;
}

#[test]
#[allow(clippy::too_many_lines)]
fn ntp_rollback_allows_ip_unlock_lease_finish_and_alert_evaluation() {
    use senlun_protocol::{
        GoogleUnlockStatus, IP_UNLOCK_SCHEMA_VERSION, IpUnlockClaim, IpUnlockOutcome,
        IpUnlockReport, UnlockServiceStatus,
    };

    let (_dir, storage, node) = fixture();
    let hash = crate::storage::hash_token(&node.agent_token);
    let t0 = unix_time_ms().unwrap();
    let t_rb1 = t0 - 30_000;
    let t_rb2 = t_rb1 - 10_000;

    // 1. Register node options with a public IPv4 and seed a live heartbeat at t0.
    let mut snap = sample(t0, 1000, 2000);
    snap.cpu_usage_percent = 95.0;
    storage.ingest(&hash, &snap, t0).unwrap();
    let mut opts = crate::control::NodeOptions {
        name: "ntp-unlock-node".into(),
        currency: "USD".into(),
        traffic_reset_day: 1,
        traffic_limit_type: "sum".into(),
        ipv4: "1.1.1.1".into(),
        ..Default::default()
    };
    storage.save_node_options(&node.node_id, &mut opts).unwrap();

    // 2. Register IP unlock collector at t0 and trigger a pending check at t0.
    let claim = IpUnlockClaim {
        schema_version: IP_UNLOCK_SCHEMA_VERSION,
        agent_version: snap.agent_version.clone(),
        available: true,
    };
    assert!(
        storage
            .claim_collector_check::<crate::ip_unlock::IpUnlock>(&node.agent_token, &claim, t0)
            .unwrap()
            .is_none()
    );
    let _started = storage
        .start_collector_check::<crate::ip_unlock::IpUnlock>(&node.node_id, 4, t0, 90)
        .unwrap();

    // 3. NTP rolls back 30s -> lease (`started_at_ms < created_at_ms`) must succeed cleanly!
    let task = storage
        .claim_collector_check::<crate::ip_unlock::IpUnlock>(&node.agent_token, &claim, t_rb1)
        .unwrap()
        .expect("ip_unlock task should be leased under NTP rollback");

    // 4. NTP rolls back another 10s -> finish (`finished_at_ms < started_at_ms`) must succeed cleanly!
    let report = IpUnlockReport {
        family: 4,
        address: "1.1.1.1".into(),
        checked_at_unix_ms: t_rb2,
        google: GoogleUnlockStatus {
            status: "normal".into(),
            region: Some("SG".into()),
        },
        services: [
            "youtube",
            "netflix",
            "disney_plus",
            "chatgpt",
            "reddit",
            "tiktok",
        ]
        .into_iter()
        .map(|id| UnlockServiceStatus {
            id: id.into(),
            status: "unlocked".into(),
            region: Some("SG".into()),
        })
        .collect(),
    };
    storage
        .finish_collector_check::<crate::ip_unlock::IpUnlock>(
            &node.agent_token,
            IpUnlockOutcome {
                id: task.id,
                report: Some(report),
                error: None,
            },
            t_rb2,
        )
        .unwrap();
    let check_state: String = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT state FROM ip_unlock_checks WHERE node_id = ?1 AND family = 4",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(check_state, "succeeded");

    // 5. Evaluate alert rule firing at t0 and then resolving after further rollback (`updated_at_ms < opened_at_ms`)!
    let mut cpu_rule = crate::control::AlertRule {
        id: String::new(),
        name: "ntp-cpu".into(),
        scope_mode: Some(crate::control::ScopeMode::Selected),
        node_ids: vec![node.node_id.clone()],
        metric: "cpu".into(),
        threshold: 80.0,
        duration_seconds: 0,
        cooldown_seconds: 60,
        channel_ids: Vec::new(),
        enabled: true,
    };
    storage.save_alert_rule(&mut cpu_rule).unwrap();
    storage.evaluate_alerts(t0, 90_000).unwrap();
    let mut low_snap = sample(t_rb2, 1100, 2100);
    low_snap.cpu_usage_percent = 10.0;
    storage.ingest(&hash, &low_snap, t_rb2).unwrap();
    storage.evaluate_alerts(t_rb2, 90_000).unwrap();
    let alert_state: String = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT status FROM alert_incidents WHERE node_id = ?1 AND rule_id = ?2",
            rusqlite::params![node.node_id, cpu_rule.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(alert_state, "resolved");
}

#[test]
fn audit_id_span_explain_uses_two_pk_seeks_without_scan() {
    let (_dir, storage, _node) = fixture();
    let main_r = storage.main_reader().unwrap();
    let sql = format!(
        "EXPLAIN QUERY PLAN {}",
        crate::storage::audit::AUDIT_ID_SPAN_SQL
    );
    let details: Vec<String> = main_r
        .prepare(&sql)
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        !details.iter().any(|d| d.contains("SCAN audit_events")),
        "AUDIT_ID_SPAN_SQL must never full-scan audit_events: {details:?}"
    );
    let pk_seeks = details
        .iter()
        .filter(|d| d.starts_with("SEARCH audit_events"))
        .count();
    assert_eq!(
        pk_seeks, 2,
        "expected 2 O(1) primary-key edge seeks for MAX(id) and MIN(id), got: {details:?}"
    );
}
