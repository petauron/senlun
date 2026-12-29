//! Administrator-triggered, bounded IP unlock and Google region checks.
//! Agents pull a fixed task; no executable, script or custom target crosses the API.

use std::net::IpAddr;

use senlun_protocol::{
    IP_UNLOCK_LEASE_MS, IP_UNLOCK_SCHEMA_VERSION, IpUnlockClaim, IpUnlockOutcome, IpUnlockTask,
    UnlockServiceStatus,
};
use serde_json::{Value, json};

use crate::{
    collector_checks::{ClaimFields, CollectorKind, Kind, KindConfig, OutcomeFields, TaskFields},
    control::NodeOptions,
    storage::StorageError,
};

const SERVICES: [&str; 6] = [
    "youtube",
    "netflix",
    "disney_plus",
    "chatgpt",
    "reddit",
    "tiktok",
];

pub(crate) use senlun_protocol::IpUnlockReport as UnlockReport;

pub(crate) struct IpUnlock;

impl CollectorKind for IpUnlock {
    type Report = UnlockReport;
    type Claim = IpUnlockClaim;
    type Task = IpUnlockTask;
    type Outcome = IpUnlockOutcome;

    const CONFIG: KindConfig = KindConfig {
        kind: Kind::IpUnlock,
        route_segment: "ip-unlock",
        audit_start: "node.ip_unlock.start",
        audit_detected: "node.ip_unlock.detected",
        audit_finish: "node.ip_unlock.finish",
        schema_version: IP_UNLOCK_SCHEMA_VERSION,
        lease_ms: IP_UNLOCK_LEASE_MS,
        pending_ttl_ms: 180_000,
        max_running: 4,
        err_unavailable: "unlock_collector_unavailable",
        err_address: "unlock_address_unavailable",
        err_busy: "unlock_check_busy",
        err_expired: "unlock_check_expired",
        err_collector: "invalid unlock collector",
        err_invalid_error: "invalid unlock error",
        err_missing_result: "missing unlock result",
        err_mismatch: "unlock result does not match task",
        err_not_registered: "unlock address is not registered to this node",
        err_stored_reports: "invalid stored unlock reports",
        allowed_errors: &[
            "invalid_task",
            "unavailable",
            "address_mismatch",
            "collection_failed",
            "timeout",
        ],
        decorate,
    };

    fn claim_fields(claim: &Self::Claim) -> ClaimFields<'_> {
        ClaimFields {
            schema_version: claim.schema_version,
            agent_version: &claim.agent_version,
            available: claim.available,
        }
    }

    fn into_task(fields: TaskFields) -> Self::Task {
        IpUnlockTask {
            id: fields.id,
            family: fields.family,
            address: fields.address,
            expires_at_unix_ms: fields.expires_at_unix_ms,
        }
    }

    fn into_outcome_fields(outcome: Self::Outcome) -> OutcomeFields<Self::Report> {
        OutcomeFields {
            id: outcome.id,
            report: outcome.report,
            error: outcome.error,
        }
    }

    fn report_family(report: &Self::Report) -> u8 {
        report.family
    }

    fn report_address(report: &Self::Report) -> &str {
        &report.address
    }

    fn report_checked_at(report: &Self::Report) -> u64 {
        report.checked_at_unix_ms
    }

    fn validate_report(report: &Self::Report, now: u64) -> Result<IpAddr, StorageError> {
        validate_report(report, now)
    }
}

fn valid_region_opt(region: Option<&str>) -> bool {
    region.is_none_or(|code| code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase()))
}

fn required_services(family: u8) -> &'static [&'static str] {
    if family == 6 {
        &SERVICES[..5]
    } else {
        &SERVICES
    }
}

fn validate_report(report: &UnlockReport, now: u64) -> Result<IpAddr, StorageError> {
    let address = report
        .address
        .parse::<IpAddr>()
        .map_err(|_| StorageError::InvalidInput("invalid unlock address"))?;
    let family_valid = match report.family {
        4 => address.is_ipv4(),
        6 => address.is_ipv6(),
        _ => false,
    };
    let required = required_services(report.family);
    if !family_valid
        || !crate::ip_info::public_ip(address)
        || report.checked_at_unix_ms == 0
        || report.checked_at_unix_ms > now.saturating_add(60_000)
        || !["normal", "china", "captcha", "unknown"].contains(&report.google.status.as_str())
        || !valid_region_opt(report.google.region.as_deref())
        || report.services.len() != required.len()
    {
        return Err(StorageError::InvalidInput("invalid IP unlock report"));
    }
    for entry in &report.services {
        if !required.contains(&entry.id.as_str())
            || !["unlocked", "originals_only", "china", "blocked", "unknown"]
                .contains(&entry.status.as_str())
            || !valid_region_opt(entry.region.as_deref())
        {
            return Err(StorageError::InvalidInput("invalid unlock service entry"));
        }
    }
    for service_id in required {
        let count = report
            .services
            .iter()
            .filter(|entry| entry.id == *service_id)
            .count();
        if count != 1 {
            return Err(StorageError::InvalidInput(
                "all unlock services are required",
            ));
        }
    }
    Ok(address)
}

pub(crate) fn decorate(options: &NodeOptions, value: &mut Value) {
    let reports: Vec<Value> = options
        .ip_unlocks
        .iter()
        .map(|report| {
            let registered = if report.family == 4 {
                &options.ipv4
            } else {
                &options.ipv6
            };
            let matches = registered
                .parse::<IpAddr>()
                .is_ok_and(|ip| Some(ip) == report.address.parse::<IpAddr>().ok());
            let services: Vec<&UnlockServiceStatus> = if matches {
                report.services.iter().collect()
            } else {
                Vec::new()
            };
            json!({
                "family": report.family,
                "checked_at_unix_ms": report.checked_at_unix_ms,
                "address_changed": !matches,
                "google": if matches {
                    json!(report.google)
                } else {
                    json!({"status": "unknown"})
                },
                "services": json!(services),
            })
        })
        .collect();
    value["ip_unlocks"] = json!(reports);
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use senlun_protocol::{EnrollmentRequest, GoogleUnlockStatus, PROTOCOL_VERSION};

    use super::*;
    use crate::{
        control::integer,
        storage::{Storage, hash_token},
    };

    fn sample_report(address: &str, checked_at_unix_ms: u64) -> UnlockReport {
        let services = SERVICES
            .iter()
            .map(|id| UnlockServiceStatus {
                id: (*id).to_owned(),
                status: if *id == "reddit" {
                    "blocked".to_owned()
                } else {
                    "unlocked".to_owned()
                },
                region: if *id == "reddit" {
                    None
                } else {
                    Some("HK".to_owned())
                },
            })
            .collect();
        UnlockReport {
            family: 4,
            address: address.to_owned(),
            checked_at_unix_ms,
            google: GoogleUnlockStatus {
                status: "normal".to_owned(),
                region: Some("HK".to_owned()),
            },
            services,
        }
    }

    fn setup_node(storage: &Storage, now: u64) -> (String, String, NodeOptions) {
        let secret = storage.create_enrollment(600, now).unwrap();
        let enrolled = storage
            .enroll(
                &EnrollmentRequest {
                    protocol_version: PROTOCOL_VERSION,
                    node_name: "Unlock QA".to_owned(),
                    agent_version: "1.0.0".to_owned(),
                    region: "HK".to_owned(),
                    group: String::new(),
                },
                &hash_token(&secret.token),
                100,
                now,
            )
            .unwrap();
        storage
            .metrics_writer_raw()
            .unwrap()
            .execute(
                "INSERT INTO node_live_state(
                    node_id,last_seen_at_ms,last_collected_at_ms,last_sample_id,
                    host_name,agent_version,uptime_seconds,cpu_usage_percent,
                    load_one,load_five,load_fifteen,memory_total_bytes,memory_used_bytes,
                    swap_total_bytes,swap_used_bytes,disk_total_bytes,disk_used_bytes,
                    net_rx_bps,net_tx_bps,net_total_rx_bytes,net_total_tx_bytes
                 ) VALUES(?1,?2,?2,'seed-sample','Unlock QA','1.0.0',1,0,0,0,0,1,0,0,0,1,0,0,0,0,0)",
                params![enrolled.node_id, integer(now)],
            )
            .unwrap();
        let mut options = NodeOptions {
            id: enrolled.node_id.clone(),
            name: "Unlock QA".to_owned(),
            ipv4: "1.1.1.1".to_owned(),
            currency: "CNY".to_owned(),
            traffic_limit_type: "sum".to_owned(),
            traffic_reset_day: 1,
            ..NodeOptions::default()
        };
        storage
            .save_node_options(&enrolled.node_id, &mut options)
            .unwrap();
        (enrolled.node_id, enrolled.agent_token, options)
    }

    #[test]
    fn unlock_lifecycle_preserves_report_and_invalidates_on_ip_change() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        let now = 1_800_000_000_000_u64;
        let (node_id, agent_token, mut options) = setup_node(&storage, now);

        let claim = IpUnlockClaim {
            schema_version: IP_UNLOCK_SCHEMA_VERSION,
            agent_version: "1.0.0".to_owned(),
            available: true,
        };
        assert!(
            storage
                .claim_collector_check::<IpUnlock>(&agent_token, &claim, now)
                .unwrap()
                .is_none()
        );

        storage
            .start_collector_check::<IpUnlock>(&node_id, 4, now, 90)
            .unwrap();
        let task = storage
            .claim_collector_check::<IpUnlock>(&agent_token, &claim, now + 1000)
            .unwrap()
            .unwrap();
        assert_eq!(task.family, 4);
        assert_eq!(task.address, "1.1.1.1");
        assert_eq!(task.expires_at_unix_ms, now + 1000 + IP_UNLOCK_LEASE_MS);

        // Reject private IPs and incomplete service sets before persistence.
        let private_report = sample_report("127.0.0.1", now + 2000);
        assert!(validate_report(&private_report, now + 2000).is_err());
        let mut short = sample_report("1.1.1.1", now + 2000);
        short.services.pop();
        assert!(validate_report(&short, now + 2000).is_err());

        // New Agent derives checked_at from expires_at_unix_ms - TTL + monotonic elapsed.
        let derived_checked_at = (task.expires_at_unix_ms - IP_UNLOCK_LEASE_MS) + 1000;
        storage
            .finish_collector_check::<IpUnlock>(
                &agent_token,
                IpUnlockOutcome {
                    id: task.id,
                    report: Some(sample_report("1.1.1.1", derived_checked_at)),
                    error: None,
                },
                now + 3000,
            )
            .unwrap();

        // Ordinary node metadata saves preserve stored ip_unlocks and ignore caller values.
        options.name = "Unlock QA Renamed".to_owned();
        options.ip_unlocks.clear();
        storage.save_node_options(&node_id, &mut options).unwrap();
        let status = storage
            .collector_status::<IpUnlock>(&node_id, now + 30 * 86_400_000)
            .unwrap();
        assert_eq!(status["ip_unlocks"][0]["google"]["region"], "HK");
        assert_eq!(status["ip_unlocks"][0]["checked_at_unix_ms"], now + 2000);
        assert!(status["ip_unlocks"][0].get("address").is_none());
        assert!(status["ip_unlocks"][0].get("stale").is_none());
        assert_eq!(status["ip_unlocks"][0]["address_changed"], false);

        // Changing registered IP invalidates displayed unlock results without leaking old IP.
        options.ipv4 = "8.8.8.8".to_owned();
        storage.save_node_options(&node_id, &mut options).unwrap();
        let invalidated = storage
            .collector_status::<IpUnlock>(&node_id, now + 5000)
            .unwrap();
        assert_eq!(invalidated["ip_unlocks"][0]["address_changed"], true);
        assert_eq!(invalidated["ip_unlocks"][0]["google"]["status"], "unknown");
        assert_eq!(invalidated["ip_unlocks"][0]["services"], json!([]));
    }

    #[test]
    fn ipv6_reports_require_five_services_without_tiktok() {
        let now = 1_800_000_000_000_u64;
        let ipv6 = "2606:4700:4700::1111";

        let mut v6_report = sample_report(ipv6, now);
        v6_report.family = 6;
        v6_report.services.retain(|entry| entry.id != "tiktok");
        assert!(validate_report(&v6_report, now).is_ok());

        let mut v6_with_tiktok = sample_report(ipv6, now);
        v6_with_tiktok.family = 6;
        assert!(validate_report(&v6_with_tiktok, now).is_err());

        // IPv4 still requires TikTok alongside the other five services.
        let mut v4_missing_tiktok = sample_report("1.1.1.1", now);
        v4_missing_tiktok
            .services
            .retain(|entry| entry.id != "tiktok");
        assert!(validate_report(&v4_missing_tiktok, now).is_err());
    }

    #[test]
    fn rejects_removed_app_only_status_and_access_type_field() {
        let now = 1_800_000_000_000_u64;

        let mut app_only_report = sample_report("1.1.1.1", now);
        app_only_report.services[0].status = "app_only".to_owned();
        assert!(validate_report(&app_only_report, now).is_err());

        for access_type in [json!("native"), Value::Null] {
            let mut payload = serde_json::to_value(sample_report("1.1.1.1", now)).unwrap();
            payload["services"][0]["access_type"] = access_type;
            assert!(serde_json::from_value::<UnlockReport>(payload).is_err());
        }
    }
}
