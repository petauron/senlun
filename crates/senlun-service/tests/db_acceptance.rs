//! Acceptance test suite for Senlun dual-SQLite storage architecture:
//! - Pillar 1: 1,000,000-row `audit_events` (all SQLite compile options, 5 EXPLAIN plans incl.
//!   age-trim, independent cold & warm per-query P99 < 20ms incl. homepage/mid/tail &
//!   `notification.failed`, in-service same-writer concurrent trim + timed HTTP login & settings
//!   writes P99 < 200ms, 128 MiB 70%->55% persistent active-page trim, zero-progress exit,
//!   AUTOINCREMENT non-reuse).
//! - Pillar 2: 200 concurrent hosts x 16 probes 90-second sustained real HTTP soak (~586 rows/s:
//!   3s snapshots + 5s probe intervals on 15 probes + 3600s long-interval 2-burst/3rd-429) +
//!   concurrent dashboard/history reads, verified admin login/settings/probes/traffic-correction,
//!   0 background flush/alert errors, real CLI subprocesses (`enrollment inspect`/`backup`/`rotate`/
//!   `revoke`/`delete`), exact ACK reconciliation, post-soak backlog drain + 10m hot eviction +
//!   600m rollup compaction with exact sample conservation + dedicated >707 rows/s sustained
//!   flush-drain throughput verification & `dbstat` audit, `host_name=None`.
//! - Pillar 3: 8 real production-path OS child-process `SIGKILL` (`signal == 9`) crash & recovery
//!   scenarios (#1 `init_partial`, #2 `init_ready_before_current`, #3a live-serve + #3b
//!   `ingest_mid_group_commit`, #4 `delete_after_stage1`, #5a/5b/5c audit-abort + genuine
//!   `SQLITE_FULL` + `correct_traffic_before_commit`, #6 live-backup-partial, #7a/#7b restore
//!   before & after `CURRENT` swap with historical same-`store_id` backup, #8 live-serve
//!   mid-chunked-flush `0<flushed<30_000`).
//! - Pillar 4: Online CLI backup of a 1M-audit-row (~486 MiB) DB under ALL 200 live concurrent hosts
//!   (0 503, 0 non-200, continuous 25ms peak-WAL sampling, real `lock_wait_ms`/`lock_hold_ms`/512
//!   `peak_queue_depth` telemetry), private perms, full manifest `format_version=2` SHA-256
//!   verification, running-serve restore rejection, genuine uncheckpointed stale-WAL offline restore,
//!   real `serve` cold-start & live online verification, unmanaged directory preservation,
//!   corrupt active-generation disaster restore, tamper/mismatch/oversize rejection.
//! - Pillar 5: Full installation lifecycle (33 tables / 39 indexes / 6 triggers inventory, perms,
//!   unmanaged file fail-closed, `a` vs `a.db`, 10-way single-use enroll 1x200/9x401, deterministic
//!   9th session eviction, all 6 `scope_mode` triggers, post-TTL inspect/retire + revoke cascade,
//!   `delete_node` 8-table control audit, real `SIGTERM` 0B WAL checkpoint, and restart onto
//!   preserved `.store/` state retention).

#![allow(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::similar_names
)]

use std::{
    collections::HashSet,
    fmt::Write as _,
    fs,
    io::Read as _,
    net::TcpListener as StdTcpListener,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use reqwest::Client;
use rusqlite::{Connection, TransactionBehavior, params};
use senlun_protocol::{
    EnrollmentResponse, PROTOCOL_VERSION, ProbeBatch, ProbeResult, SystemSnapshot,
};
use senlun_service::{Administration, AppState, ServiceConfig, router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use uuid::Uuid;

fn file_sha256_and_size(path: &Path) -> (String, u64) {
    let bytes = fs::read(path).unwrap();
    let mut hex = String::with_capacity(64);
    for b in Sha256::digest(&bytes) {
        let _ = write!(hex, "{b:02x}");
    }
    (hex, bytes.len() as u64)
}

fn log_sqlite_runtime(conn: &Connection) {
    let ver: String = conn
        .query_row("SELECT sqlite_version()", [], |r| r.get(0))
        .unwrap();
    let opts: Vec<String> = conn
        .prepare("PRAGMA compile_options")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let has_dbstat = opts.iter().any(|o| o.contains("ENABLE_DBSTAT_VTAB"));
    println!(
        "[SQLITE ENV] version={ver} | compile_options_count={} | dbstat_vtab={has_dbstat} | compile_options=[{}]",
        opts.len(),
        opts.join(", ")
    );
}

fn seed_million_audit_rows(control_path: &Path) -> (Duration, u64, Vec<String>) {
    let actions = [
        "auth.login.success",
        "auth.login.failed",
        "node.enroll",
        "node.options.save",
        "node.traffic.correct",
        "node.token.rotate",
        "node.revoke",
        "probe.save",
        "alert.rule.save",
        "notification.failed",
    ];
    let subjects: Vec<String> = (0..500)
        .map(|i| format!("55555555-5555-4555-8555-{i:012}"))
        .collect();
    let detail_pad = "x".repeat(220);

    let seed_start = Instant::now();
    {
        let mut conn = Connection::open(control_path).unwrap();
        conn.execute_batch(
            "PRAGMA synchronous=OFF; PRAGMA journal_mode=WAL; PRAGMA cache_size=-32768;",
        )
        .unwrap();
        let base_ts = 1_760_000_000_000_i64;
        for batch_idx in 0..20_i64 {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            {
                let mut stmt = tx
                    .prepare_cached(
                        "INSERT INTO audit_events(happened_at_ms, action, actor, subject_type, subject_id, detail_json)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                    )
                    .unwrap();
                for i in 0..50_000_i64 {
                    let global = batch_idx * 50_000 + i;
                    let ts = if global % 100 == 0 {
                        base_ts + (global / 10) - 5_000
                    } else {
                        base_ts + (global / 5)
                    };
                    let action = actions[(global as usize) % actions.len()];
                    let subject_id = if global % 7 == 0 {
                        ""
                    } else {
                        subjects[(global as usize) % subjects.len()].as_str()
                    };
                    let detail = format!(
                        r#"{{"seq":{global},"note":"{detail_pad}","bucket":{}}}"#,
                        global % 97
                    );
                    stmt.execute(params![ts, action, "admin", "node", subject_id, detail])
                        .unwrap();
                }
            }
            tx.commit().unwrap();
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA optimize;")
            .unwrap();
    }
    let elapsed = seed_start.elapsed();
    let size = fs::metadata(control_path).unwrap().len();
    (elapsed, size, subjects)
}

async fn login_admin_http(client: &Client, base_url: &str) -> (u16, String, String) {
    let status_resp = client
        .get(format!("{base_url}/api/auth/status"))
        .send()
        .await
        .unwrap();
    let anon_cookie = status_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let status_body: Value = status_resp.json().await.unwrap();
    let anon_csrf = status_body["csrf_token"].as_str().unwrap().to_owned();

    let login_resp = client
        .post(format!("{base_url}/api/auth/login"))
        .header("cookie", &anon_cookie)
        .header("origin", base_url)
        .header("x-csrf-token", &anon_csrf)
        .json(&json!({
            "username": "admin",
            "password": "acceptance-test-password-123456"
        }))
        .send()
        .await
        .unwrap();
    let code = login_resp.status().as_u16();
    if code != 200 {
        return (code, String::new(), String::new());
    }
    let cookie = login_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: Value = login_resp.json().await.unwrap();
    let csrf = body["csrf_token"].as_str().unwrap().to_owned();
    (code, cookie, csrf)
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_millis(),
    )
    .expect("timestamp fits u64")
}

fn active_paths(db_path: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let file_name = db_path.file_name().unwrap().to_str().unwrap();
    let store_root = db_path.parent().unwrap().join(format!("{file_name}.store"));
    let current = store_root.join("CURRENT");
    (
        store_root,
        current.join("senlun.db"),
        current.join("senlun.metrics.db"),
    )
}

fn percentile_ms(samples: &mut [f64], p: f64) -> f64 {
    samples.sort_by(f64::total_cmp);
    if samples.is_empty() {
        return 0.0;
    }
    let idx = (((samples.len() - 1) as f64) * p).round() as usize;
    samples[idx.min(samples.len() - 1)]
}

fn free_loopback_addr() -> String {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().to_string()
}

fn make_snapshot(at: u64, up: u64, down: u64, host_name: Option<&str>) -> SystemSnapshot {
    SystemSnapshot {
        protocol_version: PROTOCOL_VERSION,
        sample_id: Uuid::new_v4().to_string(),
        collected_at_unix_ms: at,
        host_name: host_name.map(ToOwned::to_owned),
        agent_version: "1.0.0-accept".into(),
        operating_system: "Debian GNU/Linux 12".into(),
        kernel_version: "6.6.0-accept".into(),
        architecture: "x86_64".into(),
        cpu_name: "Acceptance Virtual CPU".into(),
        cpu_cores: 4,
        virtualization: "kvm".into(),
        region: "SG".into(),
        group: "prod".into(),
        uptime_seconds: 3600,
        cpu_usage_percent: 24.5,
        load_one: 0.4,
        load_five: 0.3,
        load_fifteen: 0.2,
        memory_total_bytes: 8 * 1024 * 1024 * 1024,
        memory_used_bytes: 2 * 1024 * 1024 * 1024,
        swap_total_bytes: 1024 * 1024 * 1024,
        swap_used_bytes: 64 * 1024 * 1024,
        disk_total_bytes: 100 * 1024 * 1024 * 1024,
        disk_used_bytes: 25 * 1024 * 1024 * 1024,
        network_receive_bytes_per_second: 1024,
        network_transmit_bytes_per_second: 2048,
        network_total_received_bytes: down,
        network_total_transmitted_bytes: up,
        process_count: Some(128),
        tcp_connection_count: Some(42),
        udp_connection_count: Some(8),
        gpus: None,
    }
}

async fn wait_for_health(client: &Client, base_url: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Ok(resp) = client
            .get(format!("{base_url}/api/auth/status"))
            .send()
            .await
            && resp.status().is_success()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("server at {base_url} did not become ready within 15s");
}

async fn setup_admin_http(client: &Client, base_url: &str) -> (String, String) {
    let status_resp = client
        .get(format!("{base_url}/api/auth/status"))
        .send()
        .await
        .unwrap();
    assert!(status_resp.status().is_success());
    let anon_cookie = status_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let status_body: Value = status_resp.json().await.unwrap();
    let anon_csrf = status_body["csrf_token"].as_str().unwrap().to_owned();

    let setup_resp = client
        .post(format!("{base_url}/api/auth/setup"))
        .header("cookie", &anon_cookie)
        .header("origin", base_url)
        .header("x-csrf-token", &anon_csrf)
        .json(&json!({
            "username": "admin",
            "password": "acceptance-test-password-123456"
        }))
        .send()
        .await
        .unwrap();
    assert!(
        setup_resp.status().is_success(),
        "setup failed: {}",
        setup_resp.status()
    );
    let cookie = setup_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: Value = setup_resp.json().await.unwrap();
    let csrf = body["csrf_token"].as_str().unwrap().to_owned();
    (cookie, csrf)
}

fn check_db_integrity(control_path: &Path, metrics_path: &Path) {
    for (label, path) in [("control", control_path), ("metrics", metrics_path)] {
        let conn = Connection::open(path).unwrap();
        let ic: String = conn
            .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ic, "ok", "{label} integrity_check failed: {ic}");
    }
    let ctrl = Connection::open(control_path).unwrap();
    let fk_rows: Vec<String> = ctrl
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        fk_rows.is_empty(),
        "control foreign_key_check failed: {fk_rows:?}"
    );
}

// ============================================================================
// PILLAR 1: 1,000,000-Row Operation History
// ============================================================================
#[tokio::test]
async fn pillar1_million_row_operation_history() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("senlun.db");
    let max_bytes = 2 * 1024 * 1024 * 1024_u64;
    let admin = Administration::open(&db_path, max_bytes).unwrap();
    drop(admin);

    let (_, control_path, _) = active_paths(&db_path);
    let (seed_elapsed, db_size_bytes, subjects) = seed_million_audit_rows(&control_path);

    // 1. Log bundled SQLite environment & verify EXPLAIN QUERY PLAN: 0 SCAN, 0 USE TEMP B-TREE on all 5 queries.
    {
        let conn = Connection::open(&control_path).unwrap();
        log_sqlite_runtime(&conn);
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM audit_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 1_000_000);

        let queries = [
            (
                "by_id",
                "SELECT id, happened_at_ms, action, actor, subject_type, subject_id, detail_json
                 FROM audit_events WHERE id < 500000 ORDER BY id DESC LIMIT 50",
            ),
            (
                "by_time",
                "SELECT id, happened_at_ms, action, actor, subject_type, subject_id, detail_json
                 FROM audit_events WHERE (happened_at_ms, id) < (1760000100000, 500000)
                 ORDER BY happened_at_ms DESC, id DESC LIMIT 50",
            ),
            (
                "by_action",
                "SELECT id, happened_at_ms, action, actor, subject_type, subject_id, detail_json
                 FROM audit_events WHERE action = 'node.traffic.correct' AND id < 500000
                 ORDER BY id DESC LIMIT 50",
            ),
            (
                "by_subject",
                "SELECT id, happened_at_ms, action, actor, subject_type, subject_id, detail_json
                 FROM audit_events WHERE subject_id = '55555555-5555-4555-8555-000000000001'
                   AND subject_id != '' AND id < 500000
                 ORDER BY id DESC LIMIT 50",
            ),
            (
                "age_trim",
                "SELECT id FROM audit_events
                 WHERE happened_at_ms < 1760000050000
                 ORDER BY happened_at_ms ASC, id ASC LIMIT 1000",
            ),
        ];
        for (name, sql) in queries {
            let plan: Vec<String> = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let joined = plan.join(" | ");
            assert!(
                !joined.contains("SCAN "),
                "query {name} used table SCAN: {joined}"
            );
            assert!(
                !joined.contains("USE TEMP B-TREE"),
                "query {name} used TEMP B-TREE: {joined}"
            );
        }
    }

    // 2. Measure independent cold-handle vs warm-handle Keyset P99 latency (< 20 ms)
    //    separately per query shape (homepage/mid/tail, by_time, by_action incl. `notification.failed`, by_subject).
    let run_keyset_pass = |adm: &Administration| -> [f64; 4] {
        let mut by_id = Vec::new();
        let mut by_time = Vec::new();
        let mut by_action = Vec::new();
        let mut by_subject = Vec::new();
        // Cover homepage (i64::MAX), mid (500_000), tail (100), plus 47 distributed cursors.
        let mut cursors = vec![i64::MAX, 500_000, 100];
        for step in 0..47_i64 {
            cursors.push(950_000 - step * 18_000);
        }
        for (idx, cursor) in cursors.into_iter().enumerate() {
            let t0 = Instant::now();
            let r1 = adm.audit_page_by_id(cursor, 50).unwrap();
            by_id.push(t0.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(r1.len(), 50);

            let t1 = Instant::now();
            let r2 = adm
                .audit_page_by_time(
                    1_760_000_180_000 - i64::try_from(idx).unwrap() * 1_000,
                    cursor,
                    50,
                )
                .unwrap();
            by_time.push(t1.elapsed().as_secs_f64() * 1000.0);
            assert!(!r2.is_empty());

            let action = if idx % 2 == 0 {
                "notification.failed"
            } else {
                "node.traffic.correct"
            };
            let t2 = Instant::now();
            let r3 = adm.audit_page_by_action(action, cursor, 50).unwrap();
            by_action.push(t2.elapsed().as_secs_f64() * 1000.0);
            assert!(!r3.is_empty());

            let t3 = Instant::now();
            let r4 = adm
                .audit_page_by_subject(&subjects[(idx % 50) + 1], cursor, 50)
                .unwrap();
            by_subject.push(t3.elapsed().as_secs_f64() * 1000.0);
            assert!(!r4.is_empty());
        }
        [
            percentile_ms(&mut by_id, 0.99),
            percentile_ms(&mut by_time, 0.99),
            percentile_ms(&mut by_action, 0.99),
            percentile_ms(&mut by_subject, 0.99),
        ]
    };

    let cold_p99s = {
        let cold_admin = Administration::open(&db_path, max_bytes).unwrap();
        run_keyset_pass(&cold_admin)
    };
    let warm_p99s = {
        let warm_admin = Administration::open(&db_path, max_bytes).unwrap();
        let _ = run_keyset_pass(&warm_admin);
        run_keyset_pass(&warm_admin)
    };
    let cold_p99 = cold_p99s.iter().copied().fold(0.0_f64, f64::max);
    let warm_p99 = warm_p99s.iter().copied().fold(0.0_f64, f64::max);
    for (idx, name) in ["by_id", "by_time", "by_action", "by_subject"]
        .into_iter()
        .enumerate()
    {
        assert!(
            cold_p99s[idx] < 20.0 && warm_p99s[idx] < 20.0,
            "1M audit keyset {name} P99 exceeded 20ms: cold={:.2}ms, warm={:.2}ms",
            cold_p99s[idx],
            warm_p99s[idx]
        );
    }

    // 3. In-service same-writer batch trim (including `cutoff_ms = Some(...)`)
    //    + concurrent real HTTP login AND settings writes (0 503, settings P99 < 200ms).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let mut cfg = ServiceConfig::with_database(db_path.clone());
    cfg.max_database_bytes = max_bytes;
    cfg.auth.public_url.clone_from(&base_url);
    let state = AppState::open(&cfg).unwrap();
    let trim_state = state.clone();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let client = Client::builder().no_proxy().build().unwrap();
    let (cookie, csrf) = setup_admin_http(&client, &base_url).await;

    let trim_stop = Arc::new(AtomicBool::new(false));
    let trim_stop_bg = Arc::clone(&trim_stop);
    let trim_ready = Arc::new(tokio::sync::Notify::new());
    let trim_ready_bg = Arc::clone(&trim_ready);
    let trim_worker = tokio::spawn(async move {
        trim_ready_bg.notify_one();
        let mut total_deleted = 0usize;
        loop {
            let outcome = trim_state
                .maintain_audit_capacity(950_000, Some(1_760_000_020_000))
                .await
                .unwrap();
            total_deleted += outcome.deleted_rows;
            if outcome.deleted_rows == 0 || trim_stop_bg.load(Ordering::Relaxed) {
                break;
            }
            tokio::task::yield_now().await;
        }
        total_deleted
    });
    trim_ready.notified().await;

    let mut write_latencies = Vec::new();
    let mut login_latencies = Vec::new();
    for i in 0..20 {
        if i % 4 == 0 {
            let t_login = Instant::now();
            let (code, _, _) = login_admin_http(&client, &base_url).await;
            let login_ms = t_login.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(code, 200, "concurrent admin login failed during trim");
            login_latencies.push(login_ms);
        }
        let t0 = Instant::now();
        let resp = client
            .post(format!("{base_url}/api/admin/settings"))
            .header("cookie", &cookie)
            .header("origin", &base_url)
            .header("x-csrf-token", &csrf)
            .json(&json!({
                "site_name": format!("Senlun-1M-{i}"),
                "private_site": true,
                "agent_interval_seconds": 3,
                "ip_info_enabled": false,
                "daily_exchange_rates": false,
                "earth_view_mode": "maps"
            }))
            .send()
            .await
            .unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(
            resp.status(),
            200,
            "concurrent admin write failed during trim"
        );
        write_latencies.push(elapsed_ms);
    }
    assert_eq!(login_latencies.len(), 5);
    trim_stop.store(true, Ordering::Relaxed);
    let trimmed = trim_worker.await.unwrap();
    server.abort();
    let write_p99 = percentile_ms(&mut write_latencies, 0.99);
    let login_p99 = percentile_ms(&mut login_latencies, 0.99);
    assert!(trimmed > 0, "expected background audit trim to delete rows");
    assert!(
        write_p99 < 200.0,
        "concurrent admin write P99 during trim exceeded 200ms: {write_p99:.2}ms"
    );
    assert!(
        login_p99 < 200.0,
        "concurrent admin login P99 during trim exceeded 200ms: {login_p99:.2}ms"
    );

    // 4. 128 MiB cap active-page dual-watermark (70% -> 55%) + zero-progress exit + AUTOINCREMENT non-reuse.
    let cap_dir = tempfile::tempdir().unwrap();
    let cap_db_path = cap_dir.path().join("capped.db");
    let cap_bytes = 128 * 1024 * 1024_u64;
    let cap_admin = Administration::open(&cap_db_path, cap_bytes).unwrap();
    let (_, cap_ctrl, _) = active_paths(&cap_db_path);
    {
        let mut conn = Connection::open(&cap_ctrl).unwrap();
        conn.execute_batch("PRAGMA synchronous=OFF;").unwrap();
        let payload = format!(r#"{{"blob":"{}"}}"#, "z".repeat(3800));
        // Push active pages past 70% of 128 MiB (~92 MiB -> ~24,500 rows of ~3.9KB).
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO audit_events(happened_at_ms, action, actor, subject_type, subject_id, detail_json)
                     VALUES(?1, 'cap.fill', 'admin', 'node', '', ?2)",
                )
                .unwrap();
            for i in 0..24_500_i64 {
                stmt.execute(params![1_760_000_000_000_i64 + i, payload])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let active_ratio = |path: &Path| -> f64 {
        let c = Connection::open(path).unwrap();
        let pages: i64 = c.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
        let free: i64 = c
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        let max_pages = (cap_bytes / 4096) as f64;
        ((pages - free) as f64) / max_pages
    };
    let ratio_before = active_ratio(&cap_ctrl);
    assert!(
        ratio_before >= 0.70,
        "expected >=70% active pages before trim, got {:.2}%",
        ratio_before * 100.0
    );
    let mut cap_deleted = 0usize;
    let mut saw_continue = false;
    for _ in 0..10 {
        let out = cap_admin.trim_audit_events(10_000_000, None).unwrap();
        cap_deleted += out.deleted_rows;
        if out.continue_trimming {
            saw_continue = true;
        }
        if !out.continue_trimming {
            break;
        }
    }
    let ratio_after = active_ratio(&cap_ctrl);
    let remaining_rows: i64 = Connection::open(&cap_ctrl)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM audit_events", [], |r| r.get(0))
        .unwrap();
    assert!(cap_deleted > 0);
    assert!(
        ratio_after <= 0.55,
        "expected active pages trimmed strictly to <=55%, got {:.2}% (saw_continue={saw_continue})",
        ratio_after * 100.0
    );
    assert!(
        remaining_rows > 10_000,
        "active-page trim must NOT delete table to 0; remaining={remaining_rows}"
    );

    // AUTOINCREMENT non-reuse after deleting max row & emptying table.
    let max_id_before: i64 = Connection::open(&cap_ctrl)
        .unwrap()
        .query_row("SELECT MAX(id) FROM audit_events", [], |r| r.get(0))
        .unwrap();
    Connection::open(&cap_ctrl)
        .unwrap()
        .execute("DELETE FROM audit_events", [])
        .unwrap();
    let _ = cap_admin.create_enrollment(600).unwrap();
    let new_id: i64 = Connection::open(&cap_ctrl)
        .unwrap()
        .query_row("SELECT MAX(id) FROM audit_events", [], |r| r.get(0))
        .unwrap();
    assert!(
        new_id > max_id_before,
        "AUTOINCREMENT id must strictly exceed previous max ({new_id} <= {max_id_before})"
    );

    // Zero-progress exit when another table occupies >=70% active pages and audit_events is empty.
    {
        let mut conn = Connection::open(&cap_ctrl).unwrap();
        conn.execute("DELETE FROM audit_events", []).unwrap();
        conn.execute_batch("CREATE TABLE filler(id INTEGER PRIMARY KEY, blob BLOB);")
            .unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        {
            let mut stmt = tx
                .prepare("INSERT INTO filler(blob) VALUES(zeroblob(4000))")
                .unwrap();
            for _ in 0..24_500 {
                stmt.execute([]).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let zero_prog = cap_admin.trim_audit_events(10_000_000, None).unwrap();
    assert_eq!(zero_prog.deleted_rows, 0);
    assert!(
        zero_prog.zero_progress,
        "expected zero_progress=true when >=70% active pages and 0 audit rows"
    );

    println!(
        "[PILLAR 1 PASS] 1M rows seeded in {:.2}s ({:.1} MiB) | Keyset P99 cold={:.2}ms warm={:.2}ms | Concurrent during trim: login_p99={:.2}ms (n=5) settings_write_p99={:.2}ms (n=20, trimmed={trimmed}) | 128MiB active pages {:.1}%->{:.1}% (kept={remaining_rows}) | AUTOINCREMENT {max_id_before}->{new_id} | zero_progress=true",
        seed_elapsed.as_secs_f64(),
        db_size_bytes as f64 / (1024.0 * 1024.0),
        cold_p99,
        warm_p99,
        login_p99,
        write_p99,
        ratio_before * 100.0,
        ratio_after * 100.0
    );
}

// ============================================================================
// PILLAR 2: 200 Concurrent Hosts x 16 Probes Real HTTP + CLI Contention
// ============================================================================
#[tokio::test]
async fn pillar2_200_hosts_16_probes_http_and_cli() {
    const HOST_COUNT: usize = 200;
    const PROBE_COUNT: usize = 16;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("senlun.db");
    let max_bytes = 512 * 1024 * 1024_u64;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let mut cfg = ServiceConfig::with_database(db_path.clone());
    cfg.max_nodes = 250;
    cfg.max_database_bytes = max_bytes;
    cfg.auth.public_url.clone_from(&base_url);
    let state = AppState::open(&cfg).unwrap();
    let state_bg = state.clone();

    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let state_alerts = state_bg.clone();
    let state_drain = state_bg.clone();
    // Background flush & alert maintenance loop mimicking production `minute_maintenance` + `alert_maintenance`.
    let stop_flush = Arc::new(AtomicBool::new(false));
    let stop_flush_bg = Arc::clone(&stop_flush);
    let background_errors = Arc::new(AtomicUsize::new(0));
    let background_errors_bg = Arc::clone(&background_errors);
    let flusher = tokio::spawn(async move {
        let mut tick = 0u32;
        while !stop_flush_bg.load(Ordering::Relaxed) {
            state_bg
                .wait_for_flush_trigger(Duration::from_secs(2))
                .await;
            if let Err(err) = state_bg.flush_monitoring(false).await {
                eprintln!("[PILLAR 2 BG FLUSH ERR] {err}");
                background_errors_bg.fetch_add(1, Ordering::Relaxed);
            }
            tick += 1;
            if tick.is_multiple_of(3)
                && let Err(err) = state_alerts.maintain_alerts().await
            {
                eprintln!("[PILLAR 2 BG ALERT ERR] {err}");
                background_errors_bg.fetch_add(1, Ordering::Relaxed);
            }
        }
    });

    let client = Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(256)
        .build()
        .unwrap();
    let (cookie, csrf) = setup_admin_http(&client, &base_url).await;

    // Make site public so we can test both public dashboard and admin endpoints.
    let resp = client
        .post(format!("{base_url}/api/admin/settings"))
        .header("cookie", &cookie)
        .header("origin", &base_url)
        .header("x-csrf-token", &csrf)
        .json(&json!({
            "site_name": "Senlun-200H",
            "private_site": false,
            "agent_interval_seconds": 3,
            "ip_info_enabled": false,
            "daily_exchange_rates": false,
            "earth_view_mode": "maps"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // Provision 200 hosts (first 8 via real HTTP `/api/v1/agents/enroll`, remaining 192 seeded
    // directly into `nodes` to respect the 10/min anti-brute-force enrollment rate limit).
    let cli = Administration::open(&db_path, max_bytes).unwrap();
    let mut hosts: Vec<EnrollmentResponse> = Vec::with_capacity(HOST_COUNT);
    let mut first_enrollment_id = String::new();
    for idx in 0..8 {
        let secret = cli.create_enrollment(600).unwrap();
        if idx == 0 {
            first_enrollment_id = secret.id.clone();
        }
        let resp = client
            .post(format!("{base_url}/api/v1/agents/enroll"))
            .bearer_auth(&secret.token)
            .json(&json!({
                "protocol_version": PROTOCOL_VERSION,
                "node_name": format!("host-{idx:03}"),
                "agent_version": "1.0.0-accept",
                "region": "SG",
                "group": format!("pool-{}", idx % 4)
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        hosts.push(resp.json().await.unwrap());
    }
    {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let (_, ctrl_p, _) = active_paths(&db_path);
        let mut conn = Connection::open(&ctrl_p).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let ts = i64::try_from(now_ms()).unwrap();
        for idx in 8..HOST_COUNT {
            let node_id = Uuid::new_v4().to_string();
            let agent_token = format!("accept-tok-{idx:03}-{}", Uuid::new_v4().simple());
            let mut hash = String::with_capacity(64);
            for b in Sha256::digest(agent_token.as_bytes()) {
                let _ = write!(hash, "{b:02x}");
            }
            tx.execute(
                "INSERT INTO nodes(id,token_hash,enrolled_name,enrolled_agent_version,enrolled_region,enrolled_group,created_at_ms,updated_at_ms)
                 VALUES(?1,?2,?3,'1.0.0-accept','SG',?4,?5,?5)",
                params![node_id, hash, format!("host-{idx:03}"), format!("pool-{}", idx % 4), ts],
            )
            .unwrap();
            hosts.push(EnrollmentResponse {
                node_id,
                agent_token,
            });
        }
        tx.commit().unwrap();
    }

    // Create 16 global probe tasks (15 with 5s high-frequency interval for sustained ~650 rows/s
    // load + 1 with 3600s long interval for 2-burst/3rd-429 validation).
    let mut probe_ids = Vec::with_capacity(PROBE_COUNT);
    for p in 0..PROBE_COUNT {
        let id = Uuid::new_v4().to_string();
        let interval = if p == PROBE_COUNT - 1 { 3600 } else { 5 };
        let resp = client
            .post(format!("{base_url}/api/admin/probes"))
            .header("cookie", &cookie)
            .header("origin", &base_url)
            .header("x-csrf-token", &csrf)
            .json(&json!({
                "id": id,
                "name": format!("probe-{p:02}"),
                "weight": p,
                "kind": "tcp",
                "target": format!("192.0.2.{}:443", (p % 200) + 1),
                "interval_seconds": interval,
                "timeout_seconds": 5,
                "enabled": true,
                "scope_mode": "all",
                "node_ids": []
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        probe_ids.push(id);
    }

    // Pick 3 special nodes for concurrent CLI contention: rotate (197), revoke (198), delete (199).
    let rotated_node = hosts[197].node_id.clone();
    let revoked_node = hosts[198].node_id.clone();
    let revoked_old_token = hosts[198].agent_token.clone();
    let deleted_node = hosts[199].node_id.clone();

    let acked_snapshots = Arc::new(AtomicUsize::new(0));
    let acked_probes = Arc::new(AtomicUsize::new(0));
    let acked_snap_ids = Arc::new(tokio::sync::Mutex::new(HashSet::<(String, String)>::new()));
    let acked_probe_ids = Arc::new(tokio::sync::Mutex::new(
        HashSet::<(String, String, String)>::new(),
    ));
    let error_503_count = Arc::new(AtomicUsize::new(0));
    let unexpected_errors = Arc::new(AtomicUsize::new(0));
    let latencies_ms = Arc::new(tokio::sync::Mutex::new(Vec::<f64>::new()));

    // Synchronization trigger: fire real CLI subprocesses (`enrollment inspect`, `backup`,
    // `rotate`, `revoke`, `delete`) mid-soak so cross-process flock contention genuinely overlaps 200-host HTTP traffic.
    let cli_trigger = Arc::new(tokio::sync::Notify::new());
    let cli_trigger_bg = Arc::clone(&cli_trigger);
    let cli_fired = Arc::new(AtomicBool::new(false));
    let bin = env!("CARGO_BIN_EXE_senlun-service");
    let cli_db = db_path.clone();
    let inspect_eid = first_enrollment_id.clone();
    let rot_id = rotated_node.clone();
    let rev_id = revoked_node.clone();
    let del_id = deleted_node.clone();
    let cli_task = tokio::spawn(async move {
        cli_trigger_bg.notified().await;
        tokio::task::spawn_blocking(move || {
            let insp_out = Command::new(bin)
                .args(["enrollment", "inspect", &inspect_eid])
                .env("SENLUN_DATABASE_PATH", &cli_db)
                .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
                .output()
                .unwrap();
            assert!(
                insp_out.status.success(),
                "concurrent CLI enrollment inspect failed: {}",
                String::from_utf8_lossy(&insp_out.stderr)
            );
            let bkp_out = Command::new(bin)
                .arg("backup")
                .env("SENLUN_DATABASE_PATH", &cli_db)
                .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
                .output()
                .unwrap();
            assert!(
                bkp_out.status.success(),
                "concurrent CLI backup failed: {}",
                String::from_utf8_lossy(&bkp_out.stderr)
            );
            let backup_dir = PathBuf::from(String::from_utf8_lossy(&bkp_out.stdout).trim());
            assert!(backup_dir.join("manifest.json").is_file());

            for args in [
                vec!["node", "rotate", &rot_id],
                vec!["node", "revoke", &rev_id],
                vec!["node", "delete", &del_id],
            ] {
                let out = Command::new(bin)
                    .args(&args)
                    .env("SENLUN_DATABASE_PATH", &cli_db)
                    .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "concurrent CLI {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            backup_dir
        })
        .await
        .unwrap()
    });

    // Spawn concurrent mixed read + admin workload hammering dashboard, snapshot history,
    // probe history, admin login, settings write, probe save, and browser traffic correction.
    let read_stop = Arc::new(AtomicBool::new(false));
    let read_stop_bg = Arc::clone(&read_stop);
    let read_client = client.clone();
    let read_url = base_url.clone();
    let read_node = hosts[2].node_id.clone();
    let read_cookie = cookie.clone();
    let read_csrf = csrf.clone();
    let reader_503 = Arc::clone(&error_503_count);
    let reader_other = Arc::clone(&unexpected_errors);
    let extra_probe_id = Uuid::new_v4().to_string();
    let reader_task = tokio::spawn(async move {
        let mut ok_reads = 0usize;
        let mut login_ok = 0usize;
        let mut settings_ok = 0usize;
        let mut probe_save_ok = 0usize;
        let mut traffic_corrected = false;
        while !read_stop_bg.load(Ordering::Relaxed) {
            let resp = read_client
                .post(format!("{read_url}/api/rpc2"))
                .json(&json!({"jsonrpc": "2.0", "method": "common:getDashboard", "params": {}, "id": 1}))
                .send()
                .await
                .unwrap();
            if resp.status() == 503 {
                reader_503.fetch_add(1, Ordering::Relaxed);
            } else if resp.status() == 200 {
                let body: Value = resp.json().await.unwrap();
                if body.get("error").is_some() || !body["result"]["clients"].is_object() {
                    reader_other.fetch_add(1, Ordering::Relaxed);
                } else {
                    ok_reads += 1;
                }
            } else {
                reader_other.fetch_add(1, Ordering::Relaxed);
            }

            // History + probe history reads on live node.
            let hresp = read_client
                .post(format!("{read_url}/api/rpc2"))
                .json(&json!({"jsonrpc": "2.0", "method": "common:getRecords", "params": {"uuid": read_node, "hours": 1, "max_count": 100}, "id": 2}))
                .send()
                .await
                .unwrap();
            if hresp.status() == 503 {
                reader_503.fetch_add(1, Ordering::Relaxed);
            } else if hresp.status() == 200 {
                let body: Value = hresp.json().await.unwrap();
                if body.get("error").is_some() {
                    reader_other.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                reader_other.fetch_add(1, Ordering::Relaxed);
            }
            let presp = read_client
                .get(format!(
                    "{read_url}/api/v1/nodes/{read_node}/probes?hours=1"
                ))
                .send()
                .await
                .unwrap();
            if presp.status() == 503 {
                reader_503.fetch_add(1, Ordering::Relaxed);
            } else if presp.status() != 200 {
                reader_other.fetch_add(1, Ordering::Relaxed);
            }

            // Periodic concurrent admin operations during the 90s soak.
            if ok_reads == 5 {
                let (code, _, _) = login_admin_http(&read_client, &read_url).await;
                if code == 503 {
                    reader_503.fetch_add(1, Ordering::Relaxed);
                } else if code == 200 {
                    login_ok += 1;
                } else {
                    reader_other.fetch_add(1, Ordering::Relaxed);
                }
            }
            if ok_reads == 10 || ok_reads == 25 {
                let sresp = read_client
                    .post(format!("{read_url}/api/admin/settings"))
                    .header("cookie", &read_cookie)
                    .header("origin", &read_url)
                    .header("x-csrf-token", &read_csrf)
                    .json(&json!({
                        "site_name": format!("Senlun-200H-{ok_reads}"),
                        "private_site": false,
                        "agent_interval_seconds": 3,
                        "ip_info_enabled": false,
                        "daily_exchange_rates": false,
                        "earth_view_mode": "maps"
                    }))
                    .send()
                    .await
                    .unwrap();
                if sresp.status() == 200 {
                    settings_ok += 1;
                } else if sresp.status() == 503 {
                    reader_503.fetch_add(1, Ordering::Relaxed);
                } else {
                    reader_other.fetch_add(1, Ordering::Relaxed);
                }
            }
            if ok_reads == 15 {
                let pr = read_client
                    .post(format!("{read_url}/api/admin/probes"))
                    .header("cookie", &read_cookie)
                    .header("origin", &read_url)
                    .header("x-csrf-token", &read_csrf)
                    .json(&json!({
                        "id": extra_probe_id,
                        "name": "soak-extra-probe",
                        "weight": 99,
                        "kind": "tcp",
                        "target": "192.0.2.250:443",
                        "interval_seconds": 60,
                        "timeout_seconds": 5,
                        "enabled": false,
                        "scope_mode": "selected",
                        "node_ids": [&read_node]
                    }))
                    .send()
                    .await
                    .unwrap();
                if pr.status() == 200 {
                    probe_save_ok += 1;
                } else if pr.status() == 503 {
                    reader_503.fetch_add(1, Ordering::Relaxed);
                } else {
                    reader_other.fetch_add(1, Ordering::Relaxed);
                }
            }
            if ok_reads >= 20 && !traffic_corrected {
                let ctx_resp = read_client
                    .get(format!(
                        "{read_url}/api/admin/nodes/{read_node}/traffic-correction"
                    ))
                    .header("cookie", &read_cookie)
                    .send()
                    .await
                    .unwrap();
                if ctx_resp.status() == 200 {
                    let ctx: Value = ctx_resp.json().await.unwrap();
                    let corr_resp = read_client
                        .post(format!(
                            "{read_url}/api/admin/nodes/{read_node}/traffic-correction"
                        ))
                        .header("cookie", &read_cookie)
                        .header("origin", &read_url)
                        .header("x-csrf-token", &read_csrf)
                        .json(&json!({
                            "baseline": ctx["baseline"],
                            "used_up_bytes": "12345",
                            "used_down_bytes": "67890",
                            "reason": "soak concurrent correction"
                        }))
                        .send()
                        .await
                        .unwrap();
                    if corr_resp.status() == 200 {
                        traffic_corrected = true;
                    } else if corr_resp.status() == 503 {
                        reader_503.fetch_add(1, Ordering::Relaxed);
                    } else {
                        reader_other.fetch_add(1, Ordering::Relaxed);
                    }
                } else if ctx_resp.status() == 503 {
                    reader_503.fetch_add(1, Ordering::Relaxed);
                } else {
                    reader_other.fetch_add(1, Ordering::Relaxed);
                }
            }
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
        (
            ok_reads,
            login_ok,
            settings_ok,
            probe_save_ok,
            traffic_corrected,
        )
    });

    // Launch all 200 concurrent host tasks running a genuine >= 90-second soak (31 rounds x 3s = 90s+)
    // sending snapshots every 3s (host 0 uses host_name=None!) + full 16-probe batches over real HTTP.
    let soak_start = Instant::now();
    let mut join_set = tokio::task::JoinSet::new();
    let probe_ids = Arc::new(probe_ids);
    for (idx, host) in hosts.iter().enumerate() {
        let c = client.clone();
        let url = base_url.clone();
        let node_id = host.node_id.clone();
        let token = host.agent_token.clone();
        let pids = Arc::clone(&probe_ids);
        let ack_s = Arc::clone(&acked_snapshots);
        let ack_p = Arc::clone(&acked_probes);
        let ack_s_ids = Arc::clone(&acked_snap_ids);
        let ack_p_ids = Arc::clone(&acked_probe_ids);
        let err_503 = Arc::clone(&error_503_count);
        let err_other = Arc::clone(&unexpected_errors);
        let lats = Arc::clone(&latencies_ms);
        let trig = Arc::clone(&cli_trigger);
        let fired = Arc::clone(&cli_fired);
        let is_lifecycle_target = idx >= 197;

        join_set.spawn(async move {
            // Stagger smoothly across the 3s reporting interval like real agents.
            tokio::time::sleep(Duration::from_millis((idx % 30) as u64 * 100)).await;
            let host_name = if idx == 0 { None } else { Some("live-host") };

            let snap_future = async {
                let mut profile_hash: Option<String> = None;
                for round in 0..31_u64 {
                    if round > 0 {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        if round == 10 && !fired.swap(true, Ordering::AcqRel) {
                            trig.notify_one();
                        }
                    }
                    let at = now_ms();
                    let snap =
                        make_snapshot(at, 1_000 + round * 500, 2_000 + round * 1_000, host_name);
                    let sid = snap.sample_id.clone();
                    let t0 = Instant::now();
                    let resp = if round >= 1
                        && let Some(hash) = &profile_hash
                    {
                        let compact = snap.into_compact(hash.clone());
                        c.post(format!("{url}/api/v1/agents/snapshots/compact"))
                            .bearer_auth(&token)
                            .json(&compact)
                            .send()
                            .await
                            .unwrap()
                    } else {
                        c.post(format!("{url}/api/v1/agents/snapshots"))
                            .bearer_auth(&token)
                            .json(&snap)
                            .send()
                            .await
                            .unwrap()
                    };
                    let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
                    lats.lock().await.push(elapsed);
                    let status = resp.status().as_u16();
                    if status == 200 {
                        ack_s.fetch_add(1, Ordering::Relaxed);
                        ack_s_ids.lock().await.insert((node_id.clone(), sid));
                        let body: Value = resp.json().await.unwrap();
                        if let Some(h) = body["host_profile_hash"].as_str() {
                            profile_hash = Some(h.to_owned());
                        }
                    } else if status == 503 {
                        err_503.fetch_add(1, Ordering::Relaxed);
                    } else if !(is_lifecycle_target && status == 401) {
                        err_other.fetch_add(1, Ordering::Relaxed);
                    }
                }
            };

            let probe_future = async {
                // Round 0 sends all 16 probes (15x5s + 1x3600s); rounds 1..18 send the 15x5s probes
                // every 5.2s across the 90s soak (~650 rows/s sustained across 200 hosts!).
                for pround in 0..18_u64 {
                    if pround > 0 {
                        tokio::time::sleep(Duration::from_millis(5_200)).await;
                    }
                    let count = if pround == 0 {
                        pids.len()
                    } else {
                        pids.len() - 1
                    };
                    let at_p = now_ms();
                    let results: Vec<ProbeResult> = pids
                        .iter()
                        .take(count)
                        .enumerate()
                        .map(|(p, pid)| ProbeResult {
                            task_id: pid.clone(),
                            sample_id: Uuid::new_v4().to_string(),
                            collected_at_unix_ms: at_p,
                            latency_ms: Some(12.5 + p as f64),
                            success: true,
                            error: None,
                        })
                        .collect();
                    let batch_pairs: Vec<(String, String)> = results
                        .iter()
                        .map(|r| (r.task_id.clone(), r.sample_id.clone()))
                        .collect();
                    let batch = ProbeBatch {
                        schema_version: 1,
                        results,
                    };
                    let tp = Instant::now();
                    let presp = c
                        .post(format!("{url}/api/v1/agents/probes"))
                        .bearer_auth(&token)
                        .json(&batch)
                        .send()
                        .await
                        .unwrap();
                    lats.lock().await.push(tp.elapsed().as_secs_f64() * 1000.0);
                    let pstatus = presp.status().as_u16();
                    if pstatus == 200 {
                        ack_p.fetch_add(count, Ordering::Relaxed);
                        let mut guard = ack_p_ids.lock().await;
                        for (tid, sid) in batch_pairs {
                            guard.insert((node_id.clone(), tid, sid));
                        }
                    } else if pstatus == 503 {
                        err_503.fetch_add(1, Ordering::Relaxed);
                    } else if !(is_lifecycle_target && pstatus == 401) {
                        err_other.fetch_add(1, Ordering::Relaxed);
                    }
                }
            };

            tokio::join!(snap_future, probe_future);
        });
    }

    while let Some(res) = join_set.join_next().await {
        res.unwrap();
    }
    let soak_secs = soak_start.elapsed().as_secs_f64();
    assert!(
        soak_secs >= 90.0,
        "200-host soak must run >= 90s, ran {soak_secs:.1}s"
    );
    let backup_dir = cli_task.await.unwrap();
    read_stop.store(true, Ordering::Relaxed);
    let (dashboard_reads, login_ok, settings_ok, probe_save_ok, traffic_corrected) =
        reader_task.await.unwrap();
    assert!(
        dashboard_reads >= 20,
        "expected >= 20 dashboard reads during soak, got {dashboard_reads}"
    );
    assert!(login_ok >= 1, "expected concurrent admin login >= 1");
    assert!(settings_ok >= 2, "expected concurrent settings writes >= 2");
    assert!(probe_save_ok >= 1, "expected concurrent probe save >= 1");
    assert!(
        traffic_corrected,
        "expected concurrent browser traffic correction to succeed during soak"
    );
    assert_eq!(
        background_errors.load(Ordering::Relaxed),
        0,
        "0 background flush_monitoring / maintain_alerts errors allowed"
    );

    assert_eq!(
        error_503_count.load(Ordering::Relaxed),
        0,
        "0 unexpected 503s"
    );
    assert_eq!(
        unexpected_errors.load(Ordering::Relaxed),
        0,
        "0 unexpected HTTP errors"
    );

    // Verify revoked token is immediately rejected (0 penetration).
    let revoked_resp = client
        .post(format!("{base_url}/api/v1/agents/snapshots"))
        .bearer_auth(&revoked_old_token)
        .json(&make_snapshot(now_ms(), 9999, 9999, Some("revoked")))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_resp.status(), 401);

    // Verify 3600s long-interval probe: 2nd burst succeeds, 3rd returns 429!
    let long_probe_id = probe_ids.last().unwrap().clone();
    let probe_burst = |pid: &str| {
        let at = now_ms();
        ProbeBatch {
            schema_version: 1,
            results: vec![ProbeResult {
                task_id: pid.to_owned(),
                sample_id: Uuid::new_v4().to_string(),
                collected_at_unix_ms: at,
                latency_ms: Some(15.0),
                success: true,
                error: None,
            }],
        }
    };
    let second_batch = probe_burst(&long_probe_id);
    let second_sid = second_batch.results[0].sample_id.clone();
    let r_second = client
        .post(format!("{base_url}/api/v1/agents/probes"))
        .bearer_auth(&hosts[1].agent_token)
        .json(&second_batch)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_second.status(),
        200,
        "2nd burst inside 3600s window must succeed"
    );
    acked_probe_ids.lock().await.insert((
        hosts[1].node_id.clone(),
        long_probe_id.clone(),
        second_sid,
    ));
    let r_third = client
        .post(format!("{base_url}/api/v1/agents/probes"))
        .bearer_auth(&hosts[1].agent_token)
        .json(&probe_burst(&long_probe_id))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_third.status(),
        429,
        "3rd probe inside 3600s window must return 429"
    );

    // Verify host 0 (`host_name = None`) landed cleanly with enrolled fallback name.
    let (_, control_path, metrics_path) = active_paths(&db_path);
    {
        let mconn = Connection::open(&metrics_path).unwrap();
        let (hname, hash): (String, Option<String>) = mconn
            .query_row(
                "SELECT host_name, host_profile_hash FROM node_live_state WHERE node_id = ?1",
                [&hosts[0].node_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(hname, "host-000");
        assert!(hash.is_none());

        // Verify deleted_node has ZERO orphan rows across all 10 metrics tables!
        for table in [
            "node_live_state",
            "traffic_periods",
            "probe_last_received",
            "recent_sample_ids",
            "hot_snapshots",
            "hot_probe_results",
            "snapshot_minutes",
            "probe_minutes",
            "snapshot_rollups",
            "probe_rollups",
        ] {
            let orphan_cnt: i64 = mconn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE node_id = ?1"),
                    [&deleted_node],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(orphan_cnt, 0, "orphan resurrection in {table}");
        }

        // Exact per-item ACK reconciliation for both snapshots AND probes (excluding deleted_node).
        let expected_snaps: HashSet<(String, String)> = acked_snap_ids
            .lock()
            .await
            .iter()
            .filter(|(nid, _)| nid != &deleted_node)
            .cloned()
            .collect();
        let stored_snaps: HashSet<(String, String)> = mconn
            .prepare("SELECT node_id, sample_id FROM hot_snapshots")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            stored_snaps, expected_snaps,
            "stored hot_snapshots must exactly match ACKed snapshot set for surviving nodes"
        );

        let expected_probes: HashSet<(String, String, String)> = acked_probe_ids
            .lock()
            .await
            .iter()
            .filter(|(nid, _, _)| nid != &deleted_node)
            .cloned()
            .collect();
        let stored_probes: HashSet<(String, String, String)> = mconn
            .prepare("SELECT node_id, task_id, sample_id FROM hot_probe_results")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            stored_probes, expected_probes,
            "stored hot_probe_results must exactly match ACKed probe set for surviving nodes"
        );
        let sealed_minutes: i64 = mconn
            .query_row("SELECT COUNT(*) FROM snapshot_minutes", [], |r| r.get(0))
            .unwrap();
        assert!(
            sealed_minutes > 0,
            "90-second soak must flush at least one sealed minute into snapshot_minutes"
        );
    }

    stop_flush.store(true, Ordering::Relaxed);
    flusher.abort();
    server.abort();

    // Verify concurrent backup directory integrity & SHA-256 manifest match!
    check_db_integrity(
        &backup_dir.join("senlun.db"),
        &backup_dir.join("senlun.metrics.db"),
    );
    let bkp_manifest: Value =
        serde_json::from_str(&fs::read_to_string(backup_dir.join("manifest.json")).unwrap())
            .unwrap();
    let (bkp_c_sha, bkp_c_len) = file_sha256_and_size(&backup_dir.join("senlun.db"));
    let (bkp_m_sha, bkp_m_len) = file_sha256_and_size(&backup_dir.join("senlun.metrics.db"));
    assert_eq!(bkp_manifest["control_sha256"], bkp_c_sha);
    assert_eq!(bkp_manifest["control_bytes"], bkp_c_len);
    assert_eq!(bkp_manifest["metrics_sha256"], bkp_m_sha);
    assert_eq!(bkp_manifest["metrics_bytes"], bkp_m_len);

    check_db_integrity(&control_path, &metrics_path);
    let mut lats = latencies_ms.lock().await.clone();
    let p50 = percentile_ms(&mut lats, 0.50);
    let p95 = percentile_ms(&mut lats, 0.95);
    let p99 = percentile_ms(&mut lats, 0.99);
    assert!(
        p99 < 1_500.0,
        "Pillar 2 HTTP P99 latency too high under 200-host + CLI contention: {p99:.1}ms"
    );
    let query_dbstat = |path: &Path| -> String {
        let mc = Connection::open(path).unwrap();
        let rows: Vec<String> = mc
            .prepare(
                "SELECT name, SUM(pgsize) / 1024 FROM dbstat
                 WHERE name IN ('hot_snapshots','hot_probe_results','snapshot_minutes','probe_minutes','snapshot_rollups','probe_rollups')
                 GROUP BY name ORDER BY name",
            )
            .unwrap()
            .query_map([], |r| {
                Ok(format!("{}={}KiB", r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(!rows.is_empty(), "expected non-empty dbstat breakdown");
        rows.join(",")
    };
    let dbstat_live = query_dbstat(&metrics_path);

    // Post-soak lifecycle verification on the real 200-host x 16-probe dataset:
    // 1) Drain remaining unpersisted backlog to 0 after aging rows past the 10-minute hot window;
    // 2) Evict expired hot rows cleanly (hot_snapshots == 0, hot_probe_results == 0);
    // 3) Age minute buckets past 600 minutes, compact into rollups, and verify EXACT conservation
    //    of `SUM(samples)` across minutes + rollups for both snapshots and probes!
    {
        let mconn = Connection::open(&metrics_path).unwrap();
        mconn
            .execute_batch(
                "UPDATE hot_snapshots SET received_at_ms = received_at_ms - 900000;
                 UPDATE hot_probe_results SET received_at_ms = received_at_ms - 900000;",
            )
            .unwrap();
    }
    for _ in 0..120 {
        state_drain.flush_monitoring(false).await.unwrap();
        let mc = Connection::open(&metrics_path).unwrap();
        let hot_left: i64 = mc
            .query_row(
                "SELECT (SELECT COUNT(*) FROM hot_snapshots) + (SELECT COUNT(*) FROM hot_probe_results)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if hot_left == 0 {
            break;
        }
    }
    let (snap_samples_before_compact, probe_samples_before_compact): (i64, i64) = {
        let mc = Connection::open(&metrics_path).unwrap();
        let unpersisted_left: i64 = mc
            .query_row(
                "SELECT (SELECT COUNT(*) FROM hot_snapshots WHERE persisted = 0) + (SELECT COUNT(*) FROM hot_probe_results WHERE persisted = 0)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let hot_left: i64 = mc
            .query_row(
                "SELECT (SELECT COUNT(*) FROM hot_snapshots) + (SELECT COUNT(*) FROM hot_probe_results)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unpersisted_left, 0, "post-soak backlog must drain to 0");
        assert_eq!(
            hot_left, 0,
            "10-minute hot-window eviction must empty hot tables"
        );
        let ss: i64 = mc
            .query_row(
                "SELECT COALESCE(SUM(samples), 0) FROM snapshot_minutes",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ps: i64 = mc
            .query_row(
                "SELECT COALESCE(SUM(samples), 0) FROM probe_minutes",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (ss, ps)
    };
    let dbstat_after_evict = query_dbstat(&metrics_path);

    {
        let mconn = Connection::open(&metrics_path).unwrap();
        mconn
            .execute_batch(
                "UPDATE snapshot_minutes SET bucket_ms = bucket_ms - 43200000;
                 UPDATE probe_minutes SET bucket_ms = bucket_ms - 43200000;",
            )
            .unwrap();
    }
    state_drain.maintain_retention().await.unwrap();
    let (snap_rollups, probe_rollups, snap_samples_after, probe_samples_after): (
        i64,
        i64,
        i64,
        i64,
    ) = {
        let mc = Connection::open(&metrics_path).unwrap();
        let sr = mc
            .query_row("SELECT COUNT(*) FROM snapshot_rollups", [], |r| r.get(0))
            .unwrap();
        let pr = mc
            .query_row("SELECT COUNT(*) FROM probe_rollups", [], |r| r.get(0))
            .unwrap();
        let ss = mc
            .query_row(
                "SELECT (SELECT COALESCE(SUM(samples), 0) FROM snapshot_minutes)
                      + (SELECT COALESCE(SUM(samples), 0) FROM snapshot_rollups)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ps = mc
            .query_row(
                "SELECT (SELECT COALESCE(SUM(samples), 0) FROM probe_minutes)
                      + (SELECT COALESCE(SUM(samples), 0) FROM probe_rollups)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (sr, pr, ss, ps)
    };
    assert!(
        snap_rollups > 0 && probe_rollups > 0,
        "600m rollup compaction must populate snapshot_rollups & probe_rollups"
    );
    assert_eq!(
        snap_samples_after, snap_samples_before_compact,
        "600m rollup compaction must conserve exact snapshot sample total"
    );
    assert_eq!(
        probe_samples_after, probe_samples_before_compact,
        "600m rollup compaction must conserve exact probe sample total"
    );
    let dbstat_after_compact = query_dbstat(&metrics_path);

    // 4. Dedicated sustained flush-drain throughput benchmark: design peak is 200 hosts x
    //    (20 snaps + 16*12 probes) = 42,400 rows/min (706.7 rows/s); seed 1 full minute on all
    //    197 surviving nodes (41,764 closed rows after rotate/revoke/delete) and prove online
    //    `flush_monitoring(false)` drains strictly faster than 707 rows/s!
    let drain_rows_per_sec = {
        let base_min = (now_ms() / 60_000) * 60_000 - 3 * 60_000;
        {
            let mut m = Connection::open(&metrics_path).unwrap();
            let tx = m
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            {
                let mut s_stmt = tx
                    .prepare_cached(
                        "INSERT INTO hot_snapshots(
                            node_id, sample_id, collected_at_ms, received_at_ms, uptime_seconds,
                            cpu_usage_percent, load_one, load_five, load_fifteen,
                            memory_total_bytes, memory_used_bytes, swap_total_bytes, swap_used_bytes,
                            disk_total_bytes, disk_used_bytes, net_rx_bps, net_tx_bps,
                            net_total_rx_bytes, net_total_tx_bytes, process_count, extensions_json, persisted
                         ) VALUES(
                            ?1, ?2, ?3, ?3, 100, 12.0, 0.2, 0.2, 0.2,
                            1024, 256, 0, 0, 2048, 512, 10, 20, 100, 200, 10, '{}', 0
                         )",
                    )
                    .unwrap();
                let mut p_stmt = tx
                    .prepare_cached(
                        "INSERT INTO hot_probe_results(
                            node_id, task_id, sample_id, collected_at_ms, received_at_ms,
                            latency_ms, success, error, persisted
                         ) VALUES(?1, ?2, ?3, ?4, ?4, 15.0, 1, NULL, 0)",
                    )
                    .unwrap();
                for host in hosts.iter().take(197) {
                    for s in 0..20_u64 {
                        let ts = i64::try_from(base_min + s * 2_900).unwrap();
                        s_stmt
                            .execute(params![host.node_id, Uuid::new_v4().to_string(), ts])
                            .unwrap();
                    }
                    for pid in probe_ids.iter() {
                        for r in 0..12_u64 {
                            let ts = i64::try_from(base_min + r * 4_900).unwrap();
                            p_stmt
                                .execute(params![host.node_id, pid, Uuid::new_v4().to_string(), ts])
                                .unwrap();
                        }
                    }
                }
            }
            tx.commit().unwrap();
        }
        let seeded_rows = 197 * (20 + 16 * 12); // 41,764 closed rows across 197 surviving hosts
        let t_drain = Instant::now();
        state_drain.flush_monitoring(false).await.unwrap();
        let drain_secs = t_drain.elapsed().as_secs_f64().max(0.001);
        let unpersisted_after: i64 = Connection::open(&metrics_path)
            .unwrap()
            .query_row(
                "SELECT (SELECT COUNT(*) FROM hot_snapshots WHERE persisted = 0)
                      + (SELECT COUNT(*) FROM hot_probe_results WHERE persisted = 0)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            unpersisted_after, 0,
            "peak-minute flush must drain 0 backlog"
        );
        let rate = f64::from(seeded_rows) / drain_secs;
        assert!(
            rate > 707.0,
            "online flush_monitoring(false) drain throughput must exceed 707 rows/s, got {rate:.1} rows/s"
        );
        rate
    };
    drop(state_drain);

    let ctrl_kb = fs::metadata(&control_path).unwrap().len() / 1024;
    let met_kb = fs::metadata(&metrics_path).unwrap().len() / 1024;
    let total_rows = acked_snapshots.load(Ordering::Relaxed) + acked_probes.load(Ordering::Relaxed);
    let rows_per_sec = total_rows as f64 / soak_secs;
    println!(
        "[PILLAR 2 PASS] 200 hosts x 16 probes {soak_secs:.1}s soak (ingest={rows_per_sec:.1} rows/s, flush_drain={drain_rows_per_sec:.1} rows/s > 707, snaps={} probes={}) + real CLI subprocesses + admin(login={login_ok},settings={settings_ok},probe={probe_save_ok},traffic_corrected={traffic_corrected}) | bg_errs=0 503=0 | HTTP P50={:.1}ms P95={:.1}ms P99={:.1}ms | dashboard_reads={dashboard_reads} | DB: control={ctrl_kb}KiB metrics={met_kb}KiB | dbstat_live=[{dbstat_live}] | dbstat_post_10m_evict=[{dbstat_after_evict}] | dbstat_post_600m_compact=[{dbstat_after_compact}] (rollups={snap_rollups}/{probe_rollups}, samples_conserved={snap_samples_after}/{probe_samples_after}) | backup verified={}",
        acked_snapshots.load(Ordering::Relaxed),
        acked_probes.load(Ordering::Relaxed),
        p50,
        p95,
        p99,
        backup_dir.display()
    );
}

fn spawn_and_sigkill_child(scenario: &str, db_path: &Path, extra: &str) {
    let ready = db_path
        .parent()
        .unwrap()
        .join(format!(".ready-{scenario}-{}", Uuid::new_v4().simple()));
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--ignored",
            "--exact",
            "pillar3_sigkill_child_helper",
            "--nocapture",
        ])
        .env("SENLUN_ACCEPT_CHILD_SCENARIO", scenario)
        .env("SENLUN_ACCEPT_CHILD_DB", db_path)
        .env("SENLUN_ACCEPT_CHILD_READY", &ready)
        .env("SENLUN_ACCEPT_CHILD_EXTRA", extra)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut reached_sync = false;
    while Instant::now() < deadline {
        if ready.exists() {
            reached_sync = true;
            break;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("SIGKILL child for {scenario} exited early before sync point: {st}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    child.kill().unwrap();
    let status = child.wait().unwrap();
    let _ = fs::remove_file(&ready);
    assert!(
        reached_sync,
        "child process for {scenario} did not reach deterministic sync point within 10s"
    );
    assert_eq!(
        status.signal(),
        Some(9),
        "child process for {scenario} must be terminated by real SIGKILL (signal 9), got {status:?}"
    );
}

// ============================================================================
// PILLAR 3: 8 Real OS Child-Process `SIGKILL` Crash & Recovery Scenarios
// ============================================================================
#[tokio::test]
async fn pillar3_crash_and_recovery_scenarios() {
    let bin = env!("CARGO_BIN_EXE_senlun-service");
    let max_bytes = 128 * 1024 * 1024_u64;

    // --- Crash #1 (real production `initialize_fresh` + `SIGKILL` at `init_partial`) ---
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("senlun.db");
        spawn_and_sigkill_child("crash1_init_partial", &db_path, "");
        let gens_dir = dir.path().join("senlun.db.store").join("generations");
        let partials: Vec<PathBuf> = fs::read_dir(&gens_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with(".init-") && n.ends_with(".partial")
            })
            .collect();
        assert_eq!(
            partials.len(),
            1,
            "Crash #1 real initialize_fresh must leave exactly 1 .init-*.partial before recovery"
        );
        assert!(
            !dir.path().join("senlun.db.store").join("CURRENT").exists(),
            "Crash #1 must have been killed before publishing CURRENT"
        );

        let admin = Administration::open(&db_path, max_bytes).unwrap();
        assert!(
            !partials[0].exists(),
            "Crash #1 recovery must clean managed .init-*.partial"
        );
        let _ = admin.create_enrollment(600).unwrap();
        let (_, ctrl1, met1) = active_paths(&db_path);
        check_db_integrity(&ctrl1, &met1);
    }

    // --- Crash #2 (real production `initialize_fresh` + `SIGKILL` at `init_ready_before_current`) ---
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("senlun.db");
        spawn_and_sigkill_child("crash2_init_ready", &db_path, "");
        let store_root = dir.path().join("senlun.db.store");
        assert!(
            !store_root.join("CURRENT").exists(),
            "Crash #2 must be killed strictly BEFORE CURRENT symlink publish"
        );
        let gens: Vec<PathBuf> = fs::read_dir(store_root.join("generations"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(
            gens.len(),
            1,
            "Crash #2 must leave exactly 1 renamed generation dir awaiting CURRENT publish"
        );
        let marker_path = gens[0].join(".managed-init-ready");
        assert!(
            marker_path.is_file(),
            "Crash #2 generation dir must contain .managed-init-ready"
        );
        let store_id: String = Connection::open(gens[0].join("senlun.db"))
            .unwrap()
            .query_row(
                "SELECT store_id FROM storage_identity WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();

        let reopened = Administration::open(&db_path, max_bytes).unwrap();
        drop(reopened);
        assert!(store_root.join("CURRENT").exists());
        assert!(!marker_path.exists());
        let (_, ctrl2, met2) = active_paths(&db_path);
        let store_id_after: String = Connection::open(&ctrl2)
            .unwrap()
            .query_row(
                "SELECT store_id FROM storage_identity WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(store_id_after, store_id);
        check_db_integrity(&ctrl2, &met2);
    }

    // --- Crash #3: Real `senlun-service serve` child process `SIGKILL` during active HTTP heartbeats ---
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("senlun.db");
        let addr = free_loopback_addr();
        let base_url = format!("http://{addr}");
        let mut child = Command::new(bin)
            .arg("serve")
            .env("SENLUN_DATABASE_PATH", &db_path)
            .env("SENLUN_LISTEN", &addr)
            .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let client = Client::builder().no_proxy().build().unwrap();
        wait_for_health(&client, &base_url).await;

        let adm = Administration::open(&db_path, max_bytes).unwrap();
        let mut tokens = Vec::new();
        for i in 0..8 {
            let secret = adm.create_enrollment(600).unwrap();
            let resp = client
                .post(format!("{base_url}/api/v1/agents/enroll"))
                .bearer_auth(&secret.token)
                .json(&json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "node_name": format!("crash3-{i}"),
                    "agent_version": "1.0.0",
                    "region": "SG",
                    "group": ""
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200);
            let enr: EnrollmentResponse = resp.json().await.unwrap();
            tokens.push(enr);
        }
        drop(adm);

        let acked_ids = Arc::new(tokio::sync::Mutex::new(HashSet::<String>::new()));
        let inflight = Arc::new(AtomicUsize::new(0));
        let mut senders = tokio::task::JoinSet::new();
        for enr in &tokens {
            let c = client.clone();
            let url = base_url.clone();
            let tok = enr.agent_token.clone();
            let acked = Arc::clone(&acked_ids);
            let inf = Arc::clone(&inflight);
            senders.spawn(async move {
                for r in 0..3_u64 {
                    if r > 0 {
                        tokio::time::sleep(Duration::from_millis(1_050)).await;
                    }
                    let snap = make_snapshot(now_ms(), 1000 + r * 100, 2000 + r * 200, Some("c3"));
                    let sid = snap.sample_id.clone();
                    inf.fetch_add(1, Ordering::AcqRel);
                    let res = c
                        .post(format!("{url}/api/v1/agents/snapshots"))
                        .bearer_auth(&tok)
                        .json(&snap)
                        .send()
                        .await;
                    inf.fetch_sub(1, Ordering::AcqRel);
                    if let Ok(resp) = res
                        && resp.status() == 200
                    {
                        acked.lock().await.insert(sid);
                    }
                }
            });
        }
        // Wait until >= 8 snapshots are durably ACKed AND round-2 heartbeats are actively in-flight,
        // then send hard `SIGKILL` and explicitly assert both sync hit AND signal 9!
        let kill_deadline = Instant::now() + Duration::from_secs(5);
        let mut hit_sync = false;
        while Instant::now() < kill_deadline {
            if acked_ids.lock().await.len() >= 8 && inflight.load(Ordering::Acquire) > 0 {
                hit_sync = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        child.kill().unwrap();
        let c3_status = child.wait().unwrap();
        while senders.join_next().await.is_some() {}
        assert!(
            hit_sync,
            "Crash #3 must hit deterministic sync point (acked >= 8 && inflight > 0) before SIGKILL"
        );
        assert_eq!(
            c3_status.signal(),
            Some(9),
            "Crash #3 serve child must exit via SIGKILL (signal 9)"
        );

        let acked = acked_ids.lock().await.clone();
        assert!(
            acked.len() >= 8,
            "expected at least 8 ACKed snapshots before SIGKILL, got {}",
            acked.len()
        );

        // Reopen with production `AppState::open` and verify 100% of ACKed snapshots survived!
        let mut cfg = ServiceConfig::with_database(db_path.clone());
        cfg.max_database_bytes = max_bytes;
        let recovered = AppState::open(&cfg).unwrap();
        drop(recovered);
        let (_, ctrl, met) = active_paths(&db_path);
        check_db_integrity(&ctrl, &met);
        let mconn = Connection::open(&met).unwrap();
        let stored_ids: HashSet<String> = mconn
            .prepare("SELECT sample_id FROM hot_snapshots")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for sid in &acked {
            assert!(
                stored_ids.contains(sid),
                "ACKed snapshot {sid} lost after SIGKILL!"
            );
        }

        // Crash #3b: deterministic real-production `ingest_batch_with_spacing` mid-tx `SIGKILL`
        // AFTER SQLite INSERT into `hot_snapshots`/`node_live_state`/`traffic_periods`, BEFORE `tx.commit()`!
        let dir3b = tempfile::tempdir().unwrap();
        let db3b = dir3b.path().join("senlun.db");
        let addr3b = free_loopback_addr();
        let url3b = format!("http://{addr3b}");
        let mut cfg3b = ServiceConfig::with_database(db3b.clone());
        cfg3b.max_database_bytes = max_bytes;
        let state3b = AppState::open(&cfg3b).unwrap();
        let l3b = TcpListener::bind(&addr3b).await.unwrap();
        let s3b = tokio::spawn(async move {
            axum::serve(
                l3b,
                router(state3b).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let adm3b = Administration::open(&db3b, max_bytes).unwrap();
        let sec3b = adm3b.create_enrollment(600).unwrap();
        let enr3b: EnrollmentResponse = client
            .post(format!("{url3b}/api/v1/agents/enroll"))
            .bearer_auth(&sec3b.token)
            .json(&json!({
                "protocol_version": PROTOCOL_VERSION,
                "node_name": "crash3b-node",
                "agent_version": "1.0.0",
                "region": "SG",
                "group": ""
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let base_snap = make_snapshot(now_ms() - 5_000, 1000, 2000, Some("c3b"));
        let base_sid = base_snap.sample_id.clone();
        assert_eq!(
            client
                .post(format!("{url3b}/api/v1/agents/snapshots"))
                .bearer_auth(&enr3b.agent_token)
                .json(&base_snap)
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        s3b.abort();
        let _ = s3b.await;
        drop(adm3b);

        // Respect the 950ms per-node snapshot spacing window before submitting the mid-tx snapshot!
        tokio::time::sleep(Duration::from_millis(1_050)).await;
        spawn_and_sigkill_child("crash3b_ingest_mid_tx", &db3b, &enr3b.agent_token);
        let rec3b = AppState::open(&cfg3b).unwrap();
        drop(rec3b);
        let (_, ctrl3b, met3b) = active_paths(&db3b);
        check_db_integrity(&ctrl3b, &met3b);
        let m3b = Connection::open(&met3b).unwrap();
        let snap_cnt: i64 = m3b
            .query_row(
                "SELECT COUNT(*) FROM hot_snapshots WHERE node_id = ?1",
                [&enr3b.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let only_sid: String = m3b
            .query_row(
                "SELECT sample_id FROM hot_snapshots WHERE node_id = ?1",
                [&enr3b.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let (last_up, last_down): (i64, i64) = m3b
            .query_row(
                "SELECT last_raw_up, last_raw_down FROM traffic_periods WHERE node_id = ?1",
                [&enr3b.node_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            snap_cnt, 1,
            "uncommitted mid-group-commit batch must roll back cleanly"
        );
        assert_eq!(only_sid, base_sid);
        assert_eq!(
            (last_up, last_down),
            (1000, 2000),
            "uncommitted traffic ledger increment must roll back cleanly"
        );
    }

    // --- Crash #4 (real production `delete_node` + `SIGKILL` at `delete_after_stage1`) ---
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("senlun.db");
        let addr = free_loopback_addr();
        let base_url = format!("http://{addr}");
        let mut cfg = ServiceConfig::with_database(db_path.clone());
        cfg.max_database_bytes = max_bytes;
        cfg.auth.public_url.clone_from(&base_url);
        let state = AppState::open(&cfg).unwrap();
        let listener = TcpListener::bind(&addr).await.unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let (cookie4, csrf4) = setup_admin_http(&client, &base_url).await;
        let adm = Administration::open(&db_path, max_bytes).unwrap();
        let sec = adm.create_enrollment(600).unwrap();
        let enr: EnrollmentResponse = client
            .post(format!("{base_url}/api/v1/agents/enroll"))
            .bearer_auth(&sec.token)
            .json(&json!({
                "protocol_version": PROTOCOL_VERSION,
                "node_name": "orphan-victim",
                "agent_version": "1.0.0",
                "region": "SG",
                "group": ""
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            client
                .post(format!("{base_url}/api/v1/agents/snapshots"))
                .bearer_auth(&enr.agent_token)
                .json(&make_snapshot(now_ms(), 100, 200, Some("orphan")))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        // Attach a scoped probe AND scoped alert rule targeting ONLY this node so we verify
        // real production Stage-1 disables empty selected scopes & writes `node.delete` audit!
        let probe4_id = Uuid::new_v4().to_string();
        assert_eq!(
            client
                .post(format!("{base_url}/api/admin/probes"))
                .header("cookie", &cookie4)
                .header("origin", &base_url)
                .header("x-csrf-token", &csrf4)
                .json(&json!({
                    "id": probe4_id,
                    "name": "c4-scoped-probe",
                    "weight": 0,
                    "kind": "tcp",
                    "target": "192.0.2.40:443",
                    "interval_seconds": 60,
                    "timeout_seconds": 5,
                    "enabled": true,
                    "scope_mode": "selected",
                    "node_ids": [&enr.node_id]
                }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let rule4_id = Uuid::new_v4().to_string();
        assert_eq!(
            client
                .post(format!("{base_url}/api/admin/alert-rules"))
                .header("cookie", &cookie4)
                .header("origin", &base_url)
                .header("x-csrf-token", &csrf4)
                .json(&json!({
                    "id": rule4_id,
                    "name": "c4-scoped-rule",
                    "scope_mode": "selected",
                    "node_ids": [&enr.node_id],
                    "metric": "cpu",
                    "threshold": 90.0,
                    "duration_seconds": 0,
                    "cooldown_seconds": 60,
                    "channel_ids": [],
                    "enabled": true
                }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        server.abort();
        let _ = server.await;
        drop(adm);

        // Real production `Administration::delete_node` killed by OS `SIGKILL` right after Stage-1 commit!
        spawn_and_sigkill_child("crash4_delete_stage1", &db_path, &enr.node_id);
        let (_, ctrl4, met) = active_paths(&db_path);
        {
            let c4 = Connection::open(&ctrl4).unwrap();
            let (pmode, penabled): (String, i64) = c4
                .query_row(
                    "SELECT scope_mode, enabled FROM probe_tasks WHERE id = ?1",
                    [&probe4_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let (rmode, renabled): (String, i64) = c4
                .query_row(
                    "SELECT scope_mode, enabled FROM alert_rules WHERE id = ?1",
                    [&rule4_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let del_audits: i64 = c4
                .query_row(
                    "SELECT COUNT(*) FROM audit_events WHERE action = 'node.delete' AND subject_id = ?1",
                    [&enr.node_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!((pmode.as_str(), penabled), ("selected", 0));
            assert_eq!((rmode.as_str(), renabled), ("selected", 0));
            assert_eq!(
                del_audits, 1,
                "Stage-1 commit must record node.delete audit"
            );
        }
        let before: i64 = Connection::open(&met)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM node_live_state WHERE node_id = ?1",
                [&enr.node_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            before, 1,
            "Crash #4 must be killed before Stage-2 metrics cleanup runs"
        );

        // Startup `AppState::open` runs `reconcile_orphans` under LOCK_EX!
        let restarted = AppState::open(&cfg).unwrap();
        drop(restarted);
        let mconn = Connection::open(&met).unwrap();
        for table in [
            "node_live_state",
            "traffic_periods",
            "probe_last_received",
            "recent_sample_ids",
            "hot_snapshots",
            "hot_probe_results",
            "snapshot_minutes",
            "probe_minutes",
            "snapshot_rollups",
            "probe_rollups",
        ] {
            let after: i64 = mconn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE node_id = ?1"),
                    [&enr.node_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(after, 0, "Crash #4 orphan not reconciled in {table}");
        }
    }

    // --- Crash #5: Traffic correction failure (audit abort & SQLITE_FULL) -> 0 split-brain ---
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("senlun.db");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let mut cfg = ServiceConfig::with_database(db_path.clone());
        cfg.max_database_bytes = max_bytes;
        cfg.auth.public_url.clone_from(&base_url);
        let state = AppState::open(&cfg).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let (cookie, csrf) = setup_admin_http(&client, &base_url).await;
        let adm = Administration::open(&db_path, max_bytes).unwrap();
        let sec = adm.create_enrollment(600).unwrap();
        let enr: EnrollmentResponse = client
            .post(format!("{base_url}/api/v1/agents/enroll"))
            .bearer_auth(&sec.token)
            .json(&json!({
                "protocol_version": PROTOCOL_VERSION,
                "node_name": "corr-node",
                "agent_version": "1.0.0",
                "region": "SG",
                "group": ""
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            client
                .post(format!("{base_url}/api/v1/agents/snapshots"))
                .bearer_auth(&enr.agent_token)
                .json(&make_snapshot(now_ms(), 1000, 2000, Some("corr")))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let ctx: Value = client
            .get(format!(
                "{base_url}/api/admin/nodes/{}/traffic-correction",
                enr.node_id
            ))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // Inject persistent DB trigger that aborts `node.traffic.correct` audit insert!
        let (_, ctrl, _) = active_paths(&db_path);
        Connection::open(&ctrl)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_corr_audit BEFORE INSERT ON audit_events
                 WHEN NEW.action = 'node.traffic.correct'
                 BEGIN SELECT RAISE(ABORT, 'injected SQLITE_FULL/audit failure'); END;",
            )
            .unwrap();
        let resp = client
            .post(format!(
                "{base_url}/api/admin/nodes/{}/traffic-correction",
                enr.node_id
            ))
            .header("cookie", &cookie)
            .header("origin", &base_url)
            .header("x-csrf-token", &csrf)
            .json(&json!({
                "baseline": ctx["baseline"],
                "used_up_bytes": "555",
                "used_down_bytes": "777",
                "reason": "crash5 test"
            }))
            .send()
            .await
            .unwrap();
        assert!(!resp.status().is_success());
        // Verify ZERO row in `node_traffic_adjustments` and ZERO `node.traffic.correct` audit!
        let c = Connection::open(&ctrl).unwrap();
        let adj_cnt: i64 = c
            .query_row("SELECT COUNT(*) FROM node_traffic_adjustments", [], |r| {
                r.get(0)
            })
            .unwrap();
        let aud_cnt: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE action = 'node.traffic.correct'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            (adj_cnt, aud_cnt),
            (0, 0),
            "Crash #5a split-brain detected!"
        );
        server.abort();

        // Crash #5b: genuine SQLite `SQLITE_FULL` (page-cap exhaustion) during traffic correction!
        let full_dir = tempfile::tempdir().unwrap();
        let full_db = full_dir.path().join("full.db");
        let tight_cap = 64 * 1024 * 1024_u64; // 16,384 x 4KiB pages (valid minimum SENLUN_MAX_DATABASE_BYTES)
        let full_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let full_url = format!("http://{}", full_listener.local_addr().unwrap());
        let mut full_cfg = ServiceConfig::with_database(full_db.clone());
        full_cfg.max_database_bytes = tight_cap;
        full_cfg.auth.public_url.clone_from(&full_url);
        let full_state = AppState::open(&full_cfg).unwrap();
        let full_server = tokio::spawn(async move {
            axum::serve(
                full_listener,
                router(full_state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let (fcookie, fcsrf) = setup_admin_http(&client, &full_url).await;
        let fadm = Administration::open(&full_db, tight_cap).unwrap();
        let fsec = fadm.create_enrollment(600).unwrap();
        let fenr: EnrollmentResponse = client
            .post(format!("{full_url}/api/v1/agents/enroll"))
            .bearer_auth(&fsec.token)
            .json(&json!({
                "protocol_version": PROTOCOL_VERSION,
                "node_name": "full-node",
                "agent_version": "1.0.0",
                "region": "SG",
                "group": ""
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            client
                .post(format!("{full_url}/api/v1/agents/snapshots"))
                .bearer_auth(&fenr.agent_token)
                .json(&make_snapshot(now_ms(), 1000, 2000, Some("full")))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let fctx: Value = client
            .get(format!(
                "{full_url}/api/admin/nodes/{}/traffic-correction",
                fenr.node_id
            ))
            .header("cookie", &fcookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // Fill `audit_events` itself right up to `max_page_count` (16,384 pages) so the next
        // `audit_events` INSERT inside `correct_browser_traffic` hits genuine `SQLITE_FULL` and
        // rolls back the `node_traffic_adjustments` INSERT in the same transaction!
        let (_, fctrl, _) = active_paths(&full_db);
        {
            let mut fc = Connection::open(&fctrl).unwrap();
            fc.execute_batch("PRAGMA synchronous=OFF; PRAGMA max_page_count = 16384;")
                .unwrap();
            let big_detail = format!(r#"{{"pad":"{}"}}"#, "f".repeat(3800));
            let mut next_ts = 1_760_000_000_000_i64;
            'fill: for _ in 0..40 {
                let tx = fc
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .unwrap();
                let mut hit_full = false;
                {
                    let mut stmt = tx
                        .prepare(
                            "INSERT INTO audit_events(happened_at_ms, action, actor, subject_type, subject_id, detail_json)
                             VALUES(?1, 'cap.fill', 'admin', 'node', '', ?2)",
                        )
                        .unwrap();
                    for _ in 0..500 {
                        next_ts += 1;
                        if stmt.execute(params![next_ts, big_detail]).is_err() {
                            hit_full = true;
                            break;
                        }
                    }
                }
                if hit_full {
                    let _ = tx.rollback();
                    break 'fill;
                }
                if tx.commit().is_err() {
                    break 'fill;
                }
            }
            // Fill any remaining pages and partial leaf page of `audit_events` until a tiny row hits `SQLITE_FULL`.
            for sz in [3800usize, 1000, 200, 50, 1] {
                let pad = format!(r#"{{"p":"{}"}}"#, "g".repeat(sz));
                while fc
                    .execute(
                        "INSERT INTO audit_events(happened_at_ms, action, actor, subject_type, subject_id, detail_json)
                         VALUES(1760000999999, 'cap.fill', 'admin', 'node', '', ?1)",
                        [&pad],
                    )
                    .is_ok()
                {}
            }
            let err = fc
                .execute(
                    "INSERT INTO audit_events(happened_at_ms, action, actor, subject_type, subject_id, detail_json)
                     VALUES(1760000999999, 'cap.fill', 'admin', 'node', '', '{\"p\":\"tiny\"}')",
                    [],
                )
                .unwrap_err();
            assert!(
                err.to_string().to_ascii_lowercase().contains("full"),
                "expected genuine SQLITE_FULL on audit_events, got: {err}"
            );
        }
        let f_rev_before: i64 = Connection::open(&fctrl)
            .unwrap()
            .query_row(
                "SELECT config_revision FROM nodes WHERE id = ?1",
                [&fenr.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let fresp = client
            .post(format!(
                "{full_url}/api/admin/nodes/{}/traffic-correction",
                fenr.node_id
            ))
            .header("cookie", &fcookie)
            .header("origin", &full_url)
            .header("x-csrf-token", &fcsrf)
            .json(&json!({
                "baseline": fctx["baseline"],
                "used_up_bytes": "555",
                "used_down_bytes": "777",
                "reason": "x".repeat(400)
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            fresp.status(),
            503,
            "traffic correction must return HTTP 503 on underlying SQLITE_FULL"
        );
        // Also verify production CLI `correct_traffic` returns a genuine SQLite `full` error!
        let corr_payload: senlun_service::TrafficCorrection = serde_json::from_value(json!({
            "cycle_start_ms": fctx["baseline"]["cycle_start_ms"],
            "sampled_at_ms": fctx["sampled_at_ms"],
            "raw_up": 1000,
            "raw_down": 2000,
            "used_up": 555,
            "used_down": 777
        }))
        .unwrap();
        let cli_full_err = fadm
            .correct_traffic(&fenr.node_id, &corr_payload)
            .unwrap_err();
        assert!(
            cli_full_err
                .to_string()
                .to_ascii_lowercase()
                .contains("full"),
            "production correct_traffic must surface genuine SQLITE_FULL error, got: {cli_full_err}"
        );
        let fc = Connection::open(&fctrl).unwrap();
        let f_rev_after: i64 = fc
            .query_row(
                "SELECT config_revision FROM nodes WHERE id = ?1",
                [&fenr.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let f_adj: i64 = fc
            .query_row("SELECT COUNT(*) FROM node_traffic_adjustments", [], |r| {
                r.get(0)
            })
            .unwrap();
        let f_aud: i64 = fc
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE action = 'node.traffic.correct'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(f_rev_after, f_rev_before);
        assert_eq!(
            (f_adj, f_aud),
            (0, 0),
            "Crash #5b genuine SQLITE_FULL split-brain detected!"
        );
        full_server.abort();

        // Crash #5c (real production `Administration::correct_traffic` + `SIGKILL` at `correct_traffic_before_commit`):
        // Remove the #5a abort trigger first so the real production transaction executes adjustment insert,
        // `config_revision` bump, and `node.traffic.correct` audit insert, then pauses right BEFORE `tx.commit()`!
        Connection::open(&ctrl)
            .unwrap()
            .execute_batch("DROP TRIGGER fail_corr_audit;")
            .unwrap();
        let c5c_rev_before: i64 = Connection::open(&ctrl)
            .unwrap()
            .query_row(
                "SELECT config_revision FROM nodes WHERE id = ?1",
                [&enr.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let c5c_extra = serde_json::to_string(&json!({
            "node_id": enr.node_id,
            "correction": {
                "cycle_start_ms": ctx["baseline"]["cycle_start_ms"],
                "sampled_at_ms": ctx["sampled_at_ms"],
                "raw_up": 1000,
                "raw_down": 2000,
                "used_up": 555,
                "used_down": 777
            }
        }))
        .unwrap();
        spawn_and_sigkill_child("crash5c_tx_uncommitted", &db_path, &c5c_extra);
        let c5c = Connection::open(&ctrl).unwrap();
        let c5c_rev_after: i64 = c5c
            .query_row(
                "SELECT config_revision FROM nodes WHERE id = ?1",
                [&enr.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let c5c_adj: i64 = c5c
            .query_row("SELECT COUNT(*) FROM node_traffic_adjustments", [], |r| {
                r.get(0)
            })
            .unwrap();
        let c5c_aud: i64 = c5c
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE action = 'node.traffic.correct'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(c5c_rev_after, c5c_rev_before);
        assert_eq!(
            (c5c_adj, c5c_aud),
            (0, 0),
            "Crash #5c real correct_traffic mid-tx SIGKILL must roll back cleanly via WAL recovery"
        );
        let (_, ctrl5c, met5c) = active_paths(&db_path);
        check_db_integrity(&ctrl5c, &met5c);
    }

    // --- Crash #6 (real child-process `SIGKILL`): kill `senlun-service backup` mid-partial copy ---
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("senlun.db");
        let bkp_cap = 256 * 1024 * 1024_u64;
        let adm = Administration::open(&db_path, bkp_cap).unwrap();
        drop(adm);
        // Seed ~90 MiB of audit rows so `backup` takes >100ms, giving a clean window to SIGKILL mid-partial!
        let (_, ctrl_p, met_p) = active_paths(&db_path);
        {
            let mut c = Connection::open(&ctrl_p).unwrap();
            c.execute_batch("PRAGMA synchronous=OFF;").unwrap();
            let payload = format!(r#"{{"pad":"{}"}}"#, "b".repeat(3800));
            let tx = c
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            {
                let mut stmt = tx
                    .prepare_cached(
                        "INSERT INTO audit_events(happened_at_ms, action, actor, subject_type, subject_id, detail_json)
                         VALUES(?1, 'bkp.fill', 'admin', 'node', '', ?2)",
                    )
                    .unwrap();
                for i in 0..24_000_i64 {
                    stmt.execute(params![1_760_000_000_000_i64 + i, payload])
                        .unwrap();
                }
            }
            tx.commit().unwrap();
            c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }
        let mut bkp_child = Command::new(bin)
            .arg("backup")
            .env("SENLUN_DATABASE_PATH", &db_path)
            .env("SENLUN_MAX_DATABASE_BYTES", bkp_cap.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut killed_mid_partial = false;
        while Instant::now() < deadline {
            if let Ok(entries) = fs::read_dir(dir.path())
                && entries.flatten().any(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name.starts_with(".senlun.db.backup-") && name.ends_with(".partial")
                })
            {
                bkp_child.kill().unwrap();
                killed_mid_partial = true;
                break;
            }
            if bkp_child.try_wait().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        if !killed_mid_partial {
            let _ = bkp_child.kill();
        }
        let c6_status = bkp_child.wait().unwrap();
        assert!(
            killed_mid_partial,
            "Crash #6 must observe and SIGKILL real backup child while .partial dir exists"
        );
        assert_eq!(
            c6_status.signal(),
            Some(9),
            "Crash #6 backup child must exit via SIGKILL (signal 9)"
        );
        // Subsequent backup succeeds cleanly and live production DB remains 100% intact!
        let ok_backup = Administration::backup_from_path(&db_path, bkp_cap).unwrap();
        assert!(ok_backup.join("manifest.json").is_file());
        check_db_integrity(&ctrl_p, &met_p);
    }

    // --- Crash #7 (real production `Administration::restore` + `SIGKILL` BOTH BEFORE AND AFTER `CURRENT` swap) ---
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("senlun.db");
        let adm = Administration::open(&db_path, max_bytes).unwrap();
        let e1 = adm.create_enrollment(600).unwrap();
        drop(adm);
        let (store_root, ctrl_init, _) = active_paths(&db_path);
        let orig_gen = fs::read_link(store_root.join("CURRENT"))
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let orig_store_id: String = Connection::open(&ctrl_init)
            .unwrap()
            .query_row(
                "SELECT store_id FROM storage_identity WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        // Historical same-`store_id` backup contains ONLY enrollment e1.
        let backup = Administration::backup_from_path(&db_path, max_bytes).unwrap();
        // Post-backup mutation adds enrollment e2.
        let adm2 = Administration::open(&db_path, max_bytes).unwrap();
        let e2 = adm2.create_enrollment(600).unwrap();
        drop(adm2);

        // #7a: Real `Administration::restore` killed strictly BEFORE `CURRENT` symlink switch!
        spawn_and_sigkill_child(
            "crash7a_restore_before_current",
            &db_path,
            backup.to_str().unwrap(),
        );
        let gen_after_7a = fs::read_link(store_root.join("CURRENT"))
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            gen_after_7a, orig_gen,
            "Crash #7a (before CURRENT swap) must keep CURRENT pinned on original generation"
        );
        let check_7a = Administration::open(&db_path, max_bytes).unwrap();
        assert!(check_7a.inspect_enrollment(&e1.id).is_ok());
        assert!(check_7a.inspect_enrollment(&e2.id).is_ok());
        drop(check_7a);
        let (_, ctrl7a, met7a) = active_paths(&db_path);
        check_db_integrity(&ctrl7a, &met7a);

        // #7b: Real `Administration::restore` killed strictly AFTER `CURRENT` symlink switch, BEFORE rollback prune!
        spawn_and_sigkill_child(
            "crash7b_restore_after_current",
            &db_path,
            backup.to_str().unwrap(),
        );
        let gen_after_7b = fs::read_link(store_root.join("CURRENT"))
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_ne!(
            gen_after_7b, orig_gen,
            "Crash #7b (after CURRENT swap) must expose newly switched generation"
        );
        assert!(
            store_root.join("generations").join(&orig_gen).is_dir(),
            "Crash #7b must preserve original rollback generation"
        );
        let check_7b = Administration::open(&db_path, max_bytes).unwrap();
        assert!(
            check_7b.inspect_enrollment(&e1.id).is_ok(),
            "Crash #7b restored generation must contain pre-backup enrollment e1"
        );
        assert!(
            check_7b.inspect_enrollment(&e2.id).is_err(),
            "Crash #7b restored generation must NOT contain post-backup enrollment e2"
        );
        drop(check_7b);
        let (_, ctrl7b, met7b) = active_paths(&db_path);
        check_db_integrity(&ctrl7b, &met7b);
        let ctrl_sid: String = Connection::open(&ctrl7b)
            .unwrap()
            .query_row(
                "SELECT store_id FROM storage_identity WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let met_sid: String = Connection::open(&met7b)
            .unwrap()
            .query_row(
                "SELECT store_id FROM storage_identity WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ctrl_sid, orig_store_id);
        assert_eq!(met_sid, orig_store_id);
    }

    // --- Crash #8 (real child-process `SIGKILL`): kill `serve` strictly mid-chunked-flush over 30,000 closed-minute snapshots ---
    {
        const TOTAL_FLUSH_SAMPLES: i64 = 30_000;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("senlun.db");
        let adm = Administration::open(&db_path, max_bytes).unwrap();
        let sec = adm.create_enrollment(600).unwrap();
        drop(adm);

        // Seed node + 30,000 closed-minute unpersisted hot_snapshots (1,000 past minutes x 30 samples = 30 flush chunks at 1,000/chunk).
        let (_, ctrl_pre, met_pre) = active_paths(&db_path);
        let node_id = Uuid::new_v4().to_string();
        let now = now_ms();
        let base_closed_min = (now / 60_000) * 60_000 - 1_100 * 60_000;
        {
            let c = Connection::open(&ctrl_pre).unwrap();
            c.execute(
                "INSERT INTO nodes(id,token_hash,enrolled_name,enrolled_agent_version,enrolled_region,enrolled_group,created_at_ms,updated_at_ms)
                 VALUES(?1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','flush-kill','1.0.0','SG','',?2,?2)",
                params![node_id, i64::try_from(base_closed_min).unwrap()],
            )
            .unwrap();
            let _ = sec;
        }
        {
            let mut m = Connection::open(&met_pre).unwrap();
            let tx = m
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO hot_snapshots(
                        node_id, sample_id, collected_at_ms, received_at_ms, uptime_seconds,
                        cpu_usage_percent, load_one, load_five, load_fifteen,
                        memory_total_bytes, memory_used_bytes, swap_total_bytes, swap_used_bytes,
                        disk_total_bytes, disk_used_bytes, net_rx_bps, net_tx_bps,
                        net_total_rx_bytes, net_total_tx_bytes, process_count, extensions_json, persisted
                     ) VALUES(
                        ?1, ?2, ?3, ?3, 100, 10.0, 0.2, 0.2, 0.2,
                        1024, 256, 0, 0, 2048, 512, 10, 20, 100, 200, 10, '{}', 0
                     )",
                )
                .unwrap();
            for min_idx in 0..1_000_u64 {
                for s in 0..30_u64 {
                    let ts = i64::try_from(base_closed_min + min_idx * 60_000 + s * 1_500).unwrap();
                    let sid = Uuid::new_v4().to_string();
                    stmt.execute(params![node_id, sid, ts]).unwrap();
                }
            }
            drop(stmt);
            tx.commit().unwrap();
        }

        let addr = free_loopback_addr();
        let base_url = format!("http://{addr}");
        let mut child = Command::new(bin)
            .arg("serve")
            .env("SENLUN_DATABASE_PATH", &db_path)
            .env("SENLUN_LISTEN", &addr)
            .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        wait_for_health(&client, &base_url).await;

        // Poll every 5ms and send hard `SIGKILL` immediately when chunked flush starts (`0 < flushed < 30_000`)!
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut observed_flushed = 0_i64;
        let mut killed_child = false;
        while Instant::now() < deadline {
            if let Ok(mconn) = Connection::open(&met_pre)
                && let Ok(cnt) = mconn.query_row(
                    "SELECT COALESCE(SUM(samples), 0) FROM snapshot_minutes WHERE node_id = ?1",
                    [&node_id],
                    |r| r.get::<_, i64>(0),
                )
                && cnt > 0
            {
                observed_flushed = cnt;
                child.kill().unwrap();
                killed_child = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if !killed_child {
            let _ = child.kill();
        }
        let c8_status = child.wait().unwrap();
        assert!(
            killed_child && observed_flushed > 0 && observed_flushed < TOTAL_FLUSH_SAMPLES,
            "Crash #8 must kill strictly mid-chunked-flush (0 < observed_flushed < {TOTAL_FLUSH_SAMPLES}), observed={observed_flushed}"
        );
        assert_eq!(
            c8_status.signal(),
            Some(9),
            "Crash #8 serve child must exit via SIGKILL (signal 9)"
        );

        let mut cfg = ServiceConfig::with_database(db_path.clone());
        cfg.max_database_bytes = max_bytes;
        let recovered = AppState::open(&cfg).unwrap();
        recovered.flush_monitoring(true).await.unwrap();
        drop(recovered);
        let (_, ctrl, met) = active_paths(&db_path);
        check_db_integrity(&ctrl, &met);
        let mconn = Connection::open(&met).unwrap();
        let sealed_samples: i64 = mconn
            .query_row(
                "SELECT COALESCE(SUM(samples), 0) FROM snapshot_minutes WHERE node_id = ?1",
                [&node_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            sealed_samples, TOTAL_FLUSH_SAMPLES,
            "Crash #8 lost or double-counted samples across SIGKILL during chunked flush!"
        );
    }

    println!(
        "[PILLAR 3 PASS] All 8 crash/recovery scenarios verified on real production code paths with real OS SIGKILL (signal 9) [#1 init_partial, #2 init_ready_before_current, #3a live-serve + #3b ingest_mid_group_commit, #4 delete_after_stage1, #5a/5b/5c audit-abort+genuine-SQLITE_FULL+correct_traffic_before_commit, #6 live-backup-partial, #7a/7b restore before+after CURRENT swap, #8 live-serve mid-chunked-flush 0<flushed<30000] with 0 corruption and 0 lost ACKed writes"
    );
}

// ============================================================================
// PILLAR 4: Online Backup + Stale-WAL Atomic Restore + Tamper/Oversize Rejection
// ============================================================================
#[tokio::test]
async fn pillar4_online_backup_and_atomic_restore() {
    let bin = env!("CARGO_BIN_EXE_senlun-service");
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("senlun.db");
    let max_bytes = 2 * 1024 * 1024 * 1024_u64;
    let addr = free_loopback_addr();
    let base_url = format!("http://{addr}");

    // Pre-initialize store & seed 1,000,000 `audit_events` (~486 MiB) + 200 nodes so online
    // CLI backup runs against a genuine large audit DB under active 200-host concurrent heartbeats!
    {
        let init_adm = Administration::open(&db_path, max_bytes).unwrap();
        drop(init_adm);
        let (_, ctrl_p, _) = active_paths(&db_path);
        let _ = seed_million_audit_rows(&ctrl_p);
    }

    let mut serve = Command::new(bin)
        .arg("serve")
        .env("SENLUN_DATABASE_PATH", &db_path)
        .env("SENLUN_LISTEN", &addr)
        .env("SENLUN_PUBLIC_URL", &base_url)
        .env("SENLUN_MAX_NODES", "250")
        .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut serve_stderr_pipe = serve.stderr.take().unwrap();
    let serve_stderr_reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = serve_stderr_pipe.read_to_string(&mut buf);
        buf
    });

    let client = Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(256)
        .build()
        .unwrap();
    wait_for_health(&client, &base_url).await;

    // Seed primary enrolled node + 199 additional active nodes hammering HTTP heartbeats during backup.
    let adm = Administration::open(&db_path, max_bytes).unwrap();
    let sec = adm.create_enrollment(600).unwrap();
    let enr: EnrollmentResponse = client
        .post(format!("{base_url}/api/v1/agents/enroll"))
        .bearer_auth(&sec.token)
        .json(&json!({
            "protocol_version": PROTOCOL_VERSION,
            "node_name": "backup-node",
            "agent_version": "1.0.0",
            "region": "SG",
            "group": ""
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut live_tokens = vec![enr.agent_token.clone()];
    {
        let (_, ctrl_p, _) = active_paths(&db_path);
        let mut c = Connection::open(&ctrl_p).unwrap();
        let tx = c
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let ts = i64::try_from(now_ms()).unwrap();
        for idx in 1..200 {
            let nid = Uuid::new_v4().to_string();
            let tok = format!("p4-tok-{idx:03}-{}", Uuid::new_v4().simple());
            let mut hash = String::with_capacity(64);
            for b in Sha256::digest(tok.as_bytes()) {
                let _ = write!(hash, "{b:02x}");
            }
            tx.execute(
                "INSERT INTO nodes(id,token_hash,enrolled_name,enrolled_agent_version,enrolled_region,enrolled_group,created_at_ms,updated_at_ms)
                 VALUES(?1,?2,?3,'1.0.0','SG','',?4,?4)",
                params![nid, hash, format!("p4-host-{idx:03}"), ts],
            )
            .unwrap();
            live_tokens.push(tok);
        }
        tx.commit().unwrap();
    }
    assert_eq!(
        client
            .post(format!("{base_url}/api/v1/agents/snapshots"))
            .bearer_auth(&enr.agent_token)
            .json(&make_snapshot(now_ms(), 5000, 9000, Some("bkp")))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Hammer concurrent HTTP heartbeats across ALL 200 live hosts while running online CLI `backup` on the ~486 MiB DB!
    let load_stop = Arc::new(AtomicBool::new(false));
    let load_503 = Arc::new(AtomicUsize::new(0));
    let load_non_200 = Arc::new(AtomicUsize::new(0));
    let load_lats = Arc::new(tokio::sync::Mutex::new(Vec::<f64>::new()));
    let mut load_tasks = tokio::task::JoinSet::new();
    for (idx, tok) in live_tokens.iter().enumerate() {
        let c = client.clone();
        let url = base_url.clone();
        let token = tok.clone();
        let stop = Arc::clone(&load_stop);
        let e503 = Arc::clone(&load_503);
        let enon200 = Arc::clone(&load_non_200);
        let lats = Arc::clone(&load_lats);
        load_tasks.spawn(async move {
            // Stagger all 200 hosts smoothly across the real 3-second production reporting interval
            // (`agent_interval_seconds = 3`), keeping host 0 (`backup-node`) past its 950ms warmup spacing.
            let initial_delay_ms = if idx == 0 {
                1_050
            } else {
                (idx % 30) as u64 * 100
            };
            tokio::time::sleep(Duration::from_millis(initial_delay_ms)).await;
            let mut r = 0_u64;
            while !stop.load(Ordering::Relaxed) {
                let t0 = Instant::now();
                let resp = c
                    .post(format!("{url}/api/v1/agents/snapshots"))
                    .bearer_auth(&token)
                    .json(&make_snapshot(
                        now_ms(),
                        1000 + r * 50 + idx as u64,
                        2000 + r * 50,
                        Some("p4-live"),
                    ))
                    .send()
                    .await;
                let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
                match resp {
                    Ok(resp) if resp.status() == 200 => {
                        lats.lock().await.push(elapsed);
                    }
                    Ok(resp) if resp.status() == 503 => {
                        eprintln!("[PILLAR 4 LIVE HTTP] idx={idx} status=503");
                        e503.fetch_add(1, Ordering::Relaxed);
                        enon200.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(resp) => {
                        eprintln!("[PILLAR 4 LIVE HTTP] idx={idx} status={}", resp.status());
                        enon200.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(err) => {
                        eprintln!("[PILLAR 4 LIVE HTTP] idx={idx} transport err={err}");
                        enon200.fetch_add(1, Ordering::Relaxed);
                    }
                }
                r += 1;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }

    // 1. Online CLI `senlun-service backup` while `serve` is LIVE with 1M audit rows + ALL 200 live hosts!
    // Sample WAL size every 25ms throughout the entire backup to capture true peak WAL.
    tokio::time::sleep(Duration::from_millis(350)).await;
    let (_, active_ctrl, active_met) = active_paths(&db_path);
    let wal_stop = Arc::new(AtomicBool::new(false));
    let wal_stop_bg = Arc::clone(&wal_stop);
    let ctrl_wal_p = PathBuf::from(format!("{}-wal", active_ctrl.display()));
    let met_wal_p = PathBuf::from(format!("{}-wal", active_met.display()));
    let wal_sampler = tokio::spawn(async move {
        let mut peak_bytes = 0_u64;
        let mut samples = 0_usize;
        while !wal_stop_bg.load(Ordering::Relaxed) {
            let cur = [ctrl_wal_p.as_path(), met_wal_p.as_path()]
                .iter()
                .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
                .sum::<u64>();
            peak_bytes = peak_bytes.max(cur);
            samples += 1;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        (peak_bytes / 1024, samples)
    });

    let bkp_db = db_path.clone();
    let t_bkp = Instant::now();
    let bkp_out = tokio::task::spawn_blocking(move || {
        Command::new(bin)
            .arg("backup")
            .env("SENLUN_DATABASE_PATH", &bkp_db)
            .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let bkp_ms = t_bkp.elapsed().as_secs_f64() * 1000.0;
    wal_stop.store(true, Ordering::Relaxed);
    let (peak_wal_kb, wal_samples) = wal_sampler.await.unwrap();
    assert!(
        wal_samples > 0,
        "expected continuous WAL sampling during backup"
    );
    load_stop.store(true, Ordering::Relaxed);
    while load_tasks.join_next().await.is_some() {}
    assert_eq!(
        load_503.load(Ordering::Relaxed),
        0,
        "0 HTTP 503 allowed during online backup of 1M-audit DB"
    );
    assert_eq!(
        load_non_200.load(Ordering::Relaxed),
        0,
        "0 non-200 HTTP responses allowed during online backup of 1M-audit DB"
    );
    let mut bkp_http_lats = load_lats.lock().await.clone();
    assert!(
        bkp_http_lats.len() >= 200,
        "expected >= 200 concurrent 200-OK live HTTP heartbeats across 200 hosts during 1M-audit backup, got {}",
        bkp_http_lats.len()
    );
    let bkp_http_p99 = percentile_ms(&mut bkp_http_lats, 0.99);
    let bkp_http_max = bkp_http_lats.last().copied().unwrap_or(0.0);
    assert!(
        bkp_out.status.success(),
        "online CLI backup failed: {}",
        String::from_utf8_lossy(&bkp_out.stderr)
    );
    let bkp_stderr = String::from_utf8_lossy(&bkp_out.stderr);
    let parse_metric = |haystack: &str, key: &str| -> u64 {
        let prefix = format!("{key}=");
        let idx = haystack
            .find(&prefix)
            .unwrap_or_else(|| panic!("missing `{key}=` telemetry in stderr: {haystack}"));
        let rest = &haystack[idx + prefix.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits
            .parse::<u64>()
            .unwrap_or_else(|e| panic!("invalid `{key}` value `{digits}`: {e}"))
    };
    let lock_wait_ms = parse_metric(&bkp_stderr, "lock_wait_ms");
    let lock_hold_ms = parse_metric(&bkp_stderr, "lock_hold_ms");
    assert!(
        lock_hold_ms as f64 <= bkp_ms + 50.0,
        "lock_hold_ms ({lock_hold_ms}) must not exceed total backup duration ({bkp_ms:.1}ms)"
    );
    let backup_dir = PathBuf::from(String::from_utf8_lossy(&bkp_out.stdout).trim());
    assert!(backup_dir.is_dir());

    // Verify 0700 dir, 0600 files, 0 WAL/SHM sidecars, manifest format version 2.
    assert_eq!(
        fs::metadata(&backup_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for fname in ["senlun.db", "senlun.metrics.db", "manifest.json"] {
        let p = backup_dir.join(fname);
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600,
            "{fname} must be 0600"
        );
    }
    for sidecar in [
        "senlun.db-wal",
        "senlun.db-shm",
        "senlun.metrics.db-wal",
        "senlun.metrics.db-shm",
    ] {
        assert!(!backup_dir.join(sidecar).exists(), "unexpected {sidecar}");
    }
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(backup_dir.join("manifest.json")).unwrap())
            .unwrap();
    let (ctrl_sha, ctrl_len) = file_sha256_and_size(&backup_dir.join("senlun.db"));
    let (met_sha, met_len) = file_sha256_and_size(&backup_dir.join("senlun.metrics.db"));
    assert_eq!(manifest["format_version"], 2);
    assert_eq!(manifest["control"], "senlun.db");
    assert_eq!(manifest["metrics"], "senlun.metrics.db");
    assert_eq!(manifest["control_schema"], 1);
    assert_eq!(manifest["metrics_schema"], 1);
    assert_eq!(manifest["control_sha256"], ctrl_sha);
    assert_eq!(manifest["metrics_sha256"], met_sha);
    assert_eq!(manifest["control_bytes"], ctrl_len);
    assert_eq!(manifest["metrics_bytes"], met_len);
    assert!(Uuid::parse_str(manifest["store_id"].as_str().unwrap()).is_ok());
    assert!(manifest["created_at_unix_ms"].as_u64().unwrap() > 0);

    // 2. Running-serve `restore` MUST fail closed!
    let live_restore = Command::new(bin)
        .args(["restore", backup_dir.to_str().unwrap()])
        .env("SENLUN_DATABASE_PATH", &db_path)
        .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
        .output()
        .unwrap();
    assert!(
        !live_restore.status.success(),
        "restore must be rejected while serve is running!"
    );

    // 3. Mutate state AFTER backup, then stop serve cleanly via SIGTERM and collect real peak_queue_depth.
    adm.delete_node(&enr.node_id).unwrap();
    drop(adm);
    let _ = Command::new("kill")
        .args(["-TERM", &serve.id().to_string()])
        .status()
        .unwrap();
    assert!(serve.wait().unwrap().success());
    let serve_stderr = serve_stderr_reader.join().unwrap();
    let peak_queue_depth = parse_metric(&serve_stderr, "peak_queue_depth");
    assert!(
        peak_queue_depth > 0 && peak_queue_depth <= 512,
        "expected observed 512-slot queue depth in 1..=512 under 200 live hosts, got {peak_queue_depth}"
    );

    // 4. Construct a REAL uncheckpointed SQLite WAL on disk containing committed
    //    `stale-wal-poison-node` (pinned uncheckpointed by a pre-insert read snapshot so SQLite
    //    cannot auto-checkpoint on writer close) and assert `-wal` is non-empty IMMEDIATELY BEFORE
    //    calling offline `restore`!
    let (store_root, _, _) = active_paths(&db_path);
    let old_gen = fs::read_link(store_root.join("CURRENT"))
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    // Resolve the concrete old generation path (NOT through the `CURRENT` symlink, which `restore` switches!).
    let old_ctrl = store_root
        .join("generations")
        .join(&old_gen)
        .join("senlun.db");
    let poison_node_id = "99999999-9999-4999-8999-999999999999";
    let old_ctrl_wal = PathBuf::from(format!("{}-wal", old_ctrl.display()));
    let wal_pin = rusqlite::Connection::open_with_flags(
        &old_ctrl,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    wal_pin
        .execute_batch("BEGIN DEFERRED; SELECT COUNT(*) FROM nodes;")
        .unwrap();
    {
        let c = Connection::open(&old_ctrl).unwrap();
        c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        c.execute(
            "INSERT INTO nodes(id,token_hash,enrolled_name,enrolled_agent_version,enrolled_region,enrolled_group,created_at_ms,updated_at_ms)
             VALUES(?1,'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','stale-wal-poison-node','1.0.0','SG','',?2,?2)",
            params![poison_node_id, i64::try_from(now_ms()).unwrap()],
        )
        .unwrap();
    }
    assert!(
        fs::metadata(&old_ctrl_wal).unwrap().len() > 0,
        "old generation WAL must exist and be non-empty immediately before offline restore"
    );

    // 5. Run offline CLI `restore` -> publishes brand-new generation, preserves old_gen for rollback, 0% valid-WAL contamination!
    let restore_out = Command::new(bin)
        .args(["restore", backup_dir.to_str().unwrap()])
        .env("SENLUN_DATABASE_PATH", &db_path)
        .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
        .output()
        .unwrap();
    assert!(
        restore_out.status.success(),
        "offline restore failed: {}",
        String::from_utf8_lossy(&restore_out.stderr)
    );
    drop(wal_pin);
    let new_gen = fs::read_link(store_root.join("CURRENT"))
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_ne!(new_gen, old_gen);
    assert!(
        store_root.join("generations").join(&old_gen).is_dir(),
        "previous rollback generation must be preserved"
    );
    // Prove the preserved old generation's WAL truly replayed `stale-wal-poison-node` (valid SQLite WAL),
    // while the restored new generation has ZERO contamination!
    let old_poison_replayed: i64 = Connection::open(&old_ctrl)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM nodes WHERE id = ?1",
            [poison_node_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        old_poison_replayed, 1,
        "old generation WAL must genuinely replay stale-wal-poison-node"
    );
    let (_, new_ctrl, new_met) = active_paths(&db_path);
    check_db_integrity(&new_ctrl, &new_met);
    let restored_nodes: i64 = Connection::open(&new_ctrl)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        restored_nodes, 200,
        "restored backup must recover all 200 nodes including deleted backup-node"
    );
    let poison_present: i64 = Connection::open(&new_ctrl)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM nodes WHERE id = ?1",
            [poison_node_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        poison_present, 0,
        "old generation's valid committed WAL transaction must NOT contaminate restored generation!"
    );

    // Cold-start a real `senlun-service serve` child process on the restored store and verify via HTTP!
    {
        let cold_addr = free_loopback_addr();
        let cold_url = format!("http://{cold_addr}");
        let mut cold_serve = Command::new(bin)
            .arg("serve")
            .env("SENLUN_DATABASE_PATH", &db_path)
            .env("SENLUN_LISTEN", &cold_addr)
            .env("SENLUN_PUBLIC_URL", &cold_url)
            .env("SENLUN_MAX_NODES", "250")
            .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_for_health(&client, &cold_url).await;
        let (cold_cookie, _) = setup_admin_http(&client, &cold_url).await;
        // Verify restored primary node accepts a live heartbeat and reports `online = true`!
        assert_eq!(
            client
                .post(format!("{cold_url}/api/v1/agents/snapshots"))
                .bearer_auth(&enr.agent_token)
                .json(&make_snapshot(now_ms(), 5500, 9500, Some("bkp-cold")))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let dash: Value = client
            .post(format!("{cold_url}/api/rpc2"))
            .header("cookie", &cold_cookie)
            .json(
                &json!({"jsonrpc": "2.0", "method": "common:getDashboard", "params": {}, "id": 1}),
            )
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let clients = dash["result"]["clients"].as_object().unwrap();
        assert_eq!(
            clients.len(),
            200,
            "cold-started restored serve must expose all 200 nodes over HTTP"
        );
        assert!(
            !clients.contains_key(poison_node_id),
            "cold-started restored serve must not expose stale-wal-poison-node"
        );
        let statuses = dash["result"]["statuses"].as_object().unwrap();
        let online_count = statuses
            .values()
            .filter(|v| v["online"].as_bool() == Some(true))
            .count();
        assert!(
            online_count >= 1,
            "cold-started restored serve must report live restored nodes as online=true"
        );
        assert_eq!(
            statuses[&enr.node_id]["online"], true,
            "restored backup-node must be online=true on cold-started serve"
        );
        let _ = Command::new("kill")
            .args(["-TERM", &cold_serve.id().to_string()])
            .status()
            .unwrap();
        assert!(cold_serve.wait().unwrap().success());
    }

    // 6. Tampered byte, mismatched store_id, swapped roles, and oversized backup all fail closed!
    let tampered_dir = dir.path().join("tampered-backup");
    fs::create_dir(&tampered_dir).unwrap();
    fs::set_permissions(&tampered_dir, fs::Permissions::from_mode(0o700)).unwrap();
    for f in ["senlun.db", "senlun.metrics.db", "manifest.json"] {
        fs::copy(backup_dir.join(f), tampered_dir.join(f)).unwrap();
        fs::set_permissions(tampered_dir.join(f), fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut bytes = fs::read(tampered_dir.join("senlun.db")).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(tampered_dir.join("senlun.db"), &bytes).unwrap();
    assert!(Administration::restore(&db_path, &tampered_dir, max_bytes).is_err());

    // Mismatched `store_id`: pair control DB from store A with metrics DB from store B (with valid hashes).
    let other_dir = tempfile::tempdir().unwrap();
    let other_db = other_dir.path().join("other.db");
    let other_adm = Administration::open(&other_db, max_bytes).unwrap();
    drop(other_adm);
    let other_backup = Administration::backup_from_path(&other_db, max_bytes).unwrap();
    let mismatch_dir = dir.path().join("mismatch-store-id-backup");
    fs::create_dir(&mismatch_dir).unwrap();
    fs::set_permissions(&mismatch_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::copy(backup_dir.join("senlun.db"), mismatch_dir.join("senlun.db")).unwrap();
    fs::copy(
        other_backup.join("senlun.metrics.db"),
        mismatch_dir.join("senlun.metrics.db"),
    )
    .unwrap();
    fs::set_permissions(
        mismatch_dir.join("senlun.db"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fs::set_permissions(
        mismatch_dir.join("senlun.metrics.db"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let (mc_sha, mc_len) = file_sha256_and_size(&mismatch_dir.join("senlun.db"));
    let (mm_sha, mm_len) = file_sha256_and_size(&mismatch_dir.join("senlun.metrics.db"));
    let mut mm_manifest = manifest.clone();
    mm_manifest["control_sha256"] = json!(mc_sha);
    mm_manifest["control_bytes"] = json!(mc_len);
    mm_manifest["metrics_sha256"] = json!(mm_sha);
    mm_manifest["metrics_bytes"] = json!(mm_len);
    fs::write(
        mismatch_dir.join("manifest.json"),
        serde_json::to_string_pretty(&mm_manifest).unwrap(),
    )
    .unwrap();
    fs::set_permissions(
        mismatch_dir.join("manifest.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(
        Administration::restore(&db_path, &mismatch_dir, max_bytes).is_err(),
        "mismatched store_id pair must fail closed even with valid SHA-256 hashes"
    );

    // Oversized backup (limit smaller than actual backup bytes) must fail closed.
    assert!(Administration::restore(&db_path, &backup_dir, 4096).is_err());

    // CURRENT remained unchanged on new_gen!
    let current_after = fs::read_link(store_root.join("CURRENT"))
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(current_after, new_gen);

    // 7. Disaster recovery when active generation's `senlun.db` is missing/corrupt + unmanaged dir preservation!
    let manual_backup = store_root.join("generations").join("manual-backup");
    fs::create_dir(&manual_backup).unwrap();
    fs::write(manual_backup.join("keep.txt"), b"do-not-delete").unwrap();
    fs::remove_file(&new_ctrl).unwrap();
    let dr_gen = Administration::restore(&db_path, &backup_dir, max_bytes).unwrap();
    assert_ne!(dr_gen, new_gen);
    assert!(
        manual_backup.join("keep.txt").is_file(),
        "unmanaged directory in generations/ must survive restore"
    );
    let (_, dr_ctrl, dr_met) = active_paths(&db_path);
    check_db_integrity(&dr_ctrl, &dr_met);

    let total_mib = (ctrl_len + met_len) as f64 / (1024.0 * 1024.0);
    let mib_per_sec = total_mib / (bkp_ms / 1000.0).max(0.001);
    println!(
        "[PILLAR 4 PASS] 1M-audit ({total_mib:.1} MiB) online CLI backup under ALL 200 live hosts: total={bkp_ms:.1}ms ({mib_per_sec:.1} MiB/s) lock_wait={lock_wait_ms}ms lock_hold={lock_hold_ms}ms | queue_peak={peak_queue_depth}/512 | peak_wal={peak_wal_kb}KiB ({wal_samples} samples@25ms) | live_http_200={} non_200=0 503=0 P99={bkp_http_p99:.1}ms max={bkp_http_max:.1}ms | 0700/0600/no-WAL/format_version=2 SHA-256 verified | real uncheckpointed stale-WAL 0% contamination + cold-start serve verified | corrupt-active DR + unmanaged dir preserved | tamper/mismatch/oversize fail-closed",
        bkp_http_lats.len()
    );
}

// ============================================================================
// PILLAR 5: Full Installation Lifecycle & Real `SIGTERM` Checkpoint
// ============================================================================
#[tokio::test]
async fn pillar5_full_installation_lifecycle() {
    let bin = env!("CARGO_BIN_EXE_senlun-service");
    let max_bytes = 64 * 1024 * 1024_u64;

    // 1. Unmanaged `.db` file at SENLUN_DATABASE_PATH fails closed & remains untouched.
    {
        let dir = tempfile::tempdir().unwrap();
        let unmanaged = dir.path().join("unmanaged.db");
        fs::write(&unmanaged, b"unmanaged-external-bytes").unwrap();
        assert!(Administration::open(&unmanaged, max_bytes).is_err());
        assert_eq!(fs::read(&unmanaged).unwrap(), b"unmanaged-external-bytes");
    }

    // 2. Loose permissions (0755 store dir or 0644 file) fail closed.
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("perm.db");
        let adm = Administration::open(&db_path, max_bytes).unwrap();
        drop(adm);
        let (store_root, ctrl, _) = active_paths(&db_path);
        fs::set_permissions(&ctrl, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Administration::open(&db_path, max_bytes).is_err());
        fs::set_permissions(&ctrl, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&store_root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Administration::open(&db_path, max_bytes).is_err());
    }

    // 3. Same-directory `a` vs `a.db` namespace isolation (`a.store/` vs `a.db.store/`).
    {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let a_db = dir.path().join("a.db");
        let adm_a = Administration::open(&a, max_bytes).unwrap();
        let adm_adb = Administration::open(&a_db, max_bytes).unwrap();
        let _ = adm_a.create_enrollment(600).unwrap();
        let _ = adm_adb.create_enrollment(600).unwrap();
        let (root_a, ctrl_a, _) = active_paths(&a);
        let (root_adb, ctrl_adb, _) = active_paths(&a_db);
        assert_ne!(root_a, root_adb);
        let id_a: String = Connection::open(&ctrl_a)
            .unwrap()
            .query_row(
                "SELECT store_id FROM storage_identity WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let id_adb: String = Connection::open(&ctrl_adb)
            .unwrap()
            .query_row(
                "SELECT store_id FROM storage_identity WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(id_a, id_adb);
    }

    // 4. Full live server lifecycle: concurrent single-use enroll, 6-trigger `scope_mode`,
    //    delete_node cleanup without widening, post-TTL inspect & retire, real SIGTERM checkpoint,
    //    and restart onto preserved `.store/`!
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("senlun.db");
    let addr = free_loopback_addr();
    let base_url = format!("http://{addr}");
    let mut serve = Command::new(bin)
        .arg("serve")
        .env("SENLUN_DATABASE_PATH", &db_path)
        .env("SENLUN_LISTEN", &addr)
        .env("SENLUN_PUBLIC_URL", &base_url)
        .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let client = Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(256)
        .build()
        .unwrap();
    wait_for_health(&client, &base_url).await;
    let (cookie, csrf) = setup_admin_http(&client, &base_url).await;

    // Concurrent single-use enrollment race (10 racers -> exactly 1 succeeds, 9 fail).
    let adm = Administration::open(&db_path, max_bytes).unwrap();
    let secret = adm.create_enrollment(600).unwrap();
    let mut race = tokio::task::JoinSet::new();
    for i in 0..10 {
        let c = client.clone();
        let url = base_url.clone();
        let tok = secret.token.clone();
        race.spawn(async move {
            let resp = c
                .post(format!("{url}/api/v1/agents/enroll"))
                .bearer_auth(&tok)
                .json(&json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "node_name": format!("racer-{i}"),
                    "agent_version": "1.0.0",
                    "region": "SG",
                    "group": ""
                }))
                .send()
                .await
                .unwrap();
            let status = resp.status().as_u16();
            let body = if status == 200 {
                Some(resp.json::<EnrollmentResponse>().await.unwrap())
            } else {
                None
            };
            (status, body)
        });
    }
    let mut winners = Vec::new();
    let mut rejected_401 = 0usize;
    while let Some(res) = race.join_next().await {
        let (status, body) = res.unwrap();
        if status == 200 {
            winners.push(body.unwrap());
        } else {
            assert_eq!(
                status, 401,
                "single-use enrollment loser must return 401 Unauthorized, got {status}"
            );
            rejected_401 += 1;
        }
    }
    assert_eq!(
        winners.len(),
        1,
        "single-use token must have exactly 1 winner"
    );
    assert_eq!(rejected_401, 9);
    let enrolled = winners.remove(0);

    // Send a snapshot and create a scoped probe + alert rule targeting this node.
    assert_eq!(
        client
            .post(format!("{base_url}/api/v1/agents/snapshots"))
            .bearer_auth(&enrolled.agent_token)
            .json(&make_snapshot(now_ms(), 1000, 2000, Some("life")))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let probe_id = Uuid::new_v4().to_string();
    assert_eq!(
        client
            .post(format!("{base_url}/api/admin/probes"))
            .header("cookie", &cookie)
            .header("origin", &base_url)
            .header("x-csrf-token", &csrf)
            .json(&json!({
                "id": probe_id,
                "name": "scoped-life-probe",
                "weight": 0,
                "kind": "tcp",
                "target": "192.0.2.10:443",
                "interval_seconds": 60,
                "timeout_seconds": 5,
                "enabled": true,
                "scope_mode": "selected",
                "node_ids": [&enrolled.node_id]
            }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let global_probe_id = Uuid::new_v4().to_string();
    assert_eq!(
        client
            .post(format!("{base_url}/api/admin/probes"))
            .header("cookie", &cookie)
            .header("origin", &base_url)
            .header("x-csrf-token", &csrf)
            .json(&json!({
                "id": global_probe_id,
                "name": "global-life-probe",
                "weight": 1,
                "kind": "tcp",
                "target": "192.0.2.11:443",
                "interval_seconds": 60,
                "timeout_seconds": 5,
                "enabled": true,
                "scope_mode": "all",
                "node_ids": []
            }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let scoped_rule_id = Uuid::new_v4().to_string();
    assert_eq!(
        client
            .post(format!("{base_url}/api/admin/alert-rules"))
            .header("cookie", &cookie)
            .header("origin", &base_url)
            .header("x-csrf-token", &csrf)
            .json(&json!({
                "id": scoped_rule_id,
                "name": "scoped-life-rule",
                "scope_mode": "selected",
                "node_ids": [&enrolled.node_id],
                "metric": "cpu",
                "threshold": 90.0,
                "duration_seconds": 0,
                "cooldown_seconds": 60,
                "channel_ids": [],
                "enabled": true
            }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let global_rule_id = Uuid::new_v4().to_string();
    assert_eq!(
        client
            .post(format!("{base_url}/api/admin/alert-rules"))
            .header("cookie", &cookie)
            .header("origin", &base_url)
            .header("x-csrf-token", &csrf)
            .json(&json!({
                "id": global_rule_id,
                "name": "global-life-rule",
                "scope_mode": "all",
                "node_ids": [],
                "metric": "cpu",
                "threshold": 90.0,
                "duration_seconds": 0,
                "cooldown_seconds": 60,
                "channel_ids": [],
                "enabled": true
            }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Verify runtime schema inventory: 33 tables (22 control + 11 metrics), 39 explicit indexes
    // (20 control + 19 metrics), and 6 triggers!
    let (_, ctrl_path, met_path) = active_paths(&db_path);
    {
        let c = Connection::open(&ctrl_path).unwrap();
        let m = Connection::open(&met_path).unwrap();
        let ctrl_tables: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let met_tables: i64 = m
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ctrl_indexes: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND sql IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let met_indexes: i64 = m
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND sql IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ctrl_triggers: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ctrl_tables, 22, "expected 22 control tables");
        assert_eq!(met_tables, 11, "expected 11 metrics tables");
        assert_eq!(ctrl_indexes, 20, "expected 20 control explicit indexes");
        assert_eq!(met_indexes, 19, "expected 19 metrics explicit indexes");
        assert_eq!(ctrl_triggers, 6, "expected 6 control scope_mode triggers");
    }

    // Deterministic 9th session eviction: setup created session #1; 8 more logins create sessions #2..#9,
    // deterministically evicting session #1 while retaining exactly 8 active sessions!
    let mut session_cookies = vec![cookie.clone()];
    for _ in 0..8 {
        let (code, next_cookie, _) = login_admin_http(&client, &base_url).await;
        assert_eq!(code, 200);
        session_cookies.push(next_cookie);
    }
    let active_sessions: i64 = Connection::open(&ctrl_path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM auth_sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(active_sessions, 8, "auth_sessions must be capped at 8");
    let oldest_me: Value = client
        .get(format!("{base_url}/api/me"))
        .header("cookie", &session_cookies[0])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        oldest_me["logged_in"], false,
        "1st oldest session must be deterministically evicted by 9th login"
    );
    let newest_me: Value = client
        .get(format!("{base_url}/api/me"))
        .header("cookie", session_cookies.last().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(newest_me["logged_in"], true);

    // Verify ALL 6 `scope_mode` DB triggers!
    {
        let c = Connection::open(&ctrl_path).unwrap();
        c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        // Trigger 1: probe_tasks UPDATE selected -> all while probe_task_nodes exist
        assert!(
            c.execute(
                "UPDATE probe_tasks SET scope_mode = 'all' WHERE id = ?1",
                [&probe_id]
            )
            .is_err()
        );
        // Trigger 2: probe_task_nodes INSERT onto 'all' task
        assert!(
            c.execute(
                "INSERT INTO probe_task_nodes(task_id, node_id) VALUES(?1, ?2)",
                params![global_probe_id, enrolled.node_id]
            )
            .is_err()
        );
        // Trigger 3: probe_task_nodes UPDATE to 'all' task
        assert!(
            c.execute(
                "UPDATE probe_task_nodes SET task_id = ?1 WHERE task_id = ?2 AND node_id = ?3",
                params![global_probe_id, probe_id, enrolled.node_id]
            )
            .is_err()
        );
        // Trigger 4: alert_rules UPDATE selected -> all while alert_rule_nodes exist
        assert!(
            c.execute(
                "UPDATE alert_rules SET scope_mode = 'all' WHERE id = ?1",
                [&scoped_rule_id]
            )
            .is_err()
        );
        // Trigger 5: alert_rule_nodes INSERT onto 'all' rule
        assert!(
            c.execute(
                "INSERT INTO alert_rule_nodes(rule_id, node_id) VALUES(?1, ?2)",
                params![global_rule_id, enrolled.node_id]
            )
            .is_err()
        );
        // Trigger 6: alert_rule_nodes UPDATE to 'all' rule
        assert!(
            c.execute(
                "UPDATE alert_rule_nodes SET rule_id = ?1 WHERE rule_id = ?2 AND node_id = ?3",
                params![global_rule_id, scoped_rule_id, enrolled.node_id]
            )
            .is_err()
        );

        // Seed an active alert incident, pending delivery, and running ip_unlock_check, AND
        // backdate the enrollment's `expires_at_ms` past TTL to prove post-TTL inspect/retire
        // plus immediate revoke cascade cancellation!
        let ts = i64::try_from(now_ms()).unwrap();
        let past_created = ts - 1_200_000;
        let past_expires = ts - 600_000;
        c.execute(
            "UPDATE enrollment_tokens SET created_at_ms = ?1, expires_at_ms = ?2 WHERE id = ?3",
            params![past_created, past_expires, secret.id],
        )
        .unwrap();
        let inc_id = Uuid::new_v4().to_string();
        let deliv_id = Uuid::new_v4().to_string();
        let chan_id = Uuid::new_v4().to_string();
        let unlock_id = Uuid::new_v4().to_string();
        c.execute(
            "INSERT INTO alert_channels(id,name,kind,url,enabled,created_at_ms,updated_at_ms)
             VALUES(?1,'ch','webhook','https://example.invalid/hook',1,?2,?2)",
            params![chan_id, ts],
        )
        .unwrap();
        c.execute(
            "INSERT INTO alert_incidents(id,node_id,rule_id,status,message,opened_at_ms,updated_at_ms,last_sent_at_ms,firing_notified,recovery_pending)
             VALUES(?1,?2,?3,'firing','cpu high',?4,?4,?4,1,0)",
            params![inc_id, enrolled.node_id, scoped_rule_id, ts],
        )
        .unwrap();
        c.execute(
            "INSERT INTO alert_deliveries(id,incident_id,channel_id,payload,attempts,lease_generation,next_attempt_ms,created_at_ms)
             VALUES(?1,?2,?3,'{}',0,0,?4,?4)",
            params![deliv_id, inc_id, chan_id, ts],
        )
        .unwrap();
        c.execute(
            "INSERT INTO ip_unlock_checks(node_id,family,id,address,state,error,created_at_ms,started_at_ms,finished_at_ms,expires_at_ms)
             VALUES(?1,4,?2,'198.51.100.10','running','',?3,?3,0,?4)",
            params![enrolled.node_id, unlock_id, ts, ts + 60_000],
        )
        .unwrap();
    }

    // Verify post-TTL `inspect_enrollment` preserves node association AND `retire_enrollments`
    // succeeds past TTL while immediately cancelling pending deliveries/incidents/ip_unlock_checks!
    let inspected = adm.inspect_enrollment(&secret.id).unwrap();
    assert_eq!(
        inspected.node_id.as_deref(),
        Some(enrolled.node_id.as_str())
    );
    assert!(inspected.expires_at_unix_ms < now_ms());
    let retired = adm
        .retire_enrollments(std::slice::from_ref(&secret.id))
        .unwrap();
    assert_eq!(retired.node_id, enrolled.node_id);
    {
        let c = Connection::open(&ctrl_path).unwrap();
        let pending_delivs: i64 = c
            .query_row("SELECT COUNT(*) FROM alert_deliveries", [], |r| r.get(0))
            .unwrap();
        let inc_status: String = c
            .query_row(
                "SELECT status FROM alert_incidents WHERE node_id = ?1",
                [&enrolled.node_id],
                |r| r.get(0),
            )
            .unwrap();
        let unlock_state: String = c
            .query_row(
                "SELECT state FROM ip_unlock_checks WHERE node_id = ?1",
                [&enrolled.node_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pending_delivs, 0, "revoke must cancel alert_deliveries");
        assert_eq!(
            inc_status, "resolved",
            "revoke must resolve alert_incidents"
        );
        assert_eq!(
            unlock_state, "failed",
            "revoke must fail running ip_unlock_checks"
        );
    }

    // Delete node -> scoped probe & scoped alert rule both stay `scope_mode='selected'` and `enabled=0`,
    // AND every node-bound control table has 0 remaining rows while `enrollment_tokens` retains
    // historical evidence with `node_id IS NULL`!
    adm.delete_node(&enrolled.node_id).unwrap();
    {
        let c = Connection::open(&ctrl_path).unwrap();
        let (mode, enabled): (String, i64) = c
            .query_row(
                "SELECT scope_mode, enabled FROM probe_tasks WHERE id = ?1",
                [&probe_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(mode, "selected");
        assert_eq!(enabled, 0);
        let (rmode, renabled): (String, i64) = c
            .query_row(
                "SELECT scope_mode, enabled FROM alert_rules WHERE id = ?1",
                [&scoped_rule_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(rmode, "selected");
        assert_eq!(renabled, 0);
        for (tbl, col) in [
            ("nodes", "id"),
            ("node_options", "node_id"),
            ("node_traffic_adjustments", "node_id"),
            ("probe_task_nodes", "node_id"),
            ("alert_rule_nodes", "node_id"),
            ("alert_incidents", "node_id"),
            ("ip_unlock_collectors", "node_id"),
            ("ip_unlock_checks", "node_id"),
        ] {
            let cnt: i64 = c
                .query_row(
                    &format!("SELECT COUNT(*) FROM {tbl} WHERE {col} = ?1"),
                    [&enrolled.node_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(cnt, 0, "delete_node left orphan row in control table {tbl}");
        }
        let leftover_deliveries: i64 = c
            .query_row("SELECT COUNT(*) FROM alert_deliveries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leftover_deliveries, 0);
        let token_node_id: Option<String> = c
            .query_row(
                "SELECT node_id FROM enrollment_tokens WHERE id = ?1",
                [&secret.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            token_node_id.is_none(),
            "enrollment_tokens must keep record with node_id SET NULL after delete_node"
        );
    }

    // Drop CLI handle so `serve` can perform clean SIGTERM `wal_checkpoint(TRUNCATE)` with busy=0!
    drop(adm);
    let _ = Command::new("kill")
        .args(["-TERM", &serve.id().to_string()])
        .status()
        .unwrap();
    let exit = serve.wait().unwrap();
    assert!(exit.success(), "SIGTERM graceful shutdown must exit 0");

    // Verify 0-byte WAL files after SIGTERM graceful checkpoint!
    for (label, path) in [("control", &ctrl_path), ("metrics", &met_path)] {
        let wal = PathBuf::from(format!("{}-wal", path.display()));
        if let Ok(meta) = fs::metadata(&wal) {
            assert_eq!(
                meta.len(),
                0,
                "{label} WAL must be 0 bytes after SIGTERM wal_checkpoint(TRUNCATE)"
            );
        }
    }
    check_db_integrity(&ctrl_path, &met_path);

    // Restart onto preserved `.store/` succeeds cleanly and retains initialized state!
    let mut serve2 = Command::new(bin)
        .arg("serve")
        .env("SENLUN_DATABASE_PATH", &db_path)
        .env("SENLUN_LISTEN", &addr)
        .env("SENLUN_MAX_DATABASE_BYTES", max_bytes.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_health(&client, &base_url).await;
    let status: Value = client
        .get(format!("{base_url}/api/auth/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        status["initialized"], true,
        "restart onto preserved .store/ must retain initialized admin"
    );
    let _ = Command::new("kill")
        .args(["-TERM", &serve2.id().to_string()])
        .status()
        .unwrap();
    assert!(serve2.wait().unwrap().success());

    println!(
        "[PILLAR 5 PASS] 33 tables / 39 indexes / 6 triggers verified | 9th-session deterministic eviction verified | Unmanaged/perm fail-closed | a vs a.db isolated | 10-way single-use enroll=1x200/9x401 | all 6 scope_mode triggers enforced | post-TTL inspect/retire + revoke cascade verified | delete_node 8-table control audit + enrollment_tokens SET NULL verified | SIGTERM 0B WAL checkpoint | restart onto preserved .store/ retained state"
    );
}

/// Deterministic real-OS-process `SIGKILL` helper invoked by Pillar 3 via `current_exe()`.
/// Holds real open file descriptors / uncommitted SQLite transactions at exact sync points,
/// signals the parent via the READY file, and parks until killed by real OS `SIGKILL` (signal 9).
#[test]
#[ignore = "invoked internally by pillar3_crash_and_recovery_scenarios as a real child process"]
fn pillar3_sigkill_child_helper() {
    use std::sync::OnceLock;

    static TARGET_POINT: OnceLock<String> = OnceLock::new();
    static READY_PATH: OnceLock<PathBuf> = OnceLock::new();

    fn child_sync_hook(point: &'static str) {
        if TARGET_POINT.get().map(String::as_str) == Some(point) {
            let ready = READY_PATH.get().unwrap();
            fs::write(ready, point.as_bytes()).unwrap();
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
    }

    let scenario = std::env::var("SENLUN_ACCEPT_CHILD_SCENARIO").unwrap();
    let db_path = PathBuf::from(std::env::var("SENLUN_ACCEPT_CHILD_DB").unwrap());
    let ready = PathBuf::from(std::env::var("SENLUN_ACCEPT_CHILD_READY").unwrap());
    let extra = std::env::var("SENLUN_ACCEPT_CHILD_EXTRA").unwrap_or_default();
    let max_bytes = 128 * 1024 * 1024_u64;

    let target_point = match scenario.as_str() {
        "crash1_init_partial" => "init_partial",
        "crash2_init_ready" => "init_ready_before_current",
        "crash3b_ingest_mid_tx" => "ingest_mid_group_commit",
        "crash4_delete_stage1" => "delete_after_stage1",
        "crash5c_tx_uncommitted" => "correct_traffic_before_commit",
        "crash7a_restore_before_current" => "restore_before_current_swap",
        "crash7b_restore_after_current" => "restore_after_current_swap_before_prune",
        other => panic!("unknown SIGKILL child scenario: {other}"),
    };
    let _ = TARGET_POINT.set(target_point.to_owned());
    let _ = READY_PATH.set(ready);
    senlun_service::install_crash_sync_hook(child_sync_hook);

    match scenario.as_str() {
        "crash1_init_partial" | "crash2_init_ready" => {
            let _ = Administration::open(&db_path, max_bytes);
        }
        "crash3b_ingest_mid_tx" => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let addr = free_loopback_addr();
                let url = format!("http://{addr}");
                let mut cfg = ServiceConfig::with_database(db_path);
                cfg.max_database_bytes = max_bytes;
                let state = AppState::open(&cfg).unwrap();
                let listener = TcpListener::bind(&addr).await.unwrap();
                let _server = tokio::spawn(async move {
                    let _ = axum::serve(
                        listener,
                        router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
                    )
                    .await;
                });
                let client = Client::builder().no_proxy().build().unwrap();
                // Real HTTP snapshot hits production `ingest_batch_with_spacing` and parks at
                // `ingest_mid_group_commit` inside `BEGIN IMMEDIATE` right before `tx.commit()`!
                let _ = client
                    .post(format!("{url}/api/v1/agents/snapshots"))
                    .bearer_auth(&extra)
                    .json(&make_snapshot(
                        now_ms(),
                        1500,
                        2500,
                        Some("c3b-uncommitted"),
                    ))
                    .send()
                    .await;
            });
        }
        "crash4_delete_stage1" => {
            let adm = Administration::open(&db_path, max_bytes).unwrap();
            let _ = adm.delete_node(&extra);
        }
        "crash5c_tx_uncommitted" => {
            let payload: Value = serde_json::from_str(&extra).unwrap();
            let node_id = payload["node_id"].as_str().unwrap();
            let corr: senlun_service::TrafficCorrection =
                serde_json::from_value(payload["correction"].clone()).unwrap();
            let adm = Administration::open(&db_path, max_bytes).unwrap();
            let _ = adm.correct_traffic(node_id, &corr);
        }
        "crash7a_restore_before_current" | "crash7b_restore_after_current" => {
            let _ = Administration::restore(&db_path, Path::new(&extra), max_bytes);
        }
        other => panic!("unknown SIGKILL child scenario: {other}"),
    }
}
