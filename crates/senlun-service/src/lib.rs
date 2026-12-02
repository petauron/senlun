use std::{
    collections::VecDeque,
    error::Error,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use senlun_protocol::{
    EnrollmentRequest, EnrollmentResponse, HealthResponse, PROTOCOL_VERSION, SnapshotResponse,
    SystemSnapshot,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::timeout;
use uuid::Uuid;

mod assets;
mod auth;
#[cfg(test)]
mod brand_migration_tests;
pub mod brand_storage;
mod collector_checks;
mod control;
#[cfg(test)]
mod control_tests;
mod external_traffic;
mod ingest;
mod ip_info;
mod ip_unlock;
mod komari;
mod luminaplus;
mod management;
mod notifications;
mod peer_latency;
mod return_routes;
mod session_gate;
mod snapshot_validation;
mod storage;
mod themes;
mod traffic_correction;

pub use auth::{AuthConfig, GithubOAuthConfig};
use ingest::IngestOutcome;
use snapshot_validation::SnapshotMetrics;
pub use storage::{
    AuditEvent, EnrollmentRecord, EnrollmentSecret, NodeReportingRecord, NodeRetirementRecord,
};
use storage::{
    DashboardView, HistorySeries, HistoryView, RETENTION_PRUNE_BATCH_SIZE, Storage, StorageError,
    hash_token, signed_difference, unix_time_ms,
};

const DEFAULT_RETENTION_DAYS: u32 = 7;
const DEFAULT_OFFLINE_AFTER_SECONDS: u64 = 90;
const DEFAULT_MAX_NODES: u32 = 100;
const DEFAULT_MAX_DATABASE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_HISTORY_POINTS: u32 = 1_000;
const MAX_CONCURRENT_REQUESTS: usize = 128;
const REQUEST_QUEUE_TIMEOUT: Duration = Duration::from_secs(2);
const HANDLER_TIMEOUT: Duration = Duration::from_secs(15);
const ENROLLMENT_ATTEMPTS_PER_MINUTE: usize = 10;

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub database_path: PathBuf,
    pub retention_days: u32,
    pub offline_after_seconds: u64,
    pub max_nodes: u32,
    /// Maximum size of each SQLite file; excludes WAL and backup files.
    pub max_database_bytes: u64,
    pub auth: AuthConfig,
    /// A separate 0600 file containing 32 random bytes for external credentials.
    pub traffic_key_file: Option<PathBuf>,
    /// Exact network peer allowed to supply an overwritten X-Real-IP header.
    pub trusted_proxy_ip: Option<std::net::IpAddr>,
}

impl ServiceConfig {
    #[must_use]
    pub fn with_database(database_path: PathBuf) -> Self {
        Self {
            database_path,
            retention_days: DEFAULT_RETENTION_DAYS,
            offline_after_seconds: DEFAULT_OFFLINE_AFTER_SECONDS,
            max_nodes: DEFAULT_MAX_NODES,
            max_database_bytes: DEFAULT_MAX_DATABASE_BYTES,
            auth: AuthConfig::default(),
            traffic_key_file: None,
            trusted_proxy_ip: None,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    storage: Arc<Storage>,
    database_permit: Arc<Semaphore>,
    ingest: Arc<tokio::sync::OnceCell<ingest::Ingestor>>,
    request_permits: Arc<Semaphore>,
    enrollment_attempts: Arc<Mutex<VecDeque<Instant>>>,
    retention_days: u32,
    offline_after_seconds: u64,
    max_nodes: u32,
    auth: auth::AuthState,
    session_gate: session_gate::SessionGate,
    themes: Arc<themes::ThemeStore>,
    ip_info: Arc<ip_info::IpInfo>,
    traffic_key: Option<Arc<external_traffic::CredentialKey>>,
    trusted_proxy_ip: Option<std::net::IpAddr>,
}

impl AppState {
    /// Opens and validates the configured database.
    ///
    /// # Errors
    ///
    /// Returns an error when the configuration is invalid or the database cannot be opened,
    /// secured, backed up, or migrated.
    pub fn open(config: &ServiceConfig) -> Result<Self, Box<dyn Error + Send + Sync>> {
        validate_config(config)?;
        let storage = Storage::open(&config.database_path, config.max_database_bytes)?;
        let traffic_key = config
            .traffic_key_file
            .as_deref()
            .map(external_traffic::CredentialKey::from_file)
            .transpose()?
            .map(Arc::new);
        if traffic_key.is_none() && storage.has_traffic_sources()? {
            return Err("configured traffic sources require SENLUN_TRAFFIC_KEY_FILE".into());
        }
        storage.prune_expired(unix_time_ms()?, config.retention_days)?;
        let auth = auth::AuthState::new(
            &config.database_path,
            config.auth.clone(),
            config.max_database_bytes,
        )?;
        let session_gate = auth.session_gate().clone();
        let themes = Arc::new(
            themes::ThemeStore::open(&config.database_path).map_err(std::io::Error::other)?,
        );
        let ip_info = Arc::new(ip_info::IpInfo::new(storage.ip_info_cache()?)?);
        Ok(Self {
            storage: Arc::new(storage),
            database_permit: Arc::new(Semaphore::new(1)),
            ingest: Arc::new(tokio::sync::OnceCell::new()),
            request_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            enrollment_attempts: Arc::new(Mutex::new(VecDeque::new())),
            retention_days: config.retention_days,
            offline_after_seconds: config.offline_after_seconds,
            max_nodes: config.max_nodes,
            auth,
            session_gate,
            themes,
            ip_info,
            traffic_key,
            trusted_proxy_ip: config.trusted_proxy_ip,
        })
    }

    /// Prunes expired history and compacts older buckets in bounded transactions.
    ///
    /// # Errors
    ///
    /// Returns an error when the clock or a bounded database maintenance operation fails.
    pub async fn maintain_retention(&self) -> Result<usize, String> {
        let mut total_removed = 0_usize;
        loop {
            let now = unix_time_ms().map_err(|error| error.to_string())?;
            let retention_days = self.retention_days;
            let removed = self
                .database(move |storage| storage.prune_expired(now, retention_days))
                .await
                .map_err(|error| error.message)?;
            total_removed = total_removed.saturating_add(removed);
            if removed < RETENTION_PRUNE_BATCH_SIZE {
                break;
            }
            tokio::task::yield_now().await;
        }
        self.compact_retained_history().await?;
        Ok(total_removed)
    }

    async fn compact_retained_history(&self) -> Result<(), String> {
        let now = unix_time_ms().map_err(|error| error.to_string())?;
        while self
            .database(move |storage| storage.compact_history(now))
            .await
            .map_err(|error| error.message)?
        {
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    /// Persists sealed minutes, or also the partial minute during clean shutdown.
    ///
    /// # Errors
    /// Returns an error if the clock, database queue or durable commit fails.
    pub async fn flush_monitoring(&self, include_open: bool) -> Result<(), String> {
        let now = storage::unix_time_ms().map_err(|error| error.to_string())?;
        self.database(move |storage| storage.flush_monitoring(now, include_open))
            .await
            .map_err(|error| error.message)
    }

    async fn submit_ingest(&self, input: ingest::Input) -> Result<IngestOutcome, ApiError> {
        self.ingest
            .get_or_init(|| async {
                ingest::Ingestor::start(
                    Arc::clone(&self.storage),
                    Arc::clone(&self.database_permit),
                )
            })
            .await
            .submit(input)
            .await
    }

    async fn database<T, F>(&self, operation: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Storage) -> Result<T, StorageError> + Send + 'static,
    {
        let permit = timeout(
            HANDLER_TIMEOUT,
            self.database_permit.clone().acquire_owned(),
        )
        .await
        .map_err(|_| ApiError::unavailable("database queue timed out"))?
        .map_err(|_| ApiError::unavailable("database worker is unavailable"))?;
        let storage = Arc::clone(&self.storage);
        let session_lease = session_gate::current();
        let result = timeout(
            HANDLER_TIMEOUT,
            tokio::task::spawn_blocking(move || {
                let _session_lease = session_lease;
                let _permit = permit;
                operation(&storage)
            }),
        )
        .await
        .map_err(|_| ApiError::unavailable("database operation timed out"))?
        .map_err(|error| {
            tracing::error!(%error, "database worker failed");
            ApiError::unavailable("database worker failed")
        })?;
        result.map_err(map_storage_error)
    }

    /// Evaluates monitoring rules and delivers at most four notifications to
    /// HTTPS channels explicitly configured and enabled by the administrator.
    ///
    /// # Errors
    /// Returns an error when durable alert state cannot be read or updated.
    pub async fn maintain_alerts(&self) -> Result<(), String> {
        let now = current_time().map_err(|e| e.message)?;
        let offline = self.offline_after_seconds.saturating_mul(1000);
        let deliveries = self
            .database(move |storage| {
                storage.evaluate_alerts(now, offline)?;
                storage.pending_deliveries(now)
            })
            .await
            .map_err(|e| e.message)?;
        let mut tasks = tokio::task::JoinSet::new();
        for delivery in deliveries {
            tasks.spawn(async move {
                let success = notifications::send_delivery(&delivery).await;
                (delivery.id, success)
            });
        }
        while let Some(result) = tasks.join_next().await {
            let (id, success) = result.map_err(|_| "notification worker failed".to_owned())?;
            let now = current_time().map_err(|e| e.message)?;
            self.database(move |storage| storage.delivery_result(&id, success, now))
                .await
                .map_err(|e| e.message)?;
        }
        Ok(())
    }

    async fn allow_enrollment_attempt(&self) -> Result<(), ApiError> {
        let mut attempts = self.enrollment_attempts.lock().await;
        let now = Instant::now();
        let cutoff = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        while attempts.front().is_some_and(|attempt| *attempt < cutoff) {
            attempts.pop_front();
        }
        if attempts.len() >= ENROLLMENT_ATTEMPTS_PER_MINUTE {
            return Err(ApiError {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: "too many enrollment attempts; retry later".to_owned(),
            });
        }
        attempts.push_back(now);
        Ok(())
    }
}

pub use control::TrafficCorrection;

pub struct Administration {
    storage: Storage,
}

impl Administration {
    /// Opens the Service database for a bounded administrative operation.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be opened, secured, backed up, or migrated.
    pub fn open(
        database_path: &FsPath,
        max_database_bytes: u64,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        Ok(Self {
            storage: Storage::open(database_path, max_database_bytes)?,
        })
    }

    /// Creates a single-use enrollment token with an explicit lifetime.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsafe lifetime or a database failure.
    pub fn create_enrollment(
        &self,
        ttl_seconds: u64,
    ) -> Result<EnrollmentSecret, Box<dyn Error + Send + Sync>> {
        if !(60..=86_400).contains(&ttl_seconds) {
            return Err("enrollment TTL must be between 60 and 86400 seconds".into());
        }
        Ok(self
            .storage
            .create_enrollment(ttl_seconds, unix_time_ms()?)?)
    }

    /// Reads an enrollment's original node association without returning credentials.
    ///
    /// # Errors
    ///
    /// Returns an error when the enrollment does not exist or cannot be read.
    pub fn inspect_enrollment(
        &self,
        id: &str,
    ) -> Result<EnrollmentRecord, Box<dyn Error + Send + Sync>> {
        Ok(self.storage.inspect_enrollment(id)?)
    }

    /// Revokes an unused enrollment token.
    ///
    /// # Errors
    ///
    /// Returns an error when the token does not exist or the database operation fails.
    pub fn revoke_enrollment(&self, id: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        Ok(self.storage.revoke_enrollment(id, unix_time_ms()?)?)
    }

    /// Replaces an active node's credential and returns the new secret once.
    ///
    /// # Errors
    ///
    /// Returns an error when the node does not exist or the database operation fails.
    pub fn rotate_node_token(&self, node_id: &str) -> Result<String, Box<dyn Error + Send + Sync>> {
        Ok(self.storage.rotate_node_token(node_id, unix_time_ms()?)?)
    }

    /// Reads report timestamps for an active node using its current credential.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid credential or an unreadable database.
    pub fn inspect_node_reporting(
        &self,
        node_id: &str,
        token: &str,
    ) -> Result<NodeReportingRecord, Box<dyn Error + Send + Sync>> {
        Ok(self
            .storage
            .inspect_node_reporting(node_id, token, unix_time_ms()?)?)
    }

    /// Corrects current-cycle usage while retaining subsequent counter increments.
    ///
    /// # Errors
    ///
    /// Rejects stale evidence, a changed cycle, counter decreases or invalid totals.
    pub fn correct_traffic(
        &self,
        node_id: &str,
        value: &TrafficCorrection,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        Ok(self
            .storage
            .correct_traffic(node_id, value, unix_time_ms()?)?)
    }

    /// Revokes an active node without deleting its stored history.
    ///
    /// # Errors
    ///
    /// Returns an error when the node does not exist or the database operation fails.
    pub fn revoke_node(&self, node_id: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        Ok(self.storage.revoke_node(node_id, unix_time_ms()?)?)
    }

    /// Retires the single node proven by the supplied enrollment records.
    ///
    /// # Errors
    ///
    /// Refuses missing, ambiguous or unconsumed-only evidence.
    pub fn retire_enrollments(
        &self,
        ids: &[String],
    ) -> Result<NodeRetirementRecord, Box<dyn Error + Send + Sync>> {
        Ok(self.storage.retire_enrollments(ids, unix_time_ms()?)?)
    }

    /// Permanently deletes a node and its stored snapshots.
    ///
    /// # Errors
    ///
    /// Returns an error when the node does not exist or the database operation fails.
    pub fn delete_node(&self, node_id: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        Ok(self.storage.delete_node(node_id, unix_time_ms()?)?)
    }

    /// Returns the newest bounded set of credential lifecycle audit events.
    ///
    /// # Errors
    ///
    /// Returns an error when the database query fails.
    pub fn audit_events(
        &self,
        limit: u32,
    ) -> Result<Vec<AuditEvent>, Box<dyn Error + Send + Sync>> {
        Ok(self.storage.audit_events(limit.clamp(1, 1_000))?)
    }

    /// Creates a consistent private backup directory containing both databases and a manifest.
    ///
    /// # Errors
    ///
    /// Returns an error when SQLite cannot create or validate the online backup.
    pub fn backup(&self) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
        self.storage.backup()
    }
}

pub fn router(state: AppState) -> Router {
    let authentication = state.auth.router();
    Router::new()
        .route("/healthz", get(health_response))
        .route("/api/v1/agents/enroll", post(enroll_agent))
        .route("/api/v1/agents/snapshots", post(ingest_snapshot))
        .route(
            "/api/v1/agents/snapshots/compact",
            post(ingest_compact_snapshot),
        )
        .route("/api/v1/agents/tasks/claim", post(claim_tasks))
        .route("/api/v1/agents/config", get(management::agent_config))
        .route("/api/v1/agents/probes", post(management::agent_probes))
        .route("/api/v1/nodes", get(native_nodes))
        .route("/api/v1/nodes/{node_id}/history", get(native_history))
        .route(
            "/api/v1/nodes/{node_id}/probes",
            get(management::probe_history),
        )
        .merge(management::routes())
        .merge(external_traffic::routes())
        .merge(ip_info::routes())
        .merge(ip_unlock::routes())
        .merge(return_routes::routes())
        .merge(peer_latency::routes())
        .route("/api/rpc2", post(rpc_handler))
        .route(
            "/admin/ping",
            get(|| async { axum::response::Redirect::temporary("/admin?section=probes") }),
        )
        .route("/api/public", get(public_settings))
        .route("/api/me", get(me))
        .route("/api/version", get(version))
        .route("/api/records/load", get(load_records))
        .route("/api/nodes", get(komari::nodes))
        .route("/api/task/ping", get(luminaplus::ping_tasks))
        .route("/api/records/ping", get(luminaplus::ping_records))
        .route("/api/admin/ping", get(luminaplus::admin_ping_tasks))
        .route("/api/admin/client/list", get(luminaplus::admin_clients))
        .route("/api/admin/plugin/list", get(luminaplus::admin_plugins))
        .route("/api/recent/{uuid}", get(komari::recent))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .merge(themes::routes())
        .fallback(assets::static_asset)
        .with_state(state.clone())
        .merge(authentication)
        .layer(middleware::from_fn_with_state(state, request_guard))
}

async fn request_guard(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let Ok(Ok(permit)) = timeout(
        REQUEST_QUEUE_TIMEOUT,
        state.request_permits.clone().acquire_owned(),
    )
    .await
    else {
        return ApiError::unavailable("server is busy; retry later").into_response();
    };
    let path = request.uri().path();
    let handler_timeout =
        if path.starts_with("/api/public/ip-info/") || path.starts_with("/api/admin/ip-info/") {
            Duration::from_secs(30)
        } else {
            HANDLER_TIMEOUT
        };
    let administrative =
        path.starts_with("/api/admin/") || path.starts_with("/api/public/ip-info/");
    let protected = administrative
        || path == "/api/rpc2"
        || path == "/api/v1/nodes"
        || path.starts_with("/api/v1/nodes/")
        || path.starts_with("/api/records/");
    let protected = protected
        || path == "/api/nodes"
        || path == "/api/task/ping"
        || path.starts_with("/api/recent/");
    let auth_mutation = path.starts_with("/api/auth/")
        && !matches!(
            *request.method(),
            axum::http::Method::GET | axum::http::Method::HEAD
        );
    // Session-mutating handlers acquire their exclusive lease only around the brief
    // SQLite session transaction, after Origin/CSRF, rate-limit, and Argon2 checks.
    // Never let an anonymous slow upload enter authentication handlers unbuffered.
    // Retain the original request parts so cookies, Origin, and CSRF are unchanged.
    let mut request = if auth_mutation {
        match buffer_authentication_body(request).await {
            Ok(request) => request,
            Err(response) => return *response,
        }
    } else {
        request
    };
    let lease = if administrative {
        match state.session_gate.acquire(false).await {
            Ok(lease) => Some(lease),
            Err(message) => return ApiError::unavailable(message).into_response(),
        }
    } else {
        None
    };
    let response = session_gate::scope(lease, async move {
        timeout(handler_timeout, async move {
            if protected {
                let private_site = match state.database(Storage::settings).await {
                    Ok(settings) => settings.private_site,
                    Err(error) => return error.into_response(),
                };
                match state
                    .auth
                    .authorize(request.headers(), administrative, private_site)
                    .await
                {
                    Err(error) => return error.into_response(),
                    Ok(Some(session))
                        if administrative
                            && !matches!(
                                *request.method(),
                                axum::http::Method::GET | axum::http::Method::HEAD
                            ) =>
                    {
                        if let Err(error) = state.auth.verify_mutation(request.headers(), &session)
                        {
                            return error.into_response();
                        }
                        request.extensions_mut().insert(session);
                    }
                    Ok(_) => {}
                }
            }
            next.run(request).await
        })
        .await
    })
    .await;
    drop(permit);
    let mut response =
        response.unwrap_or_else(|_| ApiError::unavailable("request timed out").into_response());
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
        .headers_mut()
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
    response
}

async fn buffer_authentication_body(
    request: Request<Body>,
) -> Result<Request<Body>, Box<Response>> {
    let (parts, body) = request.into_parts();
    let mut body_request = Request::new(body);
    DefaultBodyLimit::max(auth::MAX_AUTH_REQUEST_BYTES).apply(&mut body_request);
    let bytes = timeout(
        REQUEST_QUEUE_TIMEOUT,
        Bytes::from_request(body_request, &()),
    )
    .await
    .map_err(|_| {
        Box::new(
            ApiError {
                status: StatusCode::REQUEST_TIMEOUT,
                message: "authentication request body timed out".to_owned(),
            }
            .into_response(),
        )
    })?
    .map_err(|rejection| Box::new(rejection.into_response()))?;
    Ok(Request::from_parts(parts, Body::from(bytes)))
}

async fn health_response() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

async fn enroll_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<EnrollmentRequest>,
) -> Result<Response, ApiError> {
    ensure_protocol(request.protocol_version)?;
    validate_enrollment(&request)?;
    let enrollment_token_hash = hash_token(bearer_token(&headers)?);
    state.allow_enrollment_attempt().await?;
    let max_nodes = state.max_nodes;
    let now = current_time()?;
    let enrolled: EnrollmentResponse = state
        .database(move |storage| storage.enroll(&request, &enrollment_token_hash, max_nodes, now))
        .await?;
    let mut response = Json(enrolled).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn claim_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<senlun_protocol::AgentTaskClaim>,
) -> Result<Json<senlun_protocol::AgentTaskBatch>, ApiError> {
    let token = bearer_token(&headers)?.to_owned();
    if input.return_routes.is_none() && input.ip_unlock.is_none() {
        return Err(ApiError::bad_request("no collectors requested"));
    }
    if let Some(claim) = &input.return_routes {
        Storage::validate_route_claim(claim).map_err(map_storage_error)?;
    }
    if let Some(claim) = &input.ip_unlock {
        Storage::validate_unlock_claim(claim).map_err(map_storage_error)?;
    }
    let now = current_time()?;
    state
        .database(move |storage| {
            let mut db = storage.connection()?;
            let tx = db.transaction()?;
            let node = control::authenticated_node(&tx, &token)?;
            let return_route = match input.return_routes {
                Some(claim) => Storage::claim_route_tx(&tx, &node, &claim, now)?,
                None => None,
            };
            let ip_unlock = match input.ip_unlock {
                Some(claim) => Storage::claim_unlock_tx(&tx, &node, &claim, now)?,
                None => None,
            };
            tx.commit()?;
            Ok(senlun_protocol::AgentTaskBatch {
                return_route,
                ip_unlock,
            })
        })
        .await
        .map(Json)
}

async fn ingest_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(snapshot): Json<SystemSnapshot>,
) -> Result<Json<SnapshotResponse>, ApiError> {
    ensure_protocol(snapshot.protocol_version)?;
    validate_snapshot(&snapshot)?;
    let host_profile_hash = snapshot.host_profile().map(|profile| profile.hash());
    let token_hash = hash_token(bearer_token(&headers)?);
    let received_at = current_time()?;
    let clock_skew_ms = signed_difference(received_at, snapshot.collected_at_unix_ms);
    let outcome = state
        .submit_ingest(ingest::Input::Snapshot {
            token_hash,
            snapshot: Box::new(snapshot),
            received_at,
        })
        .await?;
    Ok(Json(SnapshotResponse {
        accepted: true,
        server_time_unix_ms: received_at,
        clock_skew_ms,
        host_profile_hash: host_profile_hash.filter(|_| outcome == IngestOutcome::Inserted),
    }))
}

async fn ingest_compact_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(snapshot): Json<senlun_protocol::CompactSystemSnapshot>,
) -> Result<Json<SnapshotResponse>, ApiError> {
    ensure_protocol(snapshot.protocol_version)?;
    let metrics = SnapshotMetrics::from(&snapshot);
    metrics.validate_sample()?;
    metrics.validate_values()?;
    if snapshot.host_profile_hash.len() != 64
        || !snapshot
            .host_profile_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(ApiError::bad_request("invalid host_profile_hash"));
    }
    let host_profile_hash = Some(snapshot.host_profile_hash.clone());
    let token_hash = hash_token(bearer_token(&headers)?);
    let received_at = current_time()?;
    let clock_skew_ms = signed_difference(received_at, snapshot.collected_at_unix_ms);
    state
        .submit_ingest(ingest::Input::Compact {
            token_hash,
            snapshot: Box::new(snapshot),
            received_at,
        })
        .await?;
    Ok(Json(SnapshotResponse {
        accepted: true,
        server_time_unix_ms: received_at,
        clock_skew_ms,
        host_profile_hash,
    }))
}

#[derive(Debug, Deserialize)]
struct NativeNodesQuery {
    offset: Option<u32>,
    limit: Option<u32>,
}

async fn native_nodes(
    State(state): State<AppState>,
    Query(query): Query<NativeNodesQuery>,
) -> Result<Json<Value>, ApiError> {
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let offline_after = state.offline_after_seconds;
    let (total, nodes) = state
        .database(move |storage| storage.native_nodes(offset, limit, offline_after))
        .await?;
    Ok(Json(
        json!({ "total": total, "offset": offset, "limit": limit, "nodes": nodes }),
    ))
}

#[derive(Debug, Deserialize)]
struct HistoryQuery {
    hours: Option<u32>,
    limit: Option<u32>,
}

async fn native_history(
    State(state): State<AppState>,
    Path(node_id): Path<String>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<Value>, ApiError> {
    let hours = history_hours(query.hours, state.retention_days);
    let limit = query.limit.unwrap_or(300).clamp(1, MAX_HISTORY_POINTS);
    let now = current_time()?;
    let id = node_id.clone();
    let series = state
        .database(move |storage| storage.history(&id, hours, limit, now, HistoryView::Full))
        .await?;
    Ok(Json(json!({
        "node_id": node_id,
        "records": series.records,
        "coverage": series.coverage
    })))
}

#[derive(Debug, Deserialize)]
struct RpcRequest {
    jsonrpc: String,
    method: String,
    #[serde(default)]
    params: Value,
    id: Value,
}

async fn rpc_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(request): Json<RpcRequest>,
) -> Json<Value> {
    if request.jsonrpc != "2.0" {
        return rpc_error(&request.id, -32600, "Invalid Request");
    }
    match rpc_result(&state, &headers, &request).await {
        Ok(result) => Json(json!({ "jsonrpc": "2.0", "result": result, "id": request.id })),
        Err(ApiError {
            status: StatusCode::BAD_REQUEST,
            ..
        }) => rpc_error(&request.id, -32602, "Invalid params"),
        Err(ApiError {
            status: StatusCode::NOT_FOUND,
            ..
        }) => rpc_error(&request.id, -32601, "Method not found"),
        Err(error) => {
            tracing::warn!(message = %error.message, "RPC request failed");
            rpc_error(&request.id, -32603, "Internal error")
        }
    }
}

async fn rpc_result(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    request: &RpcRequest,
) -> Result<Value, ApiError> {
    match request.method.as_str() {
        "rpc.ping" => Ok(json!("pong")),
        "rpc.getVersion"
        | "common:getBackendVersion"
        | "common:getVersion"
        | "public:getVersion" => Ok(version_data()),
        "common:getPublicInfo" | "public:getPublicSettings" => public_settings_data(state).await,
        "rpc.version" => Ok(json!("2.0")),
        "rpc.methods" => Ok(json!([
            "rpc.ping",
            "rpc.version",
            "rpc.methods",
            "common:getNodes",
            "common:getNodesLatestStatus",
            "common:getPublicInfo",
            "common:getVersion",
            "common:getNodeRecentStatus",
            "common:getRecords",
            "public:getNodesInformation",
            "public:getPublicSettings",
            "public:getVersion",
            "public:getPublicPingTasks"
        ])),
        "public:getPublicPingTasks" => Ok(json!(luminaplus::public_tasks_data(state).await?)),
        "common:getNodes" | "public:getNodesInformation" | "common:getNodesLatestStatus" => {
            rpc_nodes(state, headers, request).await
        }
        "common:getDashboard" => {
            if request.params.get("uuids").is_some() {
                return Err(ApiError::bad_request("expected a single uuid"));
            }
            let ids = node_filter(&request.params, state.max_nodes)?;
            let view = dashboard_view(&request.params)?;
            let offline = state.offline_after_seconds;
            let limit = state.max_nodes;
            let config = dashboard_probe_config(state).await?;
            let mut projection = state
                .database(move |db| {
                    db.emerald_dashboard(offline, limit, &config, ids.as_deref(), view)
                })
                .await?;
            ip_info::enrich_projection(state, headers, &mut projection).await?;
            Ok(projection.dashboard())
        }
        "common:getNodeRecentStatus" | "common:getRecords" => {
            rpc_history(state, &request.params).await
        }
        _ => Err(ApiError {
            status: StatusCode::NOT_FOUND,
            message: "method not found".to_owned(),
        }),
    }
}

fn node_filter(params: &Value, max_nodes: u32) -> Result<Option<Vec<String>>, ApiError> {
    let valid = |value: &Value| {
        value
            .as_str()
            .filter(|id| Uuid::parse_str(id).is_ok())
            .map(str::to_owned)
            .ok_or_else(|| ApiError::bad_request("invalid uuid"))
    };
    let one = params.get("uuid").map(valid).transpose()?;
    let many = params
        .get("uuids")
        .map(|value| {
            let ids = value
                .as_array()
                .filter(|ids| ids.len() <= usize::try_from(max_nodes).unwrap_or(usize::MAX))
                .ok_or_else(|| ApiError::bad_request("invalid uuids"))?;
            ids.iter().map(valid).collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    Ok(one.map(|id| vec![id]).or(many))
}

async fn rpc_nodes(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    request: &RpcRequest,
) -> Result<Value, ApiError> {
    let ids = node_filter(&request.params, state.max_nodes)?;
    let offline = state.offline_after_seconds;
    let limit = state.max_nodes;
    let mut values = if request.method == "common:getNodesLatestStatus" {
        let view = dashboard_view(&request.params)?;
        state
            .database(move |db| db.emerald_statuses(offline, limit, ids.as_deref(), view))
            .await?
    } else {
        if dashboard_view(&request.params)? != DashboardView::Full {
            return Err(ApiError::bad_request("invalid view"));
        }
        let config = dashboard_probe_config(state).await?;
        let mut projection = state
            .database(move |db| db.emerald_clients(offline, limit, &config, ids.as_deref()))
            .await?;
        ip_info::enrich_projection(state, headers, &mut projection).await?;
        projection.clients
    };
    if let Some(id) = request.params["uuid"].as_str() {
        return Ok(values.remove(id).unwrap_or(Value::Null));
    }
    if request.method == "public:getNodesInformation" {
        return Ok(Value::Array(
            values.into_iter().map(|(_, value)| value).collect(),
        ));
    }
    Ok(Value::Object(values))
}

async fn rpc_history(state: &AppState, params: &Value) -> Result<Value, ApiError> {
    let view = history_view(rpc_view(params)?)?;
    let requested_hours = params
        .get("hours")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());
    if params.get("type").and_then(Value::as_str) == Some("ping") {
        if view != HistoryView::Full {
            return Err(ApiError::bad_request("invalid view"));
        }
        return luminaplus::ping_records_data(
            state,
            params.get("uuid").and_then(Value::as_str),
            requested_hours,
            params.get("task_id").and_then(Value::as_u64),
        )
        .await;
    }
    let node_id = rpc_node_id(params)?.to_owned();
    let hours = history_hours(requested_hours, state.retention_days);
    let limit = params
        .get("max_count")
        .or_else(|| params.get("maxCount"))
        .or_else(|| params.get("limit"))
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(150)
        .clamp(1, MAX_HISTORY_POINTS);
    let now = current_time()?;
    let series = state
        .database(move |storage| storage.history(&node_id, hours, limit, now, view))
        .await?;
    Ok(history_result(&series))
}

fn rpc_view(params: &Value) -> Result<Option<&str>, ApiError> {
    let Some(view) = params.get("view") else {
        return Ok(None);
    };
    view.as_str()
        .map(Some)
        .ok_or_else(|| ApiError::bad_request("invalid view"))
}

fn history_view(view: Option<&str>) -> Result<HistoryView, ApiError> {
    match view {
        None | Some("full") => Ok(HistoryView::Full),
        Some("chart") => Ok(HistoryView::Chart),
        _ => Err(ApiError::bad_request("invalid view")),
    }
}

fn dashboard_view(params: &Value) -> Result<DashboardView, ApiError> {
    match rpc_view(params)? {
        None | Some("full") => Ok(DashboardView::Full),
        Some("emerald") => Ok(DashboardView::Emerald),
        _ => Err(ApiError::bad_request("invalid view")),
    }
}

fn history_result(series: &HistorySeries) -> Value {
    json!({
        "count": series.records.len(),
        "records": &series.records,
        "coverage": &series.coverage
    })
}

fn rpc_node_id(params: &Value) -> Result<&str, ApiError> {
    params
        .get("uuid")
        .and_then(Value::as_str)
        .filter(|value| Uuid::parse_str(value).is_ok())
        .ok_or_else(|| ApiError::bad_request("uuid is required"))
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Json<Value> {
    Json(json!({
        "jsonrpc": "2.0",
        "error": { "code": code, "message": message },
        "id": id
    }))
}

async fn public_settings(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({
        "status": "success",
        "message": "",
        "data": public_settings_data(&state).await?
    })))
}

async fn public_settings_data(state: &AppState) -> Result<Value, ApiError> {
    let settings = state.database(Storage::settings).await?;
    let oauth_enabled = state.auth.oauth_enabled();
    let theme = state.themes.active();
    let theme_settings = if theme == "emerald" {
        json!({
            "dataUpdateInterval": settings.agent_interval_seconds,
            "rpcTransportMode": "http",
            "defaultViewMode": "card",
            "earthViewMode": settings.earth_view_mode,
            "visitorInfoCardEnabled": true,
            "dailyExchangeRates": settings.daily_exchange_rates,
            "hideAdminEntryWhenLoggedOut": false,
            "offlineNodesLast": true,
            "backgroundEnabled": false,
            "alertEnabled": false
        })
    } else {
        state.themes.settings_for_async(&theme).await?
    };
    Ok(json!({
        "allow_cors": false,
        "custom_body": "",
        "custom_head": "",
        "description": "Senlun 节点运行状态",
        "disable_password_login": false,
        "oauth_enable": oauth_enabled,
        "oauth_provider": oauth_enabled.then_some("github"),
        "ping_record_preserve_time": state.retention_days * 24,
        "private_site": settings.private_site,
        "record_enabled": true,
        "record_preserve_time": state.retention_days * 24,
        "sitename": settings.site_name,
        "theme": theme,
        "theme_settings": theme_settings
    }))
}

async fn me(
    State(state): State<AppState>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    let ip =
        peer.and_then(|peer| visitor_public_ip(peer.0.0.ip(), &headers, state.trusted_proxy_ip));
    match state.auth.session(&headers).await {
        Ok(session)=>Json(json!({ "ip":ip, "logged_in":session.is_some(), "username":session.map(|s|s.username).unwrap_or_default() })).into_response(),
        Err(error)=>error.into_response(),
    }
}

fn visitor_public_ip(
    peer: std::net::IpAddr,
    headers: &HeaderMap,
    trusted_proxy_ip: Option<std::net::IpAddr>,
) -> Option<String> {
    let ip = if trusted_proxy_ip == Some(peer) {
        // The reverse proxy must remove client-supplied X-Real-IP and set exactly
        // one value from its own verified connection metadata.
        let mut values = headers.get_all("x-real-ip").iter();
        let value = values.next()?.to_str().ok()?;
        if values.next().is_some() {
            return None;
        }
        value.parse().ok()?
    } else {
        if [
            "forwarded",
            "x-forwarded-for",
            "cf-connecting-ip",
            "x-real-ip",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
        {
            return None;
        }
        peer
    };
    let public = match ip {
        std::net::IpAddr::V4(v) => {
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_unspecified()
                && !v.is_multicast()
                && !v.is_broadcast()
        }
        std::net::IpAddr::V6(v) => {
            !v.is_loopback()
                && !v.is_unspecified()
                && !v.is_unique_local()
                && !v.is_unicast_link_local()
                && !v.is_multicast()
        }
    };
    public.then(|| ip.to_string())
}

async fn version() -> Json<Value> {
    Json(json!({ "status": "success", "message": "", "data": version_data() }))
}

fn version_data() -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "hash": option_env!("SENLUN_BUILD_GIT_HASH").unwrap_or("dev")
    })
}

#[derive(Debug, Deserialize)]
struct LoadQuery {
    view: Option<String>,
    uuid: String,
    hours: Option<u32>,
}

async fn load_records(
    State(state): State<AppState>,
    Query(query): Query<LoadQuery>,
) -> Result<Json<Value>, ApiError> {
    if Uuid::parse_str(&query.uuid).is_err() {
        return Err(ApiError::bad_request("uuid is invalid"));
    }
    let view = history_view(query.view.as_deref())?;
    let hours = history_hours(query.hours, state.retention_days);
    let node_id = query.uuid;
    let now = current_time()?;
    let series = state
        .database(move |storage| storage.history(&node_id, hours, MAX_HISTORY_POINTS, now, view))
        .await?;
    Ok(Json(json!({
        "status": "success",
        "message": "",
        "data": history_result(&series)
    })))
}

#[derive(Debug, Clone, Serialize)]
struct ApiError {
    #[serde(skip)]
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: message.into(),
        }
    }

    fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({ "error": { "message": self.message } })),
        )
            .into_response()
    }
}

fn map_storage_error(error: StorageError) -> ApiError {
    match error {
        StorageError::Unauthorized | StorageError::InvalidEnrollment => {
            ApiError::unauthorized("invalid or expired credential")
        }
        StorageError::NodeLimit => ApiError {
            status: StatusCode::CONFLICT,
            message: "node limit reached".to_owned(),
        },
        StorageError::RateLimited => ApiError {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: "snapshots are being submitted too frequently".to_owned(),
        },
        StorageError::NotFound => ApiError {
            status: StatusCode::NOT_FOUND,
            message: "record not found".to_owned(),
        },
        StorageError::InvalidInput(message) => ApiError::bad_request(message),
        StorageError::Conflict(message) => ApiError {
            status: StatusCode::CONFLICT,
            message: message.to_owned(),
        },
        StorageError::Database(error) => {
            tracing::error!(%error, "database operation failed");
            ApiError::unavailable("database operation failed")
        }
    }
}

fn bearer_token(headers: &HeaderMap) -> Result<&str, ApiError> {
    let value = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::unauthorized("bearer token required"))?;
    value
        .strip_prefix("Bearer ")
        .filter(|token| {
            (16..=512).contains(&token.len()) && !token.chars().any(char::is_whitespace)
        })
        .ok_or_else(|| ApiError::unauthorized("invalid bearer token"))
}

fn ensure_protocol(version: u16) -> Result<(), ApiError> {
    if version != PROTOCOL_VERSION {
        return Err(ApiError::bad_request(format!(
            "unsupported protocol version {version}; expected {PROTOCOL_VERSION}"
        )));
    }
    Ok(())
}

fn validate_enrollment(request: &EnrollmentRequest) -> Result<(), ApiError> {
    validate_text("node_name", &request.node_name, 1, 128)?;
    validate_text("agent_version", &request.agent_version, 1, 64)?;
    validate_text("region", &request.region, 0, 16)?;
    validate_text("group", &request.group, 0, 128)
}

fn validate_snapshot(snapshot: &SystemSnapshot) -> Result<(), ApiError> {
    let metrics = SnapshotMetrics::from(snapshot);
    metrics.validate_sample()?;
    validate_snapshot_profile(snapshot)?;
    metrics.validate_values()
}

fn validate_snapshot_profile(snapshot: &SystemSnapshot) -> Result<(), ApiError> {
    validate_text("agent_version", &snapshot.agent_version, 1, 64)?;
    validate_text("operating_system", &snapshot.operating_system, 1, 128)?;
    validate_text("kernel_version", &snapshot.kernel_version, 0, 128)?;
    validate_text("architecture", &snapshot.architecture, 1, 64)?;
    validate_text("cpu_name", &snapshot.cpu_name, 0, 256)?;
    validate_text("virtualization", &snapshot.virtualization, 0, 64)?;
    validate_text("region", &snapshot.region, 0, 16)?;
    validate_text("group", &snapshot.group, 0, 128)?;
    if let Some(host_name) = &snapshot.host_name {
        validate_text("host_name", host_name, 1, 128)?;
    }
    if snapshot.cpu_cores == 0 || snapshot.cpu_cores > 65_536 {
        return Err(ApiError::bad_request("cpu_cores is out of range"));
    }
    Ok(())
}

fn validate_text(name: &str, value: &str, min: usize, max: usize) -> Result<(), ApiError> {
    let length = value.chars().count();
    if length < min || length > max || value.chars().any(char::is_control) {
        return Err(ApiError::bad_request(format!("{name} is invalid")));
    }
    Ok(())
}

fn history_hours(requested: Option<u32>, retention_days: u32) -> u32 {
    requested
        .unwrap_or(4)
        .clamp(1, retention_days.saturating_mul(24).max(1))
}

pub(crate) async fn dashboard_probe_config(
    state: &AppState,
) -> Result<control::DashboardProbeConfig, ApiError> {
    let theme = state.themes.active();
    if themes::is_builtin_short(&theme) {
        return Ok(control::DashboardProbeConfig::default());
    }
    let settings = state.themes.settings_for_async(&theme).await?;
    Ok(control::DashboardProbeConfig::from_theme(
        &settings,
        state.retention_days,
    ))
}

fn current_time() -> Result<u64, ApiError> {
    unix_time_ms().map_err(map_storage_error)
}

fn validate_config(config: &ServiceConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
    if !(1..=3_650).contains(&config.retention_days) {
        return Err("SENLUN_RETENTION_DAYS must be between 1 and 3650".into());
    }
    if !(10..=86_400).contains(&config.offline_after_seconds) {
        return Err("SENLUN_OFFLINE_AFTER_SECONDS must be between 10 and 86400".into());
    }
    if !(1..=1_000).contains(&config.max_nodes) {
        return Err("SENLUN_MAX_NODES must be between 1 and 1000".into());
    }
    if !(64 * 1024 * 1024..=1024_u64.pow(4)).contains(&config.max_database_bytes) {
        return Err("SENLUN_MAX_DATABASE_BYTES must be between 64 MiB and 1 TiB".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
    };
    use senlun_protocol::{EnrollmentResponse, SystemSnapshot};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tower::ServiceExt;

    use super::*;

    fn test_state() -> (TempDir, AppState) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let mut config = ServiceConfig::with_database(directory.path().join("senlun.db"));
        config.max_database_bytes = 64 * 1024 * 1024;
        let state = AppState::open(&config).expect("test state");
        (directory, state)
    }

    async fn node_rpc(state: &AppState, method: &str, params: Value) -> Value {
        let request = RpcRequest {
            jsonrpc: "2.0".into(),
            method: method.into(),
            params,
            id: json!(1),
        };
        let response = rpc_handler(State(state.clone()), HeaderMap::new(), Json(request))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        response_json(response).await
    }

    #[tokio::test]
    async fn invalid_node_filters_fail_before_database_access() {
        let (_directory, mut state) = test_state();
        state.max_nodes = 1;
        state.database_permit.close();
        let id = Uuid::new_v4().to_string();
        let request = RpcRequest {
            jsonrpc: "2.0".into(),
            method: "common:getDashboard".into(),
            params: json!({"uuid":"invalid","view":"emerald"}),
            id: json!(1),
        };
        let error = rpc_result(&state, &HeaderMap::new(), &request)
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        for method in [
            "common:getDashboard",
            "common:getNodes",
            "public:getNodesInformation",
            "common:getNodesLatestStatus",
        ] {
            for params in [
                json!({"uuid":"invalid"}),
                json!({"uuid":null}),
                json!({"uuids":id}),
                json!({"uuids":[false]}),
                json!({"uuids":[id,id]}),
                json!({"uuid":id,"uuids":["invalid"]}),
            ] {
                assert_eq!(
                    node_rpc(&state, method, params).await["error"]["code"],
                    -32602
                );
            }
        }
    }

    fn enroll_without_snapshot(storage: &Storage, now: u64) -> EnrollmentResponse {
        let secret = storage.create_enrollment(60, now).unwrap();
        storage
            .enroll(
                &EnrollmentRequest {
                    protocol_version: PROTOCOL_VERSION,
                    node_name: "dashboard".into(),
                    agent_version: "test".into(),
                    region: "SG".into(),
                    group: String::new(),
                },
                &hash_token(&secret.token),
                100,
                now,
            )
            .unwrap()
    }

    fn enroll_dashboard_node(storage: &Storage, now: u64) -> String {
        let node = enroll_without_snapshot(storage, now);
        storage
            .ingest(
                &hash_token(&node.agent_token),
                &crate::control_tests::sample(now, 100, 200),
                now,
            )
            .unwrap();
        node.node_id
    }

    #[tokio::test]
    async fn dashboard_projections_match_visible_nodes_and_page_order() {
        let (_directory, state) = test_state();
        let now = unix_time_ms().unwrap();
        let first = enroll_dashboard_node(&state.storage, now);
        let second = enroll_dashboard_node(&state.storage, now + 1);
        let hidden = enroll_dashboard_node(&state.storage, now + 2);
        let revoked = enroll_dashboard_node(&state.storage, now + 3);
        state
            .storage
            .connection()
            .unwrap()
            .execute(
                r#"INSERT INTO node_options(node_id,data) VALUES(?1,'{"hidden":true}')"#,
                [&hidden],
            )
            .unwrap();
        state.storage.revoke_node(&revoked, now + 4).unwrap();

        let dashboard = node_rpc(&state, "common:getDashboard", json!({})).await;
        let explicit = node_rpc(&state, "common:getDashboard", json!({"view":"full"})).await;
        assert_eq!(dashboard["result"], explicit["result"]);
        let clients = dashboard["result"]["clients"].as_object().unwrap();
        let statuses = dashboard["result"]["statuses"].as_object().unwrap();
        assert_eq!((clients.len(), statuses.len()), (2, 2));
        assert_eq!(clients[&first]["gpu_name"], "test GPU");
        assert_eq!(clients[&first]["probes"], json!([]));
        assert_eq!(statuses[&first]["gpu"], 20.0);
        let array = json!(clients.values().collect::<Vec<_>>());
        for (method, all) in [
            ("common:getNodes", json!(clients)),
            ("common:getNodesLatestStatus", json!(statuses)),
            ("public:getNodesInformation", array.clone()),
        ] {
            let object = if method == "common:getNodesLatestStatus" {
                statuses
            } else {
                clients
            };
            assert_eq!(node_rpc(&state, method, json!({})).await["result"], all);
            assert_eq!(
                node_rpc(&state, method, json!({"uuid":second})).await["result"],
                object[&second]
            );
            for id in [&hidden, &revoked, &Uuid::new_v4().to_string()] {
                assert_eq!(
                    node_rpc(&state, method, json!({"uuid":id})).await["result"],
                    Value::Null
                );
            }
            let selected = node_rpc(
                &state,
                method,
                json!({"uuids":[hidden,second,revoked,second]}),
            )
            .await;
            let expected = if method == "public:getNodesInformation" {
                json!([object[&second]])
            } else {
                json!({(second.as_str()): object[&second]})
            };
            assert_eq!(selected["result"], expected);
        }
        let komari = komari::nodes(State(state.clone()), HeaderMap::new())
            .await
            .unwrap();
        assert_eq!(
            komari.0,
            json!({"status":"success","message":"","data":array})
        );
        let (total, all) = state.storage.native_nodes(0, 10, 90).unwrap();
        assert_eq!(total, 2);
        assert_eq!(all[0]["client"]["id"], first);
        assert_eq!(all[1]["status"]["node_id"], second);
        assert_eq!(
            state.storage.native_nodes(1, 1, 90).unwrap(),
            (2, vec![all[1].clone()])
        );
        assert_eq!(state.storage.native_nodes(2, 1, 90).unwrap(), (2, vec![]));
    }

    #[tokio::test]
    async fn scoped_dashboard_respects_visibility_and_keeps_unsampled_clients() {
        let (_directory, mut state) = test_state();
        let now = unix_time_ms().unwrap();
        let sampled = enroll_dashboard_node(&state.storage, now);
        let waiting = enroll_without_snapshot(&state.storage, now + 1).node_id;
        let outside = enroll_dashboard_node(&state.storage, now + 2);
        let hidden = enroll_dashboard_node(&state.storage, now);
        let disabled = enroll_dashboard_node(&state.storage, now);
        let deleted = enroll_dashboard_node(&state.storage, now);
        state
            .storage
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO node_options(node_id,data) VALUES(?1,?2),(?3,?4)",
                [
                    sampled.as_str(),
                    r#"{"ipv4":"192.0.2.1","ipv6":"2001:db8::1"}"#,
                    hidden.as_str(),
                    r#"{"hidden":true}"#,
                ],
            )
            .unwrap();
        state.storage.revoke_node(&disabled, now).unwrap();
        state.storage.delete_node(&deleted, now).unwrap();
        let method = "common:getDashboard";
        let present = node_rpc(&state, method, json!({"uuid":outside})).await;
        assert_eq!(present["result"]["clients"][&outside]["uuid"], outside);

        state.max_nodes = 2;
        for view in ["emerald", "full"] {
            for id in [&sampled, &waiting] {
                let reply = node_rpc(&state, method, json!({"uuid":id,"view":view})).await;
                let result = &reply["result"];
                let client = &result["clients"][id];
                assert_eq!(client["uuid"], id.as_str());
                assert!(client.get("ipv4").is_none());
                assert!(client.get("ipv6").is_none());
                assert_eq!(result["clients"].as_object().unwrap().len(), 1);
                if id == &sampled {
                    let statuses = result["statuses"].as_object().unwrap();
                    assert_eq!(statuses.len(), 1);
                    assert_eq!(statuses[id]["gpu"], 20.0);
                    assert_eq!(statuses[id]["ram_total"], 1024);
                    assert_eq!(statuses[id]["swap_total"], 0);
                    assert_eq!(statuses[id]["disk_total"], 1024);
                    for key in ["client", "collected_time", "clock_skew_ms"] {
                        assert_eq!(statuses[id].get(key).is_some(), view == "full");
                    }
                } else {
                    assert_eq!(result["statuses"], json!({}));
                }
                assert_eq!(result.get("probe_window").is_some(), view == "emerald");
            }
            for id in [&outside, &hidden, &disabled, &deleted] {
                let reply = node_rpc(&state, method, json!({"uuid":id,"view":view})).await;
                assert_eq!(reply["result"]["clients"], json!({}));
                assert_eq!(reply["result"]["statuses"], json!({}));
            }
        }
    }

    fn insert_dashboard_probe(storage: &Storage, id: &str, received: u64) {
        let mut task = control::ProbeDefinition {
            id: String::new(),
            name: "preview".into(),
            weight: 0,
            kind: senlun_protocol::ProbeKind::Tcp,
            target: "127.0.0.1:8080".into(),
            interval_seconds: 60,
            timeout_seconds: 1,
            enabled: true,
            node_ids: vec![],
        };
        storage.save_probe(&mut task).unwrap();
        storage
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO hot.probe_results(node_id,task_id,sample_id,collected_at_ms,
                 received_at_ms,latency_ms,success) VALUES(?1,?2,'preview',?3,?3,12,1)",
                rusqlite::params![id, task.id, i64::try_from(received).unwrap()],
            )
            .unwrap();
    }

    #[tokio::test]
    async fn emerald_dashboard_projects_probes_status_and_traffic() {
        let (_directory, state) = test_state();
        let now = unix_time_ms().unwrap();
        let online = enroll_dashboard_node(&state.storage, now);
        let offline = enroll_without_snapshot(&state.storage, now).node_id;
        let received = now - 180_000;
        insert_dashboard_probe(&state.storage, &online, received);
        let method = "common:getDashboard";
        let full = node_rpc(&state, method, json!({})).await;
        let full = &full["result"];
        let compact = node_rpc(&state, method, json!({"view":"emerald"})).await;
        let compact = &compact["result"];
        assert!(full.get("probe_window").is_none());
        let window = &compact["probe_window"];
        assert!(window["start"].as_u64().unwrap() <= now);
        assert_eq!(window["width"], 360_000);
        let bucket = (received - window["start"].as_u64().unwrap() - 1) / 360_000;
        let clients = &compact["clients"];
        assert!(clients[&online].get("selected_traffic").is_none());
        assert!(compact["statuses"].get(&offline).is_none());
        let fallback = &clients[&offline]["selected_traffic"];
        assert!(fallback.is_object());
        assert_eq!(fallback, &full["clients"][&offline]["selected_traffic"]);
        let probe = &clients[&online]["probes"][0];
        assert_eq!(probe.as_object().unwrap().len(), 7);
        let index = usize::try_from(bucket).unwrap();
        assert_eq!(probe["points"][index], json!([12.0, 0.0, 1]));
        let original = &full["clients"][&online]["probes"][0];
        for key in [
            "id",
            "name",
            "kind",
            "samples",
            "avg_latency_ms",
            "loss_percent",
        ] {
            assert_eq!(probe.get(key).unwrap(), &original[key]);
        }
        assert_eq!(probe["points"].as_array().unwrap().len(), 10);
        for (i, point) in probe["points"].as_array().unwrap().iter().enumerate() {
            let p = &original["points"][i];
            assert_eq!(point, &json!([p["latency"], p["loss"], p["samples"]]));
        }
        let status = &compact["statuses"][&online];
        let mut expected = full["statuses"][&online].as_object().unwrap().clone();
        for key in [
            "client",
            "collected_time",
            "clock_skew_ms",
            "tcp_connection_count",
            "udp_connection_count",
            "gpus",
        ] {
            assert!(expected.remove(key).is_some());
        }
        assert_eq!(status, &Value::Object(expected));
        assert_eq!(status["gpu"], 20.0);
        assert_eq!(status["temp"], 40.0);
        assert_eq!(status["connections"], 5);
        assert_eq!(status["connections_udp"], 3);
        assert!(status["load5"].is_number() && status["load15"].is_number());
        assert_eq!(
            status["selected_traffic"],
            full["clients"][&online]["selected_traffic"]
        );
        let latest = node_rpc(
            &state,
            "common:getNodesLatestStatus",
            json!({"uuid":online,"view":"emerald"}),
        )
        .await;
        assert_eq!(&latest["result"], status);
        let selected = &latest["result"]["selected_traffic"];
        assert_eq!(selected["source"], "local");
        assert!(selected.get("provider_name").is_none());
    }

    #[tokio::test]
    async fn disabled_provider_source_omits_provider_name_in_public_status_rpc() {
        let (_directory, state) = test_state();
        let now = unix_time_ms().unwrap();
        let id = enroll_dashboard_node(&state.storage, now);
        let config = serde_json::to_string(&external_traffic::SourceConfig {
            name: "private-disabled-provider".to_owned(),
            enabled: false,
            auth_mode: external_traffic::AuthMode::None,
            traffic_url: "https://provider.example/traffic".to_owned(),
            login_url: String::new(),
            refresh_url: String::new(),
            username_field: "email".to_owned(),
            password_field: "password".to_owned(),
            refresh_token_field: "refresh_token".to_owned(),
            access_pointer: String::new(),
            refresh_pointer: String::new(),
            up_pointer: String::new(),
            down_pointer: String::new(),
            used_pointer: "/used".to_owned(),
            limit_pointer: "/limit".to_owned(),
            limit_unit: "bytes".to_owned(),
            reset_pointer: String::new(),
        })
        .unwrap();
        {
            let db = state.storage.connection().unwrap();
            db.execute(
                "INSERT INTO node_options(node_id,data) VALUES(?1,?2)",
                [id.as_str(), r#"{"traffic_source":"provider"}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO external_traffic_sources(
                    node_id,config,credential,snapshot,last_attempt_ms,last_success_ms,generation,status
                 ) VALUES(?1,?2,X'',NULL,0,0,'gen','ok')",
                [id.as_str(), config.as_str()],
            )
            .unwrap();
        }

        let latest = node_rpc(
            &state,
            "common:getNodesLatestStatus",
            json!({"uuid":id,"view":"emerald"}),
        )
        .await;
        let selected = &latest["result"]["selected_traffic"];
        assert_eq!(selected["source"], "provider");
        assert_eq!(selected["status"], "disabled");
        assert!(selected.get("provider_name").is_none());

        let dashboard = node_rpc(
            &state,
            "common:getDashboard",
            json!({"uuid":id,"view":"emerald"}),
        )
        .await;
        assert!(
            dashboard["result"]["clients"][&id]
                .get("external_traffic")
                .is_none()
        );
        let status_selected = &dashboard["result"]["statuses"][&id]["selected_traffic"];
        assert_eq!(status_selected["status"], "disabled");
        assert!(status_selected.get("provider_name").is_none());
    }

    #[tokio::test]
    async fn invalid_projection_params_fail_closed() {
        let (_directory, state) = test_state();
        let uuid = Uuid::new_v4().to_string();
        for method in [
            "common:getNodes",
            "common:getDashboard",
            "common:getNodesLatestStatus",
            "common:getNodeRecentStatus",
            "common:getRecords",
        ] {
            for view in [json!("unknown"), json!(4), Value::Null] {
                let response = node_rpc(&state, method, json!({"view":view,"uuid":uuid})).await;
                assert_eq!(response["error"]["code"], -32602);
            }
        }
    }

    #[tokio::test]
    async fn load_history_views_match_across_http_and_rpc() {
        let (_directory, state) = test_state();
        let (cookie, _) = initialize_admin(&state).await;
        let uuid = enroll_dashboard_node(&state.storage, unix_time_ms().unwrap());
        for view in [None, Some("full"), Some("chart"), Some("unknown")] {
            let mut params = json!({"uuid":uuid});
            let mut uri = format!("/api/records/load?uuid={uuid}");
            if let Some(name) = view {
                params["view"] = json!(name);
                uri.push_str("&view=");
                uri.push_str(name);
            }
            let request = Request::builder()
                .uri(uri)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap();
            let response = router(state.clone()).oneshot(request).await.unwrap();
            if view == Some("unknown") {
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
                continue;
            }
            assert_eq!(response.status(), StatusCode::OK);
            let body = response_json(response).await;
            let data = &body["data"];
            assert_eq!(data["count"], 1);
            assert_eq!(data["coverage"]["source_points"], 1);
            let record = &data["records"][0];
            let field_count = if view == Some("chart") { 18 } else { 31 };
            assert_eq!(record.as_object().unwrap().len(), field_count);
            assert_eq!(record.get("peaks").is_some(), view != Some("chart"));
            for method in ["common:getRecords", "common:getNodeRecentStatus"] {
                let result = node_rpc(&state, method, params.clone()).await;
                assert_eq!(result["result"]["records"], data["records"]);
                assert_eq!(result["result"]["count"], data["count"]);
            }
        }
    }

    #[tokio::test]
    async fn status_reads_skip_client_tables_and_respect_a_lowered_node_cap() {
        let (_directory, mut state) = test_state();
        let now = unix_time_ms().unwrap();
        let first = enroll_dashboard_node(&state.storage, now);
        let second = enroll_dashboard_node(&state.storage, now + 1);
        state.max_nodes = 1;
        // A client read would need the task definitions and peer directory.
        state
            .storage
            .connection()
            .unwrap()
            .execute_batch("DROP TABLE probe_tasks; DROP TABLE peer_cache.peer_latencies")
            .unwrap();
        let method = "common:getNodesLatestStatus";
        assert_eq!(
            node_rpc(&state, method, json!({"uuid":first})).await["result"]["client"],
            first
        );
        let absent = node_rpc(&state, method, json!({"uuid":second})).await;
        assert_eq!(absent.get("result"), Some(&Value::Null));
        assert_eq!(
            node_rpc(&state, method, json!({"uuids":[]})).await["result"],
            json!({})
        );
    }

    #[test]
    fn visitor_ip_requires_an_explicit_trusted_proxy() {
        let proxy = "127.0.0.1".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", "8.8.8.8".parse().unwrap());
        assert_eq!(visitor_public_ip(proxy, &headers, None), None);
        assert_eq!(
            visitor_public_ip(proxy, &headers, Some(proxy)),
            Some("8.8.8.8".into())
        );
        assert_eq!(
            visitor_public_ip("127.0.0.2".parse().unwrap(), &headers, Some(proxy)),
            None
        );
    }

    #[test]
    fn visitor_ip_rejects_ambiguous_and_nonpublic_proxy_values() {
        let proxy = "127.0.0.1".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.append("x-real-ip", "8.8.8.8".parse().unwrap());
        headers.append("x-real-ip", "1.1.1.1".parse().unwrap());
        assert_eq!(visitor_public_ip(proxy, &headers, Some(proxy)), None);
        headers.remove("x-real-ip");
        for value in ["8.8.8.8, 1.1.1.1", "127.0.0.1", "10.0.0.1", "not-an-ip"] {
            headers.insert("x-real-ip", value.parse().unwrap());
            assert_eq!(visitor_public_ip(proxy, &headers, Some(proxy)), None);
        }
    }

    #[test]
    fn visitor_ip_uses_public_transport_only_without_forwarding_headers() {
        let peer = "8.8.8.8".parse().unwrap();
        let mut headers = HeaderMap::new();
        assert_eq!(
            visitor_public_ip(peer, &headers, None),
            Some("8.8.8.8".into())
        );
        headers.insert("x-forwarded-for", "1.1.1.1".parse().unwrap());
        assert_eq!(visitor_public_ip(peer, &headers, None), None);
    }

    async fn initialize_admin(state: &AppState) -> (String, String) {
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/auth/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let status = response_json(response).await;
        let response=router(state.clone()).oneshot(Request::builder().method("POST").uri("/api/auth/setup")
            .header(header::CONTENT_TYPE,"application/json").header(header::ORIGIN,"http://127.0.0.1:8080")
            .header(header::COOKIE,cookie).header("X-CSRF-Token",status["csrf_token"].as_str().unwrap())
            .body(Body::from(json!({"username":"admin","password":"example-test-password-please-change"}).to_string())).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body = response_json(response).await;
        (cookie, body["csrf_token"].as_str().unwrap().to_owned())
    }

    fn json_request(path: &str, body: &Value, token: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        builder.body(Body::from(body.to_string())).expect("request")
    }

    async fn response_json(response: Response) -> Value {
        let body = to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .expect("response body");
        serde_json::from_slice(&body).expect("JSON response")
    }

    fn snapshot() -> SystemSnapshot {
        SystemSnapshot {
            protocol_version: PROTOCOL_VERSION,
            sample_id: Uuid::new_v4().to_string(),
            collected_at_unix_ms: unix_time_ms().expect("time"),
            host_name: Some("route-test-node".to_owned()),
            agent_version: "0.1.0-test".to_owned(),
            operating_system: "Test Linux".to_owned(),
            kernel_version: "test".to_owned(),
            architecture: "x86_64".to_owned(),
            cpu_name: "Test CPU".to_owned(),
            cpu_cores: 2,
            virtualization: "kvm".to_owned(),
            region: "SG".to_owned(),
            group: "tests".to_owned(),
            uptime_seconds: 100,
            cpu_usage_percent: 12.5,
            load_one: 0.1,
            load_five: 0.2,
            load_fifteen: 0.3,
            memory_total_bytes: 1_024,
            memory_used_bytes: 512,
            swap_total_bytes: 1_024,
            swap_used_bytes: 128,
            disk_total_bytes: 4_096,
            disk_used_bytes: 1_024,
            network_receive_bytes_per_second: 20,
            network_transmit_bytes_per_second: 10,
            network_total_received_bytes: 200,
            network_total_transmitted_bytes: 100,
            process_count: None,
            tcp_connection_count: None,
            udp_connection_count: None,
            gpus: None,
        }
    }

    #[tokio::test]
    async fn local_traffic_correction_requires_admin_origin_csrf_and_fences_replay() {
        let (_directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        let now = unix_time_ms().unwrap();
        let token = state.storage.create_enrollment(600, now).unwrap();
        let node = state
            .storage
            .enroll(
                &EnrollmentRequest {
                    protocol_version: PROTOCOL_VERSION,
                    node_name: "traffic-fixture".into(),
                    agent_version: "test".into(),
                    region: String::new(),
                    group: String::new(),
                },
                &hash_token(&token.token),
                100,
                now,
            )
            .unwrap();
        state
            .storage
            .ingest(&hash_token(&node.agent_token), &snapshot(), now)
            .unwrap();
        let path = format!("/api/admin/nodes/{}/traffic-correction", node.node_id);
        let anonymous = router(state.clone())
            .oneshot(Request::builder().uri(&path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        let context = state
            .storage
            .traffic_correction_context(&node.node_id, now, 90)
            .unwrap();
        let input = json!({"baseline":context["baseline"],"used_up_bytes":"500","used_down_bytes":"800","reason":"Synthetic correction"});
        let request = |csrf: &str, origin: &str, input: &Value| {
            Request::builder()
                .method("POST")
                .uri(&path)
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, origin)
                .header("X-CSRF-Token", csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(input.to_string()))
                .unwrap()
        };
        for (token, origin) in [
            ("", "http://127.0.0.1:8080"),
            (csrf.as_str(), "https://example.invalid"),
        ] {
            let response = router(state.clone())
                .oneshot(request(token, origin, &input))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let mut forged = input.clone();
        forged["actor"] = json!("forged-administrator");
        let response = router(state.clone())
            .oneshot(request(&csrf, "http://127.0.0.1:8080", &forged))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let mut floating = input.clone();
        floating["used_up_bytes"] = json!(1.5);
        let response = router(state.clone())
            .oneshot(request(&csrf, "http://127.0.0.1:8080", &floating))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        for expected in [StatusCode::OK, StatusCode::CONFLICT] {
            let response = router(state.clone())
                .oneshot(request(&csrf, "http://127.0.0.1:8080", &input))
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
        let events = state.storage.audit_events(10).unwrap();
        let event = events
            .iter()
            .find(|event| event.action == "node.traffic.correct")
            .unwrap();
        let evidence: Value = serde_json::from_str(&event.subject).unwrap();
        assert_eq!(evidence["actor"], "admin");
    }

    async fn agent_post(state: &AppState, path: &str, token: &str, body: &Value) -> Response {
        router(state.clone())
            .oneshot(json_request(path, body, Some(token)))
            .await
            .unwrap()
    }

    const FULL_PATH: &str = "/api/v1/agents/snapshots";
    const COMPACT_PATH: &str = "/api/v1/agents/snapshots/compact";
    const UNKNOWN_TOKEN: &str = "unregistered-agent-token";

    #[tokio::test]
    async fn startup_compaction_drains_history_while_agents_report() {
        use std::io::Write;

        let mut interleaved = false;
        for node_count in [64, 128] {
            let baseline = startup_snapshot_load(node_count, false).await;
            let compacting = startup_snapshot_load(node_count, true).await;

            // Keep the measurements visible in the existing CI job on success, too.
            writeln!(
                std::io::stderr(),
                "{node_count} reporting nodes: compacted ACK p99={:?}, HTTP 503={}; \
                 backlog ACK p99={:?}, HTTP 503={}, before compaction finished: \
                 submitted={}, acknowledged={}",
                baseline.ack_p99,
                baseline.unavailable,
                compacting.ack_p99,
                compacting.unavailable,
                compacting.overlapping,
                compacting.acked_during_compaction,
            )
            .unwrap();
            assert_eq!(baseline.unavailable, 0, "baseline rejected a report");
            assert_eq!(compacting.unavailable, 0, "compaction rejected a report");
            interleaved |= compacting.acked_during_compaction > 0;
        }
        assert!(interleaved, "no report was acknowledged during compaction");
    }

    struct StartupSnapshotLoad {
        ack_p99: Option<Duration>,
        unavailable: usize,
        overlapping: usize,
        acked_during_compaction: usize,
    }

    fn seed_startup_history(
        state: &AppState,
        node_count: u32,
    ) -> (Vec<EnrollmentResponse>, u64, i64) {
        use senlun_protocol::{ProbeBatch, ProbeKind, ProbeResult};

        const MINUTE: u64 = 60_000;
        const HISTORY_MINUTES: u64 = 60;
        let now = unix_time_ms().unwrap();
        let first_minute = now / (5 * MINUTE) * (5 * MINUTE) - 24 * 60 * MINUTE;
        let enrollment = EnrollmentRequest {
            protocol_version: PROTOCOL_VERSION,
            node_name: "retention-load-test".into(),
            agent_version: "test".into(),
            region: "SG".into(),
            group: "tests".into(),
        };
        let nodes: Vec<_> = (0..node_count)
            .map(|_| {
                let secret = state.storage.create_enrollment(600, now).unwrap();
                state
                    .storage
                    .enroll(&enrollment, &hash_token(&secret.token), node_count, now)
                    .unwrap()
            })
            .collect();
        let mut probe = control::ProbeDefinition {
            id: String::new(),
            name: "retention load".into(),
            weight: 0,
            kind: ProbeKind::Tcp,
            target: "192.0.2.1:443".into(),
            interval_seconds: 60,
            timeout_seconds: 1,
            enabled: true,
            node_ids: Vec::new(),
        };
        state.storage.save_probe(&mut probe).unwrap();
        let mut db = state.storage.connection().unwrap();
        let tx = db.transaction().unwrap();
        let mut cached_tasks = None;
        for node in &nodes {
            for minute in 0..HISTORY_MINUTES {
                let at = first_minute + minute * MINUTE + 1_000;
                let host = crate::control_tests::sample(at, minute, minute * 2);
                Storage::ingest_snapshot_with_options(&tx, node.node_id.clone(), &host, at, None)
                    .unwrap();
                let probe_batch = ProbeBatch {
                    schema_version: 1,
                    results: vec![ProbeResult {
                        task_id: probe.id.clone(),
                        sample_id: Uuid::new_v4().to_string(),
                        collected_at_unix_ms: at,
                        latency_ms: Some(50.0),
                        success: true,
                        error: None,
                    }],
                };
                Storage::ingest_probes_with_tasks(
                    &tx,
                    &node.agent_token,
                    &probe_batch,
                    at,
                    &mut cached_tasks,
                )
                .unwrap();
            }
        }
        tx.commit().unwrap();
        let history_end = i64::try_from(first_minute + HISTORY_MINUTES * MINUTE).unwrap();
        (nodes, u64::from(node_count) * HISTORY_MINUTES, history_end)
    }

    async fn time_snapshot_report(app: Router, token: String) -> (Instant, Option<Duration>) {
        let request = json_request(FULL_PATH, &json!(snapshot()), Some(&token));
        let start = Instant::now();
        let response = app.oneshot(request).await.unwrap();
        let elapsed = start.elapsed();
        if response.status() == StatusCode::SERVICE_UNAVAILABLE {
            return (start, None);
        }
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["accepted"], true);
        (start, Some(elapsed))
    }

    async fn startup_snapshot_load(node_count: u32, backlog: bool) -> StartupSnapshotLoad {
        const REPORTS_PER_GROUP: usize = 64;
        let directory = tempfile::tempdir().unwrap();
        let mut config = ServiceConfig::with_database(directory.path().join("senlun.db"));
        config.max_nodes = node_count;
        config.max_database_bytes = 64 * 1024 * 1024;
        let state = AppState::open(&config).unwrap();
        let (nodes, samples, history_end) = seed_startup_history(&state, node_count);
        state.flush_monitoring(true).await.unwrap();
        if !backlog {
            state.maintain_retention().await.unwrap();
        }
        drop(state);

        let state = AppState::open(&config).unwrap();
        let query_count = |sql| {
            state
                .storage
                .connection()
                .unwrap()
                .query_row(sql, [history_end], |row| row.get::<_, i64>(0))
                .map(|count| u64::try_from(count).unwrap())
                .unwrap()
        };
        assert_eq!(
            query_count(
                "SELECT coalesce(sum(samples),0) FROM metrics.snapshot_minutes WHERE bucket_ms<?1",
            ),
            if backlog { samples } else { 0 },
        );
        assert_eq!(
            query_count(
                "SELECT coalesce(sum(samples),0) FROM metrics.probe_minutes WHERE bucket_ms<?1",
            ),
            if backlog { samples } else { 0 },
        );

        let mut nodes = nodes.into_iter();
        let app = router(state.clone());
        let reports = async {
            let mut responses = Vec::with_capacity(nodes.len());
            while let Some(first) = nodes.next() {
                // Send full batches without overfilling the bounded queue before
                // its worker has been scheduled, even on a slow CI runner.
                let mut requests = tokio::task::JoinSet::new();
                for node in nodes.by_ref().take(REPORTS_PER_GROUP - 1) {
                    requests.spawn(time_snapshot_report(app.clone(), node.agent_token));
                }
                responses.push(time_snapshot_report(app.clone(), first.agent_token).await);
                responses.extend(requests.join_all().await);
            }
            responses
        };
        let compaction = async {
            state.compact_retained_history().await.unwrap();
            Instant::now()
        };
        // Start the same compaction pass used by retention before sending the first
        // report, after AppState::open has already performed its startup prune.
        let (finished, reports) = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(biased; compaction, reports)
        })
        .await
        .expect("startup compaction and ingestion should both finish");

        let mut acks: Vec<_> = reports.iter().filter_map(|(_, ack)| *ack).collect();
        acks.sort_unstable();
        let count = acks.len();
        let p99 = (count * 99).div_ceil(100).checked_sub(1);
        let stored = query_count("SELECT count(*) FROM hot.snapshots WHERE received_at_ms>=?1");
        assert_eq!(stored, u64::try_from(count).unwrap());
        for (minutes, rollups) in [
            (
                "SELECT count(*) FROM metrics.snapshot_minutes WHERE bucket_ms<?1",
                "SELECT coalesce(sum(samples),0) FROM metrics.snapshot_rollups WHERE bucket_ms<?1",
            ),
            (
                "SELECT count(*) FROM metrics.probe_minutes WHERE bucket_ms<?1",
                "SELECT coalesce(sum(samples),0) FROM metrics.probe_rollups WHERE bucket_ms<?1",
            ),
        ] {
            assert_eq!(query_count(minutes), 0);
            assert_eq!(query_count(rollups), samples);
        }
        StartupSnapshotLoad {
            ack_p99: p99.map(|index| acks[index]),
            unavailable: reports.len() - count,
            overlapping: reports
                .iter()
                .filter(|(start, _)| *start < finished)
                .count(),
            acked_during_compaction: reports
                .iter()
                .filter(|(start, ack)| ack.is_some_and(|elapsed| *start + elapsed < finished))
                .count(),
        }
    }

    #[tokio::test]
    async fn full_and_compact_reject_invalid_metrics_before_queueing() {
        let (_directory, state) = test_state();
        let app = router(state.clone());
        let sample = snapshot();
        let full = json!(sample);
        let compact = json!(sample.into_compact("a".repeat(64)));
        let excessive_vram = json!([{"name":"GPU","memory_total_bytes":1,"memory_used_bytes":2}]);
        let overflow = json!([{"name":"GPU","memory_total_bytes":u64::MAX}]);
        for (field, invalid) in [
            ("protocol_version", json!(0)),
            ("sample_id", json!("invalid")),
            ("collected_at_unix_ms", json!(u64::MAX)),
            ("uptime_seconds", json!(u64::MAX)),
            ("cpu_usage_percent", json!(100.1)),
            ("load_one", json!(-1.0)),
            ("load_five", json!(-1.0)),
            ("load_fifteen", json!(-1.0)),
            ("memory_used_bytes", json!(1025)),
            ("swap_used_bytes", json!(1025)),
            ("disk_used_bytes", json!(4097)),
            ("network_receive_bytes_per_second", json!(u64::MAX)),
            ("network_transmit_bytes_per_second", json!(u64::MAX)),
            ("network_total_received_bytes", json!(u64::MAX)),
            ("network_total_transmitted_bytes", json!(u64::MAX)),
            ("process_count", json!(10_000_001)),
            ("tcp_connection_count", json!(10_000_001)),
            ("udp_connection_count", json!(10_000_001)),
            ("gpus", json!(vec![json!({"name":"GPU"}); 17])),
            ("gpus", json!([{"name":"bad\nname"}])),
            ("gpus", json!([{"name":"GPU","usage_percent":101}])),
            ("gpus", json!([{"name":"GPU","temperature_celsius":251}])),
            ("gpus", overflow),
            ("gpus", excessive_vram),
        ] {
            for (path, template) in [(FULL_PATH, &full), (COMPACT_PATH, &compact)] {
                let mut body = template.clone();
                body[field].clone_from(&invalid);
                let request = json_request(path, &body, Some(UNKNOWN_TOKEN));
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path} {field}");
            }
        }
        assert!(state.ingest.get().is_none());
    }

    #[tokio::test]
    async fn compact_rejects_malformed_profile_hash_before_queueing() {
        let (_directory, state) = test_state();
        let mut compact = snapshot().into_compact(String::new());
        for hash in [
            "a".repeat(63),
            "b".repeat(65),
            "A".repeat(64),
            "g".repeat(64),
            "é".repeat(32),
        ] {
            compact.host_profile_hash = hash;
            let response = agent_post(&state, COMPACT_PATH, UNKNOWN_TOKEN, &json!(compact)).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        assert!(state.ingest.get().is_none());
    }

    #[tokio::test]
    async fn replayed_full_snapshot_does_not_confirm_or_restore_an_old_profile() {
        let (_directory, state) = test_state();
        let node = control_tests::enroll_node(&state.storage);
        let token = &node.agent_token;
        let first = snapshot();
        let mut current = first.clone();
        current.sample_id = Uuid::new_v4().to_string();
        current.kernel_version = "updated".into();
        current.network_total_transmitted_bytes += 42;
        current.network_total_received_bytes += 67;

        for sample in [&first, &current] {
            let response = agent_post(&state, FULL_PATH, token, &json!(sample)).await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = response_json(response).await;
            assert_eq!(body["accepted"], true);
            let hash = sample.host_profile().unwrap().hash();
            assert_eq!(body["host_profile_hash"], hash);
        }
        let replay = agent_post(&state, FULL_PATH, token, &json!(first)).await;
        assert_eq!(replay.status(), StatusCode::OK);
        let body = response_json(replay).await;
        assert_eq!(body["accepted"], true);
        assert!(body.get("host_profile_hash").is_none());

        let db = state.storage.connection().unwrap();
        let (kernel, latest, count): (String, String, i64) = db
            .query_row(
                "SELECT kernel_version,last_sample_id,(SELECT count(*) FROM snapshots)
                 FROM nodes JOIN node_state ON node_state.node_id=nodes.id",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(kernel, current.kernel_version);
        assert_eq!(latest, current.sample_id);
        assert_eq!(count, 2);
        let ledger: (i64, i64, i64, i64) = db
            .query_row(
                "SELECT used_up,used_down,raw_up,raw_down FROM traffic_periods",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(ledger, (42, 67, 142, 267));
    }

    #[tokio::test]
    async fn compact_upload_checks_persisted_profile_before_deduplication() {
        let (_directory, state) = test_state();
        let node = control_tests::enroll_node(&state.storage);
        let token = &node.agent_token;
        let mut full = snapshot();
        let hash = full.host_profile().unwrap().hash();
        let accepted = agent_post(&state, FULL_PATH, token, &json!(full)).await;
        assert_eq!(accepted.status(), StatusCode::OK);
        assert_eq!(response_json(accepted).await["host_profile_hash"], hash);

        full.sample_id = Uuid::new_v4().to_string();
        full.network_total_transmitted_bytes += 42;
        let mut compact = full.clone().into_compact(hash.clone());
        let first = json!(compact);
        compact.sample_id = Uuid::new_v4().to_string();
        let next = json!(compact);
        for body in [&first, &next, &first] {
            let accepted = agent_post(&state, COMPACT_PATH, token, body).await;
            assert_eq!(accepted.status(), StatusCode::OK);
            assert_eq!(response_json(accepted).await["host_profile_hash"], hash);
        }
        full.region = "HK".into();
        full.sample_id = Uuid::new_v4().to_string();
        let updated = agent_post(&state, FULL_PATH, token, &json!(full)).await;
        assert_eq!(updated.status(), StatusCode::OK);
        assert_eq!(
            response_json(updated).await["host_profile_hash"],
            full.host_profile().unwrap().hash()
        );
        let rejected = agent_post(&state, COMPACT_PATH, token, &json!(compact)).await;
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        let db = state.storage.connection().unwrap();
        let latest: String = db
            .query_row("SELECT last_sample_id FROM node_state", [], |r| r.get(0))
            .unwrap();
        assert_eq!(latest, full.sample_id);
        drop(db);
        let admin = state.storage.admin_state().unwrap();
        assert_eq!(admin["nodes"][0]["traffic_used_up"], 42);
        state
            .storage
            .flush_monitoring(unix_time_ms().unwrap(), true)
            .unwrap();
        let db = state.storage.connection().unwrap();
        let sql = "SELECT sum(samples) FROM snapshot_minutes";
        let points: i64 = db.query_row(sql, [], |r| r.get(0)).unwrap();
        assert_eq!(points, 4);
    }

    fn queue_check(storage: &Storage, node: &str, table: &str, id: &str, running: bool) {
        let sql = format!(
            "INSERT INTO {table}(node_id,family,id,address,state,created_at_ms,expires_at_ms)
             VALUES(?1,4,?2,'1.1.1.1',?3,1,?4)"
        );
        let state = if running { "running" } else { "pending" };
        storage
            .connection()
            .unwrap()
            .execute(&sql, rusqlite::params![node, id, state, i64::MAX])
            .unwrap();
    }

    #[tokio::test]
    async fn combined_claim_is_atomic_and_preserves_independent_leases() {
        let (_directory, state) = test_state();
        let node = control_tests::enroll_node(&state.storage);
        for table in ["return_route_checks", "ip_unlock_checks"] {
            queue_check(&state.storage, &node.node_id, table, table, false);
        }
        let claim = json!({"schema_version":1,"agent_version":"test","available":true});
        let path = "/api/v1/agents/tasks/claim";
        let token = &node.agent_token;
        let invalid = json!({"schema_version":0,"agent_version":"test","available":true});
        let invalid_request = json!({"return_routes":claim,"ip_unlock":invalid});
        for bad in [json!({}), invalid_request] {
            let response = agent_post(&state, path, token, &bad).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let request = json!({"return_routes":claim,"ip_unlock":claim});
        let response = agent_post(&state, path, token, &request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let batch: senlun_protocol::AgentTaskBatch =
            serde_json::from_value(response_json(response).await).unwrap();
        let route = batch.return_route.unwrap();
        let unlock = batch.ip_unlock.unwrap();
        assert_eq!(route.id, "return_route_checks");
        assert_eq!(unlock.id, "ip_unlock_checks");
        assert_eq!(
            route.expires_at_unix_ms - senlun_protocol::RETURN_ROUTE_LEASE_MS,
            unlock.expires_at_unix_ms - senlun_protocol::IP_UNLOCK_LEASE_MS
        );
        state
            .storage
            .connection()
            .unwrap()
            .execute_batch(
                "UPDATE return_route_checks SET state='pending';
                 UPDATE ip_unlock_checks SET state='pending';",
            )
            .unwrap();
        let response = agent_post(&state, path, token, &json!({"ip_unlock":claim})).await;
        let only_unlock = response_json(response).await;
        assert!(only_unlock.get("return_route").is_none());
        assert_eq!(only_unlock["ip_unlock"]["id"], "ip_unlock_checks");
        let legacy = agent_post(&state, "/api/v1/agents/return-routes/claim", token, &claim).await;
        assert_eq!(response_json(legacy).await["id"], "return_route_checks");
    }

    #[tokio::test]
    async fn combined_claim_observes_separate_running_limits() {
        let (_directory, state) = test_state();
        let node = control_tests::enroll_node(&state.storage);
        for table in ["return_route_checks", "ip_unlock_checks"] {
            queue_check(&state.storage, &node.node_id, table, table, false);
        }
        for _ in 0..4 {
            let busy = control_tests::enroll_node(&state.storage).node_id;
            queue_check(&state.storage, &busy, "ip_unlock_checks", &busy, true);
        }
        let claim = json!({"schema_version":1,"agent_version":"test","available":true});
        let request = json!({"return_routes":claim,"ip_unlock":claim});
        let path = "/api/v1/agents/tasks/claim";
        let response = agent_post(&state, path, &node.agent_token, &request).await;
        let batch = response_json(response).await;
        assert_eq!(batch["return_route"]["id"], "return_route_checks");
        assert!(batch.get("ip_unlock").is_none());
        let busy = control_tests::enroll_node(&state.storage).node_id;
        queue_check(&state.storage, &busy, "return_route_checks", &busy, true);
        let waiting = control_tests::enroll_node(&state.storage);
        queue_check(
            &state.storage,
            &waiting.node_id,
            "return_route_checks",
            "waiting",
            false,
        );
        let response = agent_post(&state, path, &waiting.agent_token, &request).await;
        assert_eq!(response_json(response).await, json!({}));
    }

    #[tokio::test]
    async fn enrollment_ingestion_and_read_routes_work_together() {
        let (_directory, state) = test_state();
        let (cookie, _) = initialize_admin(&state).await;
        let secret = state
            .database(|storage| storage.create_enrollment(600, unix_time_ms()?))
            .await
            .expect("enrollment secret");
        let enrollment_request = json_request(
            "/api/v1/agents/enroll",
            &json!({
                "protocol_version": PROTOCOL_VERSION,
                "node_name": "route-test-node",
                "agent_version": "0.1.0-test",
                "region": "SG",
                "group": "tests"
            }),
            Some(&secret.token),
        );
        let enrollment_response = router(state.clone())
            .oneshot(enrollment_request)
            .await
            .expect("enrollment response");
        assert_eq!(enrollment_response.status(), StatusCode::OK);
        assert_eq!(
            enrollment_response.headers().get(header::CACHE_CONTROL),
            Some(&HeaderValue::from_static("no-store"))
        );
        let enrolled: EnrollmentResponse =
            serde_json::from_value(response_json(enrollment_response).await)
                .expect("enrollment payload");

        let snapshot_request = json_request(
            "/api/v1/agents/snapshots",
            &serde_json::to_value(snapshot()).expect("snapshot JSON"),
            Some(&enrolled.agent_token),
        );
        let snapshot_response = router(state.clone())
            .oneshot(snapshot_request)
            .await
            .expect("snapshot response");
        assert_eq!(snapshot_response.status(), StatusCode::OK);

        let nodes_response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/v1/nodes?limit=1")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .expect("nodes request"),
            )
            .await
            .expect("nodes response");
        assert_eq!(nodes_response.status(), StatusCode::OK);
        let nodes = response_json(nodes_response).await;
        assert_eq!(nodes["total"], 1);
        assert_eq!(nodes["nodes"][0]["client"]["id"], enrolled.node_id);

        let history_response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/nodes/{}/history?hours=1&limit=10",
                        enrolled.node_id
                    ))
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .expect("history request"),
            )
            .await
            .expect("history response");
        assert_eq!(history_response.status(), StatusCode::OK);
        let history = response_json(history_response).await;
        assert_eq!(history["records"].as_array().map(Vec::len), Some(1));
        assert_eq!(history["coverage"]["source_points"], 1);
        for method in ["common:getRecords", "common:getNodeRecentStatus"] {
            let response = router(state.clone())
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/rpc2")
                        .header(header::COOKIE, &cookie)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"jsonrpc":"2.0","id":1,"method":method,
                                "params":{"uuid":enrolled.node_id,"type":"ping","hours":1}})
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let result = response_json(response).await;
            assert!(result.get("error").is_none());
            assert_eq!(result["result"]["count"], 0);
            assert_eq!(result["result"]["records"], json!([]));
            assert!(result["result"]["summary"].is_array());
        }
    }

    #[tokio::test]
    async fn public_settings_and_dashboard_follow_active_theme() {
        let (_directory, state) = test_state();
        let public = public_settings_data(&state).await.unwrap();
        assert_eq!(public["theme"], "emerald");
        assert_eq!(public["theme_settings"]["rpcTransportMode"], "http");
        let config = dashboard_probe_config(&state).await.unwrap();
        assert_eq!((config.hours, config.row_count), (1, 6));

        state
            .themes
            .install(&synthetic_theme_zip("alpha", "Alpha"))
            .unwrap();
        let saved = json!({"homePingHistoryHours": 3, "homePingRowCount": 2});
        state.themes.save_settings("alpha", &saved).unwrap();
        state.themes.activate("alpha").unwrap();
        let public = public_settings_data(&state).await.unwrap();
        assert_eq!(public["theme"], "alpha");
        assert_eq!(public["theme_settings"]["title"], "Default Alpha");
        assert_eq!(public["theme_settings"]["homePingRowCount"], 2);
        let config = dashboard_probe_config(&state).await.unwrap();
        assert_eq!((config.hours, config.row_count), (3, 2));
    }

    #[tokio::test]
    async fn public_settings_report_explicit_oauth_configuration() {
        let (directory, mut state) = test_state();
        let disabled = public_settings_data(&state).await.unwrap();
        assert_eq!(disabled["oauth_enable"], false);
        assert!(disabled["oauth_provider"].is_null());
        state.auth = auth::AuthState::new(
            &directory.path().join("senlun.db"),
            AuthConfig {
                github: Some(GithubOAuthConfig {
                    client_id: "test-client-id".to_owned(),
                    client_secret: "test-client-secret".to_owned(),
                    allowed_user_id: 123,
                }),
                ..AuthConfig::default()
            },
            64 * 1024 * 1024,
        )
        .unwrap();
        let enabled = public_settings_data(&state).await.unwrap();
        assert_eq!(enabled["oauth_enable"], true);
        assert_eq!(enabled["oauth_provider"], "github");
    }

    #[tokio::test]
    async fn all_monitoring_reads_fail_closed_and_admin_requires_csrf() {
        let (_directory, state) = test_state();
        for path in [
            "/api/v1/nodes",
            "/api/nodes",
            "/api/task/ping",
            "/api/records/ping?uuid=00000000-0000-0000-0000-000000000000",
            "/api/records/load?uuid=00000000-0000-0000-0000-000000000000",
            "/api/v1/nodes/00000000-0000-0000-0000-000000000000/probes",
            "/api/admin/state",
        ] {
            let response = router(state.clone())
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
        let retired_comparison = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/v1/probes/comparison?task_id=example&hours=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(retired_comparison.status(), StatusCode::NOT_FOUND);
        let (cookie, csrf) = initialize_admin(&state).await;
        let body =
            json!({"site_name":"Senlun Test","private_site":false,"agent_interval_seconds":1})
                .to_string();
        let missing = router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/settings")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::FORBIDDEN);
        let valid = router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/settings")
                    .header(header::COOKIE, &cookie)
                    .header(header::ORIGIN, "http://127.0.0.1:8080")
                    .header("X-CSRF-Token", csrf)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(valid.status(), StatusCode::OK);
        let public = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/v1/nodes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(public.status(), StatusCode::OK);
        let admin = router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/admin/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(admin.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn ip_info_is_admin_only_disabled_by_default_and_refresh_requires_csrf() {
        let (_directory, state) = test_state();
        let (cookie, _) = initialize_admin(&state).await;
        let mut settings = state.storage.settings().unwrap();
        settings.private_site = false;
        state.storage.save_settings(&settings).unwrap();
        for path in [
            "/api/public/ip-info/v1/status",
            "/api/public/ip-info/v1/lookup",
            "/api/public/ip-info/v1/latency",
            "/api/admin/ip-info/v1/status",
        ] {
            let response = router(state.clone())
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/public/ip-info/v1/status")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response_json(response).await["data"]["available"], false);
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/ip-info/v1/refresh")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        for ip in ["127.0.0.1", "1.1.1.1"] {
            let path = format!(
                "/api/public/ip-info/v1/lookup?uuid={}&ip={ip}",
                Uuid::new_v4()
            );
            let response = router(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .header(header::COOKIE, &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
    }

    #[tokio::test]
    async fn ip_info_addresses_are_bound_and_never_exposed_to_visitors() {
        let (_directory, state) = test_state();
        let (cookie, _) = initialize_admin(&state).await;
        let mut settings = state.storage.settings().unwrap();
        settings.private_site = false;
        settings.ip_info_enabled = true;
        state.storage.save_settings(&settings).unwrap();
        let secret = state
            .storage
            .create_enrollment(600, unix_time_ms().unwrap())
            .unwrap();
        let response = router(state.clone()).oneshot(json_request("/api/v1/agents/enroll", &json!({
            "protocol_version": PROTOCOL_VERSION,"node_name":"IP QA","agent_version":"test","region":"SG","group":""
        }),Some(&secret.token))).await.unwrap();
        let enrolled: EnrollmentResponse =
            serde_json::from_value(response_json(response).await).unwrap();
        let node = state.storage.admin_state().unwrap()["nodes"][0].clone();
        let mut node = node.as_object().unwrap().clone();
        for key in [
            "disabled",
            "traffic_used_up",
            "traffic_used_down",
            "selected_traffic",
            "traffic_next_reset_unix_ms",
        ] {
            node.remove(key);
        }
        let mut options: control::NodeOptions = serde_json::from_value(json!(node)).unwrap();
        options.ipv4 = "1.1.1.1".into();
        state
            .storage
            .save_node_options(&enrolled.node_id, &mut options)
            .unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        let private = ip_info::projected_client(&state, &headers, &enrolled.node_id)
            .await
            .unwrap();
        assert_eq!(private["ipv4"], "1.1.1.1");
        let public =
            ip_info::projected_client(&state, &axum::http::HeaderMap::new(), &enrolled.node_id)
                .await
                .unwrap();
        assert!(public.get("ipv4").is_none());
        options.ipv4 = "127.0.0.1".into();
        assert!(
            state
                .storage
                .save_node_options(&enrolled.node_id, &mut options)
                .is_err()
        );
        let path = format!(
            "/api/public/ip-info/v1/lookup?uuid={}&ip=8.8.8.8",
            enrolled.node_id
        );
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let path = format!(
            "/api/public/ip-info/v1/lookup?uuid={}&ip=1.1.1.1",
            Uuid::new_v4()
        );
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn authenticated_theme_install_accepts_a_zip_above_default_request_limit() {
        use std::io::{Cursor, Write};
        use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

        let (_directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file("komari-theme.json", options).unwrap();
        writer
            .write_all(br#"{"name":"Test","short":"test","version":"1"}"#)
            .unwrap();
        writer.start_file("dist/index.html", options).unwrap();
        writer.write_all(b"<html>Test</html>").unwrap();
        writer.start_file("dist/assets/large.js", options).unwrap();
        writer.write_all(&vec![b'x'; 70 * 1024]).unwrap();
        let archive = writer.finish().unwrap().into_inner();
        assert!(archive.len() > MAX_REQUEST_BYTES);
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/theme/install")
                    .header(header::COOKIE, &cookie)
                    .header(header::ORIGIN, "http://127.0.0.1:8080")
                    .header("X-CSRF-Token", csrf)
                    .header(header::CONTENT_TYPE, "application/zip")
                    .body(Body::from(archive))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(state.themes.list().unwrap().themes.len(), 2);
        state.themes.activate("test").unwrap();
        let homepage = router(state.clone())
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(homepage.status(), StatusCode::OK);
        let body = to_bytes(homepage.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"<html>Test</html>");
        let login_page = router(state)
            .oneshot(
                Request::builder()
                    .uri("/login")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_page.status(), StatusCode::OK);
        let body = to_bytes(login_page.into_body(), 8 * 1024).await.unwrap();
        assert_ne!(&body[..], b"<html>Test</html>");
    }

    fn synthetic_theme_zip(short: &str, name: &str) -> Vec<u8> {
        use std::io::{Cursor, Write};
        use zip::{ZipWriter, write::SimpleFileOptions};

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        let manifest = json!({
            "name": name,
            "short": short,
            "version": "1.0.0",
            "configuration": {
                "type": "managed",
                "data": [{"key": "title", "default": format!("Default {name}")}]
            }
        });
        writer.start_file("komari-theme.json", options).unwrap();
        writer.write_all(manifest.to_string().as_bytes()).unwrap();
        writer.start_file("dist/index.html", options).unwrap();
        writer
            .write_all(format!("<html>{name}</html>").as_bytes())
            .unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn delete_req(
        cookie_hdr: Option<&str>,
        origin_hdr: Option<&str>,
        csrf_hdr: Option<&str>,
        body: String,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/admin/theme/delete")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(value) = cookie_hdr {
            builder = builder.header(header::COOKIE, value);
        }
        if let Some(value) = origin_hdr {
            builder = builder.header(header::ORIGIN, value);
        }
        if let Some(value) = csrf_hdr {
            builder = builder.header("X-CSRF-Token", value);
        }
        builder.body(Body::from(body)).unwrap()
    }

    fn admin_delete(cookie: &str, csrf: &str, body: String) -> Request<Body> {
        delete_req(
            Some(cookie),
            Some("http://127.0.0.1:8080"),
            Some(csrf),
            body,
        )
    }

    #[tokio::test]
    async fn admin_theme_delete_enforces_auth_csrf_and_input_validation() {
        let (_directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        let origin = "http://127.0.0.1:8080";
        let beta = synthetic_theme_zip("beta", "Beta");
        state.themes.install(&beta).unwrap();

        let beta_body = json!({"theme": "beta"}).to_string();
        let req = delete_req(None, Some(origin), None, beta_body.clone());
        let anonymous = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

        for (origin_hdr, csrf_hdr) in [
            (Some(origin), None),
            (Some("https://example.invalid"), Some(csrf.as_str())),
        ] {
            let body = beta_body.clone();
            let req = delete_req(Some(&cookie), origin_hdr, csrf_hdr, body);
            let rejected = router(state.clone()).oneshot(req).await.unwrap();
            assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
        }

        let extra = json!({"theme": "beta", "force": true}).to_string();
        let req = admin_delete(&cookie, &csrf, extra);
        let unknown_field = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(unknown_field.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let oversized = json!({"theme": "x".repeat(5 * 1024)}).to_string();
        let req = admin_delete(&cookie, &csrf, oversized);
        let too_large = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);

        for bad_short in ["emerald", "Emerald", "active", "../escape", ".delete-1", ""] {
            let body = json!({"theme": bad_short}).to_string();
            let req = admin_delete(&cookie, &csrf, body);
            let response = router(state.clone()).oneshot(req).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad_short}");
        }

        let missing_body = json!({"theme": "nonexistent"}).to_string();
        let req = admin_delete(&cookie, &csrf, missing_body);
        let missing = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn admin_theme_delete_protects_active_switches_deletes_and_audits() {
        let (_directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        let before = state.storage.settings().unwrap();
        let origin = "http://127.0.0.1:8080";
        let alpha = synthetic_theme_zip("alpha", "Alpha");
        let beta = synthetic_theme_zip("beta", "Beta");
        state.themes.install(&alpha).unwrap();
        state.themes.install(&beta).unwrap();
        let alpha_settings = json!({"title": "Custom Alpha"});
        let beta_settings = json!({"title": "Custom Beta"});
        state
            .themes
            .save_settings("alpha", &alpha_settings)
            .unwrap();
        state.themes.save_settings("beta", &beta_settings).unwrap();
        state.themes.activate("alpha").unwrap();

        let alpha_body = json!({"theme": "alpha"}).to_string();
        let beta_body = json!({"theme": "beta"}).to_string();
        let req = admin_delete(&cookie, &csrf, alpha_body.clone());
        let active_conflict = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(active_conflict.status(), StatusCode::CONFLICT);
        assert_eq!(state.themes.active(), "alpha");

        let req = admin_delete(&cookie, &csrf, beta_body);
        let delete_beta = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(delete_beta.status(), StatusCode::OK);
        let expected_beta = json!({"status": "success", "message": "", "data": {"theme": "beta"}});
        assert_eq!(response_json(delete_beta).await, expected_beta);
        assert_eq!(state.themes.active(), "alpha");
        assert_eq!(state.themes.settings()["title"], "Custom Alpha");

        let switch_req = Request::builder()
            .method("POST")
            .uri("/api/admin/theme/set")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, origin)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"theme": "emerald"}).to_string()))
            .unwrap();
        let switch_emerald = router(state.clone()).oneshot(switch_req).await.unwrap();
        assert_eq!(switch_emerald.status(), StatusCode::OK);

        let req = admin_delete(&cookie, &csrf, alpha_body.clone());
        let delete_alpha = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(delete_alpha.status(), StatusCode::OK);

        let req = admin_delete(&cookie, &csrf, alpha_body);
        let repeat_alpha = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(repeat_alpha.status(), StatusCode::NOT_FOUND);

        let list_req = Request::builder()
            .uri("/api/admin/theme/list")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap();
        let list_response = router(state.clone()).oneshot(list_req).await.unwrap();
        assert_eq!(list_response.status(), StatusCode::OK);
        let listing = response_json(list_response).await;
        assert_eq!(listing["data"]["active"], "emerald");
        assert_eq!(listing["data"]["themes"].as_array().map(Vec::len), Some(1));
        assert_eq!(listing["data"]["themes"][0]["short"], "emerald");

        let events = state.storage.audit_events(20).unwrap();
        let deleted_subjects: Vec<&str> = events
            .iter()
            .filter(|event| event.action == "theme.delete")
            .map(|event| event.subject.as_str())
            .collect();
        assert_eq!(deleted_subjects, vec!["alpha", "beta"]);
        let after = state.storage.settings().unwrap();
        assert_eq!(after.site_name, before.site_name);
        assert_eq!(after.private_site, before.private_site);
    }

    struct MutationLockHold {
        release: Option<std::sync::mpsc::SyncSender<()>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl MutationLockHold {
        async fn acquire(themes: Arc<themes::ThemeStore>) -> Self {
            let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
            let task = tokio::task::spawn_blocking(move || {
                let _guard = themes.lock_mutations_for_test();
                let _ = locked_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            });
            locked_rx.await.unwrap();
            Self {
                release: Some(release_tx),
                task,
            }
        }

        async fn release(mut self) {
            if let Some(release) = self.release.take() {
                let _ = release.send(());
            }
            self.task.await.unwrap();
        }
    }

    async fn wait_for_condition(mut condition: impl FnMut() -> bool, message: &str) {
        for _ in 0..400 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{message}");
    }

    #[tokio::test]
    async fn cancelled_theme_delete_completes_audit_without_holding_theme_lock_across_database() {
        let (directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        for short in ["cancel-mid-delete", "cancel-mid-audit"] {
            let archive = synthetic_theme_zip(short, short);
            state.themes.install(&archive).unwrap();
        }
        let permits = state.themes.delete_permits_for_test();
        let max_permits = themes::ThemeStore::max_in_flight_deletes_for_test();

        // Cancel while filesystem deletion is blocked on the theme mutation lock.
        let hold = MutationLockHold::acquire(Arc::clone(&state.themes)).await;
        let first_body = json!({"theme": "cancel-mid-delete"}).to_string();
        let req = admin_delete(&cookie, &csrf, first_body);
        let first_req = tokio::spawn(router(state.clone()).oneshot(req));
        wait_for_condition(
            || permits.available_permits() < max_permits,
            "first theme deletion did not enter permit gate",
        )
        .await;
        first_req.abort();
        assert!(first_req.await.unwrap_err().is_cancelled());
        assert!(!state.session_gate.write_available());
        hold.release().await;
        wait_for_condition(
            || permits.available_permits() == max_permits && state.session_gate.write_available(),
            "detached first theme deletion did not finish",
        )
        .await;
        assert!(!state.themes.installed("cancel-mid-delete"));

        // Cancel after filesystem deletion completes while waiting on the SQLite permit.
        let hold = MutationLockHold::acquire(Arc::clone(&state.themes)).await;
        let second_body = json!({"theme": "cancel-mid-audit"}).to_string();
        let req = admin_delete(&cookie, &csrf, second_body);
        let second_req = tokio::spawn(router(state.clone()).oneshot(req));
        wait_for_condition(
            || permits.available_permits() < max_permits,
            "second theme deletion did not enter permit gate",
        )
        .await;
        let db_guard = Arc::clone(&state.database_permit)
            .acquire_owned()
            .await
            .unwrap();
        hold.release().await;
        let audit_dir = directory.path().join("themes").join("cancel-mid-audit");
        wait_for_condition(
            || !audit_dir.exists() && state.themes.mutation_lock_available(),
            "theme mutation lock was not released before waiting on SQLite",
        )
        .await;
        assert_eq!(permits.available_permits(), max_permits - 1);
        second_req.abort();
        assert!(second_req.await.unwrap_err().is_cancelled());
        assert!(!state.session_gate.write_available());
        assert!(state.themes.mutation_lock_available());
        drop(db_guard);
        wait_for_condition(
            || permits.available_permits() == max_permits && state.session_gate.write_available(),
            "detached audit task did not complete after database permit release",
        )
        .await;
        assert!(!state.themes.installed("cancel-mid-audit"));

        let events = state.storage.audit_events(20).unwrap();
        let deleted: Vec<&str> = events
            .iter()
            .filter(|event| event.action == "theme.delete")
            .map(|event| event.subject.as_str())
            .collect();
        assert!(deleted.contains(&"cancel-mid-delete"));
        assert!(deleted.contains(&"cancel-mid-audit"));
    }

    #[tokio::test]
    async fn theme_delete_enforces_bounded_in_flight_permit_gate() {
        let (_directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        let archive = synthetic_theme_zip("busy-del", "Busy");
        state.themes.install(&archive).unwrap();

        let permits = state.themes.delete_permits_for_test();
        let mut held = Vec::new();
        for _ in 0..themes::ThemeStore::max_in_flight_deletes_for_test() {
            held.push(Arc::clone(&permits).try_acquire_owned().unwrap());
        }

        let body = json!({"theme": "busy-del"}).to_string();
        let req = admin_delete(&cookie, &csrf, body.clone());
        let rejected = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(state.themes.installed("busy-del"));
        let events = state.storage.audit_events(20).unwrap();
        assert!(events.iter().all(|event| event.action != "theme.delete"));

        drop(held);
        let req = admin_delete(&cookie, &csrf, body);
        let accepted = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(accepted.status(), StatusCode::OK);
        assert!(!state.themes.installed("busy-del"));
        let events = state.storage.audit_events(20).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.action == "theme.delete" && event.subject == "busy-del")
        );
    }

    #[tokio::test]
    async fn theme_routes_enforce_body_limits_and_fail_closed_on_corrupt_listing() {
        let (directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        let origin = "http://127.0.0.1:8080";
        let alpha = synthetic_theme_zip("alpha", "Alpha");
        state.themes.install(&alpha).unwrap();

        let admin_post = |uri: &str, body: String| {
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, origin)
                .header("X-CSRF-Token", &csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap()
        };

        let oversized_set = json!({"theme": "a".repeat(MAX_REQUEST_BYTES)}).to_string();
        let req = admin_post("/api/admin/theme/set", oversized_set);
        let set_too_large = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(set_too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let oversized_settings = json!({"pad": "a".repeat(MAX_REQUEST_BYTES)}).to_string();
        let req = admin_post("/api/admin/theme/settings?theme=alpha", oversized_settings);
        let settings_too_large = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(settings_too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let over_business = json!({"pad": "a".repeat(17 * 1024)}).to_string();
        let req = admin_post("/api/admin/theme/settings?theme=alpha", over_business);
        let settings_over_16k = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(settings_over_16k.status(), StatusCode::BAD_REQUEST);

        let padded_valid = format!("{}{{\"title\":\"Padded\"}}", " ".repeat(20 * 1024));
        let req = admin_post("/api/admin/theme/settings?theme=alpha", padded_valid);
        let settings_ok = router(state.clone()).oneshot(req).await.unwrap();
        assert_eq!(settings_ok.status(), StatusCode::OK);
        state.themes.activate("alpha").unwrap();
        assert_eq!(state.themes.settings()["title"], "Padded");

        let corrupt_dir = directory.path().join("themes").join("corrupt");
        std::fs::create_dir_all(corrupt_dir.join("dist")).unwrap();
        std::fs::write(corrupt_dir.join("komari-theme.json"), b"{bad").unwrap();

        let list_req = || {
            Request::builder()
                .uri("/api/admin/theme/list")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap()
        };
        let list_failed = router(state.clone()).oneshot(list_req()).await.unwrap();
        assert_eq!(list_failed.status(), StatusCode::SERVICE_UNAVAILABLE);

        std::fs::remove_dir_all(&corrupt_dir).unwrap();
        let list_ok = router(state.clone()).oneshot(list_req()).await.unwrap();
        assert_eq!(list_ok.status(), StatusCode::OK);
        let listing = response_json(list_ok).await;
        assert_eq!(listing["data"]["active"], "alpha");
        assert_eq!(listing["data"]["themes"].as_array().map(Vec::len), Some(2));
    }

    #[tokio::test]
    async fn oauth_callback_validation_does_not_wait_for_an_administration_lease() {
        let (_directory, state) = test_state();
        let administration = state.session_gate.acquire(false).await.unwrap();
        assert!(
            !state.auth.session_gate().write_available(),
            "root administration and OAuth issuance must share the same gate"
        );
        let response = timeout(
            Duration::from_secs(1),
            router(state.clone()).oneshot(
                Request::builder()
                    .uri("/api/auth/oauth/callback")
                    .body(Body::empty())
                    .unwrap(),
            ),
        )
        .await
        .expect("callback validation must not acquire an exclusive session lease")
        .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        drop(administration);
    }

    #[tokio::test]
    async fn oversized_authentication_body_is_rejected_before_acquiring_session_gate() {
        let (_directory, state) = test_state();
        let administration = state.session_gate.acquire(false).await.unwrap();
        let response = timeout(
            Duration::from_secs(1),
            router(state.clone()).oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("x".repeat(auth::MAX_AUTH_REQUEST_BYTES + 1)))
                    .unwrap(),
            ),
        )
        .await
        .expect("body rejection must not wait for an exclusive lease")
        .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        drop(administration);
        assert!(state.session_gate.write_available());
    }

    #[tokio::test]
    async fn cancelled_admin_http_worker_keeps_lease_until_completion_and_logout_revokes_access() {
        let (_directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        let gate = state.session_gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::sync_channel(1);
        let signals = Arc::new(std::sync::Mutex::new(Some((started_tx, finish_rx))));
        let handler_state = state.clone();
        let app = Router::new()
            .route(
                "/api/admin/test-blocking-worker",
                get(move || {
                    let handler_state = handler_state.clone();
                    let signals = Arc::clone(&signals);
                    async move {
                        let (started, finish) = signals.lock().unwrap().take().unwrap();
                        match handler_state
                            .database(move |_| {
                                let _ = started.send(());
                                finish.recv_timeout(Duration::from_secs(5)).map_err(|_| {
                                    StorageError::InvalidInput("test worker was not released")
                                })?;
                                Ok(())
                            })
                            .await
                        {
                            Ok(()) => StatusCode::NO_CONTENT.into_response(),
                            Err(error) => error.into_response(),
                        }
                    }
                }),
            )
            .layer(middleware::from_fn_with_state(state.clone(), request_guard));
        let request = tokio::spawn(
            app.oneshot(
                Request::builder()
                    .uri("/api/admin/test-blocking-worker")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            ),
        );
        started_rx.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(
            !gate.write_available(),
            "HTTP cancellation must not release a running database worker's lease"
        );
        finish_tx.send(()).unwrap();
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/logout")
                    .header(header::COOKIE, &cookie)
                    .header(header::ORIGIN, "http://127.0.0.1:8080")
                    .header("X-CSRF-Token", &csrf)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        for (method, path, body) in [
            ("GET", "/api/admin/state", ""),
            ("POST", "/api/admin/settings", "{}"),
        ] {
            let response = router(state.clone())
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::COOKIE, &cookie)
                        .header(header::ORIGIN, "http://127.0.0.1:8080")
                        .header("X-CSRF-Token", &csrf)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    #[tokio::test]
    async fn enrollment_authentication_rate_and_body_limits_fail_closed() {
        let (_directory, state) = test_state();
        let enrollment_body = json!({
            "protocol_version": PROTOCOL_VERSION,
            "node_name": "route-test-node",
            "agent_version": "0.1.0-test",
            "region": "SG",
            "group": "tests"
        });

        for _ in 0..ENROLLMENT_ATTEMPTS_PER_MINUTE {
            let response = router(state.clone())
                .oneshot(json_request(
                    "/api/v1/agents/enroll",
                    &enrollment_body,
                    Some("invalid-enrollment-token"),
                ))
                .await
                .expect("invalid enrollment response");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let limited = router(state.clone())
            .oneshot(json_request(
                "/api/v1/agents/enroll",
                &enrollment_body,
                Some("invalid-enrollment-token"),
            ))
            .await
            .expect("rate-limit response");
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);

        let oversized = Request::builder()
            .method("POST")
            .uri("/api/v1/agents/snapshots")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, "Bearer invalid-agent-token")
            .body(Body::from("x".repeat(MAX_REQUEST_BYTES + 1)))
            .expect("oversized request");
        let response = router(state)
            .oneshot(oversized)
            .await
            .expect("body-limit response");
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn malformed_enrollment_requests_do_not_consume_enrollment_budget() {
        let (_directory, state) = test_state();
        let secret = state
            .storage
            .create_enrollment(600, unix_time_ms().unwrap())
            .unwrap();
        let valid_body = json!({
            "protocol_version": PROTOCOL_VERSION,
            "node_name": "synthetic-node",
            "agent_version": "0.1.0-test",
            "region": "SG",
            "group": "tests"
        });
        let bad_protocol = json!({
            "protocol_version": PROTOCOL_VERSION + 1,
            "node_name": "synthetic-node",
            "agent_version": "0.1.0-test",
            "region": "SG",
            "group": "tests"
        });

        for _ in 0..=ENROLLMENT_ATTEMPTS_PER_MINUTE {
            let missing_token = router(state.clone())
                .oneshot(json_request("/api/v1/agents/enroll", &valid_body, None))
                .await
                .unwrap();
            assert_eq!(missing_token.status(), StatusCode::UNAUTHORIZED);

            let short_token = router(state.clone())
                .oneshot(json_request(
                    "/api/v1/agents/enroll",
                    &valid_body,
                    Some("short"),
                ))
                .await
                .unwrap();
            assert_eq!(short_token.status(), StatusCode::UNAUTHORIZED);

            let unsupported = router(state.clone())
                .oneshot(json_request(
                    "/api/v1/agents/enroll",
                    &bad_protocol,
                    Some("invalid-enrollment-token"),
                ))
                .await
                .unwrap();
            assert_eq!(unsupported.status(), StatusCode::BAD_REQUEST);
        }

        let enrolled = router(state)
            .oneshot(json_request(
                "/api/v1/agents/enroll",
                &valid_body,
                Some(&secret.token),
            ))
            .await
            .unwrap();
        assert_eq!(enrolled.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn request_guard_does_not_hold_session_gate_before_session_mutation() {
        let (_directory, state) = test_state();
        let (cookie, csrf) = initialize_admin(&state).await;
        let status = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/auth/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let anon_cookie = status
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let anon_csrf = response_json(status).await["csrf_token"]
            .as_str()
            .unwrap()
            .to_owned();

        let admin_lease = state.session_gate.acquire(false).await.unwrap();
        let wrong_password = timeout(
            Duration::from_secs(5),
            router(state.clone()).oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ORIGIN, "http://127.0.0.1:8080")
                    .header(header::COOKIE, &anon_cookie)
                    .header("X-CSRF-Token", &anon_csrf)
                    .body(Body::from(
                        json!({"username": "admin", "password": "wrong"}).to_string(),
                    ))
                    .unwrap(),
            ),
        )
        .await
        .expect("failed login must not block on an active administration lease")
        .unwrap();
        assert_eq!(wrong_password.status(), StatusCode::UNAUTHORIZED);
        drop(admin_lease);

        let logout = router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/logout")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ORIGIN, "http://127.0.0.1:8080")
                    .header(header::COOKIE, &cookie)
                    .header("X-CSRF-Token", &csrf)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(logout.status(), StatusCode::OK);
        let after = router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/admin/state")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn snapshot_boundary_rejects_out_of_range_integers_with_bad_request() {
        let limit = u64::try_from(i64::MAX).unwrap();
        let mut valid = control_tests::sample(limit, limit, limit);
        valid.uptime_seconds = limit;
        valid.memory_total_bytes = limit;
        valid.memory_used_bytes = limit;
        assert!(validate_snapshot(&valid).is_ok());

        let mut bad_time = valid.clone();
        bad_time.collected_at_unix_ms = limit + 1;
        assert_eq!(
            validate_snapshot(&bad_time).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );

        let mut bad_uptime = valid.clone();
        bad_uptime.uptime_seconds = u64::MAX;
        assert_eq!(
            validate_snapshot(&bad_uptime).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );

        let mut bad_rx = valid.clone();
        bad_rx.network_total_received_bytes = limit + 1;
        assert_eq!(
            validate_snapshot(&bad_rx).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );

        let mut bad_gpu = valid;
        bad_gpu.gpus.as_mut().unwrap()[0].memory_total_bytes = Some(u64::MAX);
        assert_eq!(
            validate_snapshot(&bad_gpu).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
    }
}
