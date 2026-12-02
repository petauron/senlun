use super::*;
use crate::{
    control_tests::{fixture, sample},
    storage::{DashboardView, HistorySeries, Storage, hash_token, unix_time_ms},
};
use senlun_protocol::{ProbeBatch, ProbeResult};

fn minute() -> u64 {
    unix_time_ms().unwrap() / MINUTE * MINUTE
}
fn total(storage: &Storage) -> u64 {
    storage
        .connection()
        .unwrap()
        .query_row(
            "SELECT coalesce(sum(samples),0) FROM snapshot_minutes",
            [],
            |r| read_u64(r, 0),
        )
        .unwrap()
}

// Capture each raw record before eviction so expected groups are independent
// of both history queries and of the persisted minute payload.
fn add_snapshot(db: &Connection, node: &str, at: u64, up: u16) -> SnapshotMinute {
    let mut snapshot = sample(at, u64::from(up), u64::from(up) * 2);
    snapshot.cpu_usage_percent = f32::from(up);
    crate::storage::insert_snapshot(db, node, &snapshot, to_i64(at).unwrap()).unwrap();
    let sql = format!("SELECT {SNAPSHOT_COLUMNS} FROM hot.snapshots WHERE sample_id=?1");
    let args = [&snapshot.sample_id];
    let record = db.query_row(&sql, args, history_row).unwrap();
    SnapshotMinute::one(record, at)
}

fn assert_snapshot_series(
    series: &crate::storage::HistorySeries,
    start: u64,
    end: u64,
    bucket: u64,
    groups: &[(&SnapshotMinute, u64)],
) {
    let records: Vec<_> = groups.iter().map(|(s, width)| s.record(*width)).collect();
    assert_eq!(series.records, records);
    assert_eq!(
        json!(series.coverage),
        json!({
            "requested_start_unix_ms": start,
            "requested_end_unix_ms": end,
            "actual_start_unix_ms": groups.iter().map(|(s, _)| s.first_received).min(),
            "actual_end_unix_ms": groups.iter().map(|(s, _)| s.last_received).max(),
            "source_points": groups.iter().map(|(s, _)| s.samples).sum::<u64>(),
            "returned_points": groups.len(),
            "bucket_ms": bucket,
            "downsampled": bucket > 0,
        })
    );
}

fn assert_chart_series(full: &HistorySeries, chart: &HistorySeries) {
    assert_eq!(json!(full.coverage), json!(chart.coverage));
    assert_eq!(full.records.len(), chart.records.len());
    for (record, projected) in full.records.iter().zip(&chart.records) {
        let mut expected = record.as_object().unwrap().clone();
        for key in [
            "peaks",
            "extensions",
            "client",
            "collected_time",
            "clock_skew_ms",
            "samples",
            "resolution_ms",
            "load5",
            "load15",
            "tcp_connection_count",
            "udp_connection_count",
            "gpus",
            "uptime",
        ] {
            assert!(expected.remove(key).is_some(), "missing full field {key}");
        }
        assert_eq!(expected.len(), 18);
        assert_eq!(projected, &Value::Object(expected));
    }
}

#[test]
fn snapshot_history_counts_only_exact_hot_rows_while_minutes_are_covered() {
    let (_dir, storage, node) = fixture();
    let db = storage.connection().unwrap();
    let node = node.node_id.as_str();
    let base = minute();
    let first = add_snapshot(&db, node, base + 1000, 80);
    let second = add_snapshot(&db, node, base + 4000, 20);
    let mut both = first.clone();
    both.merge(&second);
    let check = |from: u64, to: u64, limit, width, groups: &[(&SnapshotMinute, u64)]| {
        let series = history(&db, node, base + from, base + to, limit, HistoryView::Full).unwrap();
        let chart = history(&db, node, base + from, base + to, limit, HistoryView::Chart).unwrap();
        assert_chart_series(&series, &chart);
        assert_snapshot_series(&series, base + from, base + to, width, groups);
    };
    for persisted in [false, true] {
        if persisted {
            flush(&db, base + 5000, true).unwrap();
        }
        check(2000, 3000, 10, 0, &[]);
        check(1000, 3999, 10, 0, &[(&first, 0)]);
        check(1000, 4000, 10, 0, &[(&first, 0), (&second, 0)]);
        check(1000, 4000, 1, 3001, &[(&both, 3001)]);
    }
}

#[test]
fn snapshot_history_preserves_boundary_minutes_and_late_samples_across_restart() {
    let (dir, storage, node) = fixture();
    let node = node.node_id.as_str();
    let hour = 60 * MINUTE;
    let base = 48 * hour;
    let db = storage.connection().unwrap();
    let oldest = add_snapshot(&db, node, base - 12 * hour, 10);
    let older = add_snapshot(&db, node, base - 3 * hour, 20);
    let mut pair = add_snapshot(&db, node, base + 1000, 90);
    pair.merge(&add_snapshot(&db, node, base + 4000, 50));
    flush(&db, base + HOT_WINDOW + 2000, false).unwrap();
    // Only the second persisted hot row remains. Even a window between the
    // two samples includes the full cold minute and both actual timestamps.
    let start = base + 2000;
    let end = base + 3000;
    let series = history(&db, node, start, end, 1000, HistoryView::Full).unwrap();
    assert_snapshot_series(&series, start, end, MINUTE, &[(&pair, MINUTE)]);
    drop(db);
    drop(storage);

    let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    let db = storage.connection().unwrap();
    let series = history(&db, node, start, end, 1000, HistoryView::Full).unwrap();
    assert_snapshot_series(&series, start, end, MINUTE, &[(&pair, MINUTE)]);
    let late = add_snapshot(&db, node, base + 7000, 30);
    pair.merge(&late);
    drop(db);

    let end = base + 7000;
    let limit = crate::MAX_HISTORY_POINTS;
    for (hours, width) in [(1, MINUTE), (4, MINUTE), (24, 2 * MINUTE)] {
        let series = storage
            .history(node, hours, limit, end, HistoryView::Full)
            .unwrap();
        let mut groups = Vec::new();
        if hours == 24 {
            groups.push((&oldest, MINUTE));
        }
        if hours >= 4 {
            groups.push((&older, MINUTE));
        }
        groups.push((&pair, width));
        assert_snapshot_series(&series, end - u64::from(hours) * hour, end, width, &groups);
    }
    let series = storage.history(node, 1, 1, end, HistoryView::Full).unwrap();
    let width = hour + MINUTE;
    assert_snapshot_series(&series, end - hour, end, width, &[(&pair, width)]);
    assert_eq!(series.records[0]["peaks"]["cpu"], 90.0);
    assert_eq!(series.records[0]["net_total_up"], 30);
    assert_eq!(series.records[0]["net_total_down"], 60);
}

#[test]
fn mixed_snapshot_bucket_matches_write_summary_in_both_time_orders() {
    for hot_offset in [1000, 5000] {
        let (_dir, storage, node) = fixture();
        let db = storage.connection().unwrap();
        let start = minute();
        let node = node.node_id.as_str();
        let cold = add_snapshot(&db, node, start + 3000, 81);
        flush(&db, start + 4000, true).unwrap();
        db.execute("DELETE FROM hot.snapshots", []).unwrap();
        let ids = db
            .query_row(
                "SELECT json_array_length(data,'$.recent_ids') FROM metrics.snapshot_minutes",
                [],
                |r| read_u64(r, 0),
            )
            .unwrap();
        assert_eq!(ids, 1);
        let mut expected = add_snapshot(&db, node, start + hot_offset, 22);
        expected.merge(&cold);
        let end = start + 6000;
        let series = history(&db, node, start, end, 1, HistoryView::Full).unwrap();
        let chart = history(&db, node, start, end, 1, HistoryView::Chart).unwrap();
        assert_chart_series(&series, &chart);
        assert_snapshot_series(&series, start, end, MINUTE, &[(&expected, MINUTE)]);
    }
}

#[test]
fn sealed_history_is_weighted_preserves_peaks_and_never_double_counts_hot_rows() {
    let (_dir, storage, node) = fixture();
    let start = minute();
    let token = hash_token(&node.agent_token);
    for (offset, cpu, up) in [(1000, 10.0, 100), (4000, 90.0, 200), (61_000, 30.0, 400)] {
        let mut snapshot = sample(start + offset, up, up * 2);
        snapshot.cpu_usage_percent = cpu;
        storage.ingest(&token, &snapshot, start + offset).unwrap();
    }
    let before = storage
        .history(&node.node_id, 1, 500, start + 62_000, HistoryView::Full)
        .unwrap();
    assert_eq!(before.coverage.source_points, 3);
    assert_eq!(before.records.len(), 3);
    storage
        .flush_monitoring(start + 12 * MINUTE, false)
        .unwrap();
    assert_eq!(total(&storage), 3);
    let history = storage
        .history(
            &node.node_id,
            1,
            500,
            start + 12 * MINUTE,
            HistoryView::Full,
        )
        .unwrap();
    assert_eq!(history.coverage.source_points, 3);
    assert_eq!(history.records.len(), 2);
    assert_eq!(history.records[0]["cpu"], 50.0);
    assert_eq!(history.records[0]["peaks"]["cpu"], 90.0);
    let merged = storage
        .history(&node.node_id, 1, 1, start + 12 * MINUTE, HistoryView::Full)
        .unwrap();
    assert!((merged.records[0]["cpu"].as_f64().unwrap() - 130.0 / 3.0).abs() < 1e-10);
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["traffic_used_up"],
        300
    );
    storage
        .flush_monitoring(start + 13 * MINUTE, false)
        .unwrap();
    assert_eq!(total(&storage), 3);
    let db = storage.connection().unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM metrics.sqlite_schema WHERE name IN ('snapshots','probe_results')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
}

#[test]
fn partial_hot_eviction_switches_the_whole_minute_to_its_summary() {
    let (_dir, storage, node) = fixture();
    let start = minute();
    let token = hash_token(&node.agent_token);
    for (offset, cpu) in [(1000, 10.0), (4000, 90.0)] {
        let mut s = sample(start + offset, 100, 200);
        s.cpu_usage_percent = cpu;
        storage.ingest(&token, &s, start + offset).unwrap();
    }
    storage
        .flush_monitoring(start + HOT_WINDOW + 2000, false)
        .unwrap();
    let db = storage.connection().unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM hot.snapshots", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    drop(db);
    let result = storage
        .history(
            &node.node_id,
            1,
            100,
            start + HOT_WINDOW + 2000,
            HistoryView::Full,
        )
        .unwrap();
    assert_eq!(result.coverage.source_points, 2);
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.records[0]["cpu"], 50.0);
}

#[test]
fn same_minute_restart_retry_and_continuation_preserve_counts_and_integer_ledger() {
    let (dir, storage, node) = fixture();
    let start = minute();
    let token = hash_token(&node.agent_token);
    let first = sample(start + 1000, 100, 200);
    storage.ingest(&token, &first, start + 1000).unwrap();
    storage
        .ingest(&token, &sample(start + 4000, 200, 400), start + 4000)
        .unwrap();
    storage.flush_monitoring(start + 5000, true).unwrap();
    drop(storage);
    let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    storage.ingest(&token, &first, start + 6000).unwrap();
    storage
        .ingest(&token, &sample(start + 7000, 300, 600), start + 7000)
        .unwrap();
    let before = storage
        .history(&node.node_id, 1, 100, start + 8000, HistoryView::Full)
        .unwrap();
    assert_eq!(before.coverage.source_points, 3);
    storage.flush_monitoring(start + 9000, true).unwrap();
    assert_eq!(total(&storage), 3);
    let after = storage
        .history(&node.node_id, 1, 100, start + 10_000, HistoryView::Full)
        .unwrap();
    assert_eq!(after.coverage.source_points, 3);
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["traffic_used_up"],
        200
    );
}

#[test]
fn abrupt_restart_can_lose_hot_history_but_not_the_committed_traffic_ledger() {
    let (dir, storage, node) = fixture();
    let start = minute();
    let token = hash_token(&node.agent_token);
    storage
        .ingest(&token, &sample(start + 1000, 100, 200), start + 1000)
        .unwrap();
    let last = sample(start + 4000, 200, 400);
    storage.ingest(&token, &last, start + 4000).unwrap();
    drop(storage); // Model an abrupt exit: no shutdown flush.
    let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    assert_eq!(total(&storage), 0);
    storage.ingest(&token, &last, start + 5000).unwrap();
    storage
        .ingest(&token, &sample(start + 7000, 300, 600), start + 7000)
        .unwrap();
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["traffic_used_up"],
        200
    );
    assert_eq!(
        storage
            .history(&node.node_id, 1, 100, start + 8000, HistoryView::Full)
            .unwrap()
            .coverage
            .source_points,
        1
    );
}

#[test]
fn failed_minute_commit_rolls_back_summary_and_hot_persisted_markers() {
    let (_dir, storage, node) = fixture();
    let start = minute();
    storage
        .ingest(
            &hash_token(&node.agent_token),
            &sample(start + 1000, 100, 200),
            start + 1000,
        )
        .unwrap();
    storage.connection().unwrap().execute_batch("CREATE TABLE metrics.flush_parent(id INTEGER PRIMARY KEY);
        CREATE TABLE metrics.flush_child(id INTEGER REFERENCES flush_parent(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER metrics.reject_minute AFTER INSERT ON snapshot_minutes
        BEGIN INSERT INTO flush_child VALUES(999); END;").unwrap();
    assert!(storage.flush_monitoring(start + MINUTE, false).is_err());
    assert_eq!(total(&storage), 0);
    let db = storage.connection().unwrap();
    assert_eq!(
        db.query_row("SELECT sum(persisted) FROM snapshots", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.execute_batch("DROP TRIGGER metrics.reject_minute;")
        .unwrap();
    drop(db);
    storage.flush_monitoring(start + MINUTE, false).unwrap();
    assert_eq!(total(&storage), 1);
}

fn task(storage: &Storage, node: &str) -> crate::control::ProbeDefinition {
    let mut task = crate::control::ProbeDefinition {
        id: String::new(),
        name: "synthetic".into(),
        weight: 0,
        kind: senlun_protocol::ProbeKind::Tcp,
        target: "127.0.0.1:8080".into(),
        interval_seconds: 5,
        timeout_seconds: 1,
        enabled: true,
        node_ids: vec![node.to_owned()],
    };
    storage.save_probe(&mut task).unwrap();
    task
}
fn probe(task: &str, now: u64, latency: Option<f64>) -> ProbeResult {
    ProbeResult {
        task_id: task.to_owned(),
        sample_id: uuid::Uuid::new_v4().to_string(),
        collected_at_unix_ms: now,
        latency_ms: latency,
        success: latency.is_some(),
        error: latency.is_none().then(|| "timeout".into()),
    }
}

#[test]
fn empty_probe_history_needs_no_tables() {
    let db = Connection::open_in_memory().unwrap();
    let query = |chart| probe_history(&db, "unused", &[], 1, 1000, chart).unwrap();
    assert_eq!(query(false), json!({"records":[], "summary":[]}));
    assert_eq!(
        query(true),
        json!({"tasks":[], "records":[], "summary":[], "chart":[],
            "chart_source_points":0, "chart_bucket_ms":2, "history_resolution_ms":0,
            "range_start_unix_ms":1, "range_end_unix_ms":1000})
    );
}

#[test]
fn mixed_probe_history_and_overview_preserve_full_records() {
    let (_dir, storage, node) = fixture();
    let node = node.node_id.as_str();
    let mut tasks = [task(&storage, node), task(&storage, node)];
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    let db = storage.connection().unwrap();
    let start = minute();
    let cold = start + 3000;
    let hot = start + MINUTE;
    let insert = |at: u64, latency: Option<f64>| {
        let ts = to_i64(at).unwrap();
        for task in &tasks {
            let p = probe(&task.id, at, latency);
            db.execute(
                "INSERT INTO hot.probe_results(node_id,task_id,sample_id,collected_at_ms,
                 received_at_ms,latency_ms,success,error) VALUES(?1,?2,?3,?4,?4,?5,?6,?7)",
                params![node, task.id, p.sample_id, ts, latency, p.success, p.error],
            )
            .unwrap();
        }
    };
    insert(start, Some(10.0));
    insert(cold, None);
    flush(&db, cold, true).unwrap();
    db.execute("DELETE FROM hot.probe_results", []).unwrap();
    insert(hot, Some(110.0));
    for selected in [&tasks[..1], &tasks[..]] {
        let mut definitions = Vec::new();
        let mut summaries = Vec::new();
        let mut chart = Vec::new();
        let mut records = Vec::new();
        for task in selected {
            let id = &task.id;
            definitions.push(json!({"id":id,"name":task.name,"kind":task.kind,
                "interval_seconds":task.interval_seconds}));
            summaries.push(json!({"task_id":id,"samples":3,"loss_percent":100.0/3.0,
                "avg_latency_ms":60.0,"min_latency_ms":10.0,"max_latency_ms":110.0,
                "latest_latency_ms":110.0,"p50_latency_ms":60.0,"p95_latency_ms":105.0,
                "p99_latency_ms":109.0,"p99_p50_ratio":0.98}));
            for (at, latency, samples, failed) in [(cold, 10.0, 2, 1), (hot, 110.0, 1, 0)] {
                chart.push(
                    json!({"task_id":id,"received_at_unix_ms":at,"latency_ms":latency,
                    "samples":samples,"failed_samples":failed}),
                );
            }
        }
        for (at, latency, success, error, samples, failed, resolution) in [
            (hot, 110.0, true, None, 1, 0, 0),
            (cold, 10.0, false, Some("timeout"), 2, 1, MINUTE),
        ] {
            for task in selected.iter().rev() {
                records.push(json!({"task_id":task.id,"collected_at_unix_ms":at,
                    "received_at_unix_ms":at,"latency_ms":latency,"success":success,"error":error,
                    "samples":samples,"failed_samples":failed,"resolution_ms":resolution,
                    "aggregated":resolution > 0}));
            }
        }
        let query = |chart| probe_history(&db, node, selected, start, hot, chart).unwrap();
        assert_eq!(query(false), json!({"records":records,"summary":summaries}));
        assert_eq!(
            query(true),
            json!({"tasks":definitions,"records":records,"summary":summaries,"chart":chart,
                "chart_source_points":3 * selected.len(),"chart_bucket_ms":MINUTE,
                "history_resolution_ms":MINUTE,"range_start_unix_ms":start,"range_end_unix_ms":hot})
        );
    }
    let id = &tasks[0].id;
    assert_eq!(
        probe_overview(&db, Some(id), start, hot).unwrap(),
        [
            json!({"node_id":node,"task_id":id,"received_at_unix_ms":hot,"latency_ms":110.0,
                "success":true,"samples":1,"failed_samples":0,"resolution_ms":0}),
            json!({"node_id":node,"task_id":id,"received_at_unix_ms":cold,"latency_ms":10.0,
                "success":false,"samples":2,"failed_samples":1,"resolution_ms":MINUTE}),
        ]
    );
}

#[test]
fn single_task_history_preserves_results_and_visibility() {
    let (_dir, storage, node) = fixture();
    let start = minute();
    let first = task(&storage, &node.node_id);
    let second = task(&storage, &node.node_id);
    for (offset, first_latency, second_latency) in
        [(1000, Some(10.0), Some(30.0)), (61_000, None, Some(50.0))]
    {
        let now = start + offset;
        storage
            .ingest_probes(
                &node.agent_token,
                &ProbeBatch {
                    schema_version: 1,
                    results: vec![
                        probe(&first.id, now, first_latency),
                        probe(&second.id, now, second_latency),
                    ],
                },
                now,
            )
            .unwrap();
    }
    let now = start + 2 * MINUTE;
    storage.flush_monitoring(now, false).unwrap();
    let all = storage.probe_history(&node.node_id, None, 1, now).unwrap();
    let selected = storage
        .probe_history(&node.node_id, Some(&first.id), 1, now)
        .unwrap();
    let expected = all["summary"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == first.id)
        .unwrap();
    assert_eq!(&selected["summary"][0], expected);
    assert_eq!(selected["summary"][0]["samples"], 2);
    assert_eq!(selected["summary"][0]["loss_percent"], 50.0);
    storage
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO node_options(node_id,data) VALUES(?1,'{\"hidden\":true}')",
            [&node.node_id],
        )
        .unwrap();
    assert!(matches!(
        storage.probe_history(&node.node_id, Some(&first.id), 1, now),
        Err(StorageError::NotFound)
    ));
}

fn matching_history(
    storage: &Storage,
    node: &str,
    task: Option<&str>,
    hours: u32,
    now: u64,
) -> Value {
    let full = storage.probe_history(node, task, hours, now).unwrap();
    let projected = storage
        .projected_probe_history(node, task, hours, now, false)
        .unwrap();
    assert_eq!(
        projected,
        json!({"records":full["records"],"summary":full["summary"]})
    );
    full
}

#[test]
fn compatible_history_preserves_recent_order_and_full_window_statistics() {
    let (_dir, storage, node) = fixture();
    let id = &node.node_id;
    let now = minute();
    let empty = matching_history(&storage, id, None, 4, now);
    let empty_array: [Value; 0] = [];
    assert_eq!(empty["records"].as_array().unwrap().as_slice(), empty_array);
    assert_eq!(empty["summary"].as_array().unwrap().as_slice(), empty_array);

    let first = task(&storage, id);
    let second = task(&storage, id);
    let ingest = |at, results| {
        let batch = ProbeBatch {
            schema_version: 1,
            results,
        };
        storage
            .ingest_probes(&node.agent_token, &batch, at)
            .unwrap();
    };
    for age in [30, 6] {
        let at = now - age * 60 * MINUTE;
        ingest(at, vec![probe(&second.id, at, Some(100.0))]);
    }
    let start = now - 70 * MINUTE;
    for i in 0..=50_u32 {
        let at = start + u64::from(i) * MINUTE;
        let latency = Some(f64::from(i));
        let mut results = vec![
            probe(&first.id, at, latency),
            probe(&second.id, at, latency),
        ];
        if i == 50 {
            results.push(probe(&first.id, at, None));
        }
        ingest(at, results);
    }
    storage.flush_monitoring(now, false).unwrap();
    let mut ids = [first.id.as_str(), second.id.as_str()];
    ids.sort_unstable();
    ids.reverse();
    for (hours, extra) in [(4, 0), (24, 1), (168, 2)] {
        let all = matching_history(&storage, id, None, hours, now);
        let records = all["records"].as_array().unwrap();
        assert_eq!(records.len(), 100);
        for (i, pair) in records.as_chunks::<2>().0.iter().enumerate() {
            let at = start + (50 - u64::try_from(i).unwrap()) * MINUTE;
            for (record, task_id) in pair.iter().zip(ids) {
                assert_eq!(record["received_at_unix_ms"], at);
                assert_eq!(record["task_id"], task_id);
            }
        }
        assert_eq!(all["tasks"].as_array().unwrap().len(), 2);
        assert_eq!(all["summary"].as_array().unwrap().len(), 2);
        assert_ne!(all["chart"].as_array().unwrap().as_slice(), empty_array);
        assert_eq!(all["chart_source_points"], 103 + extra);
        assert_eq!(all["history_resolution_ms"], MINUTE);
        let window = u64::from(hours) * 60 * MINUTE;
        let width = (window + 1).div_ceil(999).div_ceil(MINUTE) * MINUTE;
        assert_eq!(all["chart_bucket_ms"], width);
        assert_eq!(all["range_start_unix_ms"], now - window);
        assert_eq!(all["range_end_unix_ms"], now);
        let selected = matching_history(&storage, id, Some(&first.id), hours, now);
        assert_eq!(selected["records"].as_array().unwrap().len(), 51);
        let latest = &selected["records"][0];
        assert_eq!(latest["success"], false);
        assert_eq!(latest["latency_ms"], 50.0);
        assert_eq!(latest["samples"], 2);
        assert_eq!(latest["failed_samples"], 1);
        assert_eq!(latest["resolution_ms"], MINUTE);
        let summary = &selected["summary"][0];
        assert_eq!(summary["samples"], 52);
        assert_eq!(summary["p50_latency_ms"], 25.0);
        assert_eq!(summary["p95_latency_ms"], 47.5);
        assert_eq!(summary["p99_latency_ms"], 49.5);
    }
}

#[test]
fn distinct_latencies_and_reverse_source_times_keep_exact_percentiles_and_failures() {
    let (_dir, storage, node) = fixture();
    let start = minute();
    let task = task(&storage, &node.node_id);
    let mut values = Vec::new();
    for i in 0..24_u32 {
        let now = start + u64::from(i / 2) * 5000 + u64::from(i % 2);
        let value = 10.001 + f64::from(i) * 0.137;
        values.push(value);
        let mut result = probe(&task.id, now, Some(value));
        result.collected_at_unix_ms = start + MINUTE - u64::from(i); // Receive time owns the bucket.
        let batch = ProbeBatch {
            schema_version: 1,
            results: vec![result.clone()],
        };
        storage
            .ingest_probes(&node.agent_token, &batch, now)
            .unwrap();
        storage
            .ingest_probes(&node.agent_token, &batch, now)
            .unwrap();
    }
    storage
        .ingest_probes(
            &node.agent_token,
            &ProbeBatch {
                schema_version: 1,
                results: vec![probe(&task.id, start + MINUTE, None)],
            },
            start + MINUTE,
        )
        .unwrap();
    storage
        .flush_monitoring(start + 12 * MINUTE, false)
        .unwrap();
    let history = storage
        .probe_history(&node.node_id, Some(&task.id), 1, start + 12 * MINUTE)
        .unwrap();
    let summary = &history["summary"][0];
    assert_eq!(summary["samples"], 25);
    assert!((summary["loss_percent"].as_f64().unwrap() - 4.0).abs() < 1e-10);
    for (name, p) in [
        ("p50_latency_ms", 50),
        ("p95_latency_ms", 95),
        ("p99_latency_ms", 99),
    ] {
        assert!(
            (summary[name].as_f64().unwrap()
                - crate::control::probe_percentile(&values, p).unwrap())
            .abs()
                < 1e-10
        );
    }
    let db = storage.connection().unwrap();
    let data: String = db
        .query_row(
            "SELECT data FROM probe_minutes WHERE node_id=?1 AND bucket_ms=?2",
            params![node.node_id, to_i64(start).unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let stored: ProbeMinute = decode(&data).unwrap();
    assert_eq!(stored.latencies.len(), 24);
    assert!(stored.recent_ids.is_empty());
    assert!(
        data.len() < 2200,
        "bounded latency-only summary: {} bytes",
        data.len()
    );
}

#[test]
fn repeated_same_minute_restarts_are_bounded_and_retries_do_not_count_twice() {
    let (dir, mut storage, node) = fixture();
    let start = minute();
    let task = task(&storage, &node.node_id);
    for i in 0..32_u32 {
        let now = start + 1000 + u64::from(i) * 10;
        let result = probe(&task.id, now, Some(10.123 + f64::from(i) * 0.321));
        let batch = ProbeBatch {
            schema_version: 1,
            results: vec![result],
        };
        storage
            .ingest_probes(&node.agent_token, &batch, now)
            .unwrap();
        storage.flush_monitoring(now + 1, true).unwrap();
        drop(storage);
        storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        storage
            .ingest_probes(&node.agent_token, &batch, now + 2)
            .unwrap();
    }
    let extra = ProbeBatch {
        schema_version: 1,
        results: vec![probe(&task.id, start + 2000, Some(30.0))],
    };
    assert!(matches!(
        storage.ingest_probes(&node.agent_token, &extra, start + 2000),
        Err(StorageError::RateLimited)
    ));
    let history = storage
        .probe_history(&node.node_id, Some(&task.id), 1, start + 3000)
        .unwrap();
    assert_eq!(history["summary"][0]["samples"], 32);
    let before: String = storage
        .connection()
        .unwrap()
        .query_row(
            "SELECT data FROM probe_minutes WHERE node_id=?1 AND task_id=?2",
            params![node.node_id, task.id],
            |r| r.get(0),
        )
        .unwrap();
    let bucket: ProbeMinute = decode(&before).unwrap();
    assert_eq!(bucket.latencies.len(), 32);
    assert_eq!(bucket.recent_ids.len(), 32);
    storage
        .flush_monitoring(start + 12 * MINUTE, false)
        .unwrap();
    let after: String = storage
        .connection()
        .unwrap()
        .query_row(
            "SELECT data FROM probe_minutes WHERE node_id=?1 AND task_id=?2",
            params![node.node_id, task.id],
            |r| r.get(0),
        )
        .unwrap();
    let bucket: ProbeMinute = decode(&after).unwrap();
    assert_eq!(bucket.latencies.len(), 32);
    assert!(bucket.recent_ids.is_empty());
    assert!(after.len() < before.len());
    eprintln!(
        "32-distinct-RTT minute bytes: recent={}, historical={}",
        before.len(),
        after.len()
    );
}

#[test]
fn forward_migration_preserves_counts_peaks_and_ledger_and_keeps_paired_backup() {
    let (dir, path, db) = crate::storage::metrics::tests::version_six_store();
    drop(db);
    let storage = Storage::open(&path, 64 * 1024 * 1024).unwrap();
    assert_eq!(total(&storage), 1);
    let db = storage.connection().unwrap();
    assert_eq!(
        db.query_row("PRAGMA main.user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        crate::storage::SCHEMA_VERSION
    );
    assert_eq!(
        db.query_row("PRAGMA metrics.user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        5
    );
    let ledger: (i64, i64) = db
        .query_row("SELECT used_up,used_down FROM traffic_periods", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(ledger, (80, 70));
    assert!(
        std::fs::read_dir(dir.path()).unwrap().any(|p| p
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("backup"))
    );
}

fn populate_tier_samples(db: &Connection, node: &str, task: &str, at: [u64; 3]) {
    for (time, cpu) in at.into_iter().zip([10, 30, 50]) {
        add_snapshot(db, node, time, cpu);
    }
    for (time, latency) in at.into_iter().zip([Some(10.0), None, Some(50.0)]) {
        let p = probe(task, time, latency);
        db.execute(
            "INSERT INTO hot.probe_results
             (node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success,error)
             VALUES(?1,?2,?3,?4,?4,?5,?6,?7)",
            params![
                node,
                task,
                p.sample_id,
                to_i64(time).unwrap(),
                p.latency_ms,
                p.success,
                p.error
            ],
        )
        .unwrap();
    }
}

#[test]
fn compaction_moves_history_through_each_tier_without_losing_samples() {
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    let (dir, storage, node) = fixture();
    let task = task(&storage, &node.node_id);
    let base = minute() / DAY * DAY - 30 * DAY;
    let node = node.node_id.as_str();
    let at = [base + 1000, base + MINUTE + 1000, base + 5 * MINUTE + 1000];
    {
        let db = storage.connection().unwrap();
        populate_tier_samples(&db, node, &task.id, at);
        flush(&db, base + 6 * MINUTE, true).unwrap();
        flush(&db, base + HOUR, false).unwrap();
        db.execute_batch(
            "CREATE TEMP TRIGGER fail_probe_rollup BEFORE INSERT ON metrics.probe_rollups
             BEGIN SELECT RAISE(ABORT, 'synthetic rollup failure'); END;",
        )
        .unwrap();
    }
    let first_cutover = base + 10 * HOUR + 5 * MINUTE;
    assert!(!storage.compact_history(first_cutover - 1).unwrap());
    assert!(storage.compact_history(first_cutover).is_err());
    assert_eq!(total(&storage), 3);
    storage
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_probe_rollup")
        .unwrap();
    for (now, resolution) in [
        (first_cutover, 5 * MINUTE),
        (base + 51 * HOUR, HOUR),
        (base + 26 * DAY, DAY),
    ] {
        while storage.compact_history(now).unwrap() {}
        let db = storage.connection().unwrap();
        let load = history(&db, node, base, base + DAY - 1, 1000, HistoryView::Full).unwrap();
        assert_eq!(load.coverage.source_points, 3);
        assert_eq!(load.coverage.source_resolution_ms, Some(resolution));
        assert_eq!(load.coverage.bucket_ms % resolution, 0);
        assert_eq!(load.records.last().unwrap()["resolution_ms"], resolution);
        let probes = probe_history(
            &db,
            node,
            std::slice::from_ref(&task),
            base,
            base + DAY - 1,
            true,
        )
        .unwrap();
        assert_eq!(probes["summary"][0]["samples"], 3);
        assert_eq!(probes["summary"][0]["p50_latency_ms"], 30.0);
        assert_eq!(probes["history_resolution_ms"], resolution);
        assert_eq!(probes["chart_bucket_ms"], resolution);
        let overview = probe_overview(&db, Some(&task.id), base, base + DAY - 1).unwrap();
        assert_eq!(
            overview
                .iter()
                .map(|p| p["samples"].as_u64().unwrap())
                .sum::<u64>(),
            3
        );
        let dashboard =
            dashboard_probe_windows(&db, &[(node, &task.id)], base, base + DAY, DAY / 10).unwrap();
        assert_eq!(dashboard[0].total.samples, 3);
    }
    // Restart reads the archive without a warm cache. An intersecting edge
    // includes the entire coarse bucket, even when only one minute is asked for.
    drop(storage);
    let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    {
        let db = storage.connection().unwrap();
        let start = base + 30 * MINUTE;
        let end = start + MINUTE;
        let edge = history(&db, node, start, end, 1000, HistoryView::Full).unwrap();
        assert_eq!(edge.coverage.source_points, 3);
        assert_eq!(edge.coverage.actual_end_unix_ms, Some(at[2]));
        let chart = history(&db, node, start, end, 1000, HistoryView::Chart).unwrap();
        assert_eq!(chart.records[0]["time"], format_timestamp(start));
        assert_eq!(chart.coverage.actual_end_unix_ms, Some(at[2]));
        let probes =
            probe_history(&db, node, std::slice::from_ref(&task), start, end, true).unwrap();
        assert_eq!(probes["chart"][0]["received_at_unix_ms"], start);
        assert_eq!(probes["records"][0]["received_at_unix_ms"], at[2]);
        assert_eq!(
            latest_minutes(&db, &json!([node]).to_string()).unwrap()[0]
                .0
                .last_received,
            at[2]
        );
    }
    assert_eq!(storage.prune_expired(base + 31 * DAY - 1, 30).unwrap(), 0);
    assert_eq!(storage.prune_expired(base + 31 * DAY, 30).unwrap(), 2);
}

#[test]
fn tier_upgrade_keeps_existing_minutes_readable_before_compaction() {
    let (dir, storage, enrolled) = fixture();
    let node = &enrolled.node_id;
    let base = minute();
    {
        let db = storage.connection().unwrap();
        add_snapshot(&db, node, base + 1000, 20);
        flush(&db, base + MINUTE, false).unwrap();
        db.execute_batch(
            "DROP TABLE metrics.snapshot_rollups;
             DROP TABLE metrics.probe_rollups;
             PRAGMA main.user_version=11;
             PRAGMA metrics.user_version=2;",
        )
        .unwrap();
    }
    drop(storage);
    let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    let db = storage.connection().unwrap();
    let load = history(&db, node, base, base + MINUTE, 10, HistoryView::Full).unwrap();
    assert_eq!(load.coverage.source_points, 1);
    assert_eq!(load.coverage.source_resolution_ms, None);
    assert_eq!(load.records[0]["cpu"], 20.0);
    assert_eq!(
        db.query_row("SELECT count(*) FROM metrics.snapshot_rollups", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
}

#[test]
fn retry_in_an_earlier_contribution_after_restart_does_not_double_count() {
    let (dir, storage, node) = fixture();
    let task = task(&storage, &node.node_id);
    let start = minute();
    let first = probe(&task.id, start + 1000, Some(1.25));
    {
        let db = storage.connection().unwrap();
        for i in 0..33 {
            // Model a legitimate legacy/imported minute above the runtime cap.
            let id = if i == 0 {
                first.sample_id.clone()
            } else {
                uuid::Uuid::new_v4().to_string()
            };
            db.execute("INSERT INTO hot.probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
                VALUES(?1,?2,?3,?4,?4,1.25,1)",params![node.node_id,task.id,id,to_i64(start+1000).unwrap()]).unwrap();
        }
    }
    storage.flush_monitoring(start + 2000, true).unwrap();
    // All 33 persisted samples still cover both cold slices of the first hot minute.
    let exact = storage
        .probe_history(&node.node_id, Some(&task.id), 1, start + 2000)
        .unwrap();
    assert_eq!(exact["history_resolution_ms"], 0);
    assert_eq!(exact["chart_source_points"], 33);
    assert_eq!(exact["summary"][0]["p50_latency_ms"], 1.25);
    drop(storage);
    let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    storage
        .ingest_probes(
            &node.agent_token,
            &ProbeBatch {
                schema_version: 1,
                results: vec![first],
            },
            start + 3000,
        )
        .unwrap();
    let history = storage
        .probe_history(&node.node_id, Some(&task.id), 1, start + 4000)
        .unwrap();
    assert_eq!(history["history_resolution_ms"], MINUTE);
    assert_eq!(history["summary"][0]["samples"], 33);
    assert_eq!(history["chart_source_points"], 33);
    assert_eq!(history["summary"][0]["avg_latency_ms"], 1.25);
}

#[test]
fn invalid_legacy_data_fails_migration_without_removing_raw_history() {
    let (_dir, path, db) = crate::storage::metrics::tests::version_six_store();
    db.execute("UPDATE probe_results SET latency_ms=31000", [])
        .unwrap();
    drop(db);
    assert!(Storage::open(&path, 64 * 1024 * 1024).is_err());
    let db = Connection::open(path.with_file_name("senlun.metrics.db")).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM probe_results", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='probe_minutes'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn legacy_minute_above_runtime_limits_migrates_in_bounded_contributions() {
    let (_dir, path, db) = crate::storage::metrics::tests::version_six_store();
    let mut latencies = vec![5.5];
    db.execute_batch("BEGIN").unwrap();
    for i in 0..8193 {
        let latency = f64::from(i) * 0.137;
        latencies.push(latency);
        db.execute("INSERT INTO probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
        VALUES('node-a','task-a',?1,1000,1000,?2,1)",params![format!("synthetic-{i}"),latency]).unwrap();
        db.execute("INSERT INTO snapshots(node_id,sample_id,collected_at_ms,received_at_ms,uptime_seconds,
            cpu_usage_percent,load_one,load_five,load_fifteen,memory_total_bytes,memory_used_bytes,
            swap_total_bytes,swap_used_bytes,disk_total_bytes,disk_used_bytes,
            network_receive_bytes_per_second,network_transmit_bytes_per_second,
            network_total_received_bytes,network_total_transmitted_bytes,extensions)
            SELECT node_id,?1,collected_at_ms,1000,uptime_seconds,?2,load_one,load_five,load_fifteen,
            memory_total_bytes,memory_used_bytes,swap_total_bytes,swap_used_bytes,disk_total_bytes,
            disk_used_bytes,network_receive_bytes_per_second,network_transmit_bytes_per_second,
            network_total_received_bytes,network_total_transmitted_bytes,extensions FROM snapshots WHERE id=7",
            params![format!("synthetic-{i}"),f64::from(i % 100)]).unwrap();
    }
    db.execute_batch("COMMIT").unwrap();
    drop(db);
    let storage = Storage::open(&path, 64 * 1024 * 1024).unwrap();
    let db = storage.connection().unwrap();
    for (table, maximum) in [("snapshot_minutes", 64), ("probe_minutes", 32)] {
        let (count, largest): (i64, i64) = db
            .query_row(
                &format!("SELECT sum(samples),max(samples) FROM {table}"),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 8194);
        assert!(largest <= maximum);
    }
    let history = history(&db, "node-a", 0, 60000, 100, HistoryView::Full).unwrap();
    assert_eq!(history.coverage.source_points, 8194);
    assert_eq!(history.records.len(), 1);
    assert_eq!(history.records[0]["peaks"]["cpu"], 99.0);
    let actual = queries::quantiles(&db, "node-a", "task-a", 0, 60000, 8194, None).unwrap();
    latencies.sort_by(f64::total_cmp);
    for (actual, p) in actual[2..].iter().zip([50, 95, 99]) {
        assert!(
            (actual.unwrap() - crate::control::probe_percentile(&latencies, p).unwrap()).abs()
                < 1e-10
        );
    }
    let latest = latest_minutes(&db, r#"["node-a"]"#).unwrap();
    assert_eq!(latest.len(), 1);
    assert_eq!(latest[0].0.last["cpu"], 92.0);
    drop(db);
    drop(storage);
    let reopened = Storage::open(&path, 64 * 1024 * 1024).unwrap();
    assert_eq!(total(&reopened), 8194);
}

#[test]
fn dashboard_counts_whole_overlap_minutes_across_eviction_and_restart() {
    let (directory, storage, node) = fixture();
    let start = minute();
    let task = task(&storage, &node.node_id);
    let record = |storage: &Storage, offset| {
        let now = start + offset;
        storage
            .ingest_probes(
                &node.agent_token,
                &ProbeBatch {
                    schema_version: 1,
                    results: vec![probe(&task.id, now, Some(10.0))],
                },
                now,
            )
            .unwrap();
    };
    let count = |storage: &Storage, after, samples: u64, resolution: u64| {
        let detail = storage
            .probe_history(&node.node_id, Some(&task.id), 1, start + 10_000)
            .unwrap();
        assert_eq!(detail["summary"][0]["p95_latency_ms"], 10.0);
        assert_eq!(detail["chart_source_points"], samples);
        assert_eq!(detail["history_resolution_ms"], resolution);
        let db = storage.connection().unwrap();
        let pairs = [(node.node_id.as_str(), task.id.as_str())];
        dashboard_probe_windows(&db, &pairs, start + after, start + 10_000, 1000).unwrap()[0]
            .total
            .samples
    };
    record(&storage, 1000);
    record(&storage, 4000);
    storage.flush_monitoring(start + 5000, true).unwrap();
    // The left boundary excludes the first sample but both persist in hot.
    assert_eq!(count(&storage, 1000, 2, 0), 1);
    storage
        .flush_monitoring(start + HOT_WINDOW + 2000, false)
        .unwrap();
    // Partially evicted minutes contribute the entire cold summary.
    assert_eq!(count(&storage, 1000, 2, MINUTE), 2);
    drop(storage);
    let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    assert_eq!(count(&storage, 0, 2, MINUTE), 2);
    record(&storage, 7000);
    assert_eq!(count(&storage, 0, 3, MINUTE), 3);
    storage.flush_monitoring(start + 8000, true).unwrap();
    assert_eq!(count(&storage, 0, 3, MINUTE), 3);
}

#[test]
fn emerald_capacity_follows_the_last_sample_in_hot_and_minute_storage() {
    let (directory, storage, node) = fixture();
    let start = minute();
    storage
        .ingest(&hash_token(&node.agent_token), &sample(start, 1, 2), start)
        .unwrap();
    let now = start + 3000;
    let latest = senlun_protocol::SystemSnapshot {
        memory_used_bytes: 768,
        memory_total_bytes: 2048,
        swap_used_bytes: 32,
        swap_total_bytes: 128,
        disk_used_bytes: 1536,
        disk_total_bytes: 4096,
        ..sample(now, 3, 4)
    };
    // Keep the client's stored capacities at the first sample's values.
    crate::storage::insert_snapshot(
        &storage.connection().unwrap(),
        &node.node_id,
        &latest,
        to_i64(now).unwrap(),
    )
    .unwrap();
    let check = |storage: &Storage| {
        let statuses = storage
            .emerald_statuses(90, 100, None, DashboardView::Emerald)
            .unwrap();
        let status = &statuses[&node.node_id];
        assert_eq!(status["ram"], latest.memory_used_bytes);
        assert_eq!(status["ram_total"], latest.memory_total_bytes);
        assert_eq!(status["swap"], latest.swap_used_bytes);
        assert_eq!(status["swap_total"], latest.swap_total_bytes);
        assert_eq!(status["disk"], latest.disk_used_bytes);
        assert_eq!(status["disk_total"], latest.disk_total_bytes);
        for key in ["client", "collected_time", "clock_skew_ms"] {
            assert!(status.get(key).is_none(), "unexpected compact field {key}");
        }
    };
    check(&storage);
    storage.flush_monitoring(now, true).unwrap();
    drop(storage);
    let reopened = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    check(&reopened);
}

#[test]
fn dashboard_status_and_extensions_survive_minute_only_restart() {
    let (directory, storage, node) = fixture();
    let now = minute() + 1000;
    storage
        .ingest(&hash_token(&node.agent_token), &sample(now, 100, 200), now)
        .unwrap();
    let config = crate::control::DashboardProbeConfig::default();
    let before = storage
        .emerald_dashboard(90, 100, &config, None, DashboardView::Full)
        .unwrap()
        .dashboard();
    storage.flush_monitoring(now, true).unwrap();
    drop(storage);
    let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    let ids = [node.node_id.clone()];
    let statuses = storage
        .emerald_statuses(90, 100, Some(&ids), DashboardView::Full)
        .unwrap();
    let clients = storage
        .emerald_clients(90, 100, &config, Some(&ids))
        .unwrap()
        .clients;
    assert_eq!(json!(statuses), before["statuses"]);
    assert_eq!(json!(clients), before["clients"]);
}

#[test]
fn dashboard_batch_queries_seek_selected_pairs_with_unrelated_history() {
    let (_dir, storage, _node) = fixture();
    let db = storage.connection().unwrap();
    db.execute_batch("WITH RECURSIVE seq(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM seq WHERE i<511)
        INSERT INTO hot.probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
        SELECT 'node-'||i,'task-'||(i%2),'sample',1000,1000,10,1 FROM seq").unwrap();
    flush(&db, 2000, true).unwrap();
    // Keep both sides populated. Only one of the two selected pairs has a hot copy.
    db.execute("DELETE FROM hot.probe_results WHERE node_id='node-3'", [])
        .unwrap();
    let keys = r#"[["node-2","task-0"],["node-3","task-1"]]"#;
    let (cold, hot) = queries::dashboard_probe_sql();
    for (sql, cold_path) in [(cold, true), (hot, false)] {
        let mut stmt = db.prepare(&sql).unwrap();
        let mut rows = if cold_path {
            stmt.query(params![keys, 0, 0, 0]).unwrap()
        } else {
            stmt.query(params![keys, 1, 2000]).unwrap()
        };
        let row = rows.next().unwrap().unwrap();
        assert_eq!(row.get::<_, i64>(0).unwrap(), i64::from(cold_path));
        assert_eq!(row.get::<_, i64>(1).unwrap(), 1);
        assert!(rows.next().unwrap().is_none());
        drop(rows);
        assert!(stmt.get_status(rusqlite::StatementStatus::FullscanStep) < 10);
    }
}

fn steps(db: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql], seek: &str) -> i32 {
    let plan = db
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map(args, |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n");
    assert!(plan.contains(seek), "{plan}");
    assert!(!plan.contains("_pending"), "{plan}");
    let mut stmt = db.prepare(sql).unwrap();
    let mut rows = stmt.query(args).unwrap();
    while rows.next().unwrap().is_some() {}
    drop(rows);
    stmt.get_status(rusqlite::StatementStatus::VmStep)
}

fn history_and_quota_steps(db: &Connection) -> [i32; 12] {
    let (snapshot_hot, snapshot_cold) = queries::snapshot_sql();
    let (count_hot, count_cold) = queries::snapshot_count_sql();
    let (dashboard_cold, dashboard_hot) = queries::dashboard_probe_sql();
    let (summary_hot, summary_cold) = queries::probe_summary_sql(true, true);
    let snapshot = "SEARCH h USING INDEX snapshots_node_received (node_id=?";
    let probe = "SEARCH h USING INDEX probe_node_task_time (node_id=? AND task_id=?";
    let keys = r#"[["target","task"]]"#;
    [
        steps(
            db,
            &count_hot,
            params!["target", 0, 2000],
            "SEARCH s USING INDEX snapshots_node_received (node_id=?",
        ),
        steps(
            db,
            &count_cold,
            params!["target", 0, 0, 0],
            "SEARCH m USING INDEX snapshot_minutes_node_time (node_id=?",
        ),
        steps(db, &snapshot_hot, params!["target", 0, 2000], snapshot),
        steps(db, &snapshot_cold, params!["target", 0, 0, 0], snapshot),
        steps(db, &dashboard_hot, params![keys, 0, 2000], probe),
        steps(db, &dashboard_cold, params![keys, 0, 0, 0], probe),
        steps(db, &summary_hot, params!["target", "task", 0, 2000], probe),
        steps(db, &summary_cold, params!["target", "task", 0, 0, 0], probe),
        steps(
            db,
            &queries::quantiles_sql(),
            params!["target", "task", 0, 2000, 0, 0, 0],
            probe,
        ),
        steps(
            db,
            &queries::persisted_probe_sql(),
            params!["target", 0, 0, r#"["task"]"#, 0],
            probe,
        ),
        steps(
            db,
            crate::storage::SNAPSHOT_BUCKET_COUNT_SQL,
            params!["target", 0],
            "USING INDEX snapshots_node_received (node_id=?",
        ),
        steps(
            db,
            crate::control::PROBE_BUCKET_COUNT_SQL,
            params!["target", "task", 0],
            "USING INDEX probe_node_task_time (node_id=? AND task_id=?",
        ),
    ]
}

fn insert_same_minute_rows(db: &Connection, first: i64, last: i64) {
    // Row zero is the selected pair. Remaining rows share its timestamp and
    // mix pending/persisted rows, other nodes and other tasks on the same node.
    let seq = "WITH RECURSIVE seq(i) AS (VALUES(?1) UNION ALL SELECT i+1 FROM seq WHERE i<?2)";
    db.execute(
        &format!(
            "{seq} INSERT INTO hot.snapshots(node_id,sample_id,collected_at_ms,received_at_ms,
             uptime_seconds,cpu_usage_percent,load_one,load_five,load_fifteen,memory_total_bytes,
             memory_used_bytes,swap_total_bytes,swap_used_bytes,disk_total_bytes,disk_used_bytes,
             network_receive_bytes_per_second,network_transmit_bytes_per_second,
             network_total_received_bytes,network_total_transmitted_bytes,persisted)
             SELECT CASE WHEN i=0 THEN 'target' ELSE 'node-'||i END,i,1000,1000,
             0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,i%2 FROM seq"
        ),
        params![first, last],
    )
    .unwrap();
    db.execute(
        &format!(
            "{seq} INSERT INTO hot.probe_results(node_id,task_id,sample_id,collected_at_ms,
             received_at_ms,latency_ms,success,persisted)
             SELECT CASE WHEN i%4<2 THEN 'target' ELSE 'node-'||i END,
             CASE WHEN i=0 OR i%4>=2 THEN 'task' ELSE 'task-'||i END,i,1000,1000,10,1,i%2 FROM seq"
        ),
        params![first, last],
    )
    .unwrap();
}

#[test]
fn history_and_quota_seeks_have_bounded_work_with_unrelated_hot_rows() {
    let (_dir, storage, _node) = fixture();
    let db = storage.connection().unwrap();
    insert_same_minute_rows(&db, 0, 0);
    flush(&db, 2000, true).unwrap();
    let baseline = history_and_quota_steps(&db);
    insert_same_minute_rows(&db, 1, 2048);
    let loaded = history_and_quota_steps(&db);
    for (before, after) in baseline.into_iter().zip(loaded) {
        assert!(after <= before + 32, "VM steps: {before} to {after}");
    }
}

#[test]
fn history_skips_hot_seeks_for_minutes_before_the_lower_bound() {
    let (_dir, storage, _node) = fixture();
    let db = storage.connection().unwrap();
    insert_same_minute_rows(&db, 0, 0);
    flush(&db, 2000, true).unwrap();
    // Move the persisted copies into the next minute. The target cold bucket
    // contributes the same data with or without the conservative shortcut.
    db.execute_batch(
        "UPDATE hot.snapshots SET received_at_ms=61000;
         UPDATE hot.probe_results SET received_at_ms=61000;",
    )
    .unwrap();
    let (_, snapshot) = queries::snapshot_sql();
    let (_, count) = queries::snapshot_count_sql();
    let (_, summary) = queries::probe_summary_sql(true, true);
    let quantiles = queries::quantiles_sql();
    let persisted = queries::persisted_probe_sql();
    let work = |bound: Option<i64>| {
        [
            steps(&db, &count, params!["target", 0, 0, bound], "SEARCH h"),
            steps(&db, &snapshot, params!["target", 0, 0, bound], "SEARCH h"),
            steps(
                &db,
                &summary,
                params!["target", "task", 0, 0, bound],
                "SEARCH h",
            ),
            steps(
                &db,
                &quantiles,
                params!["target", "task", 0, 2000, 0, 0, bound],
                "SEARCH h",
            ),
            steps(
                &db,
                &persisted,
                params!["target", 0, 0, r#"["task"]"#, bound],
                "SEARCH h",
            ),
        ]
    };
    let full = work(Some(0));
    for bound in [None, Some(60_000)] {
        for (short, full) in work(bound).into_iter().zip(full) {
            assert!(short < full, "VM steps: {short} vs {full}");
        }
    }
}

#[test]
fn snapshot_quota_counts_persisted_and_pending_samples_at_the_boundary() {
    let (_dir, storage, node) = fixture();
    let bucket = minute();
    let token = hash_token(&node.agent_token);
    // Model a dense imported minute without triggering the live spacing limit.
    {
        let db = storage.connection().unwrap();
        for offset in 0..63 {
            let now = bucket + offset;
            let snapshot = sample(now, 100, 200);
            crate::storage::insert_snapshot(&db, &node.node_id, &snapshot, to_i64(now).unwrap())
                .unwrap();
        }
        flush(&db, bucket + 100, true).unwrap();
    }
    let ingest = |offset| {
        let now = bucket + offset;
        storage.ingest(&token, &sample(now, 100, 200), now)
    };
    ingest(2000).unwrap();
    assert!(matches!(ingest(4000), Err(StorageError::RateLimited)));
    ingest(MINUTE).unwrap();
}
