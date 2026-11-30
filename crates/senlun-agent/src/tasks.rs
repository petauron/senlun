//! At most one collecting or delivering worker per collector.
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode, Url};
use senlun_protocol::{
    AgentTaskBatch, AgentTaskClaim, IP_UNLOCK_SCHEMA_VERSION, IpUnlockClaim,
    RETURN_ROUTE_SCHEMA_VERSION, ReturnRouteClaim,
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::task::{JoinHandle, JoinSet};

use crate::{
    ip_unlock, read_json_limited, return_routes,
    task_lease::{ResultDelivery, post_result},
};

const POLL: Duration = Duration::from_secs(15);

pub(crate) struct TaskRunner(JoinHandle<()>);

impl TaskRunner {
    pub(crate) fn start(client: Client, base: Url, token: String) -> Self {
        Self(tokio::spawn(run(Control {
            client,
            base,
            token,
            poll: POLL,
        })))
    }
}

impl Drop for TaskRunner {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
struct Control {
    client: Client,
    base: Url,
    token: String,
    poll: Duration,
}

impl Control {
    async fn claim<T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &impl Serialize,
    ) -> Result<T, Option<StatusCode>> {
        let url = self.base.join(path).map_err(|_| None)?;
        let response = self
            .client
            .post(url)
            .bearer_auth(&self.token)
            .json(payload)
            .send()
            .await
            .map_err(|_| None)?;
        if !response.status().is_success() {
            return Err(Some(response.status()));
        }
        read_json_limited(response).await.map_err(|_| None)
    }

    async fn deliver<T: Serialize>(
        &self,
        path: &str,
        pending: Option<(T, Instant)>,
    ) -> ResultDelivery {
        let (Some((outcome, deadline)), Ok(url)) = (pending, self.base.join(path)) else {
            return ResultDelivery::Done;
        };
        loop {
            let delivery = post_result(&self.client, &url, &self.token, &outcome, deadline).await;
            if delivery != ResultDelivery::Retry {
                return delivery;
            }
            tokio::time::sleep(self.poll).await;
        }
    }
}

#[derive(Default)]
struct Workers {
    routes: JoinSet<ResultDelivery>,
    unlock: JoinSet<ResultDelivery>,
}

impl Workers {
    fn reap(&mut self) -> bool {
        for slot in [&mut self.routes, &mut self.unlock] {
            if let Some(result) = slot.try_join_next()
                && !matches!(result, Ok(ResultDelivery::Done))
            {
                return false;
            }
        }
        true
    }

    fn dispatch(&mut self, control: &Control, batch: AgentTaskBatch, started: Instant) {
        if let Some(task) = batch.return_route
            && self.routes.is_empty()
        {
            let control = control.clone();
            self.routes.spawn(async move {
                let result = return_routes::execute(task, started).await;
                control
                    .deliver("api/v1/agents/return-routes/result", result)
                    .await
            });
        }
        if let Some(task) = batch.ip_unlock
            && self.unlock.is_empty()
        {
            let control = control.clone();
            self.unlock.spawn(async move {
                let result = ip_unlock::execute(task, started).await;
                control
                    .deliver("api/v1/agents/ip-unlock/result", result)
                    .await
            });
        }
    }

    fn claim_legacy(&mut self, control: &Control, claim: AgentTaskClaim) {
        if let Some(input) = claim.return_routes {
            let control = control.clone();
            self.routes.spawn(async move {
                let started = Instant::now();
                match control
                    .claim("api/v1/agents/return-routes/claim", &input)
                    .await
                {
                    Ok(Some(task)) => {
                        let result = return_routes::execute(task, started).await;
                        control
                            .deliver("api/v1/agents/return-routes/result", result)
                            .await
                    }
                    Err(Some(StatusCode::UNAUTHORIZED)) => ResultDelivery::Unauthorized,
                    _ => ResultDelivery::Done,
                }
            });
        }
        if let Some(input) = claim.ip_unlock {
            let control = control.clone();
            self.unlock.spawn(async move {
                let started = Instant::now();
                match control.claim("api/v1/agents/ip-unlock/claim", &input).await {
                    Ok(Some(task)) => {
                        let result = ip_unlock::execute(task, started).await;
                        control
                            .deliver("api/v1/agents/ip-unlock/result", result)
                            .await
                    }
                    Err(Some(StatusCode::UNAUTHORIZED)) => ResultDelivery::Unauthorized,
                    _ => ResultDelivery::Done,
                }
            });
        }
    }
}

async fn run(control: Control) {
    let mut workers = Workers::default();
    let mut availability = return_routes::AvailabilityCache::new();
    let mut legacy = false;
    loop {
        if !workers.reap() {
            return;
        }
        let return_routes = if workers.routes.is_empty() {
            Some(ReturnRouteClaim {
                schema_version: RETURN_ROUTE_SCHEMA_VERSION,
                agent_version: env!("CARGO_PKG_VERSION").to_owned(),
                available: availability.get().await,
            })
        } else {
            None
        };
        let ip_unlock = workers.unlock.is_empty().then(|| IpUnlockClaim {
            schema_version: IP_UNLOCK_SCHEMA_VERSION,
            agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            available: true,
        });
        if return_routes.is_some() || ip_unlock.is_some() {
            let claim = AgentTaskClaim {
                return_routes,
                ip_unlock,
            };
            if !legacy {
                let started = Instant::now();
                match control.claim("api/v1/agents/tasks/claim", &claim).await {
                    Ok(batch) => workers.dispatch(&control, batch, started),
                    Err(Some(StatusCode::NOT_FOUND)) => legacy = true,
                    Err(Some(StatusCode::UNAUTHORIZED)) => return,
                    Err(_) => {}
                }
            }
            if legacy {
                workers.claim_legacy(&control, claim);
            }
        }
        tokio::time::sleep(control.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{reply, request};
    use serde_json::{Value, json};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;

    async fn fixture() -> (TcpListener, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let worker = tokio::spawn(run(Control {
            client: Client::new(),
            base,
            token: "test".into(),
            poll: Duration::from_millis(50),
        }));
        (listener, worker)
    }

    async fn next(listener: &TcpListener) -> (TcpStream, String, Value) {
        timeout(Duration::from_secs(3), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (path, body) = request(&mut stream).await;
            (stream, path, body)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn legacy_claims_continue_after_one_404_and_stop_on_401() {
        let (listener, worker) = fixture().await;
        let (mut first, path, body) = next(&listener).await;
        assert_eq!(path, "/api/v1/agents/tasks/claim");
        assert!(body.get("ip_unlock").is_some() && body.get("return_routes").is_some());
        reply(&mut first, 404, "").await;
        for status in [200, 401] {
            let mut paths = Vec::new();
            for _ in 0..2 {
                let (mut stream, path, _) = next(&listener).await;
                paths.push(path);
                reply(&mut stream, status, "null").await;
            }
            paths.sort();
            assert_eq!(
                paths,
                [
                    "/api/v1/agents/ip-unlock/claim",
                    "/api/v1/agents/return-routes/claim"
                ]
            );
        }
        timeout(Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn combined_workers_deliver_independently_and_retry_within_the_lease() {
        let (listener, worker) = fixture().await;
        let (mut first, path, _) = next(&listener).await;
        assert_eq!(path, "/api/v1/agents/tasks/claim");
        // Valid IDs with invalid expiry exercise independent result delivery
        // without launching external network collectors.
        let task = json!({
            "id": uuid::Uuid::new_v4().to_string(), "family": 4,
            "address": "1.1.1.1", "expires_at_unix_ms": 0
        });
        let batch = json!({"return_route":task,"ip_unlock":task});
        reply(&mut first, 200, &batch.to_string()).await;
        let mut held = None;
        for _ in 0..2 {
            let (mut stream, path, outcome) = next(&listener).await;
            assert_eq!(outcome["error"], "invalid_task");
            if path == "/api/v1/agents/return-routes/result" {
                held = Some(stream);
            } else {
                assert_eq!(path, "/api/v1/agents/ip-unlock/result");
                reply(&mut stream, 503, "").await;
            }
        }
        let (mut retry, path, outcome) = next(&listener).await;
        assert_eq!(path, "/api/v1/agents/ip-unlock/result");
        assert_eq!(outcome["id"], task["id"]);
        reply(&mut retry, 200, "").await;
        let (mut idle, path, claim) = next(&listener).await;
        assert_eq!(path, "/api/v1/agents/tasks/claim");
        assert!(claim.get("ip_unlock").is_some());
        assert!(claim.get("return_routes").is_none());
        reply(&mut idle, 401, "").await;
        timeout(Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap();
        drop(held.unwrap());
    }
}
