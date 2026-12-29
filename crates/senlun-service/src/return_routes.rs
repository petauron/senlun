//! Administrator-triggered, bounded Shanghai TCP monitoring.
//! Agents pull a fixed task; no executable, script or custom target crosses the API.

use std::net::IpAddr;

use senlun_protocol::{
    RETURN_ROUTE_LEASE_MS, RETURN_ROUTE_SCHEMA_VERSION, ReturnRouteClaim, ReturnRouteOutcome,
    ReturnRouteTask,
};
use serde_json::{Value, json};

use crate::{
    collector_checks::{ClaimFields, CollectorKind, Kind, KindConfig, OutcomeFields, TaskFields},
    control::NodeOptions,
    storage::StorageError,
};

pub(crate) const COLLECTOR_REVISION: &str = "db52fc60523320fc4a34b5c369f28be38df21d13";

pub(crate) use senlun_protocol::ReturnRouteReport as RouteReport;

pub(crate) struct ReturnRoute;

impl CollectorKind for ReturnRoute {
    type Report = RouteReport;
    type Claim = ReturnRouteClaim;
    type Task = ReturnRouteTask;
    type Outcome = ReturnRouteOutcome;

    const CONFIG: KindConfig = KindConfig {
        kind: Kind::ReturnRoute,
        route_segment: "return-routes",
        options_key: "return_routes",
        audit_start: "node.return_routes.start",
        audit_detected: "node.return_routes.detected",
        audit_finish: "node.return_routes.finish",
        schema_version: RETURN_ROUTE_SCHEMA_VERSION,
        lease_ms: RETURN_ROUTE_LEASE_MS,
        pending_ttl_ms: 600_000,
        max_running: 2,
        err_unavailable: "route_collector_unavailable",
        err_address: "route_address_unavailable",
        err_busy: "route_check_busy",
        err_expired: "route_check_expired",
        err_collector: "invalid route collector",
        err_invalid_error: "invalid route error",
        err_missing_result: "missing route result",
        err_mismatch: "route result does not match task",
        err_not_registered: "route address is not registered to this node",
        err_stored_reports: "invalid stored route reports",
        allowed_errors: &[
            "invalid_task",
            "unavailable",
            "collection_failed",
            "response_too_large",
            "timeout",
            "invalid_result",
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
        ReturnRouteTask {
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
        let address = report
            .address
            .parse::<IpAddr>()
            .map_err(|_| StorageError::InvalidInput("invalid route address"))?;
        let family_valid = match report.family {
            4 => address.is_ipv4(),
            6 => address.is_ipv6(),
            _ => false,
        };
        if !family_valid
            || !crate::ip_info::public_ip(address)
            || report.region != "SH"
            || report.protocol != "tcp"
            || report.source != "TcpQuality"
            || report.revision != COLLECTOR_REVISION
            || report.checked_at_unix_ms == 0
            || report.checked_at_unix_ms > now.saturating_add(60_000)
            || report.carriers.len() != 3
        {
            return Err(StorageError::InvalidInput(
                "invalid Shanghai TCP route report",
            ));
        }
        for carrier in ["telecom", "unicom", "mobile"] {
            let entries: Vec<_> = report
                .carriers
                .iter()
                .filter(|entry| entry.carrier == carrier)
                .collect();
            if entries.len() != 1 {
                return Err(StorageError::InvalidInput(
                    "three unique carriers are required",
                ));
            }
            let entry = entries[0];
            if !["ok", "unknown", "failed"].contains(&entry.status.as_str())
                || entry.label.is_empty()
                || entry.label.len() > 64
                || entry.label.chars().any(char::is_control)
                || entry.target.is_empty()
                || entry.target.len() > 253
                || !entry
                    .target
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-:".contains(&c))
            {
                return Err(StorageError::InvalidInput("invalid carrier route"));
            }
        }
        Ok(address)
    }
}

pub(crate) fn decorate(options: &NodeOptions, value: &mut Value) {
    let reports: Vec<Value> = options
        .return_routes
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
            json!({
                "family": report.family,
                "region": "SH",
                "protocol": "tcp",
                "source": "TcpQuality",
                "checked_at_unix_ms": report.checked_at_unix_ms,
                "address_changed": !matches,
                "carriers": if matches {
                    json!(report.carriers)
                } else {
                    json!([])
                },
            })
        })
        .collect();
    value["return_routes"] = json!(reports);
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use senlun_protocol::CarrierRoute;

    use super::*;
    use crate::{control::integer, storage::Storage};

    fn sample_report(address: &str, checked_at_unix_ms: u64) -> RouteReport {
        RouteReport {
            family: 4,
            address: address.to_owned(),
            region: "SH".to_owned(),
            protocol: "tcp".to_owned(),
            source: "TcpQuality".to_owned(),
            revision: COLLECTOR_REVISION.to_owned(),
            checked_at_unix_ms,
            carriers: vec![
                CarrierRoute {
                    carrier: "telecom".to_owned(),
                    target: "telecom.example.test".to_owned(),
                    status: "ok".to_owned(),
                    label: "CN2GIA".to_owned(),
                },
                CarrierRoute {
                    carrier: "unicom".to_owned(),
                    target: "unicom.example.test".to_owned(),
                    status: "ok".to_owned(),
                    label: "4837".to_owned(),
                },
                CarrierRoute {
                    carrier: "mobile".to_owned(),
                    target: "mobile.example.test".to_owned(),
                    status: "ok".to_owned(),
                    label: "CMI".to_owned(),
                },
            ],
        }
    }

    #[test]
    fn decorate_keeps_saved_routes_without_display_expiry_and_invalidates_on_ip_change() {
        let checked_at = 1_700_000_000_000_u64;
        let mut options = NodeOptions {
            ipv4: "198.51.100.10".to_owned(),
            return_routes: vec![sample_report("198.51.100.10", checked_at)],
            ..NodeOptions::default()
        };
        let mut value = json!({});
        decorate(&options, &mut value);
        let entry = &value["return_routes"][0];
        assert_eq!(entry["checked_at_unix_ms"], checked_at);
        assert!(entry.get("stale").is_none());
        assert_eq!(entry["address_changed"], false);
        assert_eq!(entry["carriers"][0]["label"], "CN2GIA");

        options.ipv4 = "203.0.113.20".to_owned();
        let mut invalidated = json!({});
        decorate(&options, &mut invalidated);
        assert_eq!(invalidated["return_routes"][0]["address_changed"], true);
        assert_eq!(invalidated["return_routes"][0]["carriers"], json!([]));
    }

    fn registered_collector(
        now: u64,
    ) -> (
        tempfile::TempDir,
        Storage,
        senlun_protocol::EnrollmentResponse,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("senlun.db"), 64 * 1024 * 1024).unwrap();
        let secret = storage.create_enrollment(600, now).unwrap();
        let enrolled = storage
            .enroll(
                &senlun_protocol::EnrollmentRequest {
                    protocol_version: senlun_protocol::PROTOCOL_VERSION,
                    node_name: "Route Lease QA".to_owned(),
                    agent_version: "0.5.0".to_owned(),
                    region: "SG".to_owned(),
                    group: String::new(),
                },
                &crate::storage::hash_token(&secret.token),
                100,
                now,
            )
            .unwrap();
        storage
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO metrics.node_state(node_id,last_seen_at_ms) VALUES(?1,?2)",
                params![enrolled.node_id, integer(now)],
            )
            .unwrap();
        let claim = ReturnRouteClaim {
            schema_version: RETURN_ROUTE_SCHEMA_VERSION,
            agent_version: "0.5.0".to_owned(),
            available: true,
        };
        assert!(
            storage
                .claim_collector_check::<ReturnRoute>(&enrolled.agent_token, &claim, now)
                .unwrap()
                .is_none()
        );
        (dir, storage, enrolled)
    }

    fn save_route_address(storage: &Storage, node_id: &str) {
        let mut options = NodeOptions {
            name: "Route Lease QA".to_owned(),
            ipv4: "1.1.1.1".to_owned(),
            currency: "CNY".to_owned(),
            traffic_limit_type: "sum".to_owned(),
            traffic_reset_day: 1,
            ..NodeOptions::default()
        };
        storage.save_node_options(node_id, &mut options).unwrap();
    }

    #[test]
    fn start_uses_the_effective_online_window_and_checks_for_a_saved_address() {
        let now = 1_800_000_000_000_u64;
        let (_dir, storage, enrolled) = registered_collector(now);
        storage
            .save_settings(&crate::control::Settings {
                agent_interval_seconds: 300,
                ..crate::control::Settings::default()
            })
            .unwrap();

        assert!(matches!(
            storage.start_collector_check::<ReturnRoute>(&enrolled.node_id, 4, now, 90),
            Err(StorageError::InvalidInput("route_address_unavailable"))
        ));

        save_route_address(&storage, &enrolled.node_id);
        let last_online = now + 900_000;
        let pending = storage
            .start_collector_check::<ReturnRoute>(&enrolled.node_id, 4, last_online, 90)
            .unwrap();
        assert_eq!(pending["return_route_checks"][0]["state"], "pending");
        assert!(matches!(
            storage.start_collector_check::<ReturnRoute>(&enrolled.node_id, 4, last_online + 1, 90),
            Err(StorageError::Conflict("route_collector_unavailable"))
        ));
    }

    #[test]
    fn finish_accepts_server_anchored_timestamp_and_enforces_lease_expiry() {
        let now = 1_800_000_000_000_u64;
        let (_dir, storage, enrolled) = registered_collector(now);
        save_route_address(&storage, &enrolled.node_id);

        let claim = ReturnRouteClaim {
            schema_version: RETURN_ROUTE_SCHEMA_VERSION,
            agent_version: "0.5.0".to_owned(),
            available: true,
        };
        storage
            .start_collector_check::<ReturnRoute>(&enrolled.node_id, 4, now, 90)
            .unwrap();
        let claimed_at = now + 1000;
        let task = storage
            .claim_collector_check::<ReturnRoute>(&enrolled.agent_token, &claim, claimed_at)
            .unwrap()
            .unwrap();
        assert_eq!(task.expires_at_unix_ms, claimed_at + RETURN_ROUTE_LEASE_MS);

        // New Agent derives checked_at from expires_at_unix_ms - TTL + monotonic elapsed.
        let derived_checked_at = (task.expires_at_unix_ms - RETURN_ROUTE_LEASE_MS) + 25_000;
        // Expired submission after the fixed v1 lease is still rejected by Service.
        assert!(
            storage
                .finish_collector_check::<ReturnRoute>(
                    &enrolled.agent_token,
                    ReturnRouteOutcome {
                        id: task.id.clone(),
                        report: Some(sample_report("1.1.1.1", derived_checked_at)),
                        error: None,
                    },
                    task.expires_at_unix_ms,
                )
                .is_err()
        );
        // Valid submission within the lease succeeds regardless of Agent wall-clock skew.
        storage
            .finish_collector_check::<ReturnRoute>(
                &enrolled.agent_token,
                ReturnRouteOutcome {
                    id: task.id,
                    report: Some(sample_report("1.1.1.1", derived_checked_at)),
                    error: None,
                },
                claimed_at + 26_000,
            )
            .unwrap();
    }
}
