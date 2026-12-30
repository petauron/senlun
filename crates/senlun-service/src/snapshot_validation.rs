use senlun_protocol::{CompactSystemSnapshot, GpuSnapshot, SystemSnapshot};
use uuid::Uuid;

use crate::{ApiError, StorageError, map_storage_error, validate_text};

pub(super) struct SnapshotMetrics<'a> {
    sample_id: &'a str,
    collected_at_unix_ms: u64,
    uptime_seconds: u64,
    cpu_usage_percent: f32,
    load: [f64; 3],
    // Each pair is [used, total].
    capacities: [[u64; 2]; 3],
    network: [u64; 4],
    process_count: Option<u64>,
    connections: [Option<u64>; 2],
    gpus: &'a [GpuSnapshot],
}

// Both wire formats carry the same dynamic fields. Borrow their variable-size data.
macro_rules! impl_snapshot_metrics {
    ($snapshot:ty) => {
        impl<'a> From<&'a $snapshot> for SnapshotMetrics<'a> {
            fn from(wire: &'a $snapshot) -> Self {
                Self {
                    sample_id: &wire.sample_id,
                    collected_at_unix_ms: wire.collected_at_unix_ms,
                    uptime_seconds: wire.uptime_seconds,
                    cpu_usage_percent: wire.cpu_usage_percent,
                    load: [wire.load_one, wire.load_five, wire.load_fifteen],
                    capacities: [
                        [wire.memory_used_bytes, wire.memory_total_bytes],
                        [wire.swap_used_bytes, wire.swap_total_bytes],
                        [wire.disk_used_bytes, wire.disk_total_bytes],
                    ],
                    network: [
                        wire.network_receive_bytes_per_second,
                        wire.network_transmit_bytes_per_second,
                        wire.network_total_received_bytes,
                        wire.network_total_transmitted_bytes,
                    ],
                    process_count: wire.process_count,
                    connections: [wire.tcp_connection_count, wire.udp_connection_count],
                    gpus: wire.gpus.as_deref().unwrap_or_default(),
                }
            }
        }
    };
}

impl_snapshot_metrics!(SystemSnapshot);
impl_snapshot_metrics!(CompactSystemSnapshot);

impl SnapshotMetrics<'_> {
    pub(super) fn validate_integers(&self) -> Result<(), StorageError> {
        let out_of_range = |value: u64| i64::try_from(value).is_err();
        if [self.collected_at_unix_ms, self.uptime_seconds]
            .into_iter()
            .chain(self.capacities.into_iter().flatten())
            .chain(self.network)
            .chain(self.process_count)
            .chain(self.connections.into_iter().flatten())
            .any(out_of_range)
            || self.gpus.iter().any(|gpu| {
                [gpu.memory_total_bytes, gpu.memory_used_bytes]
                    .into_iter()
                    .flatten()
                    .any(out_of_range)
            })
        {
            return Err(StorageError::InvalidInput(
                "snapshot integer field is out of range",
            ));
        }
        Ok(())
    }

    pub(super) fn validate_sample(&self) -> Result<(), ApiError> {
        if Uuid::parse_str(self.sample_id).is_err() {
            return Err(ApiError::bad_request("sample_id must be a UUID"));
        }
        self.validate_integers().map_err(map_storage_error)
    }

    pub(super) fn validate_values(&self) -> Result<(), ApiError> {
        if self.process_count.is_some_and(|count| count > 10_000_000) {
            return Err(ApiError::bad_request("process_count is out of range"));
        }
        if self
            .connections
            .into_iter()
            .flatten()
            .any(|count| count > 10_000_000)
        {
            return Err(ApiError::bad_request("connection count is out of range"));
        }
        if self.gpus.len() > 16 {
            return Err(ApiError::bad_request("too many GPUs"));
        }
        for gpu in self.gpus {
            validate_text("GPU name", &gpu.name, 1, 256)?;
            if gpu
                .usage_percent
                .is_some_and(|v| !v.is_finite() || !(0.0..=100.0).contains(&v))
                || gpu
                    .temperature_celsius
                    .is_some_and(|v| !v.is_finite() || !(-100.0..=250.0).contains(&v))
                || gpu
                    .memory_used_bytes
                    .zip(gpu.memory_total_bytes)
                    .is_some_and(|(used, total)| used > total)
            {
                return Err(ApiError::bad_request("invalid GPU metrics"));
            }
        }
        if !self.cpu_usage_percent.is_finite()
            || !(0.0..=100.0).contains(&self.cpu_usage_percent)
            || self.load.iter().any(|&v| !v.is_finite() || v < 0.0)
        {
            return Err(ApiError::bad_request(
                "snapshot contains invalid load values",
            ));
        }
        if self.capacities.iter().any(|[used, total]| used > total) {
            return Err(ApiError::bad_request(
                "used capacity exceeds total capacity",
            ));
        }
        Ok(())
    }
}
