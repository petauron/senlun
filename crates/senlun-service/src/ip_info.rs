//! Opt-in, admin-only IP enrichment. No Agent command channel or plugin runtime.
use crate::{
    ApiError, AppState,
    storage::{Storage, StorageError, format_timestamp},
};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::RwLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const MAX_CACHE: u16 = 256;
const MAX_BODY: usize = 256 * 1024;
const MAX_ENTRY: usize = 16 * 1024;
const DAY: u64 = 86_400;
const GRACE: u64 = DAY;
const SCHEMA_VERSION: u64 = 1;
const PROVIDER: &str = "https://ip.net.coffee";

pub(crate) struct IpInfo {
    client: reqwest::Client,
    entries: RwLock<HashMap<String, Entry>>,
    provider: Mutex<ProviderState>,
}
#[derive(Default)]
struct ProviderState {
    next_request: Option<Instant>,
    day: u64,
    calls: u32,
    minute: u64,
    minute_calls: u32,
}
#[derive(Clone)]
pub(crate) struct Entry {
    data: Value,
    updated: u64,
    ttl: u64,
}

impl IpInfo {
    pub(crate) fn new(entries: HashMap<String, Entry>) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(6))
                .connect_timeout(Duration::from_secs(3))
                .no_proxy()
                .build()?,
            entries: RwLock::new(entries),
            provider: Mutex::new(ProviderState::default()),
        })
    }

    fn cached_entry(&self, key: &str) -> Result<Option<Entry>, ApiError> {
        let entries = self
            .entries
            .read()
            .map_err(|_| ApiError::unavailable("IP cache unavailable"))?;
        Ok(entries.get(key).cloned())
    }

    fn store_entry(&self, key: String, entry: Entry) -> Result<(), ApiError> {
        let mut entries = self
            .entries
            .write()
            .map_err(|_| ApiError::unavailable("IP cache unavailable"))?;
        entries.insert(key, entry);
        if entries.len() > usize::from(MAX_CACHE)
            && let Some(oldest) = entries
                .iter()
                .min_by(|(left_key, left), (right_key, right)| {
                    left.updated
                        .cmp(&right.updated)
                        .then_with(|| left_key.cmp(right_key))
                })
                .map(|(key, _)| key.clone())
        {
            entries.remove(&oldest);
        }
        Ok(())
    }

    #[cfg(test)]
    async fn fetch(
        &self,
        state: &AppState,
        provider: &mut ProviderState,
        ip: IpAddr,
    ) -> Result<Value, ApiError> {
        let request = |url: String| async move { self.request(&url).await };
        self.fetch_with(state, provider, ip, request).await
    }

    async fn fetch_with<F, Fut>(
        &self,
        state: &AppState,
        provider: &mut ProviderState,
        ip: IpAddr,
        request: F,
    ) -> Result<Value, ApiError>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<Value, ApiError>>,
    {
        let clock = || crate::current_time().map(|ms| ms / 1000);
        self.fetch_at(state, provider, ip, request, clock).await
    }

    async fn fetch_at<F, Fut, C>(
        &self,
        state: &AppState,
        provider: &mut ProviderState,
        ip: IpAddr,
        request: F,
        mut clock: C,
    ) -> Result<Value, ApiError>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<Value, ApiError>>,
        C: FnMut() -> Result<u64, ApiError>,
    {
        let now = clock()?;
        let key = ip.to_string();
        let old = self.cached_entry(&key)?;
        if let Some(entry) = &old
            && !entry.stale(now)
        {
            return Ok(envelope(entry, now, "hit", None));
        }
        if provider.day != now / DAY {
            provider.day = now / DAY;
            provider.calls = 0;
        }
        if provider.minute != now / 60 {
            provider.minute = now / 60;
            provider.minute_calls = 0;
        }
        if provider.calls >= 200
            || provider.minute_calls >= 6
            || provider
                .next_request
                .is_some_and(|next| Instant::now() < next)
        {
            return stale_or_error(old.as_ref(), now, "IP information rate limit; retry later");
        }
        provider.calls += 1;
        provider.minute_calls += 1;
        // Set before I/O so cancellation cannot bypass the cooldown.
        provider.next_request = Some(Instant::now() + Duration::from_secs(10));
        let url = format!("{PROVIDER}/api/ip/lookup/{ip}");
        let result = request(url).await.and_then(|raw| {
            let data = normalize_lookup(&raw, ip)?;
            if data["reputation"]["trust_score"].is_null()
                && old
                    .as_ref()
                    .is_some_and(|entry| entry.data["reputation"]["trust_score"].is_number())
            {
                return Err(ApiError::unavailable("IP score unavailable"));
            }
            Ok(data)
        });
        if let Ok(data) = result {
            let completed_at = clock()?;
            let entry = Entry {
                data,
                updated: completed_at,
                ttl: DAY,
            };
            // A successful response is durable before it is visible in memory.
            let saved_key = key.clone();
            let saved_entry = entry.clone();
            state
                .database(move |storage| storage.save_ip_info_cache(&saved_key, &saved_entry))
                .await?;
            let result = envelope(&entry, completed_at, "miss", None);
            self.store_entry(key, entry)?;
            // Clear the in-flight cancellation guard; minute/day counters govern pacing.
            provider.next_request = None;
            Ok(result)
        } else {
            provider.next_request = Some(Instant::now() + Duration::from_secs(300));
            let failed_at = clock()?;
            stale_or_error(old.as_ref(), failed_at, "IP provider unavailable")
        }
    }

    async fn request(&self, url: &str) -> Result<Value, ApiError> {
        let mut response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| ApiError::unavailable("IP provider unavailable"))?;
        if response
            .content_length()
            .is_some_and(|size| size > MAX_BODY as u64)
        {
            return Err(ApiError::unavailable("IP response too large"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ApiError::unavailable("IP response failed"))?
        {
            if bytes.len() + chunk.len() > MAX_BODY {
                return Err(ApiError::unavailable("IP response too large"));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable("invalid IP response"))
    }
}

impl Entry {
    fn stale(&self, now: u64) -> bool {
        now < self.updated || now >= self.updated.saturating_add(self.ttl)
    }

    fn within_grace(&self, now: u64) -> bool {
        now < self.updated.saturating_add(self.ttl).saturating_add(GRACE)
    }
}

pub(crate) fn create_schema(db: &Connection) -> rusqlite::Result<()> {
    // Leave room for TTL and stale grace inside the RFC 3339 calendar range.
    db.execute_batch(
        "CREATE TABLE ip_info_cache (
            cache_key TEXT PRIMARY KEY CHECK(length(cache_key) BETWEEN 3 AND 51),
            data TEXT NOT NULL CHECK(json_valid(data) AND length(CAST(data AS BLOB)) <= 16384),
            updated_at INTEGER NOT NULL CHECK(updated_at > 0 AND updated_at <= 253402127999)
        ) WITHOUT ROWID;",
    )
}

impl Storage {
    pub(crate) fn ip_info_cache(&self) -> Result<HashMap<String, Entry>, StorageError> {
        let db = self.connection()?;
        let mut statement = db.prepare(
            "SELECT cache_key,data,updated_at FROM ip_info_cache
             ORDER BY updated_at DESC,cache_key DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([MAX_CACHE], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut entries = HashMap::new();
        for row in rows {
            let (key, raw, updated) = row?;
            let updated = u64::try_from(updated)
                .map_err(|_| StorageError::InvalidInput("invalid IP cache timestamp"))?;
            let (ip, suffixed_key) = if let Some((address, kind)) = key.rsplit_once(':')
                && matches!(kind, "false" | "true")
                && let Ok(ip) = address.parse::<IpAddr>()
                && public_ip(ip)
                && address == ip.to_string()
            {
                (ip, true)
            } else {
                let ip: IpAddr = key
                    .parse()
                    .map_err(|_| StorageError::InvalidInput("invalid IP cache address"))?;
                (ip, false)
            };
            let data: Value = serde_json::from_str(&raw)
                .map_err(|_| StorageError::InvalidInput("invalid IP cache data"))?;
            let family = if ip.is_ipv4() { 4 } else { 6 };
            let schema_version = data["schema_version"].as_u64();
            if !public_ip(ip)
                || (!suffixed_key && key != ip.to_string())
                || schema_version.is_none()
                || data["address"]["value"] != ip.to_string()
                || data["address"]["family"] != family
                || data["provider"]["id"] != "net-coffee"
            {
                return Err(StorageError::InvalidInput("invalid IP cache identity"));
            }
            if suffixed_key || schema_version != Some(SCHEMA_VERSION) {
                continue;
            }
            entries.insert(
                key,
                Entry {
                    data,
                    updated,
                    ttl: DAY,
                },
            );
        }
        Ok(entries)
    }

    fn save_ip_info_cache(&self, key: &str, entry: &Entry) -> Result<(), StorageError> {
        let raw = entry.data.to_string();
        if raw.len() > MAX_ENTRY {
            return Err(StorageError::InvalidInput("IP cache entry too large"));
        }
        let updated = i64::try_from(entry.updated)
            .map_err(|_| StorageError::InvalidInput("invalid IP cache timestamp"))?;
        let mut db = self.connection()?;
        let transaction = db.transaction()?;
        transaction.execute(
            "INSERT INTO ip_info_cache(cache_key,data,updated_at) VALUES(?1,?2,?3)
             ON CONFLICT(cache_key) DO UPDATE SET data=excluded.data,updated_at=excluded.updated_at",
            params![key, raw, updated],
        )?;
        transaction.execute(
            "DELETE FROM ip_info_cache WHERE cache_key NOT IN
             (SELECT cache_key FROM ip_info_cache ORDER BY updated_at DESC,cache_key DESC LIMIT ?1)",
            [MAX_CACHE],
        )?;
        transaction.commit()?;
        Ok(())
    }
}

fn envelope(entry: &Entry, now: u64, cache: &str, warning: Option<&str>) -> Value {
    json!({"ok":true,"data":entry.data,"meta":{
        "cache":cache,"stale":entry.stale(now),"warning":warning,
        "updated_at":format_timestamp(entry.updated * 1000),
        "expires_at":format_timestamp((entry.updated + entry.ttl) * 1000),
        "stale_until":format_timestamp((entry.updated + entry.ttl + GRACE) * 1000)}})
}
fn stale_or_error(old: Option<&Entry>, now: u64, warning: &str) -> Result<Value, ApiError> {
    if let Some(entry) = old.filter(|entry| entry.within_grace(now)) {
        return Ok(envelope(entry, now, "stale", Some(warning)));
    }
    Err(ApiError::unavailable(warning))
}

pub(crate) fn valid_address(raw: &str, ipv6: bool) -> bool {
    raw.is_empty()
        || raw
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_ipv6() == ipv6 && public_ip(ip))
}
pub(crate) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(matches!(a, 0 | 10 | 127 | 224..=255)
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192
                    && (b == 168 || (b == 0 && matches!(c, 0 | 2)) || (b == 88 && c == 99)))
                || (a == 198 && (matches!(b, 18 | 19) || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            (0x2000..0x4000).contains(&s[0])
                && !(s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8))
                && s[0] != 0x2002
                && !(s[0] == 0x3fff && s[1] <= 0xfff)
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Input {
    uuid: String,
    ip: String,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/api/admin/ip-info/v1/refresh", post(refresh))
}

const MAINLAND_CHINA_REGIONS: [&str; 13] = [
    "CN",
    "CHN",
    "CHINA",
    "PRC",
    "P.R.C.",
    "MAINLAND CHINA",
    "CHINA MAINLAND",
    "PEOPLE'S REPUBLIC OF CHINA",
    "中国",
    "中国大陆",
    "中国内地",
    "中华人民共和国",
    "🇨🇳",
];

fn is_mainland_china_region(region: &str) -> bool {
    let normalized = region
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase();
    MAINLAND_CHINA_REGIONS.contains(&normalized.as_str())
}

async fn validate(state: &AppState, input: &Input) -> Result<IpAddr, ApiError> {
    let ip = input
        .ip
        .parse::<IpAddr>()
        .map_err(|_| ApiError::bad_request("invalid IP"))?;
    if !public_ip(ip) || uuid::Uuid::parse_str(&input.uuid).is_err() {
        return Err(ApiError::bad_request("invalid public IP or node"));
    }
    let target = input.uuid.clone();
    let (enabled, node) = state
        .database(move |storage| {
            let settings = storage.settings()?;
            let db = storage.connection()?;
            let reported_region: Option<String> = db
                .query_row(
                    "SELECT region FROM nodes WHERE id = ?1 AND disabled_at_ms IS NULL",
                    [&target],
                    |row| row.get(0),
                )
                .optional()?;
            let options = if reported_region.is_some() {
                crate::control::options_or_none(&db, &target)?
            } else {
                None
            };
            Ok((
                settings.ip_info_enabled,
                reported_region.map(|region| (region, options)),
            ))
        })
        .await?;
    if !enabled {
        return Err(ApiError::bad_request("IP information is disabled"));
    }
    let Some((reported_region, options)) = node else {
        return Err(ApiError::bad_request("node unavailable"));
    };
    let registered = options.as_ref().is_some_and(|opts| {
        [opts.ipv4.as_str(), opts.ipv6.as_str()]
            .iter()
            .any(|value| value.parse::<IpAddr>().ok() == Some(ip))
    });
    if !registered {
        return Err(ApiError::bad_request("IP is not registered to this node"));
    }
    let effective_region = options
        .as_ref()
        .map(|opts| opts.region.trim())
        .filter(|region| !region.is_empty())
        .unwrap_or_else(|| reported_region.trim());
    if is_mainland_china_region(effective_region) {
        return Err(ApiError::bad_request("mainland China nodes are excluded"));
    }
    Ok(ip)
}
async fn run(state: &AppState, input: &Input) -> Result<Value, ApiError> {
    let request = |url: String| async move { state.ip_info.request(&url).await };
    run_with(state, input, request).await
}
async fn run_with<F, Fut>(state: &AppState, input: &Input, request: F) -> Result<Value, ApiError>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<Value, ApiError>>,
{
    // One bounded serialized provider lane keeps validation fresh before any outbound
    // call and coalesces duplicate misses without blocking dashboard cache reads.
    let mut provider = state.ip_info.provider.lock().await;
    let ip = validate(state, input).await?;
    let mut base = state
        .ip_info
        .fetch_with(state, &mut provider, ip, request)
        .await?;
    base["data"]["uuid"] = json!(input.uuid);
    Ok(base)
}
async fn refresh(
    State(state): State<AppState>,
    Json(input): Json<Input>,
) -> Result<Json<Value>, ApiError> {
    run(&state, &input).await.map(Json)
}

pub(crate) async fn enrich_projection(
    state: &AppState,
    headers: &HeaderMap,
    projection: &mut crate::storage::ClientProjection,
) -> Result<(), ApiError> {
    let include_addresses = state.auth.authorize(headers, true, true).await.is_ok();
    if !include_addresses && !projection.scores_enabled {
        return Ok(());
    }
    let now = crate::current_time()? / 1000;
    let entries = projection
        .scores_enabled
        .then(|| state.ip_info.entries.read())
        .transpose()
        .map_err(|_| ApiError::unavailable("IP cache unavailable"))?;
    for (id, client) in &mut projection.clients {
        let Some(addresses) = projection.addresses.get(id) else {
            continue;
        };
        enrich_scores(
            client,
            addresses,
            entries.as_deref(),
            include_addresses,
            now,
        );
    }
    Ok(())
}

#[cfg(test)]
pub(crate) async fn projected_client(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
) -> Result<Value, ApiError> {
    let target = id.to_owned();
    let mut projection = state
        .database(move |db| db.emerald_dashboard(90, 100, Some(&target)))
        .await?;
    enrich_projection(state, headers, &mut projection).await?;
    Ok(projection.clients.remove(id).unwrap())
}

// Only attach cached scores to nodes already visible in this response. Public
// clients receive the family, score, and classification metadata without the
// registered address.
fn enrich_scores(
    value: &mut Value,
    addresses: &[String; 2],
    entries: Option<&HashMap<String, Entry>>,
    include_addresses: bool,
    now: u64,
) {
    if include_addresses {
        value["ipv4"] = json!(addresses[0]);
        value["ipv6"] = json!(addresses[1]);
    }
    if let Some(entries) = entries {
        let scores: Vec<Value> = addresses
            .iter()
            .zip([4, 6])
            .filter_map(|(address, family)| {
                let ip = address.parse::<IpAddr>().ok()?;
                let entry = entries
                    .get(&ip.to_string())
                    .filter(|entry| entry.within_grace(now));
                let score =
                    entry.and_then(|entry| entry.data["reputation"]["trust_score"].as_f64());
                let classification = entry.and_then(projected_classification);
                Some(json!({
                    "family": family,
                    "score": score,
                    "provider": "Net.Coffee",
                    "updated_at_unix_ms": entry.map(|entry| entry.updated * 1000),
                    "classification": classification
                }))
            })
            .collect();
        value["ip_scores"] = json!(scores);
    }
}

fn projected_classification(entry: &Entry) -> Option<Value> {
    let classification = entry.data.get("classification")?;
    let kind = classification["type"].as_str()?;
    let default_label = match kind {
        "native" => "原生 IP",
        "broadcast" => "广播 IP",
        "anycast" => "任播 IP",
        "unknown" => "未知",
        _ => return None,
    };
    let label = classification["label"]
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 64)
        .unwrap_or(default_label);
    let source = match classification["source"].as_str() {
        Some("provider_verdict") => "provider_verdict",
        Some("country_comparison") => "country_comparison",
        _ => "unavailable",
    };
    Some(json!({
        "type": kind,
        "label": label,
        "geolocated_country_code": country(classification, "geolocated_country_code"),
        "registered_country_code": country(classification, "registered_country_code"),
        "source": source
    }))
}

fn country(raw: &Value, key: &str) -> Value {
    raw[key]
        .as_str()
        .filter(|s| s.len() == 2 && s.bytes().all(|c| c.is_ascii_alphabetic()))
        .map_or(Value::Null, |s| json!(s.to_uppercase()))
}
fn normalize_lookup(raw: &Value, ip: IpAddr) -> Result<Value, ApiError> {
    let code = country(raw, "countryCode");
    if raw["ip"].as_str().and_then(|s| s.parse::<IpAddr>().ok()) != Some(ip)
        || raw["is_bogon"] == true
        || code.is_null()
    {
        return Err(ApiError::unavailable("invalid IP provider identity"));
    }
    let registered = country(raw, "registered_country_code");
    let verdict = raw["ai_verdict"]["label"].as_str().unwrap_or("");
    let (kind, label, source) = if verdict.contains("任播")
        || raw["public_service"]["service_type"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("anycast"))
    {
        ("anycast", "任播 IP", "provider_verdict")
    } else if verdict.contains("广播") {
        ("broadcast", "广播 IP", "provider_verdict")
    } else if verdict.contains("原生") {
        ("native", "原生 IP", "provider_verdict")
    } else if !registered.is_null() {
        if code == registered {
            ("native", "原生 IP", "country_comparison")
        } else {
            ("broadcast", "广播 IP", "country_comparison")
        }
    } else {
        ("unknown", "未知", "unavailable")
    };
    // Net.Coffee trust_score is a provider score, not an abuse percentage.
    let trust_score = raw["trust_score"]
        .as_f64()
        .filter(|score| (0.0..=100.0).contains(score));
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "excluded": code == "CN",
        "excluded_reason": if code == "CN" { json!("mainland_china") } else { Value::Null },
        "address": {
            "value": ip.to_string(),
            "family": if ip.is_ipv4() { 4 } else { 6 },
        },
        "country_code": code,
        "registered_country_code": registered,
        "classification": {
            "type": kind,
            "label": label,
            "geolocated_country_code": code,
            "registered_country_code": registered,
            "source": source,
        },
        "reputation": {
            "available": trust_score.is_some(),
            "trust_score": trust_score,
        },
        "provider": {
            "id": "net-coffee",
            "name": "Net.Coffee",
            "homepage": PROVIDER,
        },
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use axum::http::header;

    use super::*;

    fn test_state_with_node(ip_info_enabled: bool) -> (tempfile::TempDir, AppState, String) {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(&crate::ServiceConfig::with_database(
            directory.path().join("senlun.db"),
        ))
        .unwrap();
        let mut settings = state.storage.settings().unwrap();
        settings.private_site = false;
        settings.ip_info_enabled = ip_info_enabled;
        state.storage.save_settings(&settings).unwrap();
        let now_ms = crate::storage::unix_time_ms().unwrap();
        let secret = state.storage.create_enrollment(600, now_ms).unwrap();
        let request: senlun_protocol::EnrollmentRequest = serde_json::from_value(json!({
            "protocol_version": senlun_protocol::PROTOCOL_VERSION,
            "node_name": "Synthetic IP",
            "agent_version": "test",
            "region": "SG",
            "group": ""
        }))
        .unwrap();
        let enrolled = state
            .storage
            .enroll(
                &request,
                &crate::storage::hash_token(&secret.token),
                100,
                now_ms,
            )
            .unwrap();
        let options = json!({"ipv4": "198.51.100.10"}).to_string();
        state
            .storage
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO node_options (node_id, data) VALUES (?1, ?2)",
                params![enrolled.node_id, options],
            )
            .unwrap();
        (directory, state, enrolled.node_id)
    }

    async fn admin_headers(state: &AppState) -> HeaderMap {
        let (cookie, _) = crate::tests::initialize_admin(state).await;
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        headers
    }

    #[tokio::test]
    async fn cache_hits_do_not_consume_quota_and_expired_results_survive_limits() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(&crate::ServiceConfig::with_database(
            directory.path().join("senlun.db"),
        ))
        .unwrap();
        let service = &state.ip_info;
        let now = crate::current_time().unwrap() / 1000;
        let mut limit = ProviderState {
            day: now / DAY,
            calls: 200,
            ..ProviderState::default()
        };
        let ip: IpAddr = "1.1.1.1".parse().unwrap();
        let other: IpAddr = "8.8.8.8".parse().unwrap();
        service
            .store_entry(
                ip.to_string(),
                Entry {
                    data: json!({"test":true}),
                    updated: now,
                    ttl: 60,
                },
            )
            .unwrap();
        assert_eq!(
            service.fetch(&state, &mut limit, ip).await.unwrap()["meta"]["cache"],
            "hit"
        );
        service
            .store_entry(
                ip.to_string(),
                Entry {
                    data: json!({"test":true}),
                    updated: now - 61,
                    ttl: 60,
                },
            )
            .unwrap();
        assert_eq!(
            service.fetch(&state, &mut limit, ip).await.unwrap()["meta"]["cache"],
            "stale"
        );
        assert_eq!(limit.calls, 200);
        assert!(service.fetch(&state, &mut limit, other).await.is_err());
    }

    #[tokio::test]
    async fn mainland_china_precheck_blocks_variants_before_outbound_request() {
        let (_directory, state, node_id) = test_state_with_node(true);
        let input = Input {
            uuid: node_id.clone(),
            ip: "1.1.1.1".to_owned(),
        };
        let excluded = [
            "CN",
            " cn ",
            "CHN",
            "China",
            "PRC",
            "p.r.c.",
            "Mainland  China",
            "China Mainland",
            "People's Republic of China",
            "中国",
            "中国大陆",
            "中国内地",
            "中华人民共和国",
            "🇨🇳",
        ];
        let calls = AtomicUsize::new(0);
        let set_regions = |node_region: &str, manual_region: &str| {
            let db = state.storage.connection().unwrap();
            db.execute(
                "UPDATE nodes SET region = ?2 WHERE id = ?1",
                params![&node_id, node_region],
            )
            .unwrap();
            let data = json!({"ipv4": "1.1.1.1", "region": manual_region}).to_string();
            db.execute(
                "UPDATE node_options SET data = ?2 WHERE node_id = ?1",
                params![&node_id, data],
            )
            .unwrap();
        };
        let excluded_msg = "mainland China nodes are excluded";
        for region in excluded {
            set_regions("SG", region);
            let error = run_with(&state, &input, |_| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!({}))
            })
            .await
            .unwrap_err();
            assert_eq!(error.message, excluded_msg, "{region}");

            set_regions(region, "");
            let error = run_with(&state, &input, |_| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!({}))
            })
            .await
            .unwrap_err();
            assert_eq!(error.message, excluded_msg, "{region}");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        for allowed in ["HK", "中国香港", "MO", "TW"] {
            set_regions("SG", allowed);
            assert!(validate(&state, &input).await.is_ok(), "{allowed}");
            set_regions(allowed, "");
            assert!(validate(&state, &input).await.is_ok(), "{allowed}");
        }
        set_regions("中国香港", "");
        let response = run_with(&state, &input, |_| async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!({
                "ip": "1.1.1.1",
                "countryCode": "HK",
                "registered_country_code": "HK",
                "trust_score": 92.0
            }))
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(response["data"]["reputation"]["trust_score"], 92.0);
    }

    #[test]
    fn cache_loader_skips_older_schema_rows_reloads_current_and_rejects_corrupt() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("senlun.db");
        let now = crate::current_time().unwrap() / 1000;
        let current_ip: IpAddr = "1.1.1.1".parse().unwrap();
        let current_data = normalize_lookup(
            &json!({
                "ip": "1.1.1.1",
                "countryCode": "US",
                "registered_country_code": "US",
                "trust_score": 95.0
            }),
            current_ip,
        )
        .unwrap();
        assert_eq!(current_data["schema_version"], SCHEMA_VERSION);
        {
            let state =
                AppState::open(&crate::ServiceConfig::with_database(db_path.clone())).unwrap();
            let db = state.storage.connection().unwrap();
            let older_v6 = json!({
                "schema_version": 6,
                "address": {"value": "8.8.8.8", "family": 4},
                "provider": {"id": "net-coffee"}
            })
            .to_string();
            let older_plain = json!({
                "schema_version": 6,
                "address": {"value": "9.9.9.9", "family": 4},
                "provider": {"id": "net-coffee"}
            })
            .to_string();
            db.execute(
                "INSERT INTO ip_info_cache(cache_key,data,updated_at) VALUES(?1,?2,?3)",
                params!["8.8.8.8:false", older_v6, i64::try_from(now).unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO ip_info_cache(cache_key,data,updated_at) VALUES(?1,?2,?3)",
                params!["9.9.9.9", older_plain, i64::try_from(now).unwrap()],
            )
            .unwrap();
            drop(db);
            state
                .storage
                .save_ip_info_cache(
                    "1.1.1.1",
                    &Entry {
                        data: current_data,
                        updated: now,
                        ttl: DAY,
                    },
                )
                .unwrap();
        }

        let reopened =
            AppState::open(&crate::ServiceConfig::with_database(db_path.clone())).unwrap();
        let cache = &reopened.ip_info;
        assert!(cache.cached_entry("8.8.8.8:false").unwrap().is_none());
        assert!(cache.cached_entry("9.9.9.9").unwrap().is_none());
        let reloaded = cache.cached_entry("1.1.1.1").unwrap().unwrap();
        assert_eq!(reloaded.data["reputation"]["trust_score"], 95.0);

        {
            let db = reopened.storage.connection().unwrap();
            let corrupt = json!({
                "schema_version": SCHEMA_VERSION,
                "address": {"value": "1.1.1.1", "family": 4},
                "provider": {"id": "untrusted-provider"}
            })
            .to_string();
            db.execute(
                "INSERT INTO ip_info_cache(cache_key,data,updated_at) VALUES(?1,?2,?3)",
                params!["4.4.4.4", corrupt, i64::try_from(now).unwrap()],
            )
            .unwrap();
        }
        drop(reopened);
        assert!(AppState::open(&crate::ServiceConfig::with_database(db_path)).is_err());
    }

    #[tokio::test]
    async fn expired_cache_past_grace_is_not_projected_to_admin_or_visitors() {
        let (_directory, state, node_id) = test_state_with_node(true);
        let headers = admin_headers(&state).await;
        let now = crate::current_time().unwrap() / 1000;
        let ip: IpAddr = "198.51.100.10".parse().unwrap();
        let data = normalize_lookup(
            &json!({
                "ip": "198.51.100.10",
                "countryCode": "SG",
                "registered_country_code": "SG",
                "trust_score": 88.5
            }),
            ip,
        )
        .unwrap();

        state
            .ip_info
            .store_entry(
                ip.to_string(),
                Entry {
                    data: data.clone(),
                    updated: now - DAY - GRACE + 60,
                    ttl: DAY,
                },
            )
            .unwrap();
        for viewer_headers in [HeaderMap::new(), headers.clone()] {
            let client = projected_client(&state, &viewer_headers, &node_id)
                .await
                .unwrap();
            assert_eq!(client["ip_scores"][0]["score"], 88.5);
            assert_eq!(client["ip_scores"][0]["classification"]["type"], "native");
            assert!(client["ip_scores"][0]["updated_at_unix_ms"].is_number());
        }

        state
            .ip_info
            .store_entry(
                ip.to_string(),
                Entry {
                    data,
                    updated: now - DAY - GRACE,
                    ttl: DAY,
                },
            )
            .unwrap();
        for viewer_headers in [HeaderMap::new(), headers] {
            let client = projected_client(&state, &viewer_headers, &node_id)
                .await
                .unwrap();
            assert!(client["ip_scores"][0]["score"].is_null());
            assert!(client["ip_scores"][0]["classification"].is_null());
            assert!(client["ip_scores"][0]["updated_at_unix_ms"].is_null());
        }
    }

    #[tokio::test]
    async fn failed_fetch_rechecks_grace_deadline_after_outbound_io() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(&crate::ServiceConfig::with_database(
            directory.path().join("senlun.db"),
        ))
        .unwrap();
        let base_now = 1_700_000_000_u64;
        let ip: IpAddr = "1.1.1.1".parse().unwrap();
        state
            .ip_info
            .store_entry(
                ip.to_string(),
                Entry {
                    data: json!({"test": true}),
                    updated: base_now - DAY - GRACE + 5,
                    ttl: DAY,
                },
            )
            .unwrap();

        let clock_now = AtomicU64::new(base_now);
        let mut provider = ProviderState::default();
        let expired = state
            .ip_info
            .fetch_at(
                &state,
                &mut provider,
                ip,
                |_url| async {
                    clock_now.store(base_now + 10, Ordering::SeqCst);
                    Err(ApiError::unavailable("synthetic timeout"))
                },
                || Ok(clock_now.load(Ordering::SeqCst)),
            )
            .await;
        assert!(expired.is_err());

        clock_now.store(base_now, Ordering::SeqCst);
        let mut fresh_provider = ProviderState::default();
        let within = state
            .ip_info
            .fetch_at(
                &state,
                &mut fresh_provider,
                ip,
                |_url| async {
                    clock_now.store(base_now + 4, Ordering::SeqCst);
                    Err(ApiError::unavailable("synthetic timeout"))
                },
                || Ok(clock_now.load(Ordering::SeqCst)),
            )
            .await
            .unwrap();
        assert_eq!(within["meta"]["cache"], "stale");
    }

    #[tokio::test]
    async fn dashboard_enrichment_does_not_block_behind_slow_provider_fetch() {
        let (_directory, state, node_id) = test_state_with_node(true);
        let now = crate::current_time().unwrap() / 1000;
        let cached_ip: IpAddr = "198.51.100.10".parse().unwrap();
        state
            .ip_info
            .store_entry(
                cached_ip.to_string(),
                Entry {
                    data: json!({"reputation": {"trust_score": 88.5}}),
                    updated: now,
                    ttl: DAY,
                },
            )
            .unwrap();

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let fetch_state = state.clone();
        let fetch_task = tokio::spawn(async move {
            let mut provider = fetch_state.ip_info.provider.lock().await;
            let target: IpAddr = "203.0.113.20".parse().unwrap();
            let request = |_url: String| async move {
                let _ = started_tx.send(());
                release_rx.await.unwrap()
            };
            fetch_state
                .ip_info
                .fetch_with(&fetch_state, &mut provider, target, request)
                .await
        });
        started_rx.await.unwrap();

        let visitor = tokio::time::timeout(
            Duration::from_secs(2),
            projected_client(&state, &HeaderMap::new(), &node_id),
        )
        .await
        .expect("dashboard score enrichment must not wait on provider I/O")
        .unwrap();
        assert_eq!(visitor["ip_scores"][0]["score"], json!(88.5));
        assert!(visitor.get("ipv4").is_none());

        release_tx
            .send(Ok(json!({
                "ip": "203.0.113.20",
                "countryCode": "US",
                "registered_country_code": "US",
                "trust_score": 91.0
            })))
            .unwrap();
        let fetched = fetch_task.await.unwrap().unwrap();
        assert_eq!(fetched["meta"]["cache"], "miss");
        assert!(
            state
                .ip_info
                .cached_entry("203.0.113.20")
                .unwrap()
                .is_some()
        );
        let persisted: i64 = state
            .storage
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM ip_info_cache WHERE cache_key = ?1",
                ["203.0.113.20"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(persisted, 1);
    }

    #[tokio::test]
    async fn disabled_ip_info_enrichment_skips_score_cache_lock() {
        let (_directory, state, node_id) = test_state_with_node(false);
        let headers = admin_headers(&state).await;

        let lock_state = state.clone();
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let locker = std::thread::spawn(move || {
            let guard = lock_state.ip_info.entries.write().unwrap();
            let _ = locked_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(guard);
        });
        locked_rx.await.unwrap();

        let visitor = tokio::time::timeout(
            Duration::from_secs(2),
            projected_client(&state, &HeaderMap::new(), &node_id),
        )
        .await
        .expect("disabled visitor enrichment must skip score cache lock")
        .unwrap();
        assert!(visitor.get("ipv4").is_none());
        assert!(visitor.get("ip_scores").is_none());

        let admin = tokio::time::timeout(
            Duration::from_secs(2),
            projected_client(&state, &headers, &node_id),
        )
        .await
        .expect("disabled admin enrichment must skip score cache lock")
        .unwrap();
        assert_eq!(admin["ipv4"], "198.51.100.10");
        assert!(admin.get("ip_scores").is_none());

        release_tx.send(()).unwrap();
        locker.join().unwrap();
    }

    #[tokio::test]
    async fn provider_failure_sets_backoff_and_cache_remains_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(&crate::ServiceConfig::with_database(
            directory.path().join("senlun.db"),
        ))
        .unwrap();
        let now = crate::current_time().unwrap() / 1000;
        let ip: IpAddr = "198.51.100.10".parse().unwrap();
        state
            .ip_info
            .store_entry(
                ip.to_string(),
                Entry {
                    data: json!({"test": true}),
                    updated: now - DAY - 10,
                    ttl: DAY,
                },
            )
            .unwrap();

        let mut provider = ProviderState::default();
        let request = |_url: String| async { Err(ApiError::unavailable("synthetic outage")) };
        let response = state
            .ip_info
            .fetch_with(&state, &mut provider, ip, request)
            .await
            .unwrap();
        assert_eq!(response["meta"]["cache"], "stale");
        assert!(
            provider
                .next_request
                .is_some_and(|next| next > Instant::now() + Duration::from_secs(200))
        );

        for index in 0..=usize::from(MAX_CACHE) + 4 {
            let offset = u64::try_from(index).unwrap();
            state
                .ip_info
                .store_entry(
                    format!("2001:db8::{index:x}"),
                    Entry {
                        data: json!({"index": index}),
                        updated: now + offset,
                        ttl: DAY,
                    },
                )
                .unwrap();
        }
        assert_eq!(
            state.ip_info.entries.read().unwrap().len(),
            usize::from(MAX_CACHE)
        );
    }
    #[test]
    fn blocks_non_public_and_mapped_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "203.0.113.1",
            "::1",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2001:db8::1",
            "2002::1",
            "3fff::1",
            "fe80::1",
            "fc00::1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public_ip(ip.parse().unwrap()));
        }
        assert!(!valid_address("8.8.8.8", true));
    }
    #[test]
    fn validates_provider_identity_and_classification() {
        let ip = "8.8.8.8".parse().unwrap();
        assert!(normalize_lookup(&json!({"ip":"1.1.1.1","countryCode":"US"}), ip).is_err());
        assert!(normalize_lookup(&json!({"ip":"8.8.8.8"}), ip).is_err());
        let result = normalize_lookup(
            &json!({"ip":"8.8.8.8","countryCode":"US","registered_country_code":"US"}),
            ip,
        )
        .unwrap();
        assert_eq!(result["classification"]["type"], "native");
        assert_eq!(result["reputation"]["available"], false);
        assert!(result.get("location").is_none());
        assert!(result.get("network").is_none());
        assert!(result.get("capabilities").is_none());
        assert_eq!(
            normalize_lookup(&json!({"ip":"8.8.8.8","countryCode":"CN"}), ip).unwrap()["excluded"],
            true
        );
    }
    #[test]
    fn projects_cached_classification_per_family_without_leaking_addresses() {
        let v4: IpAddr = "198.51.100.10".parse().unwrap();
        let v6: IpAddr = "2001:db8::10".parse().unwrap();
        let v4_data = normalize_lookup(
            &json!({
                "ip": "198.51.100.10",
                "countryCode": "JP",
                "registered_country_code": "US",
                "trust_score": 78.5
            }),
            v4,
        )
        .unwrap();
        let v6_data = normalize_lookup(
            &json!({
                "ip": "2001:db8::10",
                "countryCode": "SG",
                "registered_country_code": "SG",
                "ai_verdict": {"label": "原生 IP", "confidence": 95},
                "trust_score": 96.0
            }),
            v6,
        )
        .unwrap();

        let mut entries = HashMap::new();
        entries.insert(
            v4.to_string(),
            Entry {
                data: v4_data,
                updated: 1_700_000_000,
                ttl: DAY,
            },
        );
        entries.insert(
            v6.to_string(),
            Entry {
                data: v6_data,
                updated: 1_700_000_010,
                ttl: DAY,
            },
        );

        let addresses = [v4.to_string(), v6.to_string()];
        let mut visitor = json!({});
        enrich_scores(
            &mut visitor,
            &addresses,
            Some(&entries),
            false,
            1_700_000_100,
        );
        assert!(visitor.get("ipv4").is_none());
        assert!(visitor.get("ipv6").is_none());
        assert_eq!(visitor["ip_scores"][0]["family"], 4);
        assert_eq!(visitor["ip_scores"][0]["score"], 78.5);
        assert_eq!(
            visitor["ip_scores"][0]["classification"],
            json!({
                "type": "broadcast",
                "label": "广播 IP",
                "geolocated_country_code": "JP",
                "registered_country_code": "US",
                "source": "country_comparison"
            })
        );
        assert_eq!(visitor["ip_scores"][1]["family"], 6);
        assert_eq!(visitor["ip_scores"][1]["score"], 96.0);
        assert_eq!(
            visitor["ip_scores"][1]["classification"],
            json!({
                "type": "native",
                "label": "原生 IP",
                "geolocated_country_code": "SG",
                "registered_country_code": "SG",
                "source": "provider_verdict"
            })
        );
        assert!(
            visitor["ip_scores"][1]["classification"]
                .get("confidence")
                .is_none()
        );

        let invalid = Entry {
            data: json!({"classification": {"type": "synthetic"}}),
            updated: 1_700_000_020,
            ttl: DAY,
        };
        assert!(projected_classification(&invalid).is_none());
    }
    #[test]
    fn stale_cache_is_bounded() {
        let entry = Entry {
            data: json!({}),
            updated: 100,
            ttl: 60,
        };
        assert_eq!(
            stale_or_error(Some(&entry), 161, "offline").unwrap()["meta"]["stale"],
            true
        );
        assert!(stale_or_error(Some(&entry), 160 + DAY, "offline").is_err());
    }
}
