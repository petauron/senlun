//! Browser administrator authentication. Agent bearer credentials remain separate.

use std::{
    collections::VecDeque,
    error::Error,
    fmt,
    fs::File,
    future::Future,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, time::timeout};
use totp_rs::{Builder, Secret, Totp};
use uuid::Uuid;

use crate::storage::{Storage, audit as storage_audit, hash_token, unix_time_ms};

// Persist complete logins across daily use and browser/Service restarts.
// Incomplete OAuth second factors retain the short FLOW_TTL below.
const SESSION_TTL: i64 = 30 * 24 * 60 * 60;
const SESSION_TTL_MS: i64 = SESSION_TTL * 1_000;
const FLOW_TTL: i64 = 10 * 60;
const FLOW_TTL_MS: i64 = FLOW_TTL * 1_000;
const MAX_SESSIONS: i64 = 8;
const MAX_OAUTH_FLOWS: i64 = 32;
const MAX_ATTEMPTS: usize = 20;
const MAX_OAUTH_RESPONSE_BYTES: usize = 64 * 1024;
const AUTH_DATABASE_PERMIT_CAPACITY: u32 = 4;
const AUTH_PASSWORD_PERMIT_CAPACITY: u32 = 1;
pub(crate) const MAX_AUTH_REQUEST_BYTES: usize = 8 * 1024;

#[derive(Clone)]
pub struct GithubOAuthConfig {
    pub client_id: String,
    pub client_secret: String,
    /// Immutable numeric GitHub account ID, never the mutable login name.
    pub allowed_user_id: u64,
}

impl fmt::Debug for GithubOAuthConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GithubOAuthConfig")
            .field("allowed_user_id", &self.allowed_user_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub public_url: String,
    pub github: Option<GithubOAuthConfig>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            public_url: "http://127.0.0.1:8080".to_owned(),
            github: None,
        }
    }
}

impl AuthConfig {
    /// Loads explicit browser-auth configuration without logging secret values.
    ///
    /// # Errors
    /// Returns an error for missing OAuth settings, invalid environment text, or an unreadable secret file.
    pub fn from_env() -> Result<Self, Box<dyn Error + Send + Sync>> {
        let public_url = match std::env::var("SENLUN_PUBLIC_URL") {
            Ok(value) => value,
            Err(std::env::VarError::NotPresent) => Self::default().public_url,
            Err(_) => return Err("SENLUN_PUBLIC_URL must contain valid Unicode".into()),
        };
        let client_id =
            std::env::var_os("SENLUN_GITHUB_CLIENT_ID").filter(|value| !value.is_empty());
        let secret_file =
            std::env::var_os("SENLUN_GITHUB_CLIENT_SECRET_FILE").filter(|value| !value.is_empty());
        let allowed_user_id =
            std::env::var_os("SENLUN_GITHUB_ALLOWED_USER_ID").filter(|value| !value.is_empty());
        let github = match (client_id, secret_file, allowed_user_id) {
            (None, None, None) => None,
            (Some(client_id), Some(secret_file), Some(allowed_user_id)) => {
                let client_id = client_id.into_string().map_err(|_| "GitHub client ID must contain valid Unicode")?;
                let allowed_user_id: u64 = allowed_user_id.into_string()
                    .map_err(|_| "GitHub allowed user ID must be a positive integer")?
                    .parse().map_err(|_| "GitHub allowed user ID must be a positive integer")?;
                let client_secret = read_secret_file(&PathBuf::from(secret_file), 1)?;
                Some(GithubOAuthConfig { client_id, client_secret, allowed_user_id })
            }
            _ => return Err("GitHub OAuth requires SENLUN_GITHUB_CLIENT_ID, SENLUN_GITHUB_CLIENT_SECRET_FILE, and SENLUN_GITHUB_ALLOWED_USER_ID together".into()),
        };
        Ok(Self { public_url, github })
    }
}

#[derive(Clone)]
pub struct AuthState {
    inner: Arc<AuthInner>,
    session_gate: crate::session_gate::SessionGate,
}

struct AuthInner {
    storage: Arc<Storage>,
    database_permit: Arc<Semaphore>,
    password_permit: Arc<Semaphore>,
    attempts: Mutex<VecDeque<Instant>>,
    oauth_attempts: Mutex<VecDeque<Instant>>,
    admin_attempts: Mutex<VecDeque<Instant>>,
    origin: String,
    secure: bool,
    github: Option<GithubOAuthConfig>,
    http: reqwest::Client,
    dummy_password_hash: String,
}

#[derive(Clone)]
pub struct AuthSession {
    pub username: String,
    pub csrf_token: String,
    pub totp_enabled: bool,
    token_hash: String,
    mfa_complete: bool,
}

#[derive(Serialize)]
// Public API capability flags are independent; changing them to enums would alter the wire format.
#[allow(clippy::struct_excessive_bools)]
struct AuthStatus {
    initialized: bool,
    logged_in: bool,
    username: Option<String>,
    csrf_token: String,
    totp_enabled: bool,
    oauth_enabled: bool,
    oauth_totp_required: bool,
}

#[derive(Debug)]
pub struct AuthError {
    status: StatusCode,
    message: &'static str,
}

impl AuthError {
    fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: "authentication required or credentials invalid",
        }
    }

    fn bad_request(message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }

    fn internal() -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "authentication service unavailable",
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message)
    }
}

impl Error for AuthError {}

impl From<rusqlite::Error> for AuthError {
    fn from(_: rusqlite::Error) -> Self {
        Self::internal()
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

impl AuthState {
    /// Shares the initialized `Storage` control writer & read-only pool. Never creates tables.
    ///
    /// # Errors
    /// Returns an error for invalid configuration or unavailable authentication storage.
    pub(crate) fn new(
        storage: Arc<Storage>,
        config: AuthConfig,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let url = reqwest::Url::parse(&config.public_url)?;
        let loopback = matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        );
        if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
        {
            return Err("SENLUN_PUBLIC_URL must be an HTTPS origin, or HTTP on localhost for local development".into());
        }
        if let Some(github) = &config.github
            && (github.client_id.trim().is_empty()
                || github.client_secret.trim().is_empty()
                || github.allowed_user_id == 0)
        {
            return Err(
                "GitHub OAuth requires a client ID, client secret, and allowed numeric user ID"
                    .into(),
            );
        }
        // Query all auth tables read-only up front so startup fails closed if schema is missing.
        {
            let reader = storage.main_reader()?;
            reader.query_row("SELECT COUNT(*) FROM auth_admin", [], |row| {
                row.get::<_, i64>(0)
            })?;
            reader.query_row("SELECT COUNT(*) FROM auth_sessions", [], |row| {
                row.get::<_, i64>(0)
            })?;
            reader.query_row("SELECT COUNT(*) FROM auth_oauth_flows", [], |row| {
                row.get::<_, i64>(0)
            })?;
        }
        let dummy_password_hash = hash_password(&random_token())?;
        Ok(Self {
            session_gate: crate::session_gate::SessionGate::default(),
            inner: Arc::new(AuthInner {
                storage,
                database_permit: Arc::new(Semaphore::new(AUTH_DATABASE_PERMIT_CAPACITY as usize)),
                password_permit: Arc::new(Semaphore::new(AUTH_PASSWORD_PERMIT_CAPACITY as usize)),
                attempts: Mutex::new(VecDeque::with_capacity(MAX_ATTEMPTS)),
                oauth_attempts: Mutex::new(VecDeque::with_capacity(MAX_ATTEMPTS)),
                admin_attempts: Mutex::new(VecDeque::with_capacity(MAX_ATTEMPTS)),
                origin: url.origin().ascii_serialization(),
                secure: url.scheme() == "https",
                github: config.github,
                http: reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .connect_timeout(Duration::from_secs(5))
                    .redirect(reqwest::redirect::Policy::none())
                    .pool_max_idle_per_host(1)
                    .user_agent("Senlun-Service")
                    .build()?,
                dummy_password_hash,
            }),
        })
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/api/auth/status", get(status))
            .route("/api/auth/setup", post(setup))
            .route("/api/auth/login", post(login))
            .route("/api/auth/logout", post(logout))
            .route("/api/auth/password", post(change_password))
            .route("/api/auth/totp/setup", post(totp_setup))
            .route("/api/auth/totp/enable", post(totp_enable))
            .route("/api/auth/totp/disable", post(totp_disable))
            .route("/api/auth/oauth/start", post(oauth_start))
            .route("/api/auth/oauth/callback", get(oauth_callback))
            .route("/api/auth/oauth/complete", post(oauth_complete))
            .layer(DefaultBodyLimit::max(MAX_AUTH_REQUEST_BYTES))
            .layer(middleware::from_fn(auth_response_headers))
            .with_state(self.clone())
    }

    pub(crate) fn session_gate(&self) -> &crate::session_gate::SessionGate {
        &self.session_gate
    }

    /// Waits for all in-flight auth `spawn_blocking` database and password tasks to exit
    /// cleanly during graceful shutdown before `wal_checkpoint(TRUNCATE)`.
    pub(crate) async fn drain_blocking_tasks(&self) -> Result<(), String> {
        let _db_permits = timeout(
            crate::HANDLER_TIMEOUT,
            self.inner
                .database_permit
                .acquire_many(AUTH_DATABASE_PERMIT_CAPACITY),
        )
        .await
        .map_err(|_| "timed out draining auth database tasks".to_owned())?
        .map_err(|_| "auth database semaphore closed".to_owned())?;
        let _pw_permits = timeout(
            crate::HANDLER_TIMEOUT,
            self.inner
                .password_permit
                .acquire_many(AUTH_PASSWORD_PERMIT_CAPACITY),
        )
        .await
        .map_err(|_| "timed out draining auth password tasks".to_owned())?
        .map_err(|_| "auth password semaphore closed".to_owned())?;
        Ok(())
    }

    /// Read-only query on `Storage::main_reader()` (zero write-lock contention).
    async fn read_database<T, F>(&self, operation: F) -> Result<T, AuthError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, AuthError> + Send + 'static,
    {
        let permit = timeout(
            Duration::from_secs(10),
            self.inner.database_permit.clone().acquire_owned(),
        )
        .await
        .map_err(|_| AuthError::internal())?
        .map_err(|_| AuthError::internal())?;
        let inner = Arc::clone(&self.inner);
        let session_lease = crate::session_gate::current();
        timeout(
            Duration::from_secs(15),
            tokio::task::spawn_blocking(move || {
                let _session_lease = session_lease;
                let _permit = permit;
                let reader = inner
                    .storage
                    .main_reader()
                    .map_err(|_| AuthError::internal())?;
                operation(&reader)
            }),
        )
        .await
        .map_err(|_| AuthError::internal())?
        .map_err(|_| AuthError::internal())?
    }

    /// Write transaction following strict global lock order: `SessionGate -> flock(LOCK_SH) -> main_writer`.
    async fn database<T, F>(&self, operation: F) -> Result<T, AuthError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, AuthError> + Send + 'static,
    {
        let permit = timeout(
            Duration::from_secs(10),
            self.inner.database_permit.clone().acquire_owned(),
        )
        .await
        .map_err(|_| AuthError::internal())?
        .map_err(|_| AuthError::internal())?;
        let inner = Arc::clone(&self.inner);
        let session_lease = crate::session_gate::current();
        timeout(
            Duration::from_secs(15),
            tokio::task::spawn_blocking(move || {
                let _session_lease = session_lease;
                let _permit = permit;
                let lock = inner
                    .storage
                    .acquire_shared_lock()
                    .map_err(|_| AuthError::internal())?;
                let mut connection = inner
                    .storage
                    .main_writer(&lock)
                    .map_err(|_| AuthError::internal())?;
                operation(&mut connection)
            }),
        )
        .await
        .map_err(|_| AuthError::internal())?
        .map_err(|_| AuthError::internal())?
    }

    async fn exclusive_database<T, F>(&self, operation: F) -> Result<T, AuthError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, AuthError> + Send + 'static,
    {
        let lease = self
            .session_gate
            .acquire(true)
            .await
            .map_err(|_| AuthError::internal())?;
        crate::session_gate::scope(Some(lease), self.database(operation)).await
    }

    async fn password_work<T, F>(&self, operation: F) -> Result<T, AuthError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, AuthError> + Send + 'static,
    {
        let permit = timeout(
            Duration::from_secs(5),
            Arc::clone(&self.inner.password_permit).acquire_owned(),
        )
        .await
        .map_err(|_| AuthError::internal())?
        .map_err(|_| AuthError::internal())?;
        timeout(
            Duration::from_secs(15),
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                operation()
            }),
        )
        .await
        .map_err(|_| AuthError::internal())?
        .map_err(|_| AuthError::internal())?
    }

    fn allow_attempt(&self) -> Result<(), AuthError> {
        record_attempt(&self.inner.attempts)
    }

    fn allow_oauth_attempt(&self) -> Result<(), AuthError> {
        record_attempt(&self.inner.oauth_attempts)
    }

    fn allow_admin_attempt(&self) -> Result<(), AuthError> {
        record_attempt(&self.inner.admin_attempts)
    }

    /// Reports whether the single administrator has completed setup.
    ///
    /// # Errors
    /// Returns an error if authentication storage cannot be queried.
    pub async fn initialized(&self) -> Result<bool, AuthError> {
        self.read_database(|connection| {
            Ok(
                connection.query_row("SELECT EXISTS(SELECT 1 FROM auth_admin)", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
    }

    async fn candidate_session(
        &self,
        headers: &HeaderMap,
    ) -> Result<Option<AuthSession>, AuthError> {
        let Some(token) = cookie(headers, self.session_cookie_name()) else {
            return Ok(None);
        };
        let token_hash = hash_token(&token);
        let csrf_token = csrf_for_session(&token);
        self.read_database(move |connection| {
            Ok(connection
                .query_row(
                    "SELECT a.username, a.totp_secret IS NOT NULL, s.mfa_complete
                 FROM auth_sessions s JOIN auth_admin a ON a.id = s.admin_id
                 WHERE s.token_hash = ?1 AND s.expires_at_ms > ?2 AND s.auth_version = a.auth_version",
                    params![token_hash, now_ms()?],
                    |row| {
                        Ok(AuthSession {
                            username: row.get(0)?,
                            csrf_token,
                            totp_enabled: row.get(1)?,
                            token_hash: token_hash.clone(),
                            mfa_complete: row.get(2)?,
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    /// Only returns fully authenticated administrator sessions.
    ///
    /// # Errors
    /// Returns an error if authentication storage cannot be queried.
    pub async fn session(&self, headers: &HeaderMap) -> Result<Option<AuthSession>, AuthError> {
        Ok(self
            .candidate_session(headers)
            .await?
            .filter(|session| session.mfa_complete))
    }

    /// Read APIs must call this even for public sites: initialization always precedes exposure.
    ///
    /// # Errors
    /// Returns an error for missing required authentication or unavailable storage.
    pub async fn authorize(
        &self,
        headers: &HeaderMap,
        requires_admin: bool,
        private_site: bool,
    ) -> Result<Option<AuthSession>, AuthError> {
        let session = self.session(headers).await?;
        if !self.initialized().await? || ((requires_admin || private_site) && session.is_none()) {
            return Err(AuthError::unauthorized());
        }
        Ok(session)
    }

    /// Call for every browser administration mutation, including public-site settings.
    ///
    /// # Errors
    /// Returns an error if the Origin or CSRF token does not match.
    pub fn verify_mutation(
        &self,
        headers: &HeaderMap,
        session: &AuthSession,
    ) -> Result<(), AuthError> {
        self.verify_origin(headers)?;
        verify_csrf(headers, &session.csrf_token)
    }

    fn verify_origin(&self, headers: &HeaderMap) -> Result<(), AuthError> {
        if headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            != Some(self.inner.origin.as_str())
        {
            return Err(AuthError {
                status: StatusCode::FORBIDDEN,
                message: "request Origin does not match SENLUN_PUBLIC_URL",
            });
        }
        Ok(())
    }

    async fn verify_browser(&self, headers: &HeaderMap) -> Result<(), AuthError> {
        self.verify_origin(headers)?;
        if let Some(session) = self.candidate_session(headers).await? {
            return verify_csrf(headers, &session.csrf_token);
        }
        let csrf = cookie(headers, self.csrf_cookie_name()).ok_or(AuthError::unauthorized())?;
        verify_csrf(headers, &csrf)
    }

    async fn require_mutation(&self, headers: &HeaderMap) -> Result<AuthSession, AuthError> {
        let session = self
            .session(headers)
            .await?
            .ok_or(AuthError::unauthorized())?;
        self.verify_mutation(headers, &session)?;
        Ok(session)
    }

    fn session_cookie_name(&self) -> &'static str {
        if self.inner.secure {
            "__Host-senlun-session"
        } else {
            "senlun_session"
        }
    }

    fn csrf_cookie_name(&self) -> &'static str {
        if self.inner.secure {
            "__Host-senlun-csrf"
        } else {
            "senlun_csrf"
        }
    }

    fn oauth_cookie_name(&self) -> &'static str {
        if self.inner.secure {
            "__Host-senlun-oauth"
        } else {
            "senlun_oauth"
        }
    }

    fn set_cookie(
        &self,
        response: &mut Response,
        name: &str,
        token: &str,
        max_age: i64,
    ) -> Result<(), AuthError> {
        let secure = if self.inner.secure { "; Secure" } else { "" };
        let value =
            format!("{name}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}");
        response.headers_mut().append(
            header::SET_COOKIE,
            HeaderValue::from_str(&value).map_err(|_| AuthError::internal())?,
        );
        Ok(())
    }

    fn logout_response(&self) -> Result<Response, AuthError> {
        let mut response = Json(json!({ "ok": true })).into_response();
        self.set_cookie(&mut response, self.session_cookie_name(), "", 0)?;
        Ok(response)
    }

    async fn session_response(&self, token: String) -> Result<Response, AuthError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{}={token}", self.session_cookie_name()))
                .map_err(|_| AuthError::internal())?,
        );
        let session = self
            .candidate_session(&headers)
            .await?
            .ok_or(AuthError::unauthorized())?;
        let mut response =
            Json(self.status_data(Some(session), String::new(), true)).into_response();
        self.set_cookie(
            &mut response,
            self.session_cookie_name(),
            &token,
            SESSION_TTL,
        )?;
        Ok(response)
    }

    fn status_data(
        &self,
        session: Option<AuthSession>,
        anonymous_csrf: String,
        initialized: bool,
    ) -> AuthStatus {
        let logged_in = session.as_ref().is_some_and(|session| session.mfa_complete);
        AuthStatus {
            initialized,
            logged_in,
            username: session
                .as_ref()
                .filter(|session| session.mfa_complete)
                .map(|session| session.username.clone()),
            csrf_token: session
                .as_ref()
                .map_or(anonymous_csrf, |session| session.csrf_token.clone()),
            totp_enabled: session.as_ref().is_some_and(|session| session.totp_enabled),
            oauth_enabled: initialized && self.inner.github.is_some(),
            oauth_totp_required: session.is_some_and(|session| !session.mfa_complete),
        }
    }
}

fn record_attempt(bucket: &Mutex<VecDeque<Instant>>) -> Result<(), AuthError> {
    let mut attempts = bucket.lock().map_err(|_| AuthError::internal())?;
    let now = Instant::now();
    while attempts
        .front()
        .is_some_and(|attempt| now.duration_since(*attempt) >= Duration::from_secs(60))
    {
        attempts.pop_front();
    }
    if attempts.len() >= MAX_ATTEMPTS {
        return Err(AuthError {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: "too many authentication attempts; retry in one minute",
        });
    }
    attempts.push_back(now);
    Ok(())
}

async fn auth_response_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

async fn status(State(state): State<AuthState>, headers: HeaderMap) -> Result<Response, AuthError> {
    let initialized = state.initialized().await?;
    let session = state.candidate_session(&headers).await?;
    let anonymous = session.is_none();
    let csrf = cookie(&headers, state.csrf_cookie_name()).unwrap_or_else(random_token);
    let mut response = Json(state.status_data(session, csrf.clone(), initialized)).into_response();
    if anonymous {
        state.set_cookie(&mut response, state.csrf_cookie_name(), &csrf, SESSION_TTL)?;
    }
    Ok(response)
}

#[derive(Deserialize)]
struct SetupRequest {
    username: String,
    password: String,
}

async fn setup(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(request): Json<SetupRequest>,
) -> Result<Response, AuthError> {
    state.verify_browser(&headers).await?;
    state.allow_attempt()?;
    if request.username.is_empty()
        || request.username.len() > 64
        || !request
            .username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    {
        return Err(AuthError::bad_request(
            "username must contain 1 to 64 ASCII letters, digits, underscores, hyphens, or periods",
        ));
    }
    validate_password(&request.password)?;
    if state.initialized().await? {
        return Err(AuthError {
            status: StatusCode::CONFLICT,
            message: "administrator already initialized",
        });
    }
    let pw = request.password;
    let password_hash = state.password_work(move || hash_password(&pw)).await?;
    let token = state
        .exclusive_database(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let exists: bool =
                transaction.query_row("SELECT EXISTS(SELECT 1 FROM auth_admin)", [], |row| {
                    row.get(0)
                })?;
            if exists {
                return Err(AuthError {
                    status: StatusCode::CONFLICT,
                    message: "administrator already initialized",
                });
            }
            let now = now_ms()?;
            transaction.execute(
                "INSERT INTO auth_admin (id, username, password_hash, created_at_ms, updated_at_ms)
                 VALUES (1, ?1, ?2, ?3, ?3)",
                params![request.username, password_hash, now],
            )?;
            let token = insert_session(&transaction, true)?;
            audit(&transaction, "auth.setup")?;
            transaction.commit()?;
            Ok(token)
        })
        .await?;
    state.session_response(token).await
}

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    password: String,
    code: Option<String>,
}

async fn login(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Result<Response, AuthError> {
    state.verify_browser(&headers).await?;
    state.allow_attempt()?;
    let dummy = state.inner.dummy_password_hash.clone();
    let entry = state.read_database(admin).await?;
    let hash_to_check = entry.as_ref().map_or(dummy, |a| a.password_hash.clone());
    let password = request.password;
    let valid_password = state
        .password_work(move || Ok(verify_password(&password, &hash_to_check)))
        .await?;
    let entry = entry.ok_or(AuthError::unauthorized())?;
    if !valid_password || request.username != entry.username {
        return Err(AuthError::unauthorized());
    }
    let expected_username = entry.username;
    let expected_hash = entry.password_hash;
    let expected_version = entry.auth_version;
    let token = state
        .exclusive_database(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current = admin(&transaction)?.ok_or(AuthError::unauthorized())?;
            if current.auth_version != expected_version
                || current.password_hash != expected_hash
                || current.username != expected_username
            {
                return Err(AuthError::unauthorized());
            }
            verify_totp(&transaction, &current, request.code.as_deref())?;
            let token = insert_session(&transaction, true)?;
            audit(&transaction, "auth.login")?;
            transaction.commit()?;
            Ok(token)
        })
        .await?;
    state.session_response(token).await
}

async fn logout(State(state): State<AuthState>, headers: HeaderMap) -> Result<Response, AuthError> {
    state.verify_browser(&headers).await?;
    if let Some(session) = state.candidate_session(&headers).await? {
        state
            .exclusive_database(move |connection| {
                connection.execute(
                    "DELETE FROM auth_sessions WHERE token_hash = ?1",
                    [session.token_hash],
                )?;
                Ok(())
            })
            .await?;
    }
    state.logout_response()
}

#[derive(Deserialize)]
struct PasswordRequest {
    current_password: String,
    new_password: String,
    code: Option<String>,
}

async fn change_password(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(request): Json<PasswordRequest>,
) -> Result<Response, AuthError> {
    let session = state.require_mutation(&headers).await?;
    state.allow_admin_attempt()?;
    validate_password(&request.new_password)?;
    let check_session = session.clone();
    let snapshot = state
        .read_database(move |connection| {
            require_current_session(connection, &check_session, true)?;
            admin(connection)?.ok_or(AuthError::unauthorized())
        })
        .await?;
    let expected_hash = snapshot.password_hash;
    let expected_version = snapshot.auth_version;
    let verify_hash = expected_hash.clone();
    let current_password = request.current_password;
    let new_password = request.new_password;
    let new_hash = state
        .password_work(move || {
            if !verify_password(&current_password, &verify_hash) {
                return Err(AuthError::unauthorized());
            }
            hash_password(&new_password)
        })
        .await?;
    state
        .exclusive_database(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            require_current_session(&transaction, &session, true)?;
            let current = admin(&transaction)?.ok_or(AuthError::unauthorized())?;
            if current.auth_version != expected_version || current.password_hash != expected_hash {
                return Err(AuthError::unauthorized());
            }
            verify_totp(&transaction, &current, request.code.as_deref())?;
            transaction.execute(
                "UPDATE auth_admin SET password_hash = ?1, updated_at_ms = ?2 WHERE id = 1",
                params![new_hash, now_ms()?],
            )?;
            revoke_sessions(&transaction)?;
            audit(&transaction, "auth.password.change")?;
            transaction.commit()?;
            Ok(())
        })
        .await?;
    state.logout_response()
}

#[derive(Deserialize)]
struct TotpSetupRequest {
    password: String,
}

async fn totp_setup(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(request): Json<TotpSetupRequest>,
) -> Result<Json<Value>, AuthError> {
    let session = state.require_mutation(&headers).await?;
    state.allow_admin_attempt()?;
    let check_session = session.clone();
    let snapshot = state
        .read_database(move |connection| {
            require_current_session(connection, &check_session, true)?;
            admin(connection)?.ok_or(AuthError::unauthorized())
        })
        .await?;
    let expected_hash = snapshot.password_hash;
    let expected_version = snapshot.auth_version;
    let verify_hash = expected_hash.clone();
    let password = request.password;
    let valid_password = state
        .password_work(move || Ok(verify_password(&password, &verify_hash)))
        .await?;
    if !valid_password {
        return Err(AuthError::unauthorized());
    }
    state
        .exclusive_database(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            require_current_session(&transaction, &session, true)?;
            let current = admin(&transaction)?.ok_or(AuthError::unauthorized())?;
            if current.auth_version != expected_version || current.password_hash != expected_hash {
                return Err(AuthError::unauthorized());
            }
            if current.totp_secret.is_some() {
                return Err(AuthError::bad_request("TOTP is already enabled"));
            }
            let secret = random_secret();
            let totp = totp(&secret, &current.username)?;
            let otpauth_url = totp.to_url().map_err(|_| AuthError::internal())?;
            let encoded = Secret::from(secret.clone()).to_base32();
            transaction.execute(
                "UPDATE auth_admin
                 SET pending_totp_secret = ?1, pending_totp_expires_at_ms = ?2,
                     pending_totp_session_hash = ?3, updated_at_ms = ?4
                 WHERE id = 1",
                params![
                    secret,
                    now_ms()? + FLOW_TTL_MS,
                    session.token_hash,
                    now_ms()?
                ],
            )?;
            transaction.commit()?;
            let body = json!({
                "secret": encoded,
                "otpauth_url": otpauth_url,
                "expires_in": FLOW_TTL,
            });
            Ok(Json(body))
        })
        .await
}

#[derive(Deserialize)]
struct TotpCodeRequest {
    code: String,
}

async fn totp_enable(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(request): Json<TotpCodeRequest>,
) -> Result<Response, AuthError> {
    let session = state.require_mutation(&headers).await?;
    state.allow_admin_attempt()?;
    state.exclusive_database(move |connection| {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_current_session(&transaction, &session, true)?;
        let pending: Option<(String, Vec<u8>)> = transaction.query_row(
            "SELECT username, pending_totp_secret FROM auth_admin WHERE id = 1 AND totp_secret IS NULL
             AND pending_totp_secret IS NOT NULL AND pending_totp_expires_at_ms > ?1 AND pending_totp_session_hash = ?2",
            params![now_ms()?, session.token_hash], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let (username, secret) = pending.ok_or(AuthError::bad_request("TOTP setup is missing or expired"))?;
        let step = checked_totp_step(&secret, &username, &request.code)?;
        transaction.execute("UPDATE auth_admin SET totp_secret = ?1, totp_last_step = ?2, updated_at_ms = ?3 WHERE id = 1", params![secret, step, now_ms()?])?;
        revoke_sessions(&transaction)?;
        audit(&transaction, "auth.totp.enable")?;
        transaction.commit()?;
        Ok(())
    }).await?;
    state.logout_response()
}

#[derive(Deserialize)]
struct TotpDisableRequest {
    password: String,
    code: String,
}

async fn totp_disable(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(request): Json<TotpDisableRequest>,
) -> Result<Response, AuthError> {
    let session = state.require_mutation(&headers).await?;
    state.allow_admin_attempt()?;
    let check_session = session.clone();
    let snapshot = state
        .read_database(move |connection| {
            require_current_session(connection, &check_session, true)?;
            admin(connection)?.ok_or(AuthError::unauthorized())
        })
        .await?;
    let expected_hash = snapshot.password_hash;
    let expected_version = snapshot.auth_version;
    let verify_hash = expected_hash.clone();
    let password = request.password;
    let valid_password = state
        .password_work(move || Ok(verify_password(&password, &verify_hash)))
        .await?;
    if !valid_password || snapshot.totp_secret.is_none() {
        return Err(AuthError::unauthorized());
    }
    state
        .exclusive_database(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            require_current_session(&transaction, &session, true)?;
            let current = admin(&transaction)?.ok_or(AuthError::unauthorized())?;
            if current.auth_version != expected_version
                || current.password_hash != expected_hash
                || current.totp_secret.is_none()
            {
                return Err(AuthError::unauthorized());
            }
            verify_totp(&transaction, &current, Some(&request.code))?;
            transaction.execute(
                "UPDATE auth_admin SET totp_secret = NULL, totp_last_step = -1, updated_at_ms = ?1 WHERE id = 1",
                [now_ms()?],
            )?;
            revoke_sessions(&transaction)?;
            audit(&transaction, "auth.totp.disable")?;
            transaction.commit()?;
            Ok(())
        })
        .await?;
    state.logout_response()
}

async fn oauth_start(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    state.verify_browser(&headers).await?;
    let github = state
        .inner
        .github
        .as_ref()
        .ok_or(AuthError::bad_request("GitHub OAuth is not configured"))?;
    state.allow_attempt()?;
    let flow_state = random_token();
    let binding = random_token();
    let verifier = random_token();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state_hash = hash_token(&flow_state);
    let binding_hash = hash_token(&binding);
    state.database(move |connection| {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let admin = admin(&transaction)?.ok_or(AuthError::unauthorized())?;
        let now = now_ms()?;
        transaction.execute("DELETE FROM auth_oauth_flows WHERE expires_at_ms <= ?1", [now])?;
        let count: i64 = transaction.query_row("SELECT COUNT(*) FROM auth_oauth_flows", [], |row| row.get(0))?;
        if count >= MAX_OAUTH_FLOWS {
            return Err(AuthError { status: StatusCode::TOO_MANY_REQUESTS, message: "too many OAuth flows; retry later" });
        }
        transaction.execute(
            "INSERT INTO auth_oauth_flows (state_hash, binding_hash, verifier, auth_version, created_at_ms, expires_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![state_hash, binding_hash, verifier, admin.auth_version, now, now + FLOW_TTL_MS],
        )?;
        transaction.commit()?;
        Ok(())
    }).await?;
    let mut authorization_url = reqwest::Url::parse("https://github.com/login/oauth/authorize")
        .map_err(|_| AuthError::internal())?;
    authorization_url
        .query_pairs_mut()
        .append_pair("client_id", &github.client_id)
        .append_pair(
            "redirect_uri",
            &format!("{}/api/auth/oauth/callback", state.inner.origin),
        )
        .append_pair("scope", "")
        .append_pair("state", &flow_state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("allow_signup", "false");
    let mut response =
        Json(json!({ "authorization_url": authorization_url.as_str() })).into_response();
    state.set_cookie(&mut response, state.oauth_cookie_name(), &binding, FLOW_TTL)?;
    Ok(response)
}

#[derive(Deserialize)]
struct OAuthCallback {
    code: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
struct GithubToken {
    access_token: String,
    token_type: String,
}

#[derive(Deserialize)]
struct GithubIdentity {
    id: u64,
}

fn active_oauth_flow(
    connection: &Connection,
    state_hash: &str,
    binding_hash: &str,
) -> Result<Option<(String, i64)>, AuthError> {
    Ok(connection
        .query_row(
            "SELECT f.verifier, f.auth_version FROM auth_oauth_flows f JOIN auth_admin a ON a.auth_version = f.auth_version
             WHERE f.state_hash = ?1 AND f.binding_hash = ?2 AND f.expires_at_ms > ?3 AND a.id = 1",
            params![state_hash, binding_hash, now_ms()?],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

async fn consume_oauth_flow(
    state: &AuthState,
    state_hash: String,
    binding_hash: String,
) -> Result<(String, i64), AuthError> {
    // Confirm a matching active flow read-only first so unmatched callbacks
    // never acquire a SQLite write reservation or consume callback quota.
    let pre_state = state_hash.clone();
    let pre_binding = binding_hash.clone();
    let exists = state
        .read_database(move |connection| active_oauth_flow(connection, &pre_state, &pre_binding))
        .await?;
    if exists.is_none() {
        return Err(AuthError::unauthorized());
    }
    let attempt_state = state.clone();
    state
        .database(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let flow = active_oauth_flow(&transaction, &state_hash, &binding_hash)?
                .ok_or(AuthError::unauthorized())?;
            attempt_state.allow_oauth_attempt()?;
            let deleted = transaction.execute(
                "DELETE FROM auth_oauth_flows WHERE state_hash = ?1 AND binding_hash = ?2",
                params![state_hash, binding_hash],
            )?;
            if deleted != 1 {
                return Err(AuthError::unauthorized());
            }
            transaction.commit()?;
            Ok(flow)
        })
        .await
}

async fn oauth_callback(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Query(query): Query<OAuthCallback>,
) -> Result<Response, AuthError> {
    let github = state
        .inner
        .github
        .as_ref()
        .ok_or(AuthError::unauthorized())?;
    let code = query
        .code
        .filter(|code| !code.is_empty() && code.len() <= 512)
        .ok_or(AuthError::unauthorized())?;
    let flow_state = query
        .state
        .filter(|state| valid_token(state))
        .ok_or(AuthError::unauthorized())?;
    let binding = cookie(&headers, state.oauth_cookie_name()).ok_or(AuthError::unauthorized())?;
    let state_hash = hash_token(&flow_state);
    let binding_hash = hash_token(&binding);
    let (verifier, auth_version) = consume_oauth_flow(&state, state_hash, binding_hash).await?;
    let (token, complete) = oauth_session_after_identity(
        &state,
        auth_version,
        github.allowed_user_id,
        github_identity(&state, github, &code, &verifier),
    )
    .await?;
    let mut response = Redirect::to(if complete {
        "/"
    } else {
        "/?oauth_totp=required"
    })
    .into_response();
    state.set_cookie(
        &mut response,
        state.session_cookie_name(),
        &token,
        if complete { SESSION_TTL } else { FLOW_TTL },
    )?;
    state.set_cookie(&mut response, state.oauth_cookie_name(), "", 0)?;
    Ok(response)
}

async fn oauth_session_after_identity(
    state: &AuthState,
    auth_version: i64,
    allowed_user_id: u64,
    identity: impl Future<Output = Result<GithubIdentity, AuthError>>,
) -> Result<(String, bool), AuthError> {
    // External OAuth I/O must not reserve the global session-change lease.
    // Only final session issuance/eviction competes with browser administration.
    if identity.await?.id != allowed_user_id {
        return Err(AuthError::unauthorized());
    }
    state
        .exclusive_database(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let admin = admin(&transaction)?.ok_or(AuthError::unauthorized())?;
            if admin.auth_version != auth_version {
                return Err(AuthError::unauthorized());
            }
            let complete = admin.totp_secret.is_none();
            let token = insert_session(&transaction, complete)?;
            audit(
                &transaction,
                if complete {
                    "auth.oauth.login"
                } else {
                    "auth.oauth.totp.required"
                },
            )?;
            transaction.commit()?;
            Ok((token, complete))
        })
        .await
}

async fn oauth_complete(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(request): Json<TotpCodeRequest>,
) -> Result<Response, AuthError> {
    state.verify_browser(&headers).await?;
    state.allow_attempt()?;
    let session = state
        .candidate_session(&headers)
        .await?
        .ok_or(AuthError::unauthorized())?;
    if session.mfa_complete || !session.totp_enabled {
        return Err(AuthError::unauthorized());
    }
    let token = state
        .exclusive_database(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            require_current_session(&transaction, &session, false)?;
            let admin = admin(&transaction)?.ok_or(AuthError::unauthorized())?;
            verify_totp(&transaction, &admin, Some(&request.code))?;
            transaction.execute(
                "DELETE FROM auth_sessions WHERE token_hash = ?1",
                [session.token_hash],
            )?;
            let token = insert_session(&transaction, true)?;
            audit(&transaction, "auth.oauth.login")?;
            transaction.commit()?;
            Ok(token)
        })
        .await?;
    state.session_response(token).await
}

async fn bounded_json<T: DeserializeOwned>(
    mut response: reqwest::Response,
) -> Result<T, AuthError> {
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|size| size > MAX_OAUTH_RESPONSE_BYTES as u64)
    {
        return Err(AuthError::unauthorized());
    }
    let mut bytes = Vec::with_capacity(2_048);
    while let Some(chunk) = response.chunk().await.map_err(|_| AuthError::internal())? {
        if bytes.len().saturating_add(chunk.len()) > MAX_OAUTH_RESPONSE_BYTES {
            return Err(AuthError::internal());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| AuthError::unauthorized())
}

async fn github_identity(
    state: &AuthState,
    github: &GithubOAuthConfig,
    code: &str,
    verifier: &str,
) -> Result<GithubIdentity, AuthError> {
    let token_response = state
        .inner
        .http
        .post("https://github.com/login/oauth/access_token")
        .header(header::ACCEPT, "application/json")
        .json(&json!({
            "client_id": github.client_id,
            "client_secret": github.client_secret,
            "code": code,
            "redirect_uri": format!("{}/api/auth/oauth/callback", state.inner.origin),
            "code_verifier": verifier,
        }))
        .send()
        .await
        .map_err(|_| AuthError::internal())?;
    let access: GithubToken = bounded_json(token_response).await?;
    if !access.token_type.eq_ignore_ascii_case("bearer")
        || access.access_token.is_empty()
        || access.access_token.len() > 2_048
    {
        return Err(AuthError::unauthorized());
    }
    let identity_response = state
        .inner
        .http
        .get("https://api.github.com/user")
        .header(header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .bearer_auth(&access.access_token)
        .send()
        .await
        .map_err(|_| AuthError::internal())?;
    bounded_json(identity_response).await
}

struct Admin {
    username: String,
    password_hash: String,
    auth_version: i64,
    totp_secret: Option<Vec<u8>>,
    totp_last_step: i64,
}

fn admin(connection: &Connection) -> Result<Option<Admin>, AuthError> {
    Ok(connection.query_row(
        "SELECT username, password_hash, auth_version, totp_secret, totp_last_step FROM auth_admin WHERE id = 1",
        [], |row| Ok(Admin { username: row.get(0)?, password_hash: row.get(1)?, auth_version: row.get(2)?,
            totp_secret: row.get(3)?, totp_last_step: row.get(4)? }),
    ).optional()?)
}

fn require_current_session(
    connection: &Connection,
    session: &AuthSession,
    complete: bool,
) -> Result<(), AuthError> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM auth_sessions s JOIN auth_admin a ON a.id = s.admin_id
         WHERE s.token_hash = ?1 AND s.expires_at_ms > ?2 AND s.auth_version = a.auth_version AND s.mfa_complete = ?3)",
        params![session.token_hash, now_ms()?, i64::from(complete)], |row| row.get(0),
    )?;
    if !exists {
        return Err(AuthError::unauthorized());
    }
    Ok(())
}

fn insert_session(transaction: &Transaction<'_>, mfa_complete: bool) -> Result<String, AuthError> {
    let now = now_ms()?;
    transaction.execute("DELETE FROM auth_sessions WHERE expires_at_ms <= ?1", [now])?;
    // Keep at most eight credentials, including unfinished OAuth second factors.
    transaction.execute(
        "DELETE FROM auth_sessions WHERE token_hash IN (
           SELECT token_hash FROM auth_sessions ORDER BY created_at_ms DESC, rowid DESC LIMIT -1 OFFSET ?1
         )", [MAX_SESSIONS - 1],
    )?;
    let token = random_token();
    transaction.execute(
        "INSERT INTO auth_sessions (token_hash, admin_id, auth_version, created_at_ms, expires_at_ms, mfa_complete)
         SELECT ?1, id, auth_version, ?2, ?3, ?4 FROM auth_admin WHERE id = 1",
        params![
            hash_token(&token),
            now,
            now + if mfa_complete { SESSION_TTL_MS } else { FLOW_TTL_MS },
            i64::from(mfa_complete)
        ],
    )?;
    Ok(token)
}

fn revoke_sessions(transaction: &Transaction<'_>) -> Result<(), AuthError> {
    transaction.execute("DELETE FROM auth_sessions", [])?;
    transaction.execute("DELETE FROM auth_oauth_flows", [])?;
    transaction.execute(
        "UPDATE auth_admin SET auth_version = auth_version + 1, pending_totp_secret = NULL,
         pending_totp_expires_at_ms = NULL, pending_totp_session_hash = NULL, updated_at_ms = ?1
         WHERE id = 1",
        [now_ms()?],
    )?;
    Ok(())
}

fn audit(transaction: &Transaction<'_>, action: &str) -> Result<(), AuthError> {
    let ts = unix_time_ms().map_err(|_| AuthError::internal())?;
    storage_audit::insert_audit_structured(
        transaction,
        ts,
        action,
        "administrator",
        "auth",
        "administrator",
        &json!({}),
    )
    .map_err(|_| AuthError::internal())
}

fn validate_password(password: &str) -> Result<(), AuthError> {
    if password.is_empty() {
        return Err(AuthError::bad_request("password must not be empty"));
    }
    Ok(())
}

fn hash_password(password: &str) -> Result<String, AuthError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|_| AuthError::internal())
}

fn read_secret_file(
    path: &Path,
    minimum_length: usize,
) -> Result<String, Box<dyn Error + Send + Sync>> {
    let mut contents = String::new();
    File::open(path)?
        .take(4_097)
        .read_to_string(&mut contents)?;
    let token = contents.trim();
    if contents.len() > 4_096 || token.len() < minimum_length {
        return Err("secret file is empty, too short, or exceeds 4096 bytes".into());
    }
    Ok(token.to_owned())
}

fn verify_password(password: &str, encoded: &str) -> bool {
    if password.is_empty() {
        return false;
    }
    PasswordHash::new(encoded).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

fn totp(secret: &[u8], username: &str) -> Result<Totp, AuthError> {
    Builder::new()
        .with_secret(secret.to_vec())
        .with_account_name(username)
        .with_issuer(Some("Senlun"))
        .build()
        .map_err(|_| AuthError::internal())
}

fn checked_totp_step(secret: &[u8], username: &str, code: &str) -> Result<i64, AuthError> {
    if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(AuthError::unauthorized());
    }
    let seconds = u64::try_from(now_seconds()?).map_err(|_| AuthError::internal())?;
    let step = totp(secret, username)?
        .check(code, seconds)
        .ok_or(AuthError::unauthorized())?;
    i64::try_from(step).map_err(|_| AuthError::internal())
}

fn verify_totp(
    transaction: &Transaction<'_>,
    admin: &Admin,
    code: Option<&str>,
) -> Result<(), AuthError> {
    if let Some(secret) = &admin.totp_secret {
        let step = checked_totp_step(
            secret,
            &admin.username,
            code.ok_or(AuthError::unauthorized())?,
        )?;
        if step <= admin.totp_last_step {
            return Err(AuthError::unauthorized());
        }
        transaction.execute(
            "UPDATE auth_admin SET totp_last_step = ?1 WHERE id = 1",
            [step],
        )?;
    }
    Ok(())
}

fn now_seconds() -> Result<i64, AuthError> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AuthError::internal())?
        .as_secs();
    i64::try_from(seconds).map_err(|_| AuthError::internal())
}

fn now_ms() -> Result<i64, AuthError> {
    let ms = unix_time_ms().map_err(|_| AuthError::internal())?;
    i64::try_from(ms).map_err(|_| AuthError::internal())
}

fn random_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn random_secret() -> Vec<u8> {
    [
        Uuid::new_v4().as_bytes().as_slice(),
        Uuid::new_v4().as_bytes().as_slice(),
    ]
    .concat()
}

fn csrf_for_session(token: &str) -> String {
    hash_token(&format!("senlun-session-csrf:{token}"))
}

fn secure_equal(left: &str, right: &str) -> bool {
    bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

fn valid_token(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut result = None;
    for header in headers.get_all(header::COOKIE) {
        for pair in header.to_str().ok()?.split(';') {
            let Some((key, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if key == name {
                if result.is_some() || !valid_token(value) {
                    return None;
                }
                result = Some(value.to_owned());
            }
        }
    }
    result
}

fn verify_csrf(headers: &HeaderMap, expected: &str) -> Result<(), AuthError> {
    let supplied = headers
        .get("x-csrf-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !valid_token(supplied) || !secure_equal(supplied, expected) {
        return Err(AuthError {
            status: StatusCode::FORBIDDEN,
            message: "CSRF token is missing or invalid; refresh authentication status",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt;

    const TEST_ORIGIN: &str = "http://127.0.0.1:8080";
    // Exercise setup, login, and account operations with a one-character password.
    const PASSWORD: &str = "p";

    #[test]
    fn password_hashes_use_random_salts_and_verify() {
        let first = hash_password(PASSWORD).unwrap();
        let second = hash_password(PASSWORD).unwrap();
        assert_ne!(first, second);
        assert!(first.starts_with("$argon2id$v=19$"));
        assert!(verify_password(PASSWORD, &first));
        assert!(verify_password(PASSWORD, &second));
        assert!(!verify_password("wrong", &first));
        assert!(!verify_password("", &first));
        assert!(!verify_password(PASSWORD, "invalid PHC string"));
    }

    #[test]
    fn stored_argon2id_phc_hashes_remain_verifiable() {
        // Published PHC reference vector; persisted hashes retain their own parameters.
        let encoded = "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
        assert!(verify_password("password", encoded));
        assert!(!verify_password("wrong", encoded));
    }

    fn state() -> (tempfile::TempDir, AuthState) {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("senlun.db");
        let storage = Arc::new(crate::storage::Storage::open(&database, 32 * 1024 * 1024).unwrap());
        let state = AuthState::new(
            storage,
            AuthConfig {
                public_url: TEST_ORIGIN.to_owned(),
                github: None,
            },
        )
        .unwrap();
        (directory, state)
    }

    async fn request(
        state: &AuthState,
        method: &str,
        path: &str,
        cookie: &str,
        csrf: Option<&str>,
        origin: Option<&str>,
        body: Value,
    ) -> Response {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if !cookie.is_empty() {
            builder = builder.header(header::COOKIE, cookie);
        }
        if let Some(csrf) = csrf {
            builder = builder.header("x-csrf-token", csrf);
        }
        if let Some(origin) = origin {
            builder = builder.header(header::ORIGIN, origin);
        }
        state
            .router()
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap()
    }

    fn response_cookie(response: &Response, name: &str) -> String {
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|value| value.starts_with(&format!("{name}=")))
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }

    async fn payload(response: Response) -> Value {
        serde_json::from_slice(&to_bytes(response.into_body(), 16 * 1024).await.unwrap()).unwrap()
    }

    async fn anonymous(state: &AuthState) -> (String, String) {
        let response = request(
            state,
            "GET",
            "/api/auth/status",
            "",
            None,
            None,
            json!(null),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        let cookie = response_cookie(&response, state.csrf_cookie_name());
        let body = payload(response).await;
        (cookie, body["csrf_token"].as_str().unwrap().to_owned())
    }

    async fn initialize(state: &AuthState) -> (String, String) {
        let (cookie, csrf) = anonymous(state).await;
        let response = request(
            state,
            "POST",
            "/api/auth/setup",
            &cookie,
            Some(&csrf),
            Some(TEST_ORIGIN),
            json!({ "username": "admin", "password": PASSWORD }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response_cookie(&response, state.session_cookie_name());
        let body = payload(response).await;
        assert_eq!(body["logged_in"], true);
        (cookie, body["csrf_token"].as_str().unwrap().to_owned())
    }

    fn headers(cookie: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        headers
    }

    #[test]
    fn authentication_page_limit_rejects_growth_past_a_partial_page() {
        use crate::storage::metrics::configure_limit;
        let connection = Connection::open_in_memory().unwrap();
        let page_size: i64 = connection
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap();
        assert!(
            configure_limit(&connection, "main", u64::try_from(page_size - 1).unwrap()).is_err()
        );
        configure_limit(
            &connection,
            "main",
            u64::try_from(page_size * 2 + 1).unwrap(),
        )
        .unwrap();
        let max_pages: i64 = connection
            .query_row("PRAGMA max_page_count", [], |row| row.get(0))
            .unwrap();
        assert_eq!(max_pages, 2);
        connection
            .execute("CREATE TABLE capacity_test(data BLOB)", [])
            .unwrap();
        let error = connection
            .execute(
                "INSERT INTO capacity_test VALUES (zeroblob(?1))",
                [page_size],
            )
            .unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DiskFull)
        );
    }

    #[tokio::test]
    async fn initialization_requires_origin_and_csrf_and_is_single_use() {
        let (_directory, state) = state();
        assert!(
            state
                .authorize(&HeaderMap::new(), false, false)
                .await
                .is_err()
        );
        let (cookie, csrf) = anonymous(&state).await;
        let body = json!({ "username": "admin", "password": PASSWORD });
        let missing_origin = request(
            &state,
            "POST",
            "/api/auth/setup",
            &cookie,
            Some(&csrf),
            None,
            body.clone(),
        )
        .await;
        assert_eq!(missing_origin.status(), StatusCode::FORBIDDEN);
        let missing_csrf = request(
            &state,
            "POST",
            "/api/auth/setup",
            &cookie,
            None,
            Some(TEST_ORIGIN),
            body.clone(),
        )
        .await;
        assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);
        let (session_cookie, _) = initialize(&state).await;
        let repeated = request(
            &state,
            "POST",
            "/api/auth/setup",
            &cookie,
            Some(&csrf),
            Some(TEST_ORIGIN),
            body,
        )
        .await;
        assert_eq!(repeated.status(), StatusCode::CONFLICT);
        assert!(
            state
                .authorize(&HeaderMap::new(), false, true)
                .await
                .is_err()
        );
        assert!(
            state
                .authorize(&HeaderMap::new(), true, false)
                .await
                .is_err()
        );
        assert!(
            state
                .authorize(&HeaderMap::new(), false, false)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            state
                .authorize(&headers(&session_cookie), true, true)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn concurrent_initialization_creates_exactly_one_administrator() {
        let (directory, first) = state();
        let second_storage = Arc::new(
            crate::storage::Storage::open(&directory.path().join("senlun.db"), 32 * 1024 * 1024)
                .unwrap(),
        );
        let second = AuthState::new(second_storage, AuthConfig::default()).unwrap();
        let (cookie, csrf) = anonymous(&first).await;
        let body = json!({ "username": "admin", "password": PASSWORD });
        let (left, right) = tokio::join!(
            request(
                &first,
                "POST",
                "/api/auth/setup",
                &cookie,
                Some(&csrf),
                Some(TEST_ORIGIN),
                body.clone(),
            ),
            request(
                &second,
                "POST",
                "/api/auth/setup",
                &cookie,
                Some(&csrf),
                Some(TEST_ORIGIN),
                body,
            ),
        );
        let statuses = [left.status(), right.status()];
        assert_eq!(
            statuses
                .iter()
                .filter(|status| **status == StatusCode::OK)
                .count(),
            1
        );
        assert_eq!(
            statuses
                .iter()
                .filter(|status| **status == StatusCode::CONFLICT)
                .count(),
            1
        );
        let reader = first.inner.storage.main_reader().unwrap();
        let count: i64 = reader
            .query_row("SELECT COUNT(*) FROM auth_admin", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn password_change_revokes_all_sessions_and_old_password() {
        let (_directory, state) = state();
        let (first_cookie, first_csrf) = initialize(&state).await;
        let (anonymous_cookie, csrf) = anonymous(&state).await;
        let login = request(
            &state,
            "POST",
            "/api/auth/login",
            &anonymous_cookie,
            Some(&csrf),
            Some(TEST_ORIGIN),
            json!({ "username": "admin", "password": PASSWORD }),
        )
        .await;
        assert_eq!(login.status(), StatusCode::OK);
        let second_cookie = response_cookie(&login, state.session_cookie_name());
        let change = request(
            &state,
            "POST",
            "/api/auth/password",
            &first_cookie,
            Some(&first_csrf),
            Some(TEST_ORIGIN),
            json!({ "current_password": PASSWORD, "new_password": "q" }),
        )
        .await;
        assert_eq!(change.status(), StatusCode::OK);
        assert!(
            state
                .session(&headers(&first_cookie))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            state
                .session(&headers(&second_cookie))
                .await
                .unwrap()
                .is_none()
        );
        let old_login = request(
            &state,
            "POST",
            "/api/auth/login",
            &anonymous_cookie,
            Some(&csrf),
            Some(TEST_ORIGIN),
            json!({ "username": "admin", "password": PASSWORD }),
        )
        .await;
        assert_eq!(old_login.status(), StatusCode::UNAUTHORIZED);
        let new_login = request(
            &state,
            "POST",
            "/api/auth/login",
            &anonymous_cookie,
            Some(&csrf),
            Some(TEST_ORIGIN),
            json!({ "username": "admin", "password": "q" }),
        )
        .await;
        assert_eq!(new_login.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn complete_sessions_survive_twelve_hours_and_service_restart() {
        let (directory, state) = state();
        initialize(&state).await;
        let (anonymous_cookie, csrf) = anonymous(&state).await;
        let login = request(
            &state,
            "POST",
            "/api/auth/login",
            &anonymous_cookie,
            Some(&csrf),
            Some(TEST_ORIGIN),
            json!({ "username": "admin", "password": PASSWORD }),
        )
        .await;
        assert_eq!(login.status(), StatusCode::OK);
        let cookie = response_cookie(&login, state.session_cookie_name());
        let set_cookie = login.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(set_cookie.contains("Max-Age=2592000"));
        let session = state.session(&headers(&cookie)).await.unwrap().unwrap();
        let token_hash = session.token_hash;
        state
            .database(move |connection| {
                let ttl: i64 = connection.query_row(
                    "SELECT expires_at_ms - created_at_ms FROM auth_sessions WHERE token_hash = ?1",
                    [&token_hash],
                    |row| row.get(0),
                )?;
                assert_eq!(ttl, 30 * 24 * 60 * 60 * 1_000);
                // Model a login made thirteen hours ago, beyond the previous limit.
                connection.execute(
                    "UPDATE auth_sessions SET created_at_ms = created_at_ms - ?1, expires_at_ms = expires_at_ms - ?1 WHERE token_hash = ?2",
                    params![13 * 60 * 60 * 1_000_i64, token_hash],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(state);
        let restarted_storage = Arc::new(
            crate::storage::Storage::open(&directory.path().join("senlun.db"), 32 * 1024 * 1024)
                .unwrap(),
        );
        let restarted = AuthState::new(
            restarted_storage,
            AuthConfig {
                public_url: TEST_ORIGIN.to_owned(),
                github: None,
            },
        )
        .unwrap();
        let response = request(
            &restarted,
            "GET",
            "/api/auth/status",
            &cookie,
            None,
            None,
            json!(null),
        )
        .await;
        assert_eq!(payload(response).await["logged_in"], true);
        restarted
            .database(|connection| {
                connection.execute(
                    "UPDATE auth_sessions SET created_at_ms = 0, expires_at_ms = 0",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(
            restarted
                .session(&headers(&cookie))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn sessions_expire_are_bounded_and_partial_oauth_cannot_authorize() {
        let (_directory, state) = state();
        initialize(&state).await;
        let partial = state
            .database(|connection| {
                let transaction = connection.transaction()?;
                for _ in 0..12 {
                    insert_session(&transaction, true)?;
                }
                let partial = insert_session(&transaction, false)?;
                let partial_ttl: i64 = transaction.query_row(
                    "SELECT expires_at_ms - created_at_ms FROM auth_sessions WHERE token_hash = ?1",
                    [hash_token(&partial)],
                    |row| row.get(0),
                )?;
                assert_eq!(partial_ttl, 10 * 60 * 1_000);
                let count: i64 =
                    transaction
                        .query_row("SELECT COUNT(*) FROM auth_sessions", [], |row| row.get(0))?;
                assert_eq!(count, MAX_SESSIONS);
                transaction.commit()?;
                Ok(partial)
            })
            .await
            .unwrap();
        let cookie = format!("{}={partial}", state.session_cookie_name());
        assert!(
            state
                .candidate_session(&headers(&cookie))
                .await
                .unwrap()
                .is_some()
        );
        assert!(state.session(&headers(&cookie)).await.unwrap().is_none());
        assert!(
            state
                .authorize(&headers(&cookie), true, false)
                .await
                .is_err()
        );
        assert!(
            state
                .authorize(&headers(&cookie), false, true)
                .await
                .is_err()
        );
        state
            .database(|connection| {
                connection.execute(
                    "UPDATE auth_sessions SET created_at_ms = 0, expires_at_ms = 0",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(
            state
                .candidate_session(&headers(&cookie))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn totp_accepts_a_step_once_and_stale_sessions_cannot_modify_account() {
        let (_directory, state) = state();
        let (cookie, _) = initialize(&state).await;
        let session = state.session(&headers(&cookie)).await.unwrap().unwrap();
        state
            .database(move |connection| {
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let secret = random_secret();
                transaction.execute(
                    "UPDATE auth_admin SET totp_secret = ?1 WHERE id = 1",
                    [&secret],
                )?;
                let administrator = admin(&transaction)?.unwrap();
                let seconds = u64::try_from(now_seconds()?).unwrap();
                let code = totp(&secret, &administrator.username)?
                    .generate(seconds)
                    .to_string();
                verify_totp(&transaction, &administrator, Some(&code))?;
                let administrator = admin(&transaction)?.unwrap();
                assert!(verify_totp(&transaction, &administrator, Some(&code)).is_err());
                revoke_sessions(&transaction)?;
                assert!(require_current_session(&transaction, &session, true).is_err());
                transaction.commit()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    #[test]
    fn authentication_rejects_unmanaged_database_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("unmanaged.db");
        let connection = Connection::open(&path).unwrap();
        assert!(crate::storage::Storage::open(&path, 32 * 1024 * 1024).is_err());
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 0);
    }

    #[tokio::test]
    async fn slow_oauth_identity_does_not_block_admin_or_credential_revocation() {
        let (_directory, state) = state();
        let (cookie, csrf) = initialize(&state).await;
        let auth_version = state
            .database(|connection| {
                Ok(admin(connection)?
                    .ok_or(AuthError::unauthorized())?
                    .auth_version)
            })
            .await
            .unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let oauth_state = state.clone();
        let callback = tokio::spawn(async move {
            oauth_session_after_identity(&oauth_state, auth_version, 42, async move {
                // Simulate an external identity lookup without contacting GitHub.
                let _ = entered_tx.send(());
                release_rx.await.map_err(|_| AuthError::internal())?;
                Ok(GithubIdentity { id: 42 })
            })
            .await
        });
        entered_rx.await.unwrap();
        let admin_lease = state.session_gate.acquire(false).await.unwrap();
        let admin_headers = headers(&cookie);
        let authorization = crate::session_gate::scope(
            Some(admin_lease),
            state.authorize(&admin_headers, true, true),
        )
        .await
        .unwrap();
        assert!(authorization.is_some());
        let response = request(
            &state,
            "POST",
            "/api/auth/password",
            &cookie,
            Some(&csrf),
            Some(TEST_ORIGIN),
            json!({"current_password":PASSWORD,"new_password":"replacement password during OAuth lookup"}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        release_tx.send(()).unwrap();
        let error = callback.await.unwrap().unwrap_err();
        assert_eq!(error.status, StatusCode::UNAUTHORIZED);
        assert!(state.session(&admin_headers).await.unwrap().is_none());
        let sessions = state
            .database(|connection| {
                Ok(
                    connection.query_row("SELECT count(*) FROM auth_sessions", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(
            sessions, 0,
            "an old OAuth flow must not recreate a revoked session"
        );
    }

    #[tokio::test]
    async fn cancelled_authentication_worker_keeps_its_exclusive_session_lease() {
        let (_directory, state) = state();
        let gate = state.session_gate.clone();
        let lease = gate.acquire(true).await.unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::sync_channel(1);
        let request = tokio::spawn(crate::session_gate::scope(Some(lease), async move {
            state
                .database(move |_| {
                    let _ = started_tx.send(());
                    finish_rx
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|_| AuthError::internal())?;
                    Ok(())
                })
                .await
        }));
        started_rx.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(
            !gate.write_available(),
            "authentication cancellation must retain the running worker's exclusive lease"
        );
        finish_tx.send(()).unwrap();
        let next_admin = gate.acquire(false).await.unwrap();
        drop(next_admin);
        assert!(gate.write_available());
    }

    #[tokio::test]
    async fn password_work_does_not_hold_database_write_lock() {
        let (directory, state) = state();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::sync_channel(1);
        let worker_state = state.clone();
        let worker = tokio::spawn(async move {
            worker_state
                .password_work(move || {
                    let _ = started_tx.send(());
                    finish_rx
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|_| AuthError::internal())?;
                    Ok(())
                })
                .await
        });
        started_rx.await.unwrap();
        assert!(!state.initialized().await.unwrap());
        let mut writer = Connection::open(directory.path().join("senlun.db")).unwrap();
        writer.busy_timeout(Duration::from_millis(100)).unwrap();
        let transaction = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        transaction.commit().unwrap();
        finish_tx.send(()).unwrap();
        worker.await.unwrap().unwrap();
    }

    #[test]
    fn schema_creation_rolls_back_and_sensitive_cookie_options_are_fixed() {
        let mut connection = Connection::open_in_memory().unwrap();
        {
            let transaction = connection.transaction().unwrap();
            transaction
                .execute_batch(crate::storage::schema::CONTROL_SCHEMA_SQL)
                .unwrap();
        }
        let tables: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name LIKE 'auth_%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
        let (_directory, state) = state();
        let mut response = Json(json!({})).into_response();
        state
            .set_cookie(
                &mut response,
                state.session_cookie_name(),
                &random_token(),
                SESSION_TTL,
            )
            .unwrap();
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.contains("HttpOnly; SameSite=Lax; Max-Age=2592000"));
        assert!(!cookie.contains("Domain="));
    }

    #[test]
    fn origin_validation_rejects_insecure_remote_urls_and_forwarded_headers() {
        let (_directory, state) = state();
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        headers.insert(
            "x-forwarded-host",
            HeaderValue::from_static("trusted.example"),
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://trusted.example"),
        );
        assert!(state.verify_origin(&headers).is_err());
        let config = AuthConfig {
            public_url: "http://senlun.example.com".to_owned(),
            ..AuthConfig::default()
        };
        assert!(AuthState::new(Arc::clone(&state.inner.storage), config).is_err());
        let mut duplicate = HeaderMap::new();
        let token = random_token();
        duplicate.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("senlun_session={token}; senlun_session={token}"))
                .unwrap(),
        );
        assert!(cookie(&duplicate, "senlun_session").is_none());
    }

    #[tokio::test]
    async fn unconfigured_and_malformed_oauth_callbacks_do_not_consume_login_budget() {
        let (_directory, state) = state();
        initialize(&state).await;
        let (anon_cookie, anon_csrf) = anonymous(&state).await;
        for _ in 0..=MAX_ATTEMPTS {
            let response = request(
                &state,
                "GET",
                "/api/auth/oauth/callback",
                "",
                None,
                None,
                json!(null),
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let login = request(
            &state,
            "POST",
            "/api/auth/login",
            &anon_cookie,
            Some(&anon_csrf),
            Some(TEST_ORIGIN),
            json!({ "username": "admin", "password": PASSWORD }),
        )
        .await;
        assert_eq!(login.status(), StatusCode::OK);
    }

    fn oauth_state() -> (tempfile::TempDir, std::path::PathBuf, AuthState) {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("senlun.db");
        let storage = Arc::new(crate::storage::Storage::open(&database, 32 * 1024 * 1024).unwrap());
        let state = AuthState::new(
            storage,
            AuthConfig {
                public_url: TEST_ORIGIN.to_owned(),
                github: Some(GithubOAuthConfig {
                    client_id: "synthetic-client".to_owned(),
                    client_secret: "synthetic-secret".to_owned(),
                    allowed_user_id: 42,
                }),
            },
        )
        .unwrap();
        (directory, database, state)
    }

    async fn insert_oauth_flow(
        state: &AuthState,
        state_hash: String,
        binding_hash: String,
        verifier: &'static str,
    ) -> i64 {
        state
            .database(move |connection| {
                let version = admin(connection)?
                    .ok_or(AuthError::unauthorized())?
                    .auth_version;
                let now = now_ms()?;
                connection.execute(
                    "INSERT INTO auth_oauth_flows (state_hash, binding_hash, verifier, auth_version, created_at_ms, expires_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        state_hash,
                        binding_hash,
                        verifier,
                        version,
                        now,
                        now + FLOW_TTL_MS,
                    ],
                )?;
                Ok(version)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn unmatched_oauth_callback_stays_read_only_and_uncounted() {
        let (_directory, _database, state) = oauth_state();
        initialize(&state).await;

        let flow_state = random_token();
        let valid_binding = random_token();
        let wrong_binding = random_token();
        let state_hash = hash_token(&flow_state);
        let binding_hash = hash_token(&valid_binding);
        insert_oauth_flow(
            &state,
            state_hash.clone(),
            binding_hash.clone(),
            "synthetic-verifier-000000000000000000000000",
        )
        .await;

        let control_path = state.inner.storage.active_control_path().to_path_buf();
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let writer = std::thread::spawn(move || {
            let mut connection = Connection::open(&control_path).unwrap();
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            let _ = locked_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(transaction);
        });
        locked_rx.await.unwrap();

        let wrong_cookie = format!("{}={wrong_binding}", state.oauth_cookie_name());
        let callback_path = format!("/api/auth/oauth/callback?code=synthetic&state={flow_state}");
        let wrong = timeout(
            Duration::from_secs(2),
            request(
                &state,
                "GET",
                &callback_path,
                &wrong_cookie,
                None,
                None,
                json!(null),
            ),
        )
        .await
        .expect("unmatched callback must not wait for a SQLite write reservation");
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(state.inner.oauth_attempts.lock().unwrap().len(), 0);

        release_tx.send(()).unwrap();
        writer.join().unwrap();

        let (verifier, _) = consume_oauth_flow(&state, state_hash, binding_hash)
            .await
            .unwrap();
        assert_eq!(verifier, "synthetic-verifier-000000000000000000000000");
    }

    #[tokio::test]
    async fn oauth_callback_rate_limit_requires_a_matching_flow_and_is_isolated() {
        let (_directory, _database, state) = oauth_state();
        initialize(&state).await;
        let (anon_cookie, anon_csrf) = anonymous(&state).await;

        let state_hash = hash_token(&random_token());
        let binding_hash = hash_token(&random_token());
        let auth_version = insert_oauth_flow(
            &state,
            state_hash.clone(),
            binding_hash.clone(),
            "synthetic-verifier-000000000000000000000000",
        )
        .await;

        let (verifier, version) =
            consume_oauth_flow(&state, state_hash.clone(), binding_hash.clone())
                .await
                .unwrap();
        assert_eq!(verifier, "synthetic-verifier-000000000000000000000000");
        assert_eq!(version, auth_version);
        assert_eq!(state.inner.oauth_attempts.lock().unwrap().len(), 1);
        let replay = consume_oauth_flow(&state, state_hash, binding_hash)
            .await
            .unwrap_err();
        assert_eq!(replay.status, StatusCode::UNAUTHORIZED);
        assert_eq!(state.inner.oauth_attempts.lock().unwrap().len(), 1);

        for _ in 1..MAX_ATTEMPTS {
            state.allow_oauth_attempt().unwrap();
        }
        let next_state_hash = hash_token(&random_token());
        let next_binding_hash = hash_token(&random_token());
        insert_oauth_flow(
            &state,
            next_state_hash.clone(),
            next_binding_hash.clone(),
            "synthetic-verifier-2-0000000000000000000000",
        )
        .await;
        let limited = consume_oauth_flow(&state, next_state_hash, next_binding_hash)
            .await
            .unwrap_err();
        assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);

        let login = request(
            &state,
            "POST",
            "/api/auth/login",
            &anon_cookie,
            Some(&anon_csrf),
            Some(TEST_ORIGIN),
            json!({ "username": "admin", "password": PASSWORD }),
        )
        .await;
        assert_eq!(login.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn password_hashing_and_pre_auth_checks_do_not_hold_session_gate() {
        let (_directory, state) = state();
        initialize(&state).await;
        let (anon_cookie, anon_csrf) = anonymous(&state).await;

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::sync_channel(1);
        let worker_state = state.clone();
        let worker = tokio::spawn(async move {
            worker_state
                .password_work(move || {
                    let _ = started_tx.send(());
                    finish_rx
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|_| AuthError::internal())?;
                    Ok(())
                })
                .await
        });
        started_rx.await.unwrap();
        assert!(state.session_gate.write_available());
        let admin_lease = state.session_gate.acquire(false).await.unwrap();
        finish_tx.send(()).unwrap();
        worker.await.unwrap().unwrap();

        let bad_origin = timeout(
            Duration::from_secs(5),
            request(
                &state,
                "POST",
                "/api/auth/login",
                &anon_cookie,
                Some(&anon_csrf),
                None,
                json!({ "username": "admin", "password": "wrong" }),
            ),
        )
        .await
        .expect("pre-auth origin check must not wait on session gate");
        assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

        let wrong_password = timeout(
            Duration::from_secs(5),
            request(
                &state,
                "POST",
                "/api/auth/login",
                &anon_cookie,
                Some(&anon_csrf),
                Some(TEST_ORIGIN),
                json!({ "username": "admin", "password": "wrong" }),
            ),
        )
        .await
        .expect("password verification must not wait on session gate");
        assert_eq!(wrong_password.status(), StatusCode::UNAUTHORIZED);

        let empty_logout = timeout(
            Duration::from_secs(5),
            request(
                &state,
                "POST",
                "/api/auth/logout",
                &anon_cookie,
                Some(&anon_csrf),
                Some(TEST_ORIGIN),
                json!({}),
            ),
        )
        .await
        .expect("logout without a session must not wait on session gate");
        assert_eq!(empty_logout.status(), StatusCode::OK);

        drop(admin_lease);
        assert!(state.session_gate.write_available());
    }

    #[tokio::test]
    async fn authenticated_account_mutations_are_isolated_from_login_budget() {
        let (_directory, state) = state();
        let (session_cookie, session_csrf) = initialize(&state).await;
        let (anon_cookie, anon_csrf) = anonymous(&state).await;

        // initialize() already consumed one attempt in the shared login bucket.
        for _ in 1..MAX_ATTEMPTS {
            state.allow_attempt().unwrap();
        }
        let limited = request(
            &state,
            "POST",
            "/api/auth/login",
            &anon_cookie,
            Some(&anon_csrf),
            Some(TEST_ORIGIN),
            json!({ "username": "admin", "password": PASSWORD }),
        )
        .await;
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);

        let change = request(
            &state,
            "POST",
            "/api/auth/password",
            &session_cookie,
            Some(&session_csrf),
            Some(TEST_ORIGIN),
            json!({ "current_password": PASSWORD, "new_password": "updated" }),
        )
        .await;
        assert_eq!(change.status(), StatusCode::OK);
    }
}
