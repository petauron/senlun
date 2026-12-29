use std::{env, error::Error, io::Read, net::SocketAddr, path::PathBuf, time::Duration};

use senlun_service::{Administration, AppState, ServiceConfig, router};
use tokio::net::TcpListener;
use tokio::time::MissedTickBehavior;

const DEFAULT_LISTEN_ADDRESS: &str = "127.0.0.1:8080";
const DEFAULT_MAX_DATABASE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .compact()
        .init();
    let database_path =
        PathBuf::from(env::var("SENLUN_DATABASE_PATH").unwrap_or_else(|_| "senlun.db".to_owned()));
    let max_database_bytes = parse_env("SENLUN_MAX_DATABASE_BYTES", DEFAULT_MAX_DATABASE_BYTES)?;
    let arguments: Vec<String> = env::args().skip(1).collect();
    if arguments.as_slice() == ["--version"] {
        println!("senlun-service {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if arguments.as_slice() == ["--help"] || arguments.as_slice() == ["-h"] {
        println!("{}", usage());
        return Ok(());
    }
    if arguments
        .first()
        .is_some_and(|argument| argument != "serve")
    {
        return run_admin(&arguments, &database_path, max_database_bytes);
    }

    let listen_address: SocketAddr = env::var("SENLUN_LISTEN")
        .unwrap_or_else(|_| DEFAULT_LISTEN_ADDRESS.to_owned())
        .parse()?;
    let allow_public = env::var("SENLUN_ALLOW_PUBLIC_LISTEN").as_deref() == Ok("true");
    if !listen_address.ip().is_loopback() && !allow_public {
        return Err(
            "non-loopback SENLUN_LISTEN requires SENLUN_ALLOW_PUBLIC_LISTEN=true; put TLS and access control in front of Senlun"
                .into(),
        );
    }

    let mut config = ServiceConfig::with_database(database_path);
    config.retention_days = parse_env("SENLUN_RETENTION_DAYS", config.retention_days)?;
    config.offline_after_seconds =
        parse_env("SENLUN_OFFLINE_AFTER_SECONDS", config.offline_after_seconds)?;
    config.max_nodes = parse_env("SENLUN_MAX_NODES", config.max_nodes)?;
    config.max_database_bytes = max_database_bytes;
    config.auth = senlun_service::AuthConfig::from_env()?;
    config.trusted_proxy_ip = env::var("SENLUN_TRUSTED_PROXY_IP")
        .ok()
        .filter(|value| !value.is_empty())
        .map(|value| value.parse())
        .transpose()?;
    let state = AppState::open(&config)?;
    let listener = TcpListener::bind(listen_address).await?;
    let maintenance = tokio::spawn(retention_maintenance(state.clone()));
    let alerts = tokio::spawn(alert_maintenance(state.clone()));
    let minutes = tokio::spawn(minute_maintenance(state.clone()));

    tracing::info!(address = %listen_address, "Senlun Service listening");
    let serve_result = axum::serve(
        listener,
        router(state.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;
    // 6-step graceful shutdown protocol:
    // 1. Axum stopped accepting new connections above.
    // 2. Abort & join all background maintenance tasks.
    maintenance.abort();
    alerts.abort();
    minutes.abort();
    let _ = maintenance.await;
    let _ = alerts.await;
    let _ = minutes.await;
    serve_result?;
    // 3. Drain all accepted ingestion batches and in-flight blocking tasks cleanly before final flush.
    state
        .shutdown_and_drain()
        .await
        .map_err(std::io::Error::other)?;
    // 4. Seal open minute buckets, then drain any remaining blocking tasks.
    state
        .flush_monitoring(true)
        .await
        .map_err(std::io::Error::other)?;
    state
        .drain_blocking_tasks()
        .await
        .map_err(std::io::Error::other)?;
    // 5-6. Close reader pools (waiting for active readers) and verify `wal_checkpoint(TRUNCATE)`.
    state.shutdown_checkpoint()?;
    tracing::info!(
        peak_queue_depth = state.ingest_peak_queue_depth(),
        "Senlun Service stopped cleanly"
    );
    Ok(())
}

async fn minute_maintenance(state: AppState) {
    loop {
        state.wait_for_flush_trigger(Duration::from_secs(5)).await;
        if let Err(error) = state.flush_monitoring(false).await {
            tracing::error!(%error,"monitoring minute flush failed");
        }
    }
}

async fn alert_maintenance(state: AppState) {
    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Err(error) = state.maintain_alerts().await {
            tracing::error!(%error,"alert maintenance failed");
        }
    }
}

async fn retention_maintenance(state: AppState) {
    let mut ticker = tokio::time::interval(Duration::from_hours(1));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        match state.maintain_retention().await {
            Ok(removed) if removed > 0 => {
                tracing::info!(removed, "expired monitoring rows pruned");
            }
            Ok(_) => {}
            Err(error) => {
                tracing::error!(%error, "retention maintenance failed");
            }
        }
    }
}

fn run_admin(
    arguments: &[String],
    database_path: &std::path::Path,
    max_database_bytes: u64,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    // Handle `backup` and `restore` directly via their dedicated open entrypoints.
    if let [command] = arguments
        && command == "backup"
    {
        println!(
            "{}",
            Administration::backup_from_path(database_path, max_database_bytes)?.display()
        );
        return Ok(());
    }
    if let [command, backup_dir] = arguments
        && command == "restore"
    {
        let gen_id = Administration::restore(
            database_path,
            std::path::Path::new(backup_dir),
            max_database_bytes,
        )?;
        println!("restored generation: {gen_id}");
        return Ok(());
    }
    let administration = Administration::open(database_path, max_database_bytes)?;
    match arguments {
        [area, action] if area == "enrollment" && action == "create" => {
            let secret = administration.create_enrollment(600)?;
            println!("{}", serde_json::to_string_pretty(&secret)?);
        }
        [area, action, flag, ttl]
            if area == "enrollment" && action == "create" && flag == "--ttl-seconds" =>
        {
            let secret = administration.create_enrollment(ttl.parse()?)?;
            println!("{}", serde_json::to_string_pretty(&secret)?);
        }
        [area, action, id] if area == "enrollment" && action == "inspect" => {
            let record = administration.inspect_enrollment(id)?;
            println!("{}", serde_json::to_string_pretty(&record)?);
        }
        [area, action, ids @ ..] if area == "enrollment" && action == "retire" => {
            let record = administration.retire_enrollments(ids)?;
            println!("{}", serde_json::to_string(&record)?);
        }
        [area, action, id] if area == "enrollment" && action == "revoke" => {
            administration.revoke_enrollment(id)?;
            println!("enrollment token revoked: {id}");
        }
        [area, action, id] if area == "node" && action == "rotate" => {
            let token = administration.rotate_node_token(id)?;
            println!("{token}");
        }
        [area, action, id] if area == "node" && action == "reporting" => {
            let mut token = String::new();
            std::io::stdin().take(514).read_to_string(&mut token)?;
            let token = token.trim_end_matches(['\r', '\n']);
            if !(32..=512).contains(&token.len()) || token.chars().any(char::is_whitespace) {
                return Err("invalid monitoring credential input".into());
            }
            let record = administration.inspect_node_reporting(id, token)?;
            println!("{}", serde_json::to_string_pretty(&record)?);
        }
        [area, action, id] if area == "node" && action == "correct-traffic" => {
            let mut input = String::new();
            std::io::stdin().take(4097).read_to_string(&mut input)?;
            if input.len() > 4096 {
                return Err("traffic correction input too large".into());
            }
            let value = serde_json::from_str(&input)?;
            administration.correct_traffic(id, &value)?;
            println!("current-cycle traffic corrected: {id}");
        }
        [area, action, id] if area == "node" && action == "revoke" => {
            administration.revoke_node(id)?;
            println!("node revoked: {id}");
        }
        [area, action, id] if area == "node" && action == "delete" => {
            administration.delete_node(id)?;
            println!("node and its snapshots deleted: {id}");
        }
        [command] if command == "audit" => {
            println!(
                "{}",
                serde_json::to_string_pretty(&administration.audit_events(100)?)?
            );
        }
        [command, limit] if command == "audit" => {
            println!(
                "{}",
                serde_json::to_string_pretty(&administration.audit_events(limit.parse()?)?)?
            );
        }
        _ => return Err(usage().into()),
    }
    Ok(())
}

fn usage() -> &'static str {
    "usage: senlun-service [--version | serve | enrollment create [--ttl-seconds N] | enrollment inspect ID | enrollment revoke ID | enrollment retire ID... | node rotate ID | node reporting ID (credential on stdin) | node correct-traffic ID (JSON on stdin) | node revoke ID | node delete ID | audit [LIMIT] | backup | restore BACKUP_DIR]"
}

async fn shutdown_signal() {
    let interrupt = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl-C handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = interrupt => {},
        () = terminate => {},
    }
}

fn parse_env<T>(name: &str, default: T) -> Result<T, Box<dyn Error + Send + Sync>>
where
    T: std::str::FromStr,
    T::Err: Error + Send + Sync + 'static,
{
    match env::var(name) {
        Ok(value) => Ok(value.parse()?),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(error) => Err(Box::new(error)),
    }
}
