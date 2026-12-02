//! Versioned wire types shared by Senlun Service and Senlun Agent.

mod host_profile;
mod sha256;

pub use host_profile::{CompactSystemSnapshot, HostProfile};
use serde::{Deserialize, Serialize};

/// Released enrollment/credentials/snapshot protocol. Optional snapshot metrics
/// below are an additive v2 extension; existing v2 credentials remain valid.
pub const PROTOCOL_VERSION: u16 = 2;

pub const AGENT_CONFIG_SCHEMA_VERSION: u16 = 1;
pub const PROBE_SCHEMA_VERSION: u16 = 1;
pub const MAX_PROBE_TASKS: usize = 16;
pub const MAX_PROBE_CONCURRENCY: usize = 4;
pub const MAX_GPU_DEVICES: usize = 16;

/// Fixed one-shot Shanghai TCP route monitoring; never an executable or command.
pub const RETURN_ROUTE_SCHEMA_VERSION: u16 = 1;
/// Fixed v1 Service running lease duration for return-route tasks.
pub const RETURN_ROUTE_LEASE_MS: u64 = 480_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnRouteClaim {
    pub schema_version: u16,
    pub agent_version: String,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnRouteTask {
    pub id: String,
    pub family: u8,
    pub address: String,
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnRouteReport {
    pub family: u8,
    pub address: String,
    pub region: String,
    pub protocol: String,
    pub source: String,
    pub revision: String,
    pub checked_at_unix_ms: u64,
    pub carriers: Vec<CarrierRoute>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CarrierRoute {
    pub carrier: String,
    pub target: String,
    pub status: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnRouteOutcome {
    pub id: String,
    pub report: Option<ReturnRouteReport>,
    pub error: Option<String>,
}

/// Fixed one-shot IP streaming/AI unlock and Google region check; never an executable or command.
pub const IP_UNLOCK_SCHEMA_VERSION: u16 = 1;
/// Fixed v1 Service running lease duration for IP unlock tasks.
pub const IP_UNLOCK_LEASE_MS: u64 = 120_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpUnlockClaim {
    pub schema_version: u16,
    pub agent_version: String,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpUnlockTask {
    pub id: String,
    pub family: u8,
    pub address: String,
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoogleUnlockStatus {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlockServiceStatus {
    pub id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpUnlockReport {
    pub family: u8,
    pub address: String,
    pub checked_at_unix_ms: u64,
    pub google: GoogleUnlockStatus,
    pub services: Vec<UnlockServiceStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpUnlockOutcome {
    pub id: String,
    pub report: Option<IpUnlockReport>,
    pub error: Option<String>,
}

/// Administrator-selected monitoring configuration, fetched by the Agent.
/// This is deliberately a closed set of probes, never a command channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRuntimeConfig {
    pub schema_version: u16,
    pub interval_seconds: u64,
    pub probes: Vec<ProbeTask>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    Icmp,
    Tcp,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeTask {
    pub id: String,
    pub name: String,
    pub kind: ProbeKind,
    pub target: String,
    pub interval_seconds: u64,
    pub timeout_seconds: u64,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeBatch {
    pub schema_version: u16,
    pub results: Vec<ProbeResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeResult {
    pub task_id: String,
    pub sample_id: String,
    pub collected_at_unix_ms: u64,
    pub latency_ms: Option<f64>,
    pub success: bool,
    /// Fixed error category only: never target response bodies or credentials.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuSnapshot {
    pub name: String,
    pub usage_percent: Option<f32>,
    pub memory_total_bytes: Option<u64>,
    pub memory_used_bytes: Option<u64>,
    pub temperature_celsius: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentRequest {
    pub protocol_version: u16,
    pub node_name: String,
    pub agent_version: String,
    pub region: String,
    pub group: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentResponse {
    pub node_id: String,
    pub agent_token: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemSnapshot {
    pub protocol_version: u16,
    /// Agent-generated idempotency key. Timestamps are diagnostic data and are
    /// intentionally not used as database ordering or deduplication keys.
    pub sample_id: String,
    pub collected_at_unix_ms: u64,
    pub host_name: Option<String>,
    pub agent_version: String,
    pub operating_system: String,
    pub kernel_version: String,
    pub architecture: String,
    pub cpu_name: String,
    pub cpu_cores: u32,
    pub virtualization: String,
    pub region: String,
    pub group: String,
    pub uptime_seconds: u64,
    pub cpu_usage_percent: f32,
    pub load_one: f64,
    pub load_five: f64,
    pub load_fifteen: f64,
    pub memory_total_bytes: u64,
    pub memory_used_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub disk_total_bytes: u64,
    pub disk_used_bytes: u64,
    pub network_receive_bytes_per_second: u64,
    pub network_transmit_bytes_per_second: u64,
    pub network_total_received_bytes: u64,
    pub network_total_transmitted_bytes: u64,
    /// Optional additive v2 metrics. Missing capabilities are null, not zero.
    #[serde(default)]
    pub process_count: Option<u64>,
    /// All TCP sockets in the Agent's network namespace, including listeners.
    #[serde(default)]
    pub tcp_connection_count: Option<u64>,
    /// All UDP sockets in the Agent's network namespace, including unconnected.
    #[serde(default)]
    pub udp_connection_count: Option<u64>,
    #[serde(default)]
    pub gpus: Option<Vec<GpuSnapshot>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotResponse {
    pub accepted: bool,
    pub server_time_unix_ms: u64,
    /// Server receive time minus Agent collection time.
    pub clock_skew_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_profile_hash: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTaskClaim {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_routes: Option<ReturnRouteClaim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_unlock: Option<IpUnlockClaim>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTaskBatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_route: Option<ReturnRouteTask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_unlock: Option<IpUnlockTask>,
}

pub const LEGACY_PEER_PROBE_SCHEMA_VERSION: u16 = 1;
pub const PEER_PROBE_SCHEMA_VERSION: u16 = 2;
pub const MAX_PEER_PROBE_BATCH: usize = 32;
pub const MAX_PEER_PROBE_TARGETS: usize = 99;
pub const DEFAULT_PEER_PROBE_INTERVAL_SECONDS: u64 = 60;
pub const MIN_PEER_PROBE_INTERVAL_SECONDS: u64 = 5;
pub const MAX_PEER_PROBE_INTERVAL_SECONDS: u64 = 300;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerProbeKind {
    #[default]
    Tcp,
    Icmp,
}

/// Address families the source can route to in its current network context.
/// Advertised on the plan request without changing the plan or batch schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerProbeFamilies {
    None,
    Ipv4,
    Ipv6,
    Both,
}

impl PeerProbeFamilies {
    #[must_use]
    pub fn from_routes(ipv4: bool, ipv6: bool) -> Self {
        match (ipv4, ipv6) {
            (false, false) => Self::None,
            (true, false) => Self::Ipv4,
            (false, true) => Self::Ipv6,
            (true, true) => Self::Both,
        }
    }

    #[must_use]
    pub fn as_query(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Ipv4 => "ipv4",
            Self::Ipv6 => "ipv6",
            Self::Both => "both",
        }
    }

    #[must_use]
    pub fn supports(self, address: std::net::IpAddr) -> bool {
        match self {
            Self::None => false,
            Self::Ipv4 => address.is_ipv4(),
            Self::Ipv6 => address.is_ipv6(),
            Self::Both => true,
        }
    }
}

/// The Service resolves registered numeric addresses. Agents never choose a
/// hostname or port for this probe class.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerProbeTarget {
    pub node_id: String,
    pub address: std::net::IpAddr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_address: Option<std::net::IpAddr>,
    pub kind: PeerProbeKind,
}

impl PeerProbeTarget {
    #[must_use]
    pub fn supports_families(&self, families: PeerProbeFamilies) -> bool {
        families.supports(self.address)
            || self
                .fallback_address
                .is_some_and(|ip| families.supports(ip))
    }

    #[must_use]
    pub fn with_families(mut self, families: PeerProbeFamilies) -> Option<Self> {
        self.fallback_address = self.fallback_address.filter(|&ip| families.supports(ip));
        if !families.supports(self.address) {
            self.address = self.fallback_address.take()?;
        }
        Some(self)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerProbePlan {
    pub schema_version: u16,
    pub issued_at_unix_ms: u64,
    pub interval_seconds: u64,
    pub targets: Vec<PeerProbeTarget>,
    pub next_after: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerProbeStatus {
    Ready,
    Timeout,
    Unavailable,
    Failed,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerProbeSample {
    pub node_id: String,
    pub address: std::net::IpAddr,
    pub kind: PeerProbeKind,
    pub status: PeerProbeStatus,
    pub latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternate: Option<PeerProbeObservation>,
}

impl PeerProbeSample {
    #[must_use]
    pub fn observation(&self) -> PeerProbeObservation {
        PeerProbeObservation {
            address: self.address,
            status: self.status,
            latency_ms: self.latency_ms,
        }
    }
}

/// The other attempted family. The main sample remains the current result.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerProbeObservation {
    pub address: std::net::IpAddr,
    pub status: PeerProbeStatus,
    pub latency_ms: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerProbeBatch {
    pub schema_version: u16,
    pub issued_at_unix_ms: u64,
    pub samples: Vec<PeerProbeSample>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn released_snapshot() -> SystemSnapshot {
        serde_json::from_value(serde_json::json!({
            "protocol_version": 2,
            "sample_id": "existing-v2-sample",
            "collected_at_unix_ms": 1,
            "host_name": "existing-v2-node",
            "agent_version": "0.1.0-alpha.2",
            "operating_system": "Linux",
            "kernel_version": "6.8",
            "architecture": "x86_64",
            "cpu_name": "Example CPU",
            "cpu_cores": 1,
            "virtualization": "",
            "region": "",
            "group": "",
            "uptime_seconds": 1,
            "cpu_usage_percent": 0,
            "load_one": 0,
            "load_five": 0,
            "load_fifteen": 0,
            "memory_total_bytes": 1,
            "memory_used_bytes": 0,
            "swap_total_bytes": 0,
            "swap_used_bytes": 0,
            "disk_total_bytes": 1,
            "disk_used_bytes": 0,
            "network_receive_bytes_per_second": 0,
            "network_transmit_bytes_per_second": 0,
            "network_total_received_bytes": 0,
            "network_total_transmitted_bytes": 0,
            "process_count": null
        }))
        .unwrap()
    }

    #[test]
    fn released_v2_snapshots_decode_without_additive_metrics() {
        let snapshot = released_snapshot();
        assert_eq!(snapshot.protocol_version, PROTOCOL_VERSION);
        assert!(snapshot.tcp_connection_count.is_none());
        assert!(snapshot.udp_connection_count.is_none());
        assert!(snapshot.gpus.is_none());
    }

    #[test]
    fn compact_round_trip_preserves_all_metrics_and_rejects_extra_fields() {
        let snapshot = released_snapshot();
        let profile = snapshot.host_profile().unwrap();
        let hash = profile.hash();
        let compact = snapshot.clone().into_compact(hash.clone());
        let mut wire = serde_json::to_value(&compact).unwrap();
        assert_eq!(wire["host_profile_hash"], hash);
        assert!(wire.get("host_name").is_none());
        let decoded: CompactSystemSnapshot = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(decoded.into_full(profile), snapshot);
        wire["host_name"] = "unexpected".into();
        assert!(serde_json::from_value::<CompactSystemSnapshot>(wire).is_err());
        let mut unnamed = snapshot;
        unnamed.host_name = None;
        assert!(unnamed.host_profile().is_none());
    }

    #[test]
    fn profile_hash_covers_every_static_field_and_its_boundaries() {
        let profile = released_snapshot().host_profile().unwrap();
        let digest = profile.hash();
        assert_eq!(
            digest,
            "7e4c52f10df63b7a455c3099f411ff3991dbeb90174eb292917fb18a71426d4d"
        );
        assert_eq!(digest, profile.clone().hash());
        let mutations: [fn(&mut HostProfile); 10] = [
            |p: &mut HostProfile| p.host_name.push('x'),
            |p| p.agent_version.push('x'),
            |p| p.operating_system.push('x'),
            |p| p.kernel_version.push('x'),
            |p| p.architecture.push('x'),
            |p| p.cpu_name.push('x'),
            |p| p.cpu_cores += 1,
            |p| p.virtualization.push('x'),
            |p| p.region.push('x'),
            |p| p.group.push('x'),
        ];
        for modify in mutations {
            let mut variant = profile.clone();
            modify(&mut variant);
            assert_ne!(digest, variant.hash());
        }
        let mut variant = profile;
        variant.region = "ab".into();
        variant.group = "c".into();
        let digest = variant.hash();
        variant.region = "a".into();
        variant.group = "bc".into();
        assert_ne!(digest, variant.hash());
    }

    #[test]
    fn optional_ack_and_closed_task_envelopes() {
        let ack: SnapshotResponse = serde_json::from_value(serde_json::json!({
            "accepted": true, "clock_skew_ms": 0, "server_time_unix_ms": 1, "future": 1
        }))
        .unwrap();
        assert!(ack.host_profile_hash.is_none());
        let wire = serde_json::to_value(ack).unwrap();
        assert!(wire.get("host_profile_hash").is_none());
        let claim = AgentTaskClaim {
            return_routes: None,
            ip_unlock: Some(IpUnlockClaim {
                schema_version: IP_UNLOCK_SCHEMA_VERSION,
                agent_version: "test".into(),
                available: true,
            }),
        };
        let wire = serde_json::to_value(claim).unwrap();
        assert!(wire.get("return_routes").is_none());
        let decoded: AgentTaskClaim = serde_json::from_value(wire).unwrap();
        assert!(decoded.ip_unlock.is_some());
        let batch: AgentTaskBatch = serde_json::from_str("{}").unwrap();
        assert_eq!(serde_json::to_string(&batch).unwrap(), "{}");
        assert!(serde_json::from_str::<AgentTaskClaim>(r#"{"extra":1}"#).is_err());
        assert!(serde_json::from_str::<AgentTaskBatch>(r#"{"extra":1}"#).is_err());
    }

    #[test]
    fn probe_kinds_form_a_closed_set() {
        assert_eq!(
            serde_json::from_str::<ProbeKind>("\"icmp\"").unwrap(),
            ProbeKind::Icmp
        );
        assert!(serde_json::from_str::<ProbeKind>("\"exec\"").is_err());
        assert!(serde_json::from_str::<ProbeKind>("\"shell\"").is_err());
    }
}
