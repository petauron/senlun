use super::{GpuSnapshot, SystemSnapshot};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProfile {
    pub host_name: String,
    pub agent_version: String,
    pub operating_system: String,
    pub kernel_version: String,
    pub architecture: String,
    pub cpu_name: String,
    pub cpu_cores: u32,
    pub virtualization: String,
    pub region: String,
    pub group: String,
}

impl HostProfile {
    /// SHA-256 of ten length-prefixed fields in declaration order. Lengths are
    /// unsigned 64-bit big-endian byte counts, strings are UTF-8, cores are u32 BE.
    #[must_use]
    pub fn hash(&self) -> String {
        let mut bytes = Vec::new();
        for field in [
            self.host_name.as_bytes(),
            self.agent_version.as_bytes(),
            self.operating_system.as_bytes(),
            self.kernel_version.as_bytes(),
            self.architecture.as_bytes(),
            self.cpu_name.as_bytes(),
            &self.cpu_cores.to_be_bytes(),
            self.virtualization.as_bytes(),
            self.region.as_bytes(),
            self.group.as_bytes(),
        ] {
            bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
            bytes.extend_from_slice(field);
        }
        super::sha256::digest(bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactSystemSnapshot {
    pub host_profile_hash: String,
    pub protocol_version: u16,
    /// Agent-generated idempotency key. Timestamps are diagnostic data and are
    /// intentionally not used as database ordering or deduplication keys.
    pub sample_id: String,
    pub collected_at_unix_ms: u64,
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

impl SystemSnapshot {
    #[must_use]
    pub fn host_profile(&self) -> Option<HostProfile> {
        Some(HostProfile {
            host_name: self.host_name.clone()?,
            agent_version: self.agent_version.clone(),
            operating_system: self.operating_system.clone(),
            kernel_version: self.kernel_version.clone(),
            architecture: self.architecture.clone(),
            cpu_name: self.cpu_name.clone(),
            cpu_cores: self.cpu_cores,
            virtualization: self.virtualization.clone(),
            region: self.region.clone(),
            group: self.group.clone(),
        })
    }

    #[must_use]
    pub fn into_compact(self, host_profile_hash: String) -> CompactSystemSnapshot {
        CompactSystemSnapshot {
            host_profile_hash,
            protocol_version: self.protocol_version,
            sample_id: self.sample_id,
            collected_at_unix_ms: self.collected_at_unix_ms,
            uptime_seconds: self.uptime_seconds,
            cpu_usage_percent: self.cpu_usage_percent,
            load_one: self.load_one,
            load_five: self.load_five,
            load_fifteen: self.load_fifteen,
            memory_total_bytes: self.memory_total_bytes,
            memory_used_bytes: self.memory_used_bytes,
            swap_total_bytes: self.swap_total_bytes,
            swap_used_bytes: self.swap_used_bytes,
            disk_total_bytes: self.disk_total_bytes,
            disk_used_bytes: self.disk_used_bytes,
            network_receive_bytes_per_second: self.network_receive_bytes_per_second,
            network_transmit_bytes_per_second: self.network_transmit_bytes_per_second,
            network_total_received_bytes: self.network_total_received_bytes,
            network_total_transmitted_bytes: self.network_total_transmitted_bytes,
            process_count: self.process_count,
            tcp_connection_count: self.tcp_connection_count,
            udp_connection_count: self.udp_connection_count,
            gpus: self.gpus,
        }
    }
}

impl CompactSystemSnapshot {
    #[must_use]
    pub fn into_full(self, profile: HostProfile) -> SystemSnapshot {
        SystemSnapshot {
            host_name: Some(profile.host_name),
            agent_version: profile.agent_version,
            operating_system: profile.operating_system,
            kernel_version: profile.kernel_version,
            architecture: profile.architecture,
            cpu_name: profile.cpu_name,
            cpu_cores: profile.cpu_cores,
            virtualization: profile.virtualization,
            region: profile.region,
            group: profile.group,
            protocol_version: self.protocol_version,
            sample_id: self.sample_id,
            collected_at_unix_ms: self.collected_at_unix_ms,
            uptime_seconds: self.uptime_seconds,
            cpu_usage_percent: self.cpu_usage_percent,
            load_one: self.load_one,
            load_five: self.load_five,
            load_fifteen: self.load_fifteen,
            memory_total_bytes: self.memory_total_bytes,
            memory_used_bytes: self.memory_used_bytes,
            swap_total_bytes: self.swap_total_bytes,
            swap_used_bytes: self.swap_used_bytes,
            disk_total_bytes: self.disk_total_bytes,
            disk_used_bytes: self.disk_used_bytes,
            network_receive_bytes_per_second: self.network_receive_bytes_per_second,
            network_transmit_bytes_per_second: self.network_transmit_bytes_per_second,
            network_total_received_bytes: self.network_total_received_bytes,
            network_total_transmitted_bytes: self.network_total_transmitted_bytes,
            process_count: self.process_count,
            tcp_connection_count: self.tcp_connection_count,
            udp_connection_count: self.udp_connection_count,
            gpus: self.gpus,
        }
    }
}
