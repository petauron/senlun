use super::*;
use crate::{
    control_tests::{fixture, sample},
    storage::{Storage, hash_token, unix_time_ms},
};
use senlun_protocol::{ProbeBatch, ProbeResult};

fn minute() -> u64 {
    unix_time_ms().unwrap() / MINUTE * MINUTE
}
fn total(storage: &Storage) -> u64 {
    storage
        .metrics_reader()
        .unwrap()
        .query_row(
            "SELECT coalesce(sum(samples),0) FROM snapshot_minutes",
            [],
            |r| read_u64(r, 0),
        )
        .unwrap()
}

fn flush(db: &Connection, now: u64, include_open: bool) -> Result<(), StorageError> {
    while flush_chunk(db, now, include_open)? > 0 {}
    Ok(())
}

// Capture each raw record before eviction so expected groups are independent
// of both history queries and of the persisted minute payload.
fn add_snapshot(db: &Connection, node: &str, at: u64, up: u16) -> SnapshotMinute {
    let mut snapshot = sample(at, u64::from(up), u64::from(up) * 2);
    snapshot.cpu_usage_percent = f32::from(up);
    crate::storage::insert_snapshot(db, node, &snapshot, to_i64(at).unwrap()).unwrap();
    let sql = format!("SELECT {SNAPSHOT_COLUMNS} FROM hot_snapshots WHERE sample_id=?1");
    let args = [&snapshot.sample_id];
    let record = db
        .query_row(&sql, args, |row| snapshot_row(row, false))
        .unwrap();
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

#[test]
fn snapshot_history_counts_only_exact_hot_rows_while_minutes_are_covered() {
    let (_dir, storage, node) = fixture();
    let db = storage.metrics_writer_raw().unwrap();
    let node = node.node_id.as_str();
    let base = minute();
    let first = add_snapshot(&db, node, base + 1000, 80);
    let second = add_snapshot(&db, node, base + 4000, 20);
    let mut both = first.clone();
    both.merge(&second);
    let check = |from: u64, to: u64, limit, width, groups: &[(&SnapshotMinute, u64)]| {
        let series = history(&db, node, base + from, base + to, limit).unwrap();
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
    let db = storage.metrics_writer_raw().unwrap();
    let oldest = add_snapshot(&db, node, base - 12 * hour, 10);
    let older = add_snapshot(&db, node, base - 3 * hour, 20);
    let mut pair = add_snapshot(&db, node, base + 1000, 90);
    pair.merge(&add_snapshot(&db, node, base + 4000, 50));
    flush(&db, base + HOT_WINDOW + 2000, false).unwrap();
    // Only the second persisted hot row remains. Even a window between the
    // two samples includes the full cold minute and both actual timestamps.
    let start = base + 2000;
    let end = base + 3000;
    let series = history(&db, node, start, end, 1000).unwrap();
    assert_snapshot_series(&series, start, end, MINUTE, &[(&pair, MINUTE)]);
    drop(db);
    drop(storage);

    let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    let db = storage.metrics_writer_raw().unwrap();
    let series = history(&db, node, start, end, 1000).unwrap();
    assert_snapshot_series(&series, start, end, MINUTE, &[(&pair, MINUTE)]);
    let late = add_snapshot(&db, node, base + 7000, 30);
    pair.merge(&late);
    drop(db);

    let end = base + 7000;
    let limit = crate::MAX_HISTORY_POINTS;
    for (hours, width) in [(1, MINUTE), (4, MINUTE), (24, 2 * MINUTE)] {
        let series = storage.history(node, hours, limit, end).unwrap();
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
    let series = storage.history(node, 1, 1, end).unwrap();
    let width = hour + MINUTE;
    assert_snapshot_series(&series, end - hour, end, width, &[(&pair, width)]);
    assert_eq!(series.records[0]["net_total_up"], 30);
    assert_eq!(series.records[0]["net_total_down"], 60);
}

#[test]
fn mixed_snapshot_bucket_matches_write_summary_in_both_time_orders() {
    for hot_offset in [1000, 5000] {
        let (_dir, storage, node) = fixture();
        let db = storage.metrics_writer_raw().unwrap();
        let start = minute();
        let node = node.node_id.as_str();
        let cold = add_snapshot(&db, node, start + 3000, 81);
        flush(&db, start + 4000, true).unwrap();
        db.execute("DELETE FROM hot_snapshots", []).unwrap();
        let mut expected = add_snapshot(&db, node, start + hot_offset, 22);
        expected.merge(&cold);
        let end = start + 6000;
        let series = history(&db, node, start, end, 1).unwrap();
        assert_snapshot_series(&series, start, end, MINUTE, &[(&expected, MINUTE)]);
    }
}

#[test]
fn sealed_history_is_weighted_and_never_double_counts_hot_rows() {
    let (_dir, storage, node) = fixture();
    let start = minute();
    let token = hash_token(&node.agent_token);
    for (offset, cpu, up) in [(1000, 10.0, 100), (4000, 90.0, 200), (61_000, 30.0, 400)] {
        let mut snapshot = sample(start + offset, up, up * 2);
        snapshot.cpu_usage_percent = cpu;
        storage.ingest(&token, &snapshot, start + offset).unwrap();
    }
    let before = storage
        .history(&node.node_id, 1, 500, start + 62_000)
        .unwrap();
    assert_eq!(before.coverage.source_points, 3);
    assert_eq!(before.records.len(), 3);
    storage
        .flush_monitoring(start + 12 * MINUTE, false)
        .unwrap();
    assert_eq!(total(&storage), 3);
    let history = storage
        .history(&node.node_id, 1, 500, start + 12 * MINUTE)
        .unwrap();
    assert_eq!(history.coverage.source_points, 3);
    assert_eq!(history.records.len(), 2);
    assert_eq!(history.records[0]["cpu"], 50.0);
    let merged = storage
        .history(&node.node_id, 1, 1, start + 12 * MINUTE)
        .unwrap();
    assert!((merged.records[0]["cpu"].as_f64().unwrap() - 130.0 / 3.0).abs() < 1e-10);
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["selected_traffic"]["up_bytes"],
        300
    );
    storage
        .flush_monitoring(start + 13 * MINUTE, false)
        .unwrap();
    assert_eq!(total(&storage), 3);
    let db = storage.metrics_reader().unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('hot_snapshots','hot_probe_results')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap(),
        2
    );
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
        .history(&node.node_id, 1, 100, start + 8000)
        .unwrap();
    assert_eq!(before.coverage.source_points, 3);
    storage.flush_monitoring(start + 9000, true).unwrap();
    assert_eq!(total(&storage), 3);
    let after = storage
        .history(&node.node_id, 1, 100, start + 10_000)
        .unwrap();
    assert_eq!(after.coverage.source_points, 3);
    assert_eq!(
        storage
            .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
            .unwrap()["nodes"][0]["selected_traffic"]["up_bytes"],
        200
    );
}

#[test]
fn abrupt_restart_retains_durable_hot_history_and_committed_traffic_ledger() {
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
            .unwrap()["nodes"][0]["selected_traffic"]["up_bytes"],
        200
    );
    assert_eq!(
        storage
            .history(&node.node_id, 1, 100, start + 8000)
            .unwrap()
            .coverage
            .source_points,
        3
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
    storage
        .metrics_writer_raw()
        .unwrap()
        .execute_batch(
            "CREATE TABLE flush_parent(id INTEGER PRIMARY KEY);
             CREATE TABLE flush_child(id INTEGER REFERENCES flush_parent(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER reject_minute AFTER INSERT ON snapshot_minutes
             BEGIN INSERT INTO flush_child VALUES(999); END;",
        )
        .unwrap();
    assert!(storage.flush_monitoring(start + MINUTE, false).is_err());
    assert_eq!(total(&storage), 0);
    let db = storage.metrics_writer_raw().unwrap();
    assert_eq!(
        db.query_row("SELECT sum(persisted) FROM hot_snapshots", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.execute_batch("DROP TRIGGER reject_minute;").unwrap();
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
        scope_mode: None,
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
    assert_eq!(
        probe_history(&db, "unused", &[], 1, 1000).unwrap(),
        json!({"tasks":[], "records":[], "summary":[], "chart":[],
            "chart_source_points":0, "chart_bucket_ms":2, "history_resolution_ms":0,
            "range_start_unix_ms":1, "range_end_unix_ms":1000})
    );
}

#[test]
fn mixed_probe_history_preserves_full_records() {
    let (_dir, storage, node) = fixture();
    let node = node.node_id.as_str();
    let mut tasks = [task(&storage, node), task(&storage, node)];
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    let db = storage.metrics_writer_raw().unwrap();
    let start = minute();
    let cold = start + 3000;
    let hot = start + MINUTE;
    let insert = |at: u64, latency: Option<f64>| {
        let ts = to_i64(at).unwrap();
        for task in &tasks {
            let p = probe(&task.id, at, latency);
            db.execute(
                "INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,
                 received_at_ms,latency_ms,success,error) VALUES(?1,?2,?3,?4,?4,?5,?6,?7)",
                params![node, task.id, p.sample_id, ts, latency, p.success, p.error],
            )
            .unwrap();
        }
    };
    insert(start, Some(10.0));
    insert(cold, None);
    flush(&db, cold, true).unwrap();
    db.execute("DELETE FROM hot_probe_results", []).unwrap();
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
        assert_eq!(
            probe_history(&db, node, selected, start, hot).unwrap(),
            json!({"tasks":definitions,"records":records,"summary":summaries,"chart":chart,
                "chart_source_points":3 * selected.len(),"chart_bucket_ms":MINUTE,
                "history_resolution_ms":MINUTE,"range_start_unix_ms":start,"range_end_unix_ms":hot})
        );
    }
}

fn matching_history(storage: &Storage, node: &str, hours: u32, now: u64) -> Value {
    storage
        .probe_history(node, hours, crate::DEFAULT_RETENTION_DAYS, now)
        .unwrap()
}

#[test]
fn compatible_history_preserves_recent_order_and_full_window_statistics() {
    let (_dir, storage, node) = fixture();
    let id = &node.node_id;
    let now = minute();
    let empty = matching_history(&storage, id, 4, now);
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
        let all = matching_history(&storage, id, hours, now);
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
        let db = storage.metrics_reader().unwrap();
        let selected =
            probe_history(&db, id, std::slice::from_ref(&first), now - window, now).unwrap();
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

fn expected_percentile(sorted: &[f64], percentile: usize) -> Option<f64> {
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
        .probe_history(
            &node.node_id,
            1,
            crate::DEFAULT_RETENTION_DAYS,
            start + 12 * MINUTE,
        )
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
            (summary[name].as_f64().unwrap() - expected_percentile(&values, p).unwrap()).abs()
                < 1e-10
        );
    }
    let db = storage.metrics_reader().unwrap();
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
#[allow(clippy::too_many_lines)]
fn repeated_same_minute_restarts_are_bounded_and_retries_do_not_count_twice() {
    let (dir, mut storage, node) = fixture();
    let start = minute();
    let task = task(&storage, &node.node_id);
    let mut first_batch = None;
    {
        let db = storage.metrics_writer_raw().unwrap();
        for i in 0..30_u32 {
            let now = start + 1000 + u64::from(i) * 10;
            let result = probe(&task.id, now, Some(10.123 + f64::from(i) * 0.321));
            db.execute(
                "INSERT INTO hot_probe_results
                 (node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
                 VALUES(?1,?2,?3,?4,?4,?5,1)",
                params![
                    node.node_id,
                    task.id,
                    result.sample_id,
                    to_i64(now).unwrap(),
                    result.latency_ms
                ],
            )
            .unwrap();
            db.execute(
                "INSERT INTO recent_sample_ids(node_id,kind,task_id,sample_id,expires_at_ms)
                 VALUES(?1,2,?2,?3,?4)",
                params![
                    node.node_id,
                    task.id,
                    result.sample_id,
                    to_i64(now + 660_000).unwrap()
                ],
            )
            .unwrap();
            if first_batch.is_none() {
                first_batch = Some(ProbeBatch {
                    schema_version: 1,
                    results: vec![result],
                });
            }
        }
        db.execute(
            "INSERT INTO probe_last_received(node_id,task_id,last_received_at_ms,bucket_ms,bucket_count)
             VALUES(?1,?2,?3,?4,30)",
            params![
                node.node_id,
                task.id,
                to_i64(start + 1290).unwrap(),
                to_i64(start).unwrap()
            ],
        )
        .unwrap();
    }
    storage.flush_monitoring(start + 1500, true).unwrap();
    drop(storage);
    storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    storage
        .ingest_probes(
            &node.agent_token,
            first_batch.as_ref().unwrap(),
            start + 1502,
        )
        .unwrap();

    for i in 30..32_u32 {
        let now = start + 6_500 + u64::from(i - 30) * 100;
        let result = probe(&task.id, now, Some(10.123 + f64::from(i) * 0.321));
        let batch = ProbeBatch {
            schema_version: 1,
            results: vec![result],
        };
        storage
            .ingest_probes(&node.agent_token, &batch, now)
            .unwrap();
        storage.flush_monitoring(now + 1, true).unwrap();
        if i == 30 {
            drop(storage);
            storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        }
        storage
            .ingest_probes(&node.agent_token, &batch, now + 2)
            .unwrap();
    }
    let extra = ProbeBatch {
        schema_version: 1,
        results: vec![probe(&task.id, start + 12_000, Some(30.0))],
    };
    assert!(matches!(
        storage.ingest_probes(&node.agent_token, &extra, start + 12_000),
        Err(StorageError::RateLimited)
    ));
    let history = matching_history(&storage, &node.node_id, 1, start + 13_000);
    assert_eq!(history["summary"][0]["samples"], 32);
    let read_probe_minute = |storage: &Storage| -> (String, ProbeMinute) {
        let raw: String = storage
            .metrics_reader()
            .unwrap()
            .query_row(
                "SELECT data FROM probe_minutes WHERE node_id=?1 AND task_id=?2",
                params![node.node_id, task.id],
                |r| r.get(0),
            )
            .unwrap();
        let bucket = decode(&raw).unwrap();
        (raw, bucket)
    };
    let (_before, bucket) = read_probe_minute(&storage);
    assert_eq!(bucket.latencies.len(), 32);
    storage
        .flush_monitoring(start + 12 * MINUTE, false)
        .unwrap();
    let (_after, bucket) = read_probe_minute(&storage);
    assert_eq!(bucket.latencies.len(), 32);
    assert!(bucket.recent_ids.is_empty());
}

fn populate_tier_samples(db: &Connection, node: &str, task: &str, at: [u64; 3]) {
    for (time, cpu) in at.into_iter().zip([10, 30, 50]) {
        add_snapshot(db, node, time, cpu);
    }
    for (time, latency) in at.into_iter().zip([Some(10.0), None, Some(50.0)]) {
        let p = probe(task, time, latency);
        db.execute(
            "INSERT INTO hot_probe_results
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
        let db = storage.metrics_writer_raw().unwrap();
        populate_tier_samples(&db, node, &task.id, at);
        flush(&db, base + 6 * MINUTE, true).unwrap();
        flush(&db, base + HOUR, false).unwrap();
        db.execute_batch(
            "CREATE TEMP TRIGGER fail_probe_rollup BEFORE INSERT ON probe_rollups
             BEGIN SELECT RAISE(ABORT, 'synthetic rollup failure'); END;",
        )
        .unwrap();
    }
    let first_cutover = base + 10 * HOUR + 5 * MINUTE;
    assert!(!storage.compact_history(first_cutover - 1).unwrap());
    assert!(storage.compact_history(first_cutover).is_err());
    assert_eq!(total(&storage), 3);
    storage
        .metrics_writer_raw()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_probe_rollup")
        .unwrap();
    for (now, resolution) in [
        (first_cutover, 5 * MINUTE),
        (base + 51 * HOUR, HOUR),
        (base + 26 * DAY, DAY),
    ] {
        while storage.compact_history(now).unwrap() {}
        let db = storage.metrics_reader().unwrap();
        let load = history(&db, node, base, base + DAY - 1, 1000).unwrap();
        assert_eq!(load.coverage.source_points, 3);
        assert_eq!(load.coverage.source_resolution_ms, Some(resolution));
        assert_eq!(load.coverage.bucket_ms % resolution, 0);
        let probes =
            probe_history(&db, node, std::slice::from_ref(&task), base, base + DAY - 1).unwrap();
        assert_eq!(probes["summary"][0]["samples"], 3);
        assert_eq!(probes["summary"][0]["p50_latency_ms"], 30.0);
        assert_eq!(probes["history_resolution_ms"], resolution);
        assert_eq!(probes["chart_bucket_ms"], resolution);
        let dashboard =
            dashboard_probe_windows(&db, &[(node, &task.id)], base, base + DAY, DAY / 10).unwrap();
        assert_eq!(dashboard[0].total.samples, 3);
    }
    // Restart reads the archive without a warm cache. An intersecting edge
    // includes the entire coarse bucket, even when only one minute is asked for.
    drop(storage);
    let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    {
        let db = storage.metrics_reader().unwrap();
        let start = base + 30 * MINUTE;
        let end = start + MINUTE;
        let chart = history(&db, node, start, end, 1000).unwrap();
        assert_eq!(chart.coverage.source_points, 3);
        assert_eq!(chart.records[0]["time"], format_timestamp(start));
        assert_eq!(chart.coverage.actual_end_unix_ms, Some(at[2]));
        let probes = probe_history(&db, node, std::slice::from_ref(&task), start, end).unwrap();
        assert_eq!(probes["chart"][0]["received_at_unix_ms"], start);
        assert_eq!(probes["records"][0]["received_at_unix_ms"], at[2]);
    }
    assert_eq!(storage.prune_expired(base + 31 * DAY - 1, 30).unwrap().0, 0);
    assert_eq!(storage.prune_expired(base + 31 * DAY, 30).unwrap().0, 2);
}

#[test]
fn retry_in_an_earlier_contribution_after_restart_does_not_double_count() {
    let (dir, storage, node) = fixture();
    let task = task(&storage, &node.node_id);
    let start = minute();
    let first = probe(&task.id, start + 1000, Some(1.25));
    {
        let db = storage.metrics_writer_raw().unwrap();
        for i in 0..32 {
            let id = if i == 0 {
                first.sample_id.clone()
            } else {
                uuid::Uuid::new_v4().to_string()
            };
            db.execute(
                "INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
                 VALUES(?1,?2,?3,?4,?4,1.25,1)",
                params![node.node_id, task.id, id, to_i64(start + 1000).unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO recent_sample_ids(node_id,kind,task_id,sample_id,expires_at_ms)
                 VALUES(?1,2,?2,?3,?4)",
                params![node.node_id, task.id, id, to_i64(start + 660_000).unwrap()],
            )
            .unwrap();
        }
    }
    storage.flush_monitoring(start + 2000, true).unwrap();
    let exact = storage
        .probe_history(
            &node.node_id,
            1,
            crate::DEFAULT_RETENTION_DAYS,
            start + 2000,
        )
        .unwrap();
    assert_eq!(exact["history_resolution_ms"], 0);
    assert_eq!(exact["chart_source_points"], 32);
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
        .probe_history(
            &node.node_id,
            1,
            crate::DEFAULT_RETENTION_DAYS,
            start + 4000,
        )
        .unwrap();
    assert_eq!(history["summary"][0]["samples"], 32);
    assert_eq!(history["chart_source_points"], 32);
    assert_eq!(history["summary"][0]["avg_latency_ms"], 1.25);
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
            .probe_history(
                &node.node_id,
                1,
                crate::DEFAULT_RETENTION_DAYS,
                start + 10_000,
            )
            .unwrap();
        assert_eq!(detail["summary"][0]["p95_latency_ms"], 10.0);
        assert_eq!(detail["chart_source_points"], samples);
        assert_eq!(detail["history_resolution_ms"], resolution);
        let db = storage.metrics_reader().unwrap();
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
fn emerald_capacity_follows_the_last_sample_in_live_state_and_minute_storage() {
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
    storage
        .ingest(&hash_token(&node.agent_token), &latest, now)
        .unwrap();
    let check = |storage: &Storage| {
        let statuses = storage.emerald_statuses(90, 100, None).unwrap();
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
    let before = storage
        .emerald_dashboard(90, 100, None)
        .unwrap()
        .dashboard();
    storage.flush_monitoring(now, true).unwrap();
    drop(storage);
    let storage = Storage::open(&directory.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
    let statuses = storage
        .emerald_statuses(90, 100, Some(&node.node_id))
        .unwrap();
    let clients = storage
        .emerald_dashboard(90, 100, Some(&node.node_id))
        .unwrap()
        .clients;
    assert_eq!(json!(statuses), before["statuses"]);
    assert_eq!(json!(clients), before["clients"]);
}

fn synth_uuid(prefix: &str, i: i64) -> String {
    format!("{prefix}-0000-4000-8000-{i:012}")
}

#[test]
fn dashboard_batch_queries_seek_selected_pairs_with_unrelated_history() {
    let (_dir, storage, _node) = fixture();
    let db = storage.metrics_writer_raw().unwrap();
    db.execute_batch(
        "WITH RECURSIVE seq(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM seq WHERE i<511)
        INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,received_at_ms,latency_ms,success)
        SELECT printf('10000000-0000-4000-8000-%012d',i),
               printf('20000000-0000-4000-8000-%012d',i%2),
               'sample',1000,1000,10,1 FROM seq",
    )
    .unwrap();
    flush(&db, 2000, true).unwrap();
    // Keep both sides populated. Only one of the two selected pairs has a hot copy.
    db.execute(
        "DELETE FROM hot_probe_results WHERE node_id=?1",
        [synth_uuid("10000000", 3)],
    )
    .unwrap();
    let keys = json!([
        [synth_uuid("10000000", 2), synth_uuid("20000000", 0)],
        [synth_uuid("10000000", 3), synth_uuid("20000000", 1)]
    ])
    .to_string();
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

const TARGET_NODE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const TARGET_TASK: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

fn history_and_quota_steps(db: &Connection) -> [i32; 10] {
    let (snapshot_hot, snapshot_cold) = queries::snapshot_sql();
    let (count_hot, count_cold) = queries::snapshot_count_sql();
    let (dashboard_cold, dashboard_hot) = queries::dashboard_probe_sql();
    let (summary_hot, summary_cold) = queries::probe_summary_sql(true);
    let snapshot = "SEARCH h USING INDEX hot_snapshots_node_time (node_id=?";
    let probe = "SEARCH h USING INDEX hot_probe_node_task_time (node_id=? AND task_id=?";
    let keys = json!([[TARGET_NODE, TARGET_TASK]]).to_string();
    let task_list = json!([TARGET_TASK]).to_string();
    [
        steps(
            db,
            &count_hot,
            params![TARGET_NODE, 0, 2000],
            "SEARCH s USING INDEX hot_snapshots_node_time (node_id=?",
        ),
        steps(
            db,
            &count_cold,
            params![TARGET_NODE, 0, 0, 0],
            "SEARCH m USING INDEX sqlite_autoindex_snapshot_minutes_1 (node_id=?",
        ),
        steps(db, &snapshot_hot, params![TARGET_NODE, 0, 2000], snapshot),
        steps(db, &snapshot_cold, params![TARGET_NODE, 0, 0, 0], snapshot),
        steps(db, &dashboard_hot, params![keys, 0, 2000], probe),
        steps(db, &dashboard_cold, params![keys, 0, 0, 0], probe),
        steps(
            db,
            &summary_hot,
            params![TARGET_NODE, TARGET_TASK, 0, 2000],
            probe,
        ),
        steps(
            db,
            &summary_cold,
            params![TARGET_NODE, TARGET_TASK, 0, 0, 0],
            probe,
        ),
        steps(
            db,
            &queries::quantiles_sql(),
            params![TARGET_NODE, TARGET_TASK, 0, 2000, 0, 0, 0],
            probe,
        ),
        steps(
            db,
            &queries::persisted_probe_sql(),
            params![TARGET_NODE, 0, 0, task_list, 0],
            probe,
        ),
    ]
}

fn insert_same_minute_rows(db: &Connection, first: i64, last: i64) {
    // Row zero is the selected pair. Remaining rows share its timestamp and
    // mix pending/persisted rows, other nodes and other tasks on the same node.
    let seq = "WITH RECURSIVE seq(i) AS (VALUES(?1) UNION ALL SELECT i+1 FROM seq WHERE i<?2)";
    db.execute(
        &format!(
            "{seq} INSERT INTO hot_snapshots(node_id,sample_id,collected_at_ms,received_at_ms,
             uptime_seconds,cpu_usage_percent,load_one,load_five,load_fifteen,memory_total_bytes,
             memory_used_bytes,swap_total_bytes,swap_used_bytes,disk_total_bytes,disk_used_bytes,
             net_rx_bps,net_tx_bps,net_total_rx_bytes,net_total_tx_bytes,persisted)
             SELECT CASE WHEN i=0 THEN '{TARGET_NODE}' ELSE printf('10000000-0000-4000-8000-%012d',i) END,
             CAST(i AS TEXT),1000,1000,
             0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,i%2 FROM seq"
        ),
        params![first, last],
    )
    .unwrap();
    db.execute(
        &format!(
            "{seq} INSERT INTO hot_probe_results(node_id,task_id,sample_id,collected_at_ms,
             received_at_ms,latency_ms,success,persisted)
             SELECT CASE WHEN i%4<2 THEN '{TARGET_NODE}' ELSE printf('10000000-0000-4000-8000-%012d',i) END,
             CASE WHEN i=0 OR i%4>=2 THEN '{TARGET_TASK}' ELSE printf('20000000-0000-4000-8000-%012d',i) END,
             CAST(i AS TEXT),1000,1000,10,1,i%2 FROM seq"
        ),
        params![first, last],
    )
    .unwrap();
}

#[test]
fn history_and_quota_seeks_have_bounded_work_with_unrelated_hot_rows() {
    let (_dir, storage, _node) = fixture();
    let db = storage.metrics_writer_raw().unwrap();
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
    let db = storage.metrics_writer_raw().unwrap();
    insert_same_minute_rows(&db, 0, 0);
    flush(&db, 2000, true).unwrap();
    // Move the persisted copies into the next minute. The target cold bucket
    // contributes the same data with or without the conservative shortcut.
    db.execute_batch(
        "UPDATE hot_snapshots SET received_at_ms=61000;
         UPDATE hot_probe_results SET received_at_ms=61000;",
    )
    .unwrap();
    let (_, snapshot) = queries::snapshot_sql();
    let (_, count) = queries::snapshot_count_sql();
    let (_, summary) = queries::probe_summary_sql(true);
    let quantiles = queries::quantiles_sql();
    let persisted = queries::persisted_probe_sql();
    let task_list = json!([TARGET_TASK]).to_string();
    let work = |bound: Option<i64>| {
        [
            steps(&db, &count, params![TARGET_NODE, 0, 0, bound], "SEARCH h"),
            steps(
                &db,
                &snapshot,
                params![TARGET_NODE, 0, 0, bound],
                "SEARCH h",
            ),
            steps(
                &db,
                &summary,
                params![TARGET_NODE, TARGET_TASK, 0, 0, bound],
                "SEARCH h",
            ),
            steps(
                &db,
                &quantiles,
                params![TARGET_NODE, TARGET_TASK, 0, 2000, 0, 0, bound],
                "SEARCH h",
            ),
            steps(
                &db,
                &persisted,
                params![TARGET_NODE, 0, 0, task_list, bound],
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
    // Seed 63 samples in the same minute and advance node_live_state's O(1) guard counter.
    storage
        .ingest(&token, &sample(bucket, 100, 200), bucket)
        .unwrap();
    {
        let db = storage.metrics_writer_raw().unwrap();
        for offset in 1..63 {
            let now = bucket + offset;
            let snapshot = sample(now, 100, 200);
            crate::storage::insert_snapshot(&db, &node.node_id, &snapshot, to_i64(now).unwrap())
                .unwrap();
        }
        db.execute(
            "UPDATE node_live_state SET snapshot_bucket_ms=?1, snapshot_bucket_count=63, last_seen_at_ms=?2 WHERE node_id=?3",
            params![to_i64(bucket).unwrap(), to_i64(bucket + 62).unwrap(), node.node_id],
        )
        .unwrap();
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

#[test]
fn concurrent_history_and_probe_reads_stay_consistent_during_flush_and_compaction() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let (_dir, storage, node) = fixture();
    let storage = Arc::new(storage);
    let probe_task = task(&storage, &node.node_id);
    let token_hash = hash_token(&node.agent_token);
    let agent_token = node.agent_token.clone();
    let node_id = node.node_id.clone();

    // Seed 24 past minutes older than the 600-minute promotion threshold so compaction
    // genuinely promotes rows from `snapshot_minutes`/`probe_minutes` into `*_rollups`
    // while concurrent readers run `history`, `probe_history`, and `emerald_dashboard`.
    let base = minute() - 12 * 3_600_000;
    let total_seeded = 24_u64;
    for m in 0..total_seeded {
        let at = base + m * MINUTE + 1000;
        storage
            .ingest(&token_hash, &sample(at, 1000 + m * 10, 2000 + m * 10), at)
            .unwrap();
        storage
            .ingest_probes(
                &agent_token,
                &senlun_protocol::ProbeBatch {
                    schema_version: 1,
                    results: vec![probe(
                        &probe_task.id,
                        at,
                        Some(10.0 + f64::from(u32::try_from(m).unwrap())),
                    )],
                },
                at,
            )
            .unwrap();
    }

    let stop = Arc::new(AtomicBool::new(false));
    let reader_storage = Arc::clone(&storage);
    let reader_stop = Arc::clone(&stop);
    let reader_node = node_id.clone();
    let end_ts = base + total_seeded * MINUTE + 30_000;

    let reader = std::thread::spawn(move || {
        let mut iterations = 0_usize;
        while !reader_stop.load(Ordering::Relaxed) || iterations < 40 {
            let hist = reader_storage
                .history(&reader_node, 6, 500, end_ts)
                .unwrap();
            assert_eq!(
                hist.coverage.source_points, total_seeded,
                "snapshot history double-counted or dropped rows during concurrent flush/compaction"
            );
            let ph = reader_storage
                .probe_history(&reader_node, 6, 7, end_ts)
                .unwrap();
            assert_eq!(
                ph["chart_source_points"].as_u64().unwrap(),
                total_seeded,
                "probe history double-counted or dropped rows during concurrent flush/compaction"
            );
            let dash = reader_storage
                .emerald_dashboard(90, 50, Some(&reader_node))
                .unwrap();
            assert_eq!(dash.clients.len(), 1);
            iterations += 1;
        }
        iterations
    });

    // Interleave flush, hot eviction, and real 600m->5m rollup compaction concurrently with readers.
    let now_for_compact = base + 14 * 3_600_000;
    let mut compacted_any = false;
    for _ in 0..16 {
        let _ = storage
            .flush_monitoring_chunk(now_for_compact, true)
            .unwrap();
        let _ = storage.prune_expired(now_for_compact, 30).unwrap();
        if storage.compact_history(now_for_compact).unwrap() {
            compacted_any = true;
        }
        std::thread::yield_now();
    }
    stop.store(true, Ordering::Relaxed);
    let reads = reader.join().unwrap();
    assert!(reads >= 40);
    assert!(
        compacted_any,
        "compaction must genuinely promote minute rows into rollup tiers"
    );
    let mconn = storage.metrics_reader().unwrap();
    let snap_rollups: i64 = mconn
        .query_row("SELECT COUNT(*) FROM snapshot_rollups", [], |r| r.get(0))
        .unwrap();
    let probe_rollups: i64 = mconn
        .query_row("SELECT COUNT(*) FROM probe_rollups", [], |r| r.get(0))
        .unwrap();
    assert!(snap_rollups > 0 && probe_rollups > 0);
}

#[test]
fn deep_rollback_protected_hot_snapshot_never_double_counts_after_rollup_compaction() {
    let (_dir, storage, node) = fixture();
    let hash = hash_token(&node.agent_token);
    let t_a = 1_760_043_900_000_u64; // 12:05 UTC (minute aligned)
    let t_b = t_a - 12 * 3_600_000; // 00:05 UTC (12h deep rollback, > 600m rollup threshold!)
    let t_flush = t_a + 2 * 60_000; // 12:07 UTC (A still inside 10m hot window!)
    let t_evict = t_a + 12 * 60_000; // 12:17 UTC (A + B both past 10m hot window!)

    let mut snap_a = sample(t_a, 1000, 2000);
    snap_a.cpu_usage_percent = 20.0;
    let mut snap_b = sample(t_b, 50, 2050);
    snap_b.cpu_usage_percent = 80.0;

    // 1. Commit A at 12:05, then deep-rollback B at 00:05 (`id(B) > id(A)`).
    storage.ingest(&hash, &snap_a, t_a).unwrap();
    storage.ingest(&hash, &snap_b, t_b).unwrap();

    let assert_exact_two = |label: &str, now_query: u64| {
        let series = storage.history(&node.node_id, 24, 100, now_query).unwrap();
        assert_eq!(
            series.coverage.source_points, 2,
            "{label}: expected exact source_points == 2 (0 double counting), got {}",
            series.coverage.source_points
        );
        let cpus: Vec<f64> = series
            .records
            .iter()
            .filter_map(|r| r["cpu"].as_f64())
            .collect();
        assert_eq!(cpus.len(), 2, "{label}: expected 2 distinct points");
        assert!(
            (cpus[0] - 80.0).abs() < 0.01 && (cpus[1] - 20.0).abs() < 0.01,
            "{label}: unexpected CPU statistics: {cpus:?}"
        );
    };

    // Stage 1: Before flush (both A and B unpersisted in hot_snapshots).
    assert_exact_two("before-flush", t_flush);

    // Stage 2: After flush at 12:07 — B is persisted=1 AND still protected in hot_snapshots because A is hot!
    storage.flush_monitoring(t_flush, false).unwrap();
    {
        let m = storage.metrics_reader().unwrap();
        let b_in_hot: i64 = m
            .query_row(
                "SELECT COUNT(*) FROM hot_snapshots WHERE node_id = ?1 AND received_at_ms = ?2 AND persisted = 1",
                rusqlite::params![node.node_id, crate::storage::to_i64(t_b).unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            b_in_hot, 1,
            "B must remain in hot_snapshots while anchor A is inside the 10m hot window"
        );
    }
    assert_exact_two("after-flush", t_flush);

    // Stage 3: Compact history at 12:07 — B's snapshot_minutes (>600m old) compacts into snapshot_rollups
    // and is deleted from snapshot_minutes while B STILL resides in hot_snapshots!
    assert!(storage.compact_history(t_flush).unwrap());
    {
        let m = storage.metrics_reader().unwrap();
        let b_minutes: i64 = m
            .query_row(
                "SELECT COUNT(*) FROM snapshot_minutes WHERE node_id = ?1 AND bucket_ms = ?2",
                rusqlite::params![node.node_id, crate::storage::to_i64(t_b).unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        let b_rollups: i64 = m
            .query_row(
                "SELECT COUNT(*) FROM snapshot_rollups WHERE node_id = ?1",
                [&node.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let b_still_hot: i64 = m
            .query_row(
                "SELECT COUNT(*) FROM hot_snapshots WHERE node_id = ?1 AND received_at_ms = ?2",
                rusqlite::params![node.node_id, crate::storage::to_i64(t_b).unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            b_minutes, 0,
            "B's minute row must be compacted out of snapshot_minutes"
        );
        assert!(b_rollups > 0, "B must be present in snapshot_rollups");
        assert_eq!(
            b_still_hot, 1,
            "B must still reside in hot_snapshots while A is hot"
        );
    }
    assert_exact_two("after-compaction-with-protected-hot-row", t_flush);

    // Stage 4: Advance past A's 10m hot window (12:17) -> both A and B evict cleanly from hot_snapshots!
    storage.flush_monitoring(t_evict, false).unwrap();
    {
        let m = storage.metrics_reader().unwrap();
        let hot_left: i64 = m
            .query_row(
                "SELECT COUNT(*) FROM hot_snapshots WHERE node_id = ?1",
                [&node.node_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            hot_left, 0,
            "both A and B must evict once A leaves the 10m hot window"
        );
    }
    assert_exact_two("after-eviction", t_evict);
}
