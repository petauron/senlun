//! At most one collecting or delivering worker per collector.
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode, Url};
use senlun_protocol::{AgentTaskBatch, AgentTaskClaim, IP_UNLOCK_SCHEMA_VERSION, IpUnlockClaim};
use serde::{Serialize, de::DeserializeOwned};
use tokio::task::{JoinHandle, JoinSet};

use crate::{
    ip_unlock, read_json_limited,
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
    unlock: JoinSet<ResultDelivery>,
}

impl Workers {
    fn reap(&mut self) -> bool {
        if let Some(result) = self.unlock.try_join_next()
            && !matches!(result, Ok(ResultDelivery::Done))
        {
            return false;
        }
        true
    }

    fn dispatch(&mut self, control: &Control, batch: AgentTaskBatch, started: Instant) {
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
}

async fn run(control: Control) {
    let mut workers = Workers::default();
    loop {
        if !workers.reap() {
            return;
        }
        let ip_unlock = workers.unlock.is_empty().then(|| IpUnlockClaim {
            schema_version: IP_UNLOCK_SCHEMA_VERSION,
            agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            available: true,
        });
        if ip_unlock.is_some() {
            let claim = AgentTaskClaim { ip_unlock };
            let started = Instant::now();
            match control.claim("api/v1/agents/tasks/claim", &claim).await {
                Ok(batch) => workers.dispatch(&control, batch, started),
                Err(Some(StatusCode::UNAUTHORIZED)) => return,
                Err(_) => {}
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
    async fn ip_unlock_worker_delivers_and_retries_within_the_lease() {
        let (listener, worker) = fixture().await;
        let (mut first, path, _) = next(&listener).await;
        assert_eq!(path, "/api/v1/agents/tasks/claim");
        // A valid ID with invalid expiry exercises result delivery and retry
        // without launching external network requests.
        let task = json!({
            "id": uuid::Uuid::new_v4().to_string(), "family": 4,
            "address": "1.1.1.1", "expires_at_unix_ms": 0
        });
        let batch = json!({"ip_unlock": task});
        reply(&mut first, 200, &batch.to_string()).await;
        let (mut failed, path, outcome) = next(&listener).await;
        assert_eq!(path, "/api/v1/agents/ip-unlock/result");
        assert_eq!(outcome["error"], "invalid_task");
        reply(&mut failed, 503, "").await;
        let (mut retry, path, outcome) = next(&listener).await;
        assert_eq!(path, "/api/v1/agents/ip-unlock/result");
        assert_eq!(outcome["id"], task["id"]);
        reply(&mut retry, 200, "").await;
        let (mut idle, path, claim) = next(&listener).await;
        assert_eq!(path, "/api/v1/agents/tasks/claim");
        assert!(claim.get("ip_unlock").is_some());
        reply(&mut idle, 401, "").await;
        timeout(Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap();
    }
}
