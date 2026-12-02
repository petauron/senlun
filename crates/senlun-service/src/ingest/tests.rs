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
        .connection()
        .unwrap()
        .query_row("SELECT count(*) FROM snapshots", [], |r| r.get(0))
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
    assert_eq!(state["nodes"][0]["traffic_used_up"], 130);
    assert_eq!(state["nodes"][0]["traffic_used_down"], 250);
    let times: Vec<i64> = storage
        .connection()
        .unwrap()
        .prepare("SELECT collected_at_ms FROM snapshots ORDER BY received_at_ms")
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
    // A second task lookup after a successful insert would expose malformed JSON.
    storage
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TEMP VIEW probe_tasks AS SELECT rowid AS rowid,
             CASE WHEN EXISTS(SELECT 1 FROM hot.probe_results) THEN '{' ELSE data END AS data
             FROM main.probe_tasks",
        )
        .unwrap();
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
    let db = storage.connection().unwrap();
    assert_eq!(db.execute("DELETE FROM hot.probe_results", []).unwrap(), 1);
    drop(db);
    assert!(storage.ingest_batch(&[&cross_task]).unwrap()[0].is_ok());
    let rows: i64 = storage
        .connection()
        .unwrap()
        .query_row("SELECT count(*) FROM hot.probe_results", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn batch_reuses_valid_options_and_isolates_strict_decode_failures() {
    let (_dir, storage, good) = fixture();
    let bad = crate::control_tests::enroll_node(&storage);
    let db = storage.connection().unwrap();
    db.execute(
        "INSERT INTO node_options(node_id,data) VALUES(?1,'{}'),(?2,'{')",
        [&good.node_id, &bad.node_id],
    )
    .unwrap();
    // A second lookup after the first ledger write would fail strict decoding.
    db.execute_batch(
        r#"CREATE TEMP VIEW node_options AS
         SELECT o.node_id, CASE WHEN t.node_id IS NULL THEN o.data
             ELSE '{"unknown_field":true}' END AS data
         FROM main.node_options o LEFT JOIN metrics.traffic_periods t ON t.node_id=o.node_id"#,
    )
    .unwrap();
    drop(db);
    let now = unix_time_ms().unwrap();
    let first = input(&good.agent_token, now, 100, 200);
    let next = input(&good.agent_token, now + 3000, 125, 240);
    let invalid = input(&bad.agent_token, now, 100, 200);
    let results = storage
        .ingest_batch(&[&invalid, &first, &invalid, &next])
        .unwrap();
    assert!(matches!(results[0], Err(StorageError::InvalidInput(_))));
    assert!(results[1].is_ok());
    assert!(matches!(results[2], Err(StorageError::InvalidInput(_))));
    assert!(results[3].is_ok());
    assert_eq!(count(&storage), 2);
    let after = input(&good.agent_token, now + 6000, 130, 245);
    let results = storage.ingest_batch(&[&after, &after]).unwrap();
    assert!(matches!(results[0], Err(StorageError::InvalidInput(_))));
    assert!(matches!(results[1], Err(StorageError::InvalidInput(_))));
    let db = storage.connection().unwrap();
    let ledger: (String, i64, i64, i64) = db
        .query_row(
            "SELECT node_id,used_up,used_down,(SELECT count(*) FROM node_state)
             FROM traffic_periods",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(ledger, (good.node_id, 25, 40, 1));
}

#[test]
fn batch_traffic_reset_distinguishes_missing_options_and_legacy_transition() {
    // 2026-12-01 00:00 UTC. A missing reset day decodes to zero, which
    // shares day one's monthly boundary but differs in transition comparisons.
    const TRANSITION: &str =
        r#"{"traffic_reset_transition":{"previous_day":1,"effective_at_ms":1798761600000}}"#;
    let boundary = 1_796_083_200_000;
    for (options, day, totals) in [
        (None, 1, (20, 30)),
        (Some("{}"), 0, (20, 30)),
        (Some(TRANSITION), 0, (30, 50)),
    ] {
        let (_dir, storage, node) = fixture();
        let db = storage.connection().unwrap();
        if let Some(data) = options {
            db.execute(
                "INSERT INTO node_options(node_id,data) VALUES(?1,?2)",
                rusqlite::params![node.node_id, data],
            )
            .unwrap();
        }
        let decoded = crate::control::options_or_none(&db, &node.node_id).unwrap();
        assert_eq!(crate::control::reset_day(decoded.as_ref()), day);
        drop(db);
        let first = input(&node.agent_token, boundary - 6000, 100, 200);
        let next = input(&node.agent_token, boundary - 3000, 110, 220);
        let last = input(&node.agent_token, boundary, 130, 250);
        let results = storage.ingest_batch(&[&first, &next, &last]).unwrap();
        assert!(results.iter().all(Result::is_ok));
        let used: (i64, i64) = storage
            .connection()
            .unwrap()
            .query_row("SELECT used_up,used_down FROM traffic_periods", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(used, totals);
    }
}

#[test]
fn commit_failure_rolls_back_all_samples_and_usage_before_any_success() {
    let (_dir, storage, node) = fixture();
    storage.connection().unwrap().execute_batch("CREATE TABLE metrics.commit_parent(id INTEGER PRIMARY KEY);
        CREATE TABLE metrics.commit_child(id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER metrics.reject_commit AFTER INSERT ON traffic_periods BEGIN INSERT INTO commit_child VALUES(999); END;").unwrap();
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
            .connection()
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
    let permit = Arc::new(Semaphore::new(1));
    let held = permit.acquire().await.unwrap();
    let writer = Arc::new(Ingestor::start(Arc::clone(&storage), Arc::clone(&permit)));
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
        Arc::new(Semaphore::new(1)),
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
        .send(Pending {
            input: request,
            reply,
            _lease: None,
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
    let writer = Ingestor::start(Arc::clone(&storage), Arc::new(Semaphore::new(1)));
    let now = unix_time_ms().unwrap();
    let (reply, result) = oneshot::channel();
    writer
        .sender
        .try_send(Pending {
            input: input(&node.agent_token, now, 1, 2),
            reply,
            _lease: None,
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
    let writer = Ingestor::start(Arc::clone(&storage), Arc::new(Semaphore::new(1)));
    let (reply, result) = oneshot::channel();
    writer
        .sender
        .try_send(Pending {
            input: input(&node.agent_token, unix_time_ms().unwrap(), 1, 2),
            reply,
            _lease: None,
        })
        .ok()
        .unwrap();
    drop(writer);
    result.await.unwrap().unwrap();
    assert_eq!(count(&storage), 1);
    let (sender, _receiver) = mpsc::channel(1);
    let full = Ingestor { sender };
    let (reply, _result) = oneshot::channel();
    full.sender
        .try_send(Pending {
            input: input(&node.agent_token, unix_time_ms().unwrap(), 1, 2),
            reply,
            _lease: None,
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
    assert_eq!(state["nodes"][0]["traffic_used_up"], 100);
    assert_eq!(state["nodes"][0]["traffic_used_down"], 250);
}

#[test]
fn compact_replay_checks_static_bounds_even_if_the_stored_hash_matches() {
    let (_dir, storage, node) = fixture();
    let now = unix_time_ms().unwrap();
    let token_hash = hash_token(&node.agent_token);
    let mut full = sample(now, 100, 200);
    storage.ingest(&token_hash, &full, now).unwrap();
    storage
        .connection()
        .unwrap()
        .execute("UPDATE nodes SET cpu_cores=0 WHERE id=?1", [&node.node_id])
        .unwrap();
    full.cpu_cores = 0;
    let hash = full.host_profile().unwrap().hash();
    let replay = Input::Compact {
        token_hash,
        snapshot: Box::new(full.into_compact(hash)),
        received_at: now,
    };
    let results = storage.ingest_batch(&[&replay]).unwrap();
    assert!(matches!(
        results[0],
        Err(StorageError::InvalidInput("invalid snapshot"))
    ));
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

    // Hold a real BEGIN IMMEDIATE write transaction on a second connection.
    let mut writer_conn = rusqlite::Connection::open(&db_path).unwrap();
    let writer_tx = writer_conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let writer_now = i64::try_from(now).unwrap();
    writer_tx
        .execute(
            "INSERT INTO audit_events(happened_at_ms, action, subject) VALUES(?1, 'test.writer', 'synthetic')",
            [writer_now],
        )
        .unwrap();

    // Read-only inspection stays non-blocking while another connection holds a write lock.
    let reporting = storage
        .inspect_node_reporting(&node.node_id, &node.agent_token, now)
        .unwrap();
    assert_eq!(reporting.node_id, node.node_id);

    // SQLite invokes busy_handler for BEGIN IMMEDIATE contention, whereas a DEFERRED
    // read-to-write upgrade against an active writer bypasses busy_handler.
    TEST_BUSY.with(|called| called.set(false));
    storage
        .connection()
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

    writer_tx.commit().unwrap();
    let results = storage.ingest_batch(&[&sample_input]).unwrap();
    assert!(results[0].is_ok());
    assert_eq!(count(&storage), 1);
    let events = storage.audit_events(10).unwrap();
    assert!(events.iter().any(|event| event.action == "test.writer"));
}
