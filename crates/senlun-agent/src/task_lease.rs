//! Shared monotonic lease calculation for Service-issued v1 one-shot tasks.

use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use reqwest::{Client, StatusCode, Url};
use serde::Serialize;
use uuid::Uuid;

const MAX_SMALL_ACK_BYTES: usize = 256;
const ACK_DRAIN_CAP: Duration = Duration::from_millis(250);
const MAX_EGRESS_BODY: usize = 128;

pub(crate) fn parse_egress_ip(
    body: &[u8],
    expected: IpAddr,
    mismatch_error: &'static str,
) -> Result<(), &'static str> {
    let text = std::str::from_utf8(body).map_err(|_| "collection_failed")?;
    let actual: IpAddr = text.trim().parse().map_err(|_| "collection_failed")?;
    if actual != expected {
        return Err(mismatch_error);
    }
    Ok(())
}

pub(crate) async fn verify_egress_ip(
    client: &Client,
    family: u8,
    expected: IpAddr,
    mismatch_error: &'static str,
) -> Result<(), &'static str> {
    let url = match family {
        4 => "https://api.ipify.org",
        6 => "https://api6.ipify.org",
        _ => return Err("invalid_task"),
    };
    let mut response = client
        .get(url)
        .header(
            reqwest::header::USER_AGENT,
            concat!("senlun-agent/", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await
        .map_err(|_| "collection_failed")?;
    if !response.status().is_success() {
        return Err("collection_failed");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "collection_failed")? {
        if body.len().saturating_add(chunk.len()) > MAX_EGRESS_BODY {
            return Err("collection_failed");
        }
        body.extend_from_slice(&chunk);
    }
    parse_egress_ip(&body, expected, mismatch_error)
}

/// Consume a small, explicitly sized success body so HTTP/1.1 can reuse the connection.
pub(crate) async fn drain_small_ack(mut response: reqwest::Response, deadline: Instant) {
    use reqwest::header::{CONTENT_LENGTH, TRANSFER_ENCODING};

    let now = Instant::now();
    let deadline = deadline.min(now + ACK_DRAIN_CAP);
    if deadline <= now || response.headers().contains_key(TRANSFER_ENCODING) {
        return;
    }
    let length = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if !matches!(length, Some(1..=MAX_SMALL_ACK_BYTES)) {
        return;
    }

    // The status already acknowledged delivery. Body errors only forfeit reuse.
    let _ = tokio::time::timeout_at(deadline.into(), async {
        let mut consumed = 0_usize;
        while let Ok(Some(chunk)) = response.chunk().await {
            consumed = consumed.saturating_add(chunk.len());
            if consumed > MAX_SMALL_ACK_BYTES {
                break;
            }
        }
    })
    .await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResultDelivery {
    /// Result accepted or permanently rejected/expired; clear pending state.
    Done,
    /// Transient transport/server error before lease expiry; retry on next poll.
    Retry,
    /// Agent credential was rejected by Service; stop the worker.
    Unauthorized,
}

/// Posts a one-shot task outcome strictly within its monotonic lease deadline.
pub(crate) async fn post_result<T: Serialize>(
    client: &Client,
    url: &Url,
    token: &str,
    outcome: &T,
    deadline: Instant,
) -> ResultDelivery {
    if Instant::now() >= deadline {
        return ResultDelivery::Done;
    }
    let request_deadline = deadline.min(Instant::now() + crate::REQUEST_TIMEOUT);
    match tokio::time::timeout_at(
        deadline.into(),
        client
            .post(url.clone())
            .bearer_auth(token)
            .json(outcome)
            .send(),
    )
    .await
    {
        Ok(Ok(response)) if response.status() == StatusCode::UNAUTHORIZED => {
            ResultDelivery::Unauthorized
        }
        Ok(Ok(response)) if response.status().is_success() => {
            drain_small_ack(response, request_deadline).await;
            ResultDelivery::Done
        }
        Ok(Ok(response))
            if response.status() == StatusCode::CONFLICT
                || response.status() == StatusCode::BAD_REQUEST =>
        {
            ResultDelivery::Done
        }
        Err(_) => ResultDelivery::Done,
        Ok(Ok(_) | Err(_)) => ResultDelivery::Retry,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimValidation {
    /// Task ID is invalid, or the monotonic lease already elapsed before execution.
    Ignore,
    /// Valid task ID with invalid lease metadata; report `invalid_task` within the lease.
    InvalidTask { deadline: Instant },
    /// Ready to collect within `deadline` and stamp reports relative to Service claim time.
    Ready(TaskLease),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TaskLease {
    pub(crate) deadline: Instant,
    claimed_at_unix_ms: u64,
    received_at: Instant,
    lease_ms: u64,
}

impl TaskLease {
    /// Absolute deadline bounded by both the monotonic task lease and a per-collector cap.
    pub(crate) fn collection_deadline(self, now: Instant, cap: Duration) -> Instant {
        now.checked_add(cap)
            .map_or(self.deadline, |capped| capped.min(self.deadline))
    }

    /// Conservative lower bound on Service wall time when collection finishes:
    /// `claimed_at_unix_ms` is the Service's v1 claim timestamp (`expires_at_unix_ms - TTL`),
    /// and `received_at` is strictly after the Service issued the lease, so
    /// `claimed_at_unix_ms <= checked_at_unix_ms <= service_finish_time`.
    pub(crate) fn checked_at_unix_ms(self, finished_at: Instant) -> u64 {
        let elapsed = finished_at
            .saturating_duration_since(self.received_at)
            .as_millis()
            .min(u128::from(self.lease_ms));
        let elapsed_ms = u64::try_from(elapsed).unwrap_or(self.lease_ms);
        self.claimed_at_unix_ms.saturating_add(elapsed_ms)
    }
}

pub(crate) fn validate_claimed_task(
    task_id: &str,
    expires_at_unix_ms: u64,
    lease_ms: u64,
    claim_started: Instant,
    claim_received: Instant,
) -> ClaimValidation {
    let Some(deadline) = claim_started.checked_add(Duration::from_millis(lease_ms)) else {
        return ClaimValidation::Ignore;
    };
    if Uuid::parse_str(task_id).is_err() || claim_received >= deadline {
        return ClaimValidation::Ignore;
    }
    let Some(claimed_at_unix_ms) = expires_at_unix_ms
        .checked_sub(lease_ms)
        .filter(|timestamp| *timestamp > 0)
    else {
        return ClaimValidation::InvalidTask { deadline };
    };
    ClaimValidation::Ready(TaskLease {
        deadline,
        claimed_at_unix_ms,
        received_at: claim_received,
        lease_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use senlun_protocol::{IP_UNLOCK_LEASE_MS, RETURN_ROUTE_LEASE_MS};

    #[test]
    fn valid_claim_computes_monotonic_deadline_and_server_anchored_timestamp() {
        let started = Instant::now();
        let received = started + Duration::from_secs(2);
        let server_claimed_at = 1_700_000_000_000_u64;
        let id = Uuid::new_v4().to_string();

        for lease_ms in [RETURN_ROUTE_LEASE_MS, IP_UNLOCK_LEASE_MS] {
            let ClaimValidation::Ready(lease) = validate_claimed_task(
                &id,
                server_claimed_at + lease_ms,
                lease_ms,
                started,
                received,
            ) else {
                panic!("valid claimed task should produce monotonic lease");
            };
            assert_eq!(lease.deadline, started + Duration::from_millis(lease_ms));
            assert_eq!(lease.claimed_at_unix_ms, server_claimed_at);
            assert_eq!(
                lease.checked_at_unix_ms(received + Duration::from_secs(15)),
                server_claimed_at + 15_000
            );
            assert_eq!(
                lease.checked_at_unix_ms(received + Duration::from_mins(15)),
                server_claimed_at + lease_ms
            );
            assert_eq!(
                lease.collection_deadline(received, Duration::from_secs(35)),
                (received + Duration::from_secs(35)).min(lease.deadline)
            );
            assert_eq!(
                lease.collection_deadline(received, Duration::from_mins(15)),
                lease.deadline
            );
        }
    }

    #[test]
    fn invalid_id_exhausted_claim_and_invalid_expiry_follow_lease_contract() {
        let started = Instant::now();
        let received = started + Duration::from_millis(50);
        let id = Uuid::new_v4().to_string();

        assert_eq!(
            validate_claimed_task(
                "not-a-uuid",
                1_700_000_000_000,
                IP_UNLOCK_LEASE_MS,
                started,
                received,
            ),
            ClaimValidation::Ignore
        );

        let exhausted = started + Duration::from_millis(IP_UNLOCK_LEASE_MS);
        assert_eq!(
            validate_claimed_task(
                &id,
                1_700_000_000_000,
                IP_UNLOCK_LEASE_MS,
                started,
                exhausted,
            ),
            ClaimValidation::Ignore
        );

        for invalid_expires_at in [0, IP_UNLOCK_LEASE_MS] {
            let result = validate_claimed_task(
                &id,
                invalid_expires_at,
                IP_UNLOCK_LEASE_MS,
                started,
                received,
            );
            assert_eq!(
                result,
                ClaimValidation::InvalidTask {
                    deadline: started + Duration::from_millis(IP_UNLOCK_LEASE_MS),
                }
            );
        }
    }

    #[test]
    fn egress_ip_comparison_canonicalizes_ipv6_and_rejects_mismatch() {
        let expected_v6: IpAddr = "2001:db8::1".parse().unwrap();
        let expanded_v6 = b"2001:0DB8:0000:0000:0000:0000:0000:0001\n";
        assert!(parse_egress_ip(expanded_v6, expected_v6, "collection_failed").is_ok());
        assert_eq!(
            parse_egress_ip(b"2001:db8::2\n", expected_v6, "address_mismatch"),
            Err("address_mismatch")
        );
        assert_eq!(
            parse_egress_ip(b"not-an-ip", expected_v6, "address_mismatch"),
            Err("collection_failed")
        );

        let expected_v4: IpAddr = "198.51.100.10".parse().unwrap();
        assert!(parse_egress_ip(b"198.51.100.10\n", expected_v4, "collection_failed").is_ok());
        assert_eq!(
            parse_egress_ip(b"198.51.100.11", expected_v4, "collection_failed"),
            Err("collection_failed")
        );
    }
}
