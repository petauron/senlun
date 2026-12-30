use super::*;
use crate::control_tests::{fixture, sample};
use crate::storage::{hash_token, unix_time_ms};
use senlun_protocol::{ProbeBatch, ProbeResult};

fn input(token: &str, now: u64, up: u64, down: u64) -> Input {
    Input::Snapshot {
        token_hash: hash_token(token),
        snapshot: Box::new(sample(now, up, down)),
        received_at: now,
    }
}
fn count(storage: &Storage) -> i64 {
    storage
        .metrics_reader()
        .unwrap()
        .query_row("SELECT count(*) FROM hot_snapshots", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn batch_preserves_every_sample_and_exact_deltas_across_duplicates_and_counter_reset() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let first = input(&node.agent_token, now, 1000, 2000);
    let next = input(&node.agent_token, now + 3000, 1100, 2200);
    let reset = input(&node.agent_token, now + 6000, 20, 30);
    let last = input(&node.agent_token, now + 9000, 50, 80);
    let bad = input("invalid-credential", now + 3000, 9999, 9999);
    let too_fast = input(&node.agent_token, now + 100, 9999, 9999);
    let results = storage
        .ingest_batch(&[&first, &first, &bad, &too_fast, &next, &reset, &last])
        .unwrap();
    assert!(matches!(results[0], Ok(IngestOutcome::Inserted)));
    assert!(matches!(results[1], Ok(IngestOutcome::Deduplicated)));
    assert!(matches!(results[2], Err(StorageError::Unauthorized)));
    assert!(matches!(results[3], Err(StorageError::RateLimited)));
    assert!(results[4..].iter().all(Result::is_ok));
    assert_eq!(count(&storage), 4);
    let state = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(state["nodes"][0]["selected_traffic"]["up_bytes"], 130);
    assert_eq!(state["nodes"][0]["selected_traffic"]["down_bytes"], 250);
    let times: Vec<i64> = storage
        .metrics_reader()
        .unwrap()
        .prepare("SELECT collected_at_ms FROM hot_snapshots ORDER BY received_at_ms")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        times,
        [now, now + 3000, now + 6000, now + 9000].map(|v| i64::try_from(v).unwrap())
    );
}

#[test]
fn rejected_probe_batch_does_not_remove_other_requests_or_leave_partial_results() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let mut task = crate::control::ProbeDefinition {
        id: String::new(),
        name: "synthetic".into(),
        weight: 0,
        kind: senlun_protocol::ProbeKind::Tcp,
        target: "127.0.0.1:8080".into(),
        interval_seconds: 60,
        timeout_seconds: 1,
        enabled: true,
        scope_mode: None,
        node_ids: vec![node.node_id.clone()],
    };
    storage.save_probe(&mut task).unwrap();
    let mut other_task = task.clone();
    other_task.id.clear();
    storage.save_probe(&mut other_task).unwrap();
    let mut unassigned = task.clone();
    unassigned.id.clear();
    unassigned.node_ids = vec![crate::control_tests::enroll_node(&storage).node_id];
    storage.save_probe(&mut unassigned).unwrap();
    let result = ProbeResult {
        task_id: task.id,
        sample_id: uuid::Uuid::new_v4().to_string(),
        collected_at_unix_ms: now,
        latency_ms: Some(1.0),
        success: true,
        error: None,
    };
    let mut invalid = result.clone();
    invalid.task_id = unassigned.id;
    invalid.sample_id = uuid::Uuid::new_v4().to_string();
    let probes = Input::Probes {
        token: node.agent_token.clone(),
        batch: ProbeBatch {
            schema_version: 1,
            results: vec![
                ProbeResult {
                    sample_id: uuid::Uuid::new_v4().to_string(),
                    ..result.clone()
                },
                invalid,
            ],
        },
        received_at: now,
    };
    let single = |token: &str, result| Input::Probes {
        token: token.into(),
        batch: ProbeBatch {
            schema_version: 1,
            results: vec![result],
        },
        received_at: now,
    };
    let denied = single("invalid-credential", result.clone());
    let valid = single(&node.agent_token, result.clone());
    let cross_task = single(
        &node.agent_token,
        ProbeResult {
            task_id: other_task.id,
            ..result
        },
    );
    let snapshot = input(&node.agent_token, now, 100, 200);
    let results = storage
        .ingest_batch(&[&snapshot, &probes, &denied, &valid, &cross_task])
        .unwrap();
    assert!(matches!(
        results.as_slice(),
        [
            Ok(IngestOutcome::Inserted),
            Err(StorageError::InvalidInput(_)),
            Err(StorageError::Unauthorized),
            Ok(IngestOutcome::ProbesAccepted),
            Ok(IngestOutcome::ProbesAccepted),
        ]
    ));
    assert_eq!(count(&storage), 1);
    storage.flush_monitoring(now, true).unwrap();
    let db = storage.metrics_writer_raw().unwrap();
    assert_eq!(db.execute("DELETE FROM hot_probe_results", []).unwrap(), 2);
    drop(db);
    assert!(storage.ingest_batch(&[&cross_task]).unwrap()[0].is_ok());
    let rows: i64 = storage
        .metrics_reader()
        .unwrap()
        .query_row("SELECT count(*) FROM hot_probe_results", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn batch_reuses_valid_options_and_isolates_invalid_snapshots() {
    let (_dir, storage, good) = fixture();
    let now = unix_time_ms().unwrap();
    let first = input(&good.agent_token, now, 100, 200);
    let next = input(&good.agent_token, now + 3000, 125, 240);
    let mut bad_snap = sample(now, 100, 200);
    bad_snap.cpu_cores = 0;
    let invalid = Input::Snapshot {
        token_hash: hash_token(&good.agent_token),
        snapshot: Box::new(bad_snap),
        received_at: now,
    };
    let results = storage
        .ingest_batch(&[&invalid, &first, &invalid, &next])
        .unwrap();
    assert!(matches!(results[0], Err(StorageError::InvalidInput(_))));
    assert!(results[1].is_ok());
    assert!(matches!(results[2], Err(StorageError::InvalidInput(_))));
    assert!(results[3].is_ok());
    assert_eq!(count(&storage), 2);
    let db = storage.metrics_reader().unwrap();
    let ledger: (String, i64, i64, i64) = db
        .query_row(
            "SELECT node_id,accumulated_up,accumulated_down,(SELECT count(*) FROM node_live_state)
             FROM traffic_periods",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(ledger, (good.node_id, 25, 40, 1));
}

#[test]
fn batch_traffic_reset_distinguishes_missing_options_and_reset_transition() {
    // 2026-12-01 00:00 UTC. Missing options and explicit reset day 1 reset at the
    // boundary, while an active reset transition with a future effective_at_ms carries over.
    let boundary = 1_796_083_200_000_i64;
    let future_effective = 1_798_761_600_000_i64;
    for (seed, day, totals) in [(0_u8, 1_u8, (20, 30)), (1, 1, (20, 30)), (2, 1, (30, 50))] {
        let (_dir, storage, node) = fixture();
        {
            let db = storage.main_writer_raw().unwrap();
            match seed {
                0 => {}
                1 => {
                    db.execute(
                        "INSERT INTO node_options(node_id,traffic_reset_day,updated_at_ms) VALUES(?1,1,1)",
                        rusqlite::params![node.node_id],
                    )
                    .unwrap();
                }
                2 => {
                    db.execute(
                        "INSERT INTO node_options(
                             node_id,traffic_reset_day,traffic_reset_prev_day,
                             traffic_reset_effective_at_ms,updated_at_ms
                         ) VALUES(?1,1,15,?2,1)",
                        rusqlite::params![node.node_id, future_effective],
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
            let decoded = crate::control::options_or_none(&db, &node.node_id).unwrap();
            assert_eq!(crate::control::reset_day(decoded.as_ref()), day);
        }
        let boundary_u = u64::try_from(boundary).unwrap();
        let first = input(&node.agent_token, boundary_u - 6000, 100, 200);
        let next = input(&node.agent_token, boundary_u - 3000, 110, 220);
        let last = input(&node.agent_token, boundary_u, 130, 250);
        let results = storage.ingest_batch(&[&first, &next, &last]).unwrap();
        assert!(results.iter().all(Result::is_ok));
        let used: (i64, i64) = storage
            .metrics_reader()
            .unwrap()
            .query_row(
                "SELECT accumulated_up,accumulated_down FROM traffic_periods",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(used, totals);
    }
}

#[test]
fn commit_failure_rolls_back_all_samples_and_usage_before_any_success() {
    let (_dir, storage, node) = fixture();
    storage
        .metrics_writer_raw()
        .unwrap()
        .execute_batch(
            "CREATE TABLE commit_parent(id INTEGER PRIMARY KEY);
             CREATE TABLE commit_child(id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER reject_commit AFTER INSERT ON traffic_periods BEGIN INSERT INTO commit_child VALUES(999); END;",
        )
        .unwrap();
    let now = unix_time_ms().unwrap();
    let a = input(&node.agent_token, now, 100, 200);
    let b = input(&node.agent_token, now + 3000, 150, 250);
    assert!(matches!(
        storage.ingest_batch(&[&a, &a, &b]),
        Err(StorageError::Database(_))
    ));
    assert_eq!(count(&storage), 0);
    assert_eq!(
        storage
            .metrics_reader()
            .unwrap()
            .query_row("SELECT count(*) FROM traffic_periods", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn acknowledgement_waits_for_database_commit() {
    let (_dir, storage, node) = fixture();
    let storage = Arc::new(storage);
    let held = storage.acquire_exclusive_lock().unwrap();
    let writer = Arc::new(Ingestor::start(
        Arc::clone(&storage),
        Arc::new(Notify::new()),
    ));
    let request = input(&node.agent_token, unix_time_ms().unwrap(), 100, 200);
    let cloned = Arc::clone(&writer);
    let waiting = tokio::spawn(async move { cloned.submit(request).await });
    tokio::time::sleep(MAX_BATCH_DELAY + Duration::from_millis(50)).await;
    assert!(!waiting.is_finished());
    assert_eq!(count(&storage), 0);
    drop(held);
    assert_eq!(waiting.await.unwrap().unwrap(), IngestOutcome::Inserted);
    assert_eq!(count(&storage), 1);
}

#[tokio::test]
async fn cancelled_caller_is_committed_and_retry_is_not_counted_twice() {
    let (_dir, storage, node) = fixture();
    let storage = Arc::new(storage);
    let writer = Arc::new(Ingestor::start(
        Arc::clone(&storage),
        Arc::new(Notify::new()),
    ));
    let now = unix_time_ms().unwrap();
    let first = sample(now, 100, 200);
    let request = Input::Snapshot {
        token_hash: hash_token(&node.agent_token),
        snapshot: Box::new(first.clone()),
        received_at: now,
    };
    let (reply, cancelled) = oneshot::channel();
    writer
        .sender
        .lock()
        .await
        .as_ref()
        .unwrap()
        .send(Pending {
            input: request,
            reply,
        })
        .await
        .ok()
        .unwrap();
    drop(cancelled);
    let retry = writer
        .submit(Input::Snapshot {
            token_hash: hash_token(&node.agent_token),
            snapshot: Box::new(first),
            received_at: now + 3000,
        })
        .await
        .unwrap();
    assert_eq!(retry, IngestOutcome::Deduplicated);
    assert_eq!(count(&storage), 1);
}

#[tokio::test]
async fn credential_revoked_while_queued_is_rechecked_before_writing() {
    let (_dir, storage, node) = fixture();
    let storage = Arc::new(storage);
    let writer = Ingestor::start(Arc::clone(&storage), Arc::new(Notify::new()));
    let now = unix_time_ms().unwrap();
    let (reply, result) = oneshot::channel();
    writer
        .sender
        .lock()
        .await
        .as_ref()
        .unwrap()
        .try_send(Pending {
            input: input(&node.agent_token, now, 1, 2),
            reply,
        })
        .ok()
        .unwrap();
    storage.revoke_node(&node.node_id, now).unwrap();
    assert_eq!(
        result.await.unwrap().unwrap_err().status,
        axum::http::StatusCode::UNAUTHORIZED
    );
    assert_eq!(count(&storage), 0);
}

#[tokio::test]
async fn closing_queue_drains_partial_batch_and_saturated_queue_fails_explicitly() {
    let (_dir, storage, node) = fixture();
    let storage = Arc::new(storage);
    let writer = Ingestor::start(Arc::clone(&storage), Arc::new(Notify::new()));
    let (reply, result) = oneshot::channel();
    writer
        .sender
        .lock()
        .await
        .as_ref()
        .unwrap()
        .try_send(Pending {
            input: input(&node.agent_token, unix_time_ms().unwrap(), 1, 2),
            reply,
        })
        .ok()
        .unwrap();
    writer.shutdown_and_drain().await;
    result.await.unwrap().unwrap();
    assert_eq!(count(&storage), 1);
    let (sender, _receiver) = mpsc::channel(1);
    let full = Ingestor {
        sender: Mutex::new(Some(sender)),
        worker: Mutex::new(None),
        peak_queue_depth: AtomicUsize::new(0),
    };
    let (reply, _result) = oneshot::channel();
    full.sender
        .lock()
        .await
        .as_ref()
        .unwrap()
        .try_send(Pending {
            input: input(&node.agent_token, unix_time_ms().unwrap(), 1, 2),
            reply,
        })
        .ok()
        .unwrap();
    assert_eq!(
        full.submit(input(&node.agent_token, unix_time_ms().unwrap(), 1, 2))
            .await
            .unwrap_err()
            .status,
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
}

#[test]
fn out_of_range_snapshot_is_isolated_from_valid_samples_in_same_batch() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let first = input(&node.agent_token, now, 1000, 2000);
    let mut bad_counter = sample(now + 1500, 1050, u64::MAX);
    bad_counter.sample_id = uuid::Uuid::new_v4().to_string();
    let bad_counter = Input::Snapshot {
        token_hash: hash_token(&node.agent_token),
        snapshot: Box::new(bad_counter),
        received_at: now + 1500,
    };
    let mut bad_time = sample(u64::MAX, 1060, 2060);
    bad_time.sample_id = uuid::Uuid::new_v4().to_string();
    let bad_time = Input::Snapshot {
        token_hash: hash_token(&node.agent_token),
        snapshot: Box::new(bad_time),
        received_at: now + 2000,
    };
    let second = input(&node.agent_token, now + 3000, 1100, 2250);
    let results = storage
        .ingest_batch(&[&first, &bad_counter, &first, &bad_time, &second])
        .unwrap();
    assert!(matches!(
        results.as_slice(),
        [
            Ok(IngestOutcome::Inserted),
            Err(StorageError::InvalidInput(_)),
            Ok(IngestOutcome::Deduplicated),
            Err(StorageError::InvalidInput(_)),
            Ok(IngestOutcome::Inserted),
        ]
    ));
    assert_eq!(count(&storage), 2);
    let state = storage
        .admin_state(crate::DEFAULT_OFFLINE_AFTER_SECONDS)
        .unwrap();
    assert_eq!(state["nodes"][0]["selected_traffic"]["up_bytes"], 100);
    assert_eq!(state["nodes"][0]["selected_traffic"]["down_bytes"], 250);
}

#[test]
fn compact_replay_checks_static_bounds_even_if_the_stored_hash_matches() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let token_hash = hash_token(&node.agent_token);
    let mut full = sample(now, 100, 200);
    storage.ingest(&token_hash, &full, now).unwrap();
    // Schema CHECK itself forbids cpu_cores=0 from ever entering node_live_state.
    assert!(
        storage
            .metrics_writer_raw()
            .unwrap()
            .execute(
                "UPDATE node_live_state SET cpu_cores=0 WHERE node_id=?1",
                [&node.node_id],
            )
            .is_err()
    );
    let hash = full.host_profile().unwrap().hash();
    full.sample_id = uuid::Uuid::new_v4().to_string();
    full.cpu_usage_percent = 101.0;
    let replay = Input::Compact {
        token_hash,
        snapshot: Box::new(full.into_compact(hash)),
        received_at: now + 3000,
    };
    let results = storage.ingest_batch(&[&replay]).unwrap();
    assert!(matches!(results[0], Err(StorageError::InvalidInput(_))));
    assert_eq!(count(&storage), 1);
}

#[test]
fn ingest_batch_uses_immediate_lock_and_keeps_readonly_paths_nonblocking() {
    thread_local! {
        static TEST_BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("senlun.db");
    let storage = Storage::open(&db_path, 64 * 1024 * 1024).unwrap();
    let now = unix_time_ms().unwrap();
    let secret = storage.create_enrollment(600, now).unwrap();
    let node = storage
        .enroll(
            &senlun_protocol::EnrollmentRequest {
                protocol_version: senlun_protocol::PROTOCOL_VERSION,
                node_name: "synthetic-ingest".into(),
                agent_version: "test".into(),
                region: "SG".into(),
                group: String::new(),
            },
            &hash_token(&secret.token),
            100,
            now,
        )
        .unwrap();

    // Hold a real BEGIN IMMEDIATE write transaction on a second connection to metrics DB.
    let mut writer_conn = rusqlite::Connection::open(storage.active_metrics_path()).unwrap();
    let writer_tx = writer_conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let writer_now = i64::try_from(now).unwrap();
    let writer_bucket = writer_now / 60_000 * 60_000;
    writer_tx
        .execute(
            "INSERT INTO probe_last_received(node_id,task_id,last_received_at_ms,bucket_ms,bucket_count)
             VALUES('00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000002',?1,?2,1)",
            params![writer_now, writer_bucket],
        )
        .unwrap();

    // Read-only inspection stays non-blocking while another connection holds a write lock.
    let reporting = storage
        .inspect_node_reporting(&node.node_id, &node.agent_token, now)
        .unwrap();
    assert_eq!(reporting.node_id, node.node_id);

    // SQLite invokes busy_handler for BEGIN IMMEDIATE contention on metrics_writer.
    TEST_BUSY.with(|called| called.set(false));
    storage
        .metrics_writer_raw()
        .unwrap()
        .busy_handler(Some(|_| {
            TEST_BUSY.with(|called| called.set(true));
            false
        }))
        .unwrap();
    let sample_input = input(&node.agent_token, now, 100, 200);
    let busy = storage.ingest_batch(&[&sample_input]).unwrap_err();
    assert!(matches!(busy, StorageError::Database(_)));
    assert!(
        TEST_BUSY.with(std::cell::Cell::get),
        "IMMEDIATE ingest_batch must engage SQLite busy_handler under write contention"
    );

    writer_tx.rollback().unwrap();
    let results = storage.ingest_batch(&[&sample_input]).unwrap();
    assert!(results[0].is_ok());
    assert_eq!(count(&storage), 1);
}

#[test]
fn ntp_rollback_after_restart_enforces_64_per_minute_and_flushes_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("senlun.db");
    let storage = Storage::open(&db_path, 64 * 1024 * 1024).unwrap();
    let bucket = (unix_time_ms().unwrap() / 60_000) * 60_000 - 120_000;
    let secret = storage.create_enrollment(600, bucket).unwrap();
    let node = storage
        .enroll(
            &senlun_protocol::EnrollmentRequest {
                protocol_version: senlun_protocol::PROTOCOL_VERSION,
                node_name: "rollback-node".into(),
                agent_version: "test".into(),
                region: "SG".into(),
                group: String::new(),
            },
            &hash_token(&secret.token),
            100,
            bucket,
        )
        .unwrap();
    let token_hash = hash_token(&node.agent_token);

    // Seed 63 valid snapshots inside `bucket` up to `bucket + 59_500`.
    storage
        .ingest(&token_hash, &sample(bucket, 1000, 2000), bucket)
        .unwrap();
    {
        let db = storage.metrics_writer_raw().unwrap();
        for offset in 1..63_u64 {
            let ts = bucket + offset * 940;
            let snap = sample(ts, 1000 + offset, 2000 + offset);
            crate::storage::insert_snapshot(&db, &node.node_id, &snap, to_i64(ts).unwrap())
                .unwrap();
        }
        db.execute(
            "UPDATE node_live_state
             SET last_seen_at_ms = ?1, snapshot_bucket_ms = ?2, snapshot_bucket_count = 63
             WHERE node_id = ?3",
            params![
                to_i64(bucket + 59_500).unwrap(),
                to_i64(bucket).unwrap(),
                node.node_id
            ],
        )
        .unwrap();
    }
    drop(storage);

    // Simulate process restart + NTP clock rollback inside the SAME minute (`bucket + 10_000`).
    let reopened = Storage::open(&db_path, 64 * 1024 * 1024).unwrap();
    reopened
        .ingest(
            &token_hash,
            &sample(bucket + 10_000, 1100, 2100),
            bucket + 10_000,
        )
        .unwrap();
    // 65th snapshot in the same minute under rollback MUST be rate-limited even with >= 950ms spacing!
    let err65 = reopened
        .ingest(
            &token_hash,
            &sample(bucket + 12_000, 1105, 2105),
            bucket + 12_000,
        )
        .unwrap_err();
    assert!(matches!(err65, StorageError::RateLimited));

    // Sealing flush must succeed cleanly with exact sample count 64 (never poisoned!).
    reopened.flush_monitoring(bucket + 120_000, false).unwrap();
    let sealed: i64 = reopened
        .metrics_reader()
        .unwrap()
        .query_row(
            "SELECT samples FROM snapshot_minutes WHERE node_id = ?1 AND bucket_ms = ?2",
            params![node.node_id, to_i64(bucket).unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sealed, 64);

    // Subsequent live write in next minute (>= 950ms after `bucket + 59_500`)
    // + cross-minute rollback into full bucket + shutdown checkpoint.
    reopened
        .ingest(
            &token_hash,
            &sample(bucket + 61_000, 1200, 2200),
            bucket + 61_000,
        )
        .unwrap();
    let err_cross = reopened
        .ingest(
            &token_hash,
            &sample(bucket + 15_000, 1205, 2205),
            bucket + 15_000,
        )
        .unwrap_err();
    assert!(matches!(err_cross, StorageError::RateLimited));
    reopened.flush_monitoring(bucket + 180_000, true).unwrap();
    reopened.shutdown_checkpoint().unwrap();
}

#[test]
fn probe_sliding_window_handles_ntp_rollback_without_lockout_or_cap_breach() {
    let (_dir, storage, node) = fixture();
    let bucket = (unix_time_ms().unwrap() / 60_000) * 60_000;
    let mut task = crate::control::ProbeDefinition {
        id: uuid::Uuid::new_v4().to_string(),
        name: "rollback-probe".into(),
        weight: 0,
        kind: senlun_protocol::ProbeKind::Tcp,
        target: "192.0.2.10:443".into(),
        interval_seconds: 3600,
        timeout_seconds: 5,
        enabled: true,
        scope_mode: Some(crate::control::ScopeMode::All),
        node_ids: Vec::new(),
    };
    storage.save_probe(&mut task).unwrap();
    let mk_batch = |at: u64| senlun_protocol::ProbeBatch {
        schema_version: 1,
        results: vec![senlun_protocol::ProbeResult {
            task_id: task.id.clone(),
            sample_id: uuid::Uuid::new_v4().to_string(),
            collected_at_unix_ms: at,
            latency_ms: Some(12.0),
            success: true,
            error: None,
        }],
    };
    // Accept 2 bursts at `bucket + 30_000` and `bucket + 31_000` (fills 3600s window at +31s).
    storage
        .ingest_probes(
            &node.agent_token,
            &mk_batch(bucket + 30_000),
            bucket + 30_000,
        )
        .unwrap();
    storage
        .ingest_probes(
            &node.agent_token,
            &mk_batch(bucket + 31_000),
            bucket + 31_000,
        )
        .unwrap();
    // 3rd at +32s is rate-limited.
    assert!(matches!(
        storage.ingest_probes(
            &node.agent_token,
            &mk_batch(bucket + 32_000),
            bucket + 32_000
        ),
        Err(StorageError::RateLimited)
    ));
    // Clock rolls back 10s to `bucket + 20_000` (< `last_ts`): window `(bucket - 3_580_000, bucket + 20_000]`
    // has 0 rows so a legitimate probe at +20s is NOT permanently locked out behind future `prev_ts`,
    // and 2 at +20s/+21s succeed while the 3rd at +22s is rate-limited.
    storage
        .ingest_probes(
            &node.agent_token,
            &mk_batch(bucket + 20_000),
            bucket + 20_000,
        )
        .unwrap();
    storage
        .ingest_probes(
            &node.agent_token,
            &mk_batch(bucket + 21_000),
            bucket + 21_000,
        )
        .unwrap();
    assert!(matches!(
        storage.ingest_probes(
            &node.agent_token,
            &mk_batch(bucket + 22_000),
            bucket + 22_000
        ),
        Err(StorageError::RateLimited)
    ));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn ingestor_clock_rollback_and_restart_never_drift_ahead_of_wall_clock() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("senlun.db");
    let base = (unix_time_ms().unwrap() / 60_000) * 60_000 - 15 * 60_000;
    let t_1205 = base + 5 * 60_000;
    let t_1200 = base;
    let t_1201 = base + 60_000;
    let t_1210 = base + 10 * 60_000;

    // 1. Pre-restart write at 12:05 sets persisted high watermark to 12:05.
    let node = {
        let storage = Arc::new(Storage::open(&db_path, 64 * 1024 * 1024).unwrap());
        let secret = storage.create_enrollment(600, t_1200).unwrap();
        let node = storage
            .enroll(
                &senlun_protocol::EnrollmentRequest {
                    protocol_version: senlun_protocol::PROTOCOL_VERSION,
                    node_name: "clock-drift-node".into(),
                    agent_version: "1.0.0".into(),
                    region: "SG".into(),
                    group: String::new(),
                },
                &hash_token(&secret.token),
                100,
                t_1200,
            )
            .unwrap();
        let clock = Arc::new(AtomicU64::new(t_1205));
        let clk_fn = {
            let c = Arc::clone(&clock);
            Arc::new(move || c.load(Ordering::Acquire))
        };
        let ingestor =
            Ingestor::start_with_clock(Arc::clone(&storage), Arc::new(Notify::new()), clk_fn);
        ingestor
            .submit(input(&node.agent_token, t_1205, 1000, 2000))
            .await
            .unwrap();
        ingestor.shutdown_and_drain().await;
        node
    };

    // 2. Restart with wall clock rolled back 5 minutes to 12:00.
    let storage = Arc::new(Storage::open(&db_path, 64 * 1024 * 1024).unwrap());
    let wall = Arc::new(AtomicU64::new(t_1200));
    let clk_fn = {
        let c = Arc::clone(&wall);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let ingestor =
        Ingestor::start_with_clock(Arc::clone(&storage), Arc::new(Notify::new()), clk_fn);

    // 2a. Same-batch concurrent submission DURING rollback (while DB still has future 12:05):
    //     - Item 1: stale Compact hash (must fail 409 Conflict and NOT block Item 2!)
    //     - Item 2: fresh Snapshot with CHANGED HostProfile (`rollback-renamed-host`) -> Inserted (200)
    //     - Item 3: duplicate retry of Item 2's sample_id -> Deduplicated (200)
    //     - Item 4: distinct fresh Snapshot for same node in the SAME batch -> 429 RateLimited!
    let mut renamed_snap = sample(t_1200, 1100, 2100);
    renamed_snap.host_name = Some("rollback-renamed-host".into());
    let new_profile_hash = renamed_snap.host_profile().unwrap().hash();
    let bad_compact = sample(t_1200, 1090, 2090).into_compact("0".repeat(64));
    let distinct_same_batch = sample(t_1200, 1105, 2105);

    let (res_bad_compact, res_first, res_dedup, res_second) = tokio::join!(
        ingestor.submit(Input::Compact {
            token_hash: hash_token(&node.agent_token),
            snapshot: Box::new(bad_compact),
            received_at: t_1200,
        }),
        ingestor.submit(Input::Snapshot {
            token_hash: hash_token(&node.agent_token),
            snapshot: Box::new(renamed_snap.clone()),
            received_at: t_1200,
        }),
        ingestor.submit(Input::Snapshot {
            token_hash: hash_token(&node.agent_token),
            snapshot: Box::new(renamed_snap),
            received_at: t_1200,
        }),
        ingestor.submit(Input::Snapshot {
            token_hash: hash_token(&node.agent_token),
            snapshot: Box::new(distinct_same_batch),
            received_at: t_1200,
        }),
    );
    assert_eq!(
        res_bad_compact.unwrap_err().status,
        axum::http::StatusCode::CONFLICT
    );
    assert!(matches!(res_first.unwrap(), IngestOutcome::Inserted));
    assert!(matches!(res_dedup.unwrap(), IngestOutcome::Deduplicated));
    assert_eq!(
        res_second.unwrap_err().status,
        axum::http::StatusCode::TOO_MANY_REQUESTS,
        "second distinct snapshot for same node in same group-commit batch must be 429"
    );

    let hist_1200 = storage.history(&node.node_id, 1, 100, t_1200).unwrap();
    assert_eq!(hist_1200.coverage.source_points, 1);

    // Rapid follow-up submit < 950ms during rollback must be rate-limited by monotonic Instant.
    let too_fast = ingestor
        .submit(input(&node.agent_token, t_1200, 1110, 2110))
        .await
        .unwrap_err();
    assert_eq!(too_fast.status, axum::http::StatusCode::TOO_MANY_REQUESTS);

    // 2b. Wait >= 1s (monotonic spacing), advance wall clock to 12:01 (STILL < pre-restart 12:05!):
    //     Compact snapshot using the NEW HostProfile hash MUST succeed!
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    wall.store(t_1201, Ordering::Release);
    let compact_1201 = sample(t_1201, 1200, 2200).into_compact(new_profile_hash);
    assert!(matches!(
        ingestor
            .submit(Input::Compact {
                token_hash: hash_token(&node.agent_token),
                snapshot: Box::new(compact_1201),
                received_at: t_1201,
            })
            .await
            .unwrap(),
        IngestOutcome::Inserted
    ));

    // 2c. STILL BEFORE wall clock reaches 12:05: traffic_correction_context at 12:01 MUST succeed
    //     and select the newest committed snapshot (12:01), NOT the stale future 12:05 row!
    let preview_1201 = storage
        .traffic_correction_context(&node.node_id, t_1201, 90)
        .unwrap();
    assert_eq!(preview_1201["sampled_at_ms"], t_1201);

    // 2d. STILL BEFORE wall clock reaches 12:05: stopping reporting after 12:01 MUST trigger
    //     offline alert at 12:01 + 91s (NOT delayed until 12:05 + 91s)!
    let mut offline_rule = crate::control::AlertRule {
        id: String::new(),
        name: "offline-check".into(),
        scope_mode: Some(crate::control::ScopeMode::Selected),
        node_ids: vec![node.node_id.clone()],
        metric: "offline".into(),
        threshold: 1.0,
        duration_seconds: 0,
        cooldown_seconds: 60,
        channel_ids: Vec::new(),
        enabled: true,
    };
    storage.save_alert_rule(&mut offline_rule).unwrap();
    storage.evaluate_alerts(t_1201 + 91_000, 90_000).unwrap();
    let inc_1201: String = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT status FROM alert_incidents WHERE node_id = ?1 AND rule_id = ?2",
            params![node.node_id, offline_rule.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        inc_1201, "firing",
        "offline alert must fire at 12:01 + 91s during rollback instead of waiting for future 12:05"
    );

    // 3. Advance wall clock to 12:10 -> stored at EXACT wall time 12:10 (ZERO 5-minute drift!),
    //    traffic preview succeeds, history includes all 4 samples, flush seals cleanly, and
    //    offline alert resolves on 12:10 heartbeat then re-fires cleanly at 12:10 + 91s.
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    wall.store(t_1210, Ordering::Release);
    ingestor
        .submit(input(&node.agent_token, t_1210, 1300, 2300))
        .await
        .unwrap();
    ingestor.shutdown_and_drain().await;

    let latest_seen: i64 = storage
        .metrics_reader()
        .unwrap()
        .query_row(
            "SELECT last_seen_at_ms FROM node_live_state WHERE node_id = ?1",
            [&node.node_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(latest_seen, to_i64(t_1210).unwrap());

    // Traffic correction preview at 12:10 must succeed without `sampled > now` conflict!
    let preview = storage
        .traffic_correction_context(&node.node_id, t_1210, 90)
        .unwrap();
    assert_eq!(preview["sampled_at_ms"], t_1210);

    // History up to 12:10 sees all 4 samples (12:00, 12:01, 12:05, 12:10).
    let hist_1210 = storage.history(&node.node_id, 1, 100, t_1210).unwrap();
    assert_eq!(hist_1210.coverage.source_points, 4);

    // Flush seals cleanly without errors.
    storage.flush_monitoring(t_1210 + 120_000, false).unwrap();

    // Online at 12:10 resolves the firing incident, then stopping reporting re-fires at 12:10 + 91s!
    storage.evaluate_alerts(t_1210 + 1_000, 90_000).unwrap();
    storage.evaluate_alerts(t_1210 + 91_000, 90_000).unwrap();
    let inc_status: String = storage
        .main_reader()
        .unwrap()
        .query_row(
            "SELECT status FROM alert_incidents WHERE node_id = ?1 AND rule_id = ?2",
            params![node.node_id, offline_rule.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(inc_status, "firing");
}
