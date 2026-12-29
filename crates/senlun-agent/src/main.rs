//! Outbound-only Senlun host metrics and fixed-probe agent.

mod extended_metrics;
mod ip_unlock;
mod probes;
mod region;
mod return_routes;
mod system_command;
mod task_lease;
mod tasks;

use std::{
    collections::HashSet,
    env,
    error::Error,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use reqwest::{Client, StatusCode, Url};
use senlun_protocol::{
    EnrollmentRequest, EnrollmentResponse, PROTOCOL_VERSION, SnapshotResponse, SystemSnapshot,
};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use sysinfo::DiskRefreshKind;
use sysinfo::{Disks, Networks, System};
use tempfile::NamedTempFile;
use tokio::{
    sync::{oneshot, watch},
    time::{MissedTickBehavior, interval},
};
use uuid::Uuid;

const DEFAULT_SERVICE_URL: &str = "http://127.0.0.1:8080";
const DEFAULT_INTERVAL_SECONDS: u64 = 3;
const MIN_INTERVAL_SECONDS: u64 = 1;
const MAX_INTERVAL_SECONDS: u64 = 300;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 16 * 1024;
const COLLECTION_STALE_AFTER: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct AgentConfig {
    service_url: Url,
    credentials_path: PathBuf,
    enrollment_token_file: Option<PathBuf>,
    node_name: String,
    region: String,
    geoip_provider: region::Provider,
    group: String,
    virtualization: String,
    interval: Duration,
    disk_mount_points: Option<HashSet<String>>,
    network_interfaces: Option<HashSet<String>>,
    extended_metrics: bool,
    gpu_metrics: bool,
}

impl AgentConfig {
    async fn from_env() -> Result<Self, Box<dyn Error + Send + Sync>> {
        let service_url = parse_service_url(
            &env::var("SENLUN_SERVICE_URL").unwrap_or_else(|_| DEFAULT_SERVICE_URL.to_owned()),
        )?;
        let interval_seconds = env::var("SENLUN_INTERVAL_SECONDS")
            .map_or(Ok(DEFAULT_INTERVAL_SECONDS), |value| value.parse::<u64>())?;
        if !(MIN_INTERVAL_SECONDS..=MAX_INTERVAL_SECONDS).contains(&interval_seconds) {
            return Err(format!(
                "SENLUN_INTERVAL_SECONDS must be between {MIN_INTERVAL_SECONDS} and {MAX_INTERVAL_SECONDS}"
            )
            .into());
        }
        let credentials_path = match env::var_os("SENLUN_CREDENTIALS_PATH") {
            Some(path) => PathBuf::from(path),
            None => default_credentials_path()?,
        };

        let enrollment_token_file = env::var_os("SENLUN_ENROLLMENT_TOKEN_FILE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);

        let mut config = Self {
            service_url,
            credentials_path,
            enrollment_token_file,
            node_name: env::var("SENLUN_NODE_NAME")
                .ok()
                .filter(|name| !name.trim().is_empty())
                .or_else(|| System::host_name().ok())
                .unwrap_or_else(|| "unnamed-node".to_owned()),
            region: env::var("SENLUN_NODE_REGION").unwrap_or_default(),
            geoip_provider: region::Provider::parse(
                &env::var("SENLUN_GEOIP_PROVIDER").unwrap_or_default(),
            )?,
            group: env::var("SENLUN_NODE_GROUP").unwrap_or_default(),
            virtualization: env::var("SENLUN_NODE_VIRTUALIZATION").unwrap_or_default(),
            interval: Duration::from_secs(interval_seconds),
            disk_mount_points: parse_allowlist("SENLUN_DISK_MOUNT_POINTS")?,
            network_interfaces: parse_allowlist("SENLUN_NETWORK_INTERFACES")?,
            extended_metrics: parse_enabled("SENLUN_EXTENDED_METRICS")?,
            gpu_metrics: parse_enabled("SENLUN_GPU_METRICS")?,
        };
        validate_local_text("SENLUN_NODE_NAME", &config.node_name, 1, 128)?;
        validate_local_text("SENLUN_NODE_REGION", &config.region, 0, 16)?;
        validate_local_text("SENLUN_NODE_GROUP", &config.group, 0, 128)?;
        validate_local_text("SENLUN_NODE_VIRTUALIZATION", &config.virtualization, 0, 64)?;
        if config.virtualization.trim().is_empty()
            && parse_enabled("SENLUN_AUTODETECT_VIRTUALIZATION")?
        {
            config.virtualization = extended_metrics::detect_virtualization()
                .await
                .unwrap_or_default();
        }
        Ok(config)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentCredentials {
    protocol_version: u16,
    service_url: String,
    node_id: String,
    agent_token: String,
}

struct HostCollectionConfig {
    node_name: String,
    virtualization: String,
    region: String,
    group: String,
    disk_mount_points: Option<HashSet<String>>,
    network_interfaces: Option<HashSet<String>>,
}

impl From<&AgentConfig> for HostCollectionConfig {
    fn from(config: &AgentConfig) -> Self {
        Self {
            node_name: config.node_name.clone(),
            virtualization: config.virtualization.clone(),
            region: config.region.clone(),
            group: config.group.clone(),
            disk_mount_points: config.disk_mount_points.clone(),
            network_interfaces: config.network_interfaces.clone(),
        }
    }
}

type CollectionReply<T> = oneshot::Sender<Result<T, String>>;

/// Runs synchronous host collection on one dedicated OS thread with at most
/// one in-flight sample so stalled mounts never block the `current_thread`
/// runtime or pile up blocking tasks across ticks.
struct SingleFlightWorker<T> {
    request_tx: mpsc::SyncSender<CollectionReply<T>>,
    in_flight: Option<(Instant, oneshot::Receiver<Result<T, String>>)>,
    warned_stall: bool,
}

impl<T: Send + 'static> SingleFlightWorker<T> {
    fn start<Work>(name: &str, mut work: Work) -> io::Result<Self>
    where
        Work: FnMut() -> Result<T, String> + Send + 'static,
    {
        let (request_tx, request_rx) = mpsc::sync_channel::<CollectionReply<T>>(1);
        thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                while let Ok(reply) = request_rx.recv() {
                    let _ = reply.send(work());
                }
            })?;
        Ok(Self {
            request_tx,
            in_flight: None,
            warned_stall: false,
        })
    }

    fn is_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    fn try_start(&mut self) -> Result<bool, &'static str> {
        if self.in_flight.is_some() {
            if !self.warned_stall {
                self.warned_stall = true;
                tracing::warn!("host metric collection still in progress; skipping tick");
            }
            return Ok(false);
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        self.request_tx
            .try_send(reply_tx)
            .map_err(|_| "Agent host collector stopped")?;
        self.in_flight = Some((Instant::now(), reply_rx));
        self.warned_stall = false;
        Ok(true)
    }

    async fn finish(&mut self) -> Result<(T, Duration), String> {
        let Some((_, rx)) = self.in_flight.as_mut() else {
            return std::future::pending().await;
        };
        let outcome = rx
            .await
            .unwrap_or_else(|_| Err("Agent host collector stopped".to_owned()));
        let elapsed = self
            .in_flight
            .take()
            .map_or(Duration::ZERO, |(started, _)| started.elapsed());
        self.warned_stall = false;
        outcome.map(|value| (value, elapsed))
    }
}

fn start_host_collector(
    config: &AgentConfig,
    extended: extended_metrics::ExtendedCollector,
) -> io::Result<SingleFlightWorker<SystemSnapshot>> {
    let collection_config = HostCollectionConfig::from(config);
    let mut collector = None;
    SingleFlightWorker::start("senlun-host-collector", move || {
        if collector.is_none() {
            collector = Some(Collector::new_blocking().map_err(|error| error.to_string())?);
        }
        let Some(collector) = collector.as_mut() else {
            unreachable!("collector initialized above");
        };
        let extra = extended.collect_local_sync();
        collector
            .collect(&collection_config, extra)
            .map_err(|error| error.to_string())
    })
}

fn clamp_cpu_percent(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn clamp_load_average(value: f64) -> f64 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

fn clamp_used_to_total(used: u64, total: u64) -> u64 {
    used.min(total)
}

fn is_stale_collection(elapsed: Duration, interval: Duration) -> bool {
    elapsed > interval.max(COLLECTION_STALE_AFTER)
}

struct Collector {
    system: System,
    disks: Disks,
    networks: Networks,
    last_network_refresh: Instant,
    operating_system: String,
    kernel_version: String,
    architecture: String,
    cpu_name: String,
}

impl Collector {
    fn new_blocking() -> Result<Self, Box<dyn Error + Send + Sync>> {
        let mut system = System::new()?;
        system.refresh_memory();
        system.refresh_cpu_all();
        thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        system.refresh_cpu_all();

        #[cfg(unix)]
        let disks = Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing())?;
        #[cfg(not(unix))]
        let disks = Disks::new_with_refreshed_list()?;
        Ok(Self {
            cpu_name: system
                .cpus()
                .first()
                .map_or_else(String::new, |cpu| cpu.brand().to_owned()),
            kernel_version: System::kernel_long_version()?,
            architecture: System::cpu_arch(),
            system,
            disks,
            networks: Networks::new_with_refreshed_list()?,
            last_network_refresh: Instant::now(),
            operating_system: extended_metrics::operating_system()
                .or_else(|| System::long_os_version().ok())
                .filter(|name| name.len() <= 128)
                .unwrap_or_else(|| "Unknown".to_owned()),
        })
    }

    fn disk_totals(&self, allowed: Option<&HashSet<String>>) -> (u64, u64) {
        sum_distinct_disks(self.disks.iter().filter_map(|disk| {
            let mount_point = disk.mount_point().to_string_lossy();
            if allowed.is_some_and(|mounts| !mounts.contains(mount_point.as_ref())) {
                return None;
            }
            let (total, used) = disk_usage(disk)?;
            Some((disk.name().to_string_lossy(), total, used))
        }))
    }

    fn collect(
        &mut self,
        config: &HostCollectionConfig,
        extra: extended_metrics::ExtendedSnapshot,
    ) -> Result<SystemSnapshot, Box<dyn Error + Send + Sync>> {
        self.system.refresh_memory();
        self.system.refresh_cpu_usage();
        #[cfg(unix)]
        self.disks
            .refresh_specifics(true, DiskRefreshKind::nothing());
        #[cfg(not(unix))]
        self.disks.refresh(true);

        let elapsed = self.last_network_refresh.elapsed();
        self.networks.refresh(true);
        self.last_network_refresh = Instant::now();

        let (disk_total_bytes, disk_used_bytes) =
            self.disk_totals(config.disk_mount_points.as_ref());
        let mut network_received = 0_u64;
        let mut network_transmitted = 0_u64;
        let mut network_total_received = 0_u64;
        let mut network_total_transmitted = 0_u64;
        for (name, network) in &self.networks {
            let Some(name) = name.to_str() else {
                continue;
            };
            if !include_network_interface(name, config.network_interfaces.as_ref()) {
                continue;
            }
            network_received = network_received.saturating_add(network.received());
            network_transmitted = network_transmitted.saturating_add(network.transmitted());
            network_total_received =
                network_total_received.saturating_add(network.total_received());
            network_total_transmitted =
                network_total_transmitted.saturating_add(network.total_transmitted());
        }
        let load = System::load_average()?;
        let collected_at = SystemTime::now().duration_since(UNIX_EPOCH)?;

        let memory_total_bytes = self.system.total_memory();
        let memory_used_bytes = clamp_used_to_total(self.system.used_memory(), memory_total_bytes);
        let swap_total_bytes = self.system.total_swap();
        let swap_used_bytes = clamp_used_to_total(self.system.used_swap(), swap_total_bytes);

        Ok(SystemSnapshot {
            protocol_version: PROTOCOL_VERSION,
            sample_id: Uuid::new_v4().to_string(),
            collected_at_unix_ms: collected_at.as_millis().try_into()?,
            host_name: Some(config.node_name.clone()),
            agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            operating_system: self.operating_system.clone(),
            kernel_version: self.kernel_version.clone(),
            architecture: self.architecture.clone(),
            cpu_name: self.cpu_name.clone(),
            cpu_cores: self.system.cpus().len().try_into()?,
            virtualization: config.virtualization.clone(),
            region: config.region.clone(),
            group: config.group.clone(),
            uptime_seconds: System::uptime()?,
            cpu_usage_percent: clamp_cpu_percent(self.system.global_cpu_usage()),
            load_one: clamp_load_average(load.one),
            load_five: clamp_load_average(load.five),
            load_fifteen: clamp_load_average(load.fifteen),
            memory_total_bytes,
            memory_used_bytes,
            swap_total_bytes,
            swap_used_bytes,
            disk_total_bytes,
            disk_used_bytes,
            network_receive_bytes_per_second: rate_per_second(network_received, elapsed),
            network_transmit_bytes_per_second: rate_per_second(network_transmitted, elapsed),
            network_total_received_bytes: network_total_received,
            network_total_transmitted_bytes: network_total_transmitted,
            process_count: extra.process_count,
            tcp_connection_count: extra.tcp_connection_count,
            udp_connection_count: extra.udp_connection_count,
            gpus: extra.gpus,
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    tracing_subscriber::fmt().compact().init();
    if run_credentials_command()? {
        return Ok(());
    }
    let config = AgentConfig::from_env().await?;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(REQUEST_TIMEOUT)
        .pool_max_idle_per_host(1)
        .user_agent(concat!("senlun-agent/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let credentials = load_or_enroll(&client, &config).await?;
    let region = region::RegionResolver::start(&config.region, config.geoip_provider);
    let extended =
        extended_metrics::ExtendedCollector::new(config.extended_metrics, config.gpu_metrics);
    let mut probes = probes::ProbeRunner::start(
        client.clone(),
        config.service_url.clone(),
        credentials.agent_token.clone(),
        config.interval,
    )?;
    let _tasks = tasks::TaskRunner::start(
        client.clone(),
        config.service_url.clone(),
        credentials.agent_token.clone(),
    );
    tracing::info!(node_id = %credentials.node_id, "Senlun Agent started");

    let mut host_worker = start_host_collector(&config, extended)?;
    let mut ticker = interval(config.interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut collected_sequence = 0_u64;
    // Keep at most the latest unsent snapshot while one request is in flight.
    // Network stalls therefore cannot delay collection or grow a retry queue.
    let (snapshots, receiver) = watch::channel(None);
    let mut sender = tokio::spawn(send_snapshots(
        client.clone(),
        config.service_url.clone(),
        credentials.agent_token.clone(),
        receiver,
    ));

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let _ = host_worker.try_start()?;
            }
            collected = host_worker.finish(), if host_worker.is_in_flight() => {
                let (mut snapshot, elapsed) = collected?;
                if is_stale_collection(elapsed, ticker.period()) {
                    tracing::warn!(
                        elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                        "discarding stale host snapshot after stalled collection"
                    );
                    continue;
                }
                extended.attach_nvidia(&mut snapshot).await;
                snapshot.region = region.current();
                tracing::debug!(
                    collected_at_unix_ms = snapshot.collected_at_unix_ms,
                    "host snapshot collected"
                );
                collected_sequence = collected_sequence.saturating_add(1);
                snapshots.send_replace(Some((collected_sequence, snapshot)));
            }
            result = &mut sender => {
                const UNAUTHORIZED_ERROR: &str = concat!(
                    "agent credential was rejected; rotate the node token in the admin panel ",
                    "and run `senlun-agent credentials replace`, or remove the credential file ",
                    "to re-enroll"
                );
                return match result {
                    Ok(Err(SnapshotSendError::Unauthorized)) => Err(UNAUTHORIZED_ERROR.into()),
                    _ => Err("Agent snapshot sender stopped".into()),
                };
            }
            changed = probes.interval.changed() => {
                changed.map_err(|_| "Agent configuration worker stopped")?;
                let configured_interval = *probes.interval.borrow_and_update();
                if ticker.period() != configured_interval {
                    ticker = interval(configured_interval);
                    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
                    tracing::info!(interval_seconds = configured_interval.as_secs(), "metrics interval updated");
                }
            }
        }
    }
}

async fn send_snapshots(
    client: Client,
    service_url: Url,
    agent_token: String,
    mut snapshots: watch::Receiver<Option<(u64, SystemSnapshot)>>,
) -> Result<(), SnapshotSendError> {
    let mut previous = 0_u64;
    let mut upload = SnapshotUpload::default();
    while snapshots.changed().await.is_ok() {
        let snapshot = snapshots.borrow_and_update().clone();
        let Some((sequence, snapshot)) = snapshot else {
            continue;
        };
        let skipped = sequence.saturating_sub(previous).saturating_sub(1);
        if skipped > 0 {
            tracing::warn!(
                skipped,
                "snapshot delivery lagged; older pending samples replaced"
            );
        }
        previous = sequence;
        match upload
            .send(&client, &service_url, &agent_token, &snapshot)
            .await
        {
            Ok(()) => tracing::debug!("snapshot accepted"),
            Err(SnapshotSendError::Unauthorized) => return Err(SnapshotSendError::Unauthorized),
            Err(SnapshotSendError::Transient(error)) => {
                tracing::warn!(%error, "snapshot delivery failed; the next interval will retry with fresh data");
            }
        }
    }
    Ok(())
}

async fn load_or_enroll(
    client: &Client,
    config: &AgentConfig,
) -> Result<AgentCredentials, Box<dyn Error + Send + Sync>> {
    if config.credentials_path.exists() {
        ensure_credentials_are_private(&config.credentials_path)?;
        let bytes = fs::read(&config.credentials_path)?;
        let credentials: AgentCredentials = serde_json::from_slice(&bytes)?;
        if credentials.protocol_version != PROTOCOL_VERSION {
            return Err("stored credentials use an unsupported protocol version".into());
        }
        if credentials.service_url != config.service_url.as_str() {
            return Err("stored credentials belong to a different Senlun Service URL".into());
        }
        return Ok(credentials);
    }

    let Some(enrollment_token_file) = config.enrollment_token_file.as_deref() else {
        return Err("SENLUN_ENROLLMENT_TOKEN_FILE is required for first enrollment".into());
    };
    let enrollment_token = read_secret_file(enrollment_token_file, "enrollment token")?;
    if !(16..=512).contains(&enrollment_token.len())
        || enrollment_token.chars().any(char::is_whitespace)
    {
        return Err("enrollment token is invalid".into());
    }
    // Verify private, writable storage before consuming a single-use token.
    let credential_file = prepare_credentials_file(&config.credentials_path)?;
    let endpoint = config.service_url.join("api/v1/agents/enroll")?;
    let response = client
        .post(endpoint)
        .bearer_auth(&enrollment_token)
        .json(&EnrollmentRequest {
            protocol_version: PROTOCOL_VERSION,
            node_name: config.node_name.clone(),
            agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            region: config.region.clone(),
            group: config.group.clone(),
        })
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(format!("agent enrollment failed with HTTP {}", response.status()).into());
    }
    let enrolled: EnrollmentResponse = read_json_limited(response).await?;
    let credentials = AgentCredentials {
        protocol_version: PROTOCOL_VERSION,
        service_url: config.service_url.as_str().to_owned(),
        node_id: enrolled.node_id,
        agent_token: enrolled.agent_token,
    };
    persist_credentials(credential_file, &config.credentials_path, &credentials, false)
        .map_err(|error| {
            format!(
                "enrollment succeeded for node {}; credential storage failed: {error}. Stop the Agent, rotate this node's token on the Service, then restore it with senlun-agent credentials import NODE_ID (token on stdin)",
                credentials.node_id
            )
        })?;
    tracing::info!(path = %config.credentials_path.display(), "agent credentials saved");
    Ok(credentials)
}

#[cfg(unix)]
fn ensure_credentials_are_private(path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    use std::os::unix::fs::PermissionsExt;

    if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        return Err("agent credentials must not be readable or writable by group or others".into());
    }
    Ok(())
}

#[cfg(unix)]
fn ensure_secret_file_is_private(path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    use std::os::unix::fs::PermissionsExt;

    if fs::metadata(path)?.permissions().mode() & 0o037 != 0 {
        return Err("secret file must not be group-writable or accessible by others".into());
    }
    Ok(())
}

fn read_secret_file(
    path: &Path,
    description: &str,
) -> Result<String, Box<dyn Error + Send + Sync>> {
    ensure_secret_file_is_private(path)?;
    let mut value = String::new();
    fs::File::open(path)?.take(513).read_to_string(&mut value)?;
    let value = value.trim().to_owned();
    if value.len() > 512 {
        return Err(format!("{description} exceeds 512 bytes").into());
    }
    Ok(value)
}

#[cfg(not(unix))]
fn ensure_credentials_are_private(_path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("Senlun Agent credential storage is supported only on Unix platforms".into())
}

#[cfg(not(unix))]
fn ensure_secret_file_is_private(_path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("Senlun Agent credential storage is supported only on Unix platforms".into())
}

#[derive(Debug)]
enum SnapshotSendError {
    Unauthorized,
    Transient(Box<dyn Error + Send + Sync>),
}

#[derive(Default)]
struct SnapshotUpload {
    confirmed_host_profile_hash: Option<String>,
}

impl SnapshotUpload {
    async fn send(
        &mut self,
        client: &Client,
        service_url: &Url,
        token: &str,
        snapshot: &SystemSnapshot,
    ) -> Result<(), SnapshotSendError> {
        let hash = snapshot.host_profile().map(|profile| profile.hash());
        if let Some(confirmed) = &self.confirmed_host_profile_hash
            && Some(confirmed) == hash.as_ref()
        {
            let compact = snapshot.clone().into_compact(confirmed.clone());
            let response =
                post_snapshot(client, service_url, token, "snapshots/compact", &compact).await?;
            if response.status() != StatusCode::CONFLICT {
                return self.confirm(response, hash).await;
            }
        }
        self.confirmed_host_profile_hash = None;
        let response = post_snapshot(client, service_url, token, "snapshots", snapshot).await?;
        self.confirm(response, hash).await
    }

    async fn confirm(
        &mut self,
        response: reqwest::Response,
        hash: Option<String>,
    ) -> Result<(), SnapshotSendError> {
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(SnapshotSendError::Unauthorized);
        }
        let response = response
            .error_for_status()
            .map_err(|error| SnapshotSendError::Transient(Box::new(error)))?;
        let ack = read_json_limited::<SnapshotResponse>(response)
            .await
            .map_err(SnapshotSendError::Transient)?;
        self.confirmed_host_profile_hash =
            hash.filter(|value| ack.accepted && ack.host_profile_hash.as_ref() == Some(value));
        Ok(())
    }
}

async fn post_snapshot(
    client: &Client,
    service_url: &Url,
    token: &str,
    path: &str,
    payload: &impl Serialize,
) -> Result<reqwest::Response, SnapshotSendError> {
    let endpoint = service_url
        .join(&format!("api/v1/agents/{path}"))
        .map_err(|error| SnapshotSendError::Transient(Box::new(error)))?;
    client
        .post(endpoint)
        .bearer_auth(token)
        .json(payload)
        .send()
        .await
        .map_err(|error| SnapshotSendError::Transient(Box::new(error)))
}

async fn read_json_limited<T>(
    response: reqwest::Response,
) -> Result<T, Box<dyn Error + Send + Sync>>
where
    T: serde::de::DeserializeOwned,
{
    read_json_with_limit(response, MAX_RESPONSE_BYTES).await
}

async fn read_json_with_limit<T>(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<T, Box<dyn Error + Send + Sync>>
where
    T: serde::de::DeserializeOwned,
{
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err("Senlun Service response exceeded its size limit".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len().saturating_add(chunk.len()) > limit {
            return Err("Senlun Service response exceeded its size limit".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&body)?)
}

fn parse_service_url(value: &str) -> Result<Url, Box<dyn Error + Send + Sync>> {
    let mut url = Url::parse(value)?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "SENLUN_SERVICE_URL must not include credentials, a query, or a fragment".into(),
        );
    }
    if url.scheme() != "https" {
        let loopback = url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        });
        if url.scheme() != "http" || !loopback {
            return Err("remote SENLUN_SERVICE_URL values must use HTTPS".into());
        }
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}

fn default_credentials_path() -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    if let Some(state_home) = env::var_os("XDG_STATE_HOME") {
        return Ok(PathBuf::from(state_home).join("senlun/agent-credentials.json"));
    }
    let home = env::var_os("HOME").ok_or("HOME is not set; configure SENLUN_CREDENTIALS_PATH")?;
    Ok(PathBuf::from(home).join(".local/state/senlun/agent-credentials.json"))
}

fn run_credentials_command() -> Result<bool, Box<dyn Error + Send + Sync>> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    if arguments.is_empty() {
        return Ok(false);
    }
    if arguments.as_slice() == ["--version"] {
        println!("senlun-agent {}", env!("CARGO_PKG_VERSION"));
        return Ok(true);
    }
    if arguments.as_slice() == ["--help"] || arguments.as_slice() == ["-h"] {
        println!("{}", agent_usage());
        return Ok(true);
    }
    let import_node = match arguments.as_slice() {
        [area, action] if area == "credentials" && action == "replace" => None,
        [area, action, node_id] if area == "credentials" && action == "import" => {
            Some(Uuid::parse_str(node_id)?.to_string())
        }
        _ => return Err(agent_usage().into()),
    };

    let credentials_path = env::var_os("SENLUN_CREDENTIALS_PATH")
        .map(PathBuf::from)
        .map_or_else(default_credentials_path, Ok)?;
    let overwrite = import_node.is_none();
    let mut credentials = if let Some(node_id) = import_node {
        if credentials_path.try_exists()? {
            return Err("credentials already exist; use credentials replace for rotation".into());
        }
        AgentCredentials {
            protocol_version: PROTOCOL_VERSION,
            service_url: parse_service_url(
                &env::var("SENLUN_SERVICE_URL").unwrap_or_else(|_| DEFAULT_SERVICE_URL.to_owned()),
            )?
            .to_string(),
            node_id,
            agent_token: String::new(),
        }
    } else {
        ensure_credentials_are_private(&credentials_path)?;
        serde_json::from_slice(&fs::read(&credentials_path)?)?
    };
    let credential_file = prepare_credentials_file(&credentials_path)?;
    let mut replacement = String::new();
    io::stdin().take(513).read_to_string(&mut replacement)?;
    let replacement = replacement.trim();
    if !(32..=512).contains(&replacement.len()) || replacement.chars().any(char::is_whitespace) {
        return Err("replacement agent token from stdin is invalid".into());
    }
    credentials.protocol_version = PROTOCOL_VERSION;
    replacement.clone_into(&mut credentials.agent_token);
    persist_credentials(credential_file, &credentials_path, &credentials, overwrite)?;
    println!("agent credential saved");
    Ok(true)
}

fn agent_usage() -> &'static str {
    "usage: senlun-agent [--version | credentials replace | credentials import NODE_ID]"
}

fn prepare_credentials_file(path: &Path) -> Result<NamedTempFile, Box<dyn Error + Send + Sync>> {
    let parent = path
        .parent()
        .ok_or("credentials path has no parent directory")?;
    ensure_private_directory(parent)?;
    let file = tempfile::Builder::new()
        .prefix(".agent-credentials-")
        .tempfile_in(parent)?;
    ensure_credentials_are_private(file.path())?;
    file.as_file().sync_all()?;
    sync_directory(parent)?;
    Ok(file)
}

fn persist_credentials(
    mut file: NamedTempFile,
    path: &Path,
    credentials: &AgentCredentials,
    overwrite: bool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    serde_json::to_writer(&mut file, credentials)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    if overwrite {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    ensure_credentials_are_private(path)?;
    sync_directory(
        path.parent()
            .ok_or("credentials path has no parent directory")?,
    )?;
    Ok(())
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("Senlun Agent credential storage is supported only on Unix platforms".into())
}

#[cfg(unix)]
fn ensure_private_directory(path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    use std::os::unix::fs::PermissionsExt;

    if !path.exists() {
        fs::create_dir_all(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        return Err("agent credential directory must have mode 0700 or stricter".into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_private_directory(_path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("Senlun Agent credential storage is supported only on Unix platforms".into())
}

fn parse_allowlist(name: &str) -> Result<Option<HashSet<String>>, Box<dyn Error + Send + Sync>> {
    let Ok(value) = env::var(name) else {
        return Ok(None);
    };
    let entries: HashSet<String> = value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if entries.is_empty()
        || entries
            .iter()
            .any(|entry| entry.chars().any(char::is_control))
    {
        return Err(format!("{name} must be a comma-separated list of exact names").into());
    }
    Ok(Some(entries))
}

fn parse_enabled(name: &str) -> Result<bool, Box<dyn Error + Send + Sync>> {
    match env::var(name).unwrap_or_default().trim() {
        "" | "enabled" => Ok(true),
        "disabled" => Ok(false),
        _ => Err(format!("{name} must be enabled or disabled").into()),
    }
}

fn validate_local_text(
    name: &str,
    value: &str,
    minimum: usize,
    maximum: usize,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let length = value.chars().count();
    if length < minimum || length > maximum || value.chars().any(char::is_control) {
        return Err(format!("{name} is invalid").into());
    }
    Ok(())
}

fn include_network_interface(name: &str, allowed: Option<&HashSet<String>>) -> bool {
    allowed.map_or_else(
        || {
            // Exclude virtual bridges and container links by default so they do
            // not double-count provider-facing traffic. An explicit allowlist
            // still overrides the default for intentional custom monitoring.
            const EXCLUDED_PREFIXES: [&str; 12] = [
                "br", "cni", "docker", "podman", "flannel", "lo", "veth", "virbr", "vmbr", "tap",
                "fwbr", "fwpr",
            ];
            !EXCLUDED_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        },
        |allowed| allowed.contains(name),
    )
}

fn sum_distinct_disks<'a>(
    disks: impl Iterator<Item = (std::borrow::Cow<'a, str>, u64, u64)>,
) -> (u64, u64) {
    let mut seen = HashSet::new();
    let mut total_bytes = 0_u64;
    let mut used_bytes = 0_u64;
    for (name, total, used) in disks {
        if total > 0 && seen.insert((name, total)) {
            total_bytes = total_bytes.saturating_add(total);
            used_bytes = used_bytes.saturating_add(used);
        }
    }
    (total_bytes, clamp_used_to_total(used_bytes, total_bytes))
}

#[cfg(unix)]
fn disk_usage(disk: &sysinfo::Disk) -> Option<(u64, u64)> {
    // Count allocated blocks as used; blocks reserved for the
    // filesystem are not ordinary-user available space, but are not used.
    let stats = rustix::fs::statvfs(disk.mount_point()).ok()?;
    Some(disk_usage_from_blocks(
        stats.f_blocks,
        stats.f_bfree,
        stats.f_frsize,
    ))
}

#[cfg(not(unix))]
fn disk_usage(disk: &sysinfo::Disk) -> Option<(u64, u64)> {
    let total = disk.total_space();
    Some((total, total.saturating_sub(disk.available_space())))
}

#[cfg(unix)]
fn disk_usage_from_blocks(blocks: u64, free_blocks: u64, block_size: u64) -> (u64, u64) {
    (
        blocks.saturating_mul(block_size),
        blocks
            .saturating_sub(free_blocks)
            .saturating_mul(block_size),
    )
}

fn rate_per_second(bytes: u64, elapsed: Duration) -> u64 {
    let elapsed_millis = elapsed.as_millis().max(1);
    let bytes_per_second = u128::from(bytes).saturating_mul(1_000) / elapsed_millis;
    bytes_per_second.try_into().unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_totals_count_each_nonempty_name_and_capacity_pair_once() {
        let disks = [
            ("root".into(), 100, 70),
            ("root".into(), 100, 80),
            ("root".into(), 200, 90),
            ("data".into(), 100, 20),
            ("empty".into(), 0, 10),
        ];
        assert_eq!(sum_distinct_disks(disks.into_iter()), (400, 180));
    }

    #[test]
    fn snapshot_uses_cached_host_metadata() {
        let mut collector = Collector::new_blocking().unwrap();
        "cached kernel".clone_into(&mut collector.kernel_version);
        "cached architecture".clone_into(&mut collector.architecture);
        "cached CPU".clone_into(&mut collector.cpu_name);
        let config = HostCollectionConfig {
            node_name: "test".to_owned(),
            virtualization: String::new(),
            region: String::new(),
            group: String::new(),
            disk_mount_points: None,
            network_interfaces: Some(HashSet::new()),
        };
        let snapshot = collector
            .collect(&config, extended_metrics::ExtendedSnapshot::default())
            .unwrap();
        #[cfg(unix)]
        assert!(snapshot.disk_total_bytes > 0);
        assert_eq!(snapshot.kernel_version, "cached kernel");
        assert_eq!(snapshot.architecture, "cached architecture");
        assert_eq!(snapshot.cpu_name, "cached CPU");
        assert_eq!(
            usize::try_from(snapshot.cpu_cores).unwrap(),
            collector.system.cpus().len()
        );
    }

    pub(super) async fn request(stream: &mut tokio::net::TcpStream) -> (String, serde_json::Value) {
        use tokio::io::AsyncReadExt;

        let mut raw = Vec::new();
        let mut byte = [0_u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).await.unwrap();
            raw.push(byte[0]);
            assert!(raw.len() < 16 * 1024);
        }
        let headers = String::from_utf8(raw).unwrap();
        let length: usize = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().ok())
                    .flatten()
            })
            .unwrap();
        let mut body = vec![0_u8; length];
        stream.read_exact(&mut body).await.unwrap();
        let path = headers.split_ascii_whitespace().nth(1).unwrap().to_owned();
        (path, serde_json::from_slice(&body).unwrap())
    }

    pub(super) async fn reply(stream: &mut tokio::net::TcpStream, status: u16, body: &str) {
        use tokio::io::AsyncWriteExt;

        let headers = format!(
            "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
    }

    fn sample(at: u64) -> SystemSnapshot {
        serde_json::from_value(serde_json::json!({
            "protocol_version": 2, "sample_id": format!("sample-{at}"), "collected_at_unix_ms": at,
            "host_name": "test", "agent_version": "test", "operating_system": "Linux",
            "kernel_version": "test", "architecture": "x86_64", "cpu_name": "test", "cpu_cores": 1,
            "virtualization": "", "region": "", "group": "", "uptime_seconds": 1,
            "cpu_usage_percent": 1, "load_one": 0, "load_five": 0, "load_fifteen": 0,
            "memory_total_bytes": 1, "memory_used_bytes": 1, "swap_total_bytes": 0,
            "swap_used_bytes": 0,
            "disk_total_bytes": 1, "disk_used_bytes": 1, "network_receive_bytes_per_second": 0,
            "network_transmit_bytes_per_second": 0, "network_total_received_bytes": at,
            "network_total_transmitted_bytes": at
        }))
        .unwrap()
    }

    const BASE_ACK: &str = r#"{"accepted":true,"server_time_unix_ms":1,"clock_skew_ms":0}"#;

    #[tokio::test]
    async fn snapshot_negotiation_replays_the_same_sample_on_conflict() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let worker = tokio::spawn(async move {
            let client = Client::new();
            let mut upload = SnapshotUpload::default();
            for at in 1..=5 {
                let mut snapshot = sample(at);
                if at >= 4 {
                    snapshot.region = "HK".into();
                }
                upload
                    .send(&client, &url, "token", &snapshot)
                    .await
                    .unwrap();
            }
        });
        let full = "/api/v1/agents/snapshots";
        let compact = "/api/v1/agents/snapshots/compact";
        for (at, path, status) in [
            (1, full, 200),
            (2, full, 200),
            (3, compact, 409),
            (3, full, 200),
            (4, full, 200),
            (5, compact, 200),
        ] {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let (actual, body) = request(&mut stream).await;
            assert_eq!(actual, path);
            assert_eq!(body["sample_id"], format!("sample-{at}"));
            assert_eq!(body.get("host_name").is_some(), path == full);
            let mut ack: serde_json::Value = serde_json::from_str(BASE_ACK).unwrap();
            if at > 1 && status == 200 {
                let hash = if path == full {
                    serde_json::from_value::<SystemSnapshot>(body)
                        .unwrap()
                        .host_profile()
                        .unwrap()
                        .hash()
                } else {
                    body["host_profile_hash"].as_str().unwrap().to_owned()
                };
                ack["host_profile_hash"] = hash.into();
            }
            reply(&mut stream, status, &ack.to_string()).await;
        }
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn slow_snapshot_delivery_keeps_only_the_latest_pending_sample() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let service_url =
            Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let (tx, rx) = watch::channel(None);
        let worker = tokio::spawn(send_snapshots(
            Client::new(),
            service_url,
            "test-token".into(),
            rx,
        ));
        tx.send_replace(Some((1, sample(1))));
        let (mut first, _) = listener.accept().await.unwrap();
        assert_eq!(request(&mut first).await.1["collected_at_unix_ms"], 1);
        // While the first response is held back, collection can publish twice.
        tx.send_replace(Some((2, sample(2))));
        tx.send_replace(Some((3, sample(3))));
        reply(&mut first, 200, BASE_ACK).await;
        let (mut second, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request(&mut second).await.1["collected_at_unix_ms"], 3);
        reply(&mut second, 200, BASE_ACK).await;
        drop(tx);
        assert!(worker.await.unwrap().is_ok());
    }

    #[test]
    fn network_interface_defaults_exclude_virtual_links_without_blocking_an_explicit_allowlist() {
        for name in [
            "br0",
            "cni0",
            "docker0",
            "podman0",
            "flannel.1",
            "lo",
            "veth123",
            "virbr0",
            "vmbr0",
            "tap0",
            "fwbr0",
            "fwpr0",
        ] {
            assert!(!include_network_interface(name, None), "{name}");
        }
        for name in ["eth0", "ens3", "enp1s0", "wlan0"] {
            assert!(include_network_interface(name, None), "{name}");
        }
        let allowed = HashSet::from(["veth123".to_owned()]);
        assert!(include_network_interface("veth123", Some(&allowed)));
        assert!(!include_network_interface("eth0", Some(&allowed)));
    }

    #[test]
    fn remote_plain_http_is_rejected() {
        assert!(parse_service_url("http://example.com:8080").is_err());
        assert!(parse_service_url("http://127.0.0.1:8080").is_ok());
        assert!(parse_service_url("http://[::1]:8080").is_ok());
        assert!(parse_service_url("http://[::2]:8080").is_err());
        assert!(parse_service_url("http://[2001:db8::1]:8080").is_err());
        assert!(parse_service_url("https://senlun.example.com").is_ok());
    }

    #[tokio::test]
    async fn invalid_credential_storage_is_rejected_before_enrollment() {
        let directory = tempfile::tempdir().unwrap();
        let token_path = directory.path().join("enrollment-token");
        fs::write(&token_path, b"test-enrollment-token\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let parent = directory.path().join("not-a-directory");
        fs::write(&parent, b"existing file").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let config = AgentConfig {
            service_url: parse_service_url(&format!("http://{}", listener.local_addr().unwrap()))
                .unwrap(),
            credentials_path: parent.join("credentials.json"),
            enrollment_token_file: Some(token_path),
            node_name: "test-node".to_owned(),
            region: String::new(),
            geoip_provider: region::Provider::Disabled,
            group: String::new(),
            virtualization: String::new(),
            interval: Duration::from_secs(5),
            disk_mount_points: None,
            network_interfaces: None,
            extended_metrics: false,
            gpu_metrics: false,
        };

        assert!(load_or_enroll(&Client::new(), &config).await.is_err());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(fs::read(parent).unwrap(), b"existing file");
    }

    #[cfg(unix)]
    #[test]
    fn secret_file_accepts_load_credential_mode_while_persisted_credentials_stay_0600() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let token_path = directory.path().join("enrollment-token");
        fs::write(&token_path, b"test-enrollment-token\n").unwrap();

        for mode in [0o400, 0o440, 0o600] {
            fs::set_permissions(&token_path, fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(
                read_secret_file(&token_path, "enrollment token").unwrap(),
                "test-enrollment-token"
            );
        }

        for mode in [0o444, 0o644, 0o660, 0o460, 0o450] {
            fs::set_permissions(&token_path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                read_secret_file(&token_path, "enrollment token").is_err(),
                "mode {mode:o} must be rejected"
            );
        }

        fs::set_permissions(&token_path, fs::Permissions::from_mode(0o440)).unwrap();
        assert!(ensure_credentials_are_private(&token_path).is_err());
        fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(ensure_credentials_are_private(&token_path).is_ok());
    }

    #[test]
    fn host_metric_clamping_keeps_values_within_service_bounds() {
        assert_eq!(clamp_cpu_percent(-5.0), 0.0);
        assert_eq!(clamp_cpu_percent(42.5), 42.5);
        assert_eq!(clamp_cpu_percent(104.2), 100.0);
        assert_eq!(clamp_cpu_percent(f32::NAN), 0.0);
        assert_eq!(clamp_cpu_percent(f32::INFINITY), 0.0);

        assert_eq!(clamp_load_average(-1.0), 0.0);
        assert_eq!(clamp_load_average(f64::NAN), 0.0);
        assert_eq!(clamp_load_average(f64::INFINITY), 0.0);
        assert_eq!(clamp_load_average(1.25), 1.25);

        assert_eq!(clamp_used_to_total(2048, 1024), 1024);
        assert_eq!(clamp_used_to_total(512, 1024), 512);

        assert!(!is_stale_collection(
            Duration::from_secs(10),
            Duration::from_secs(3)
        ));
        assert!(is_stale_collection(
            Duration::from_secs(11),
            Duration::from_secs(3)
        ));
        assert!(!is_stale_collection(
            Duration::from_secs(30),
            Duration::from_secs(30)
        ));
        assert!(is_stale_collection(
            Duration::from_secs(31),
            Duration::from_secs(30)
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn single_flight_worker_skips_ticks_without_blocking_current_thread_runtime() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::sync::Notify;

        let entered = Arc::new(Notify::new());
        let entered_worker = Arc::clone(&entered);
        let (release_tx, release_rx) = mpsc::sync_channel::<()>(2);
        let calls = Arc::new(AtomicUsize::new(0));
        let worker_calls = Arc::clone(&calls);

        let mut worker = SingleFlightWorker::start("test-single-flight", move || {
            let seq = worker_calls.fetch_add(1, Ordering::SeqCst) + 1;
            entered_worker.notify_one();
            let _ = release_rx.recv();
            Ok(seq)
        })
        .unwrap();

        assert!(worker.try_start().unwrap());
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .expect("worker should start first collection");

        // Additional ticks while blocked must not queue work or pile up threads.
        assert!(!worker.try_start().unwrap());
        assert!(!worker.try_start().unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // The current_thread runtime stays responsive to control events while blocked.
        let (ctrl_tx, mut ctrl_rx) = watch::channel(1_u64);
        ctrl_tx.send_replace(2);
        let event_handled = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::select! {
                _ = worker.finish(), if worker.is_in_flight() => false,
                changed = ctrl_rx.changed() => changed.is_ok(),
            }
        })
        .await
        .expect("control event should not be blocked by stalled collector");
        assert!(event_handled);
        assert!(worker.is_in_flight());

        // Releasing the stalled collector delivers the sample, reports elapsed time,
        // and frees the single slot for the next tick.
        release_tx.send(()).unwrap();
        let (first, first_elapsed) = tokio::time::timeout(Duration::from_secs(2), worker.finish())
            .await
            .expect("first collection should complete after release")
            .unwrap();
        assert_eq!(first, 1);
        assert!(first_elapsed < Duration::from_secs(2));
        assert!(!worker.is_in_flight());

        assert!(worker.try_start().unwrap());
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .expect("worker should start second collection");
        release_tx.send(()).unwrap();
        let (second, _) = tokio::time::timeout(Duration::from_secs(2), worker.finish())
            .await
            .expect("second collection should complete")
            .unwrap();
        assert_eq!(second, 2);
    }
}
