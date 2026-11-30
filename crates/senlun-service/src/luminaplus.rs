//! Read-only Komari data shapes used by `LuminaPlus`. No remote Agent control.
use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

use crate::{
    ApiError, AppState, current_time, history_hours,
    storage::{Storage, format_timestamp},
};

/// A stable, JavaScript-safe numeric view of a Senlun probe UUID.
fn numeric_task_id(raw: &str) -> Option<u64> {
    let uuid = Uuid::parse_str(raw).ok()?;
    let bytes = uuid.as_bytes();
    let upper = u64::from_be_bytes(bytes[..8].try_into().ok()?);
    let lower = u64::from_be_bytes(bytes[8..].try_into().ok()?);
    Some(((upper ^ lower) & ((1_u64 << 53) - 1)).max(1))
}

fn compat_task(raw: &Value, admin: bool) -> Option<Value> {
    let id = numeric_task_id(raw.get("id")?.as_str()?)?;
    let mut value = json!({
        "id": id,
        "name": raw.get("name")?.as_str()?,
        "type": raw.get("type").or_else(|| raw.get("kind")).cloned().unwrap_or(json!("icmp")),
        "interval": raw.get("interval").or_else(|| raw.get("interval_seconds")).cloned().unwrap_or(json!(60)),
        "clients": raw.get("clients").or_else(|| raw.get("node_ids")).cloned().unwrap_or(json!([])),
        "default_on": raw.get("default_on").cloned().unwrap_or(json!(false)),
        "loss": 0,
        "weight": raw.get("weight").cloned().unwrap_or(json!(0)),
        "target": ""
    });
    if admin {
        value["target"] = raw.get("target").cloned().unwrap_or(json!(""));
    }
    Some(value)
}

fn compat_tasks(raw: &[Value], admin: bool) -> Result<Vec<Value>, ApiError> {
    let mut seen = HashSet::new();
    let mut output = Vec::new();
    for task in raw {
        let value =
            compat_task(task, admin).ok_or_else(|| ApiError::unavailable("invalid probe task"))?;
        let id = value["id"].as_u64().unwrap_or_default();
        if !seen.insert(id) {
            return Err(ApiError::unavailable("probe ID collision"));
        }
        output.push(value);
    }
    Ok(output)
}

pub(crate) async fn public_tasks_data(state: &AppState) -> Result<Vec<Value>, ApiError> {
    let tasks = state.database(Storage::public_ping_tasks).await?;
    compat_tasks(&tasks, false)
}

pub(crate) async fn ping_tasks(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let tasks = public_tasks_data(&state).await?;
    Ok(Json(json!({"status":"success","message":"","data":tasks})))
}

pub(crate) async fn admin_ping_tasks(
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let admin = state.database(Storage::admin_state).await?;
    let raw = admin["probes"]
        .as_array()
        .ok_or_else(|| ApiError::unavailable("probe data unavailable"))?;
    let tasks = compat_tasks(raw, true)?;
    Ok(Json(json!({"status":"success","message":"","data":tasks})))
}

pub(crate) async fn admin_clients(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let admin = state.database(Storage::admin_state).await?;
    let raw = admin["nodes"]
        .as_array()
        .ok_or_else(|| ApiError::unavailable("node data unavailable"))?;
    let nodes: Vec<Value> = raw
        .iter()
        .filter_map(|node| {
            let uuid = node["id"].as_str()?;
            Some(json!({
                "uuid": uuid,
                "name": node["name"],
                "group": node["group"],
                "region": node["region"],
                "weight": node["weight"]
            }))
        })
        .collect();
    Ok(Json(json!({"status":"success","message":"","data":nodes})))
}

pub(crate) async fn admin_plugins() -> Json<Value> {
    Json(json!({"status":"success","message":"","data":[]}))
}

#[derive(Deserialize)]
pub(crate) struct PingQuery {
    uuid: Option<String>,
    task_id: Option<u64>,
    hours: Option<u32>,
}

pub(crate) async fn ping_records(
    State(state): State<AppState>,
    Query(query): Query<PingQuery>,
) -> Result<Json<Value>, ApiError> {
    let result =
        ping_records_data(&state, query.uuid.as_deref(), query.hours, query.task_id).await?;
    Ok(Json(json!({"status":"success","message":"","data":result})))
}

pub(crate) async fn ping_records_data(
    state: &AppState,
    uuid: Option<&str>,
    hours: Option<u32>,
    task_id: Option<u64>,
) -> Result<Value, ApiError> {
    if let Some(uuid) = uuid
        && Uuid::parse_str(uuid).is_err()
    {
        return Err(ApiError::bad_request("uuid is invalid"));
    }
    if uuid.is_none() && task_id.is_none() {
        return Err(ApiError::bad_request("uuid or task_id is required"));
    }
    let raw_tasks = state.database(Storage::public_ping_tasks).await?;
    let tasks = compat_tasks(&raw_tasks, false)?;
    let task_uuid = if let Some(id) = task_id {
        let Some((raw, _)) = raw_tasks
            .iter()
            .zip(&tasks)
            .find(|(_, task)| task["id"].as_u64() == Some(id))
        else {
            return Ok(json!({"count":0,"records":[],"tasks":tasks}));
        };
        let uuid = raw["id"]
            .as_str()
            .ok_or_else(|| ApiError::unavailable("invalid probe task"))?;
        Some(uuid.to_owned())
    } else {
        None
    };
    let hours = history_hours(hours, state.retention_days);
    let now = current_time()?;
    let (raw, mut summary) = if let Some(uuid) = uuid {
        let uuid = uuid.to_owned();
        let mut result = state
            .database(move |storage| {
                storage.projected_probe_history(&uuid, task_uuid.as_deref(), hours, now, false)
            })
            .await?;
        (
            result["records"]
                .as_array_mut()
                .map(std::mem::take)
                .unwrap_or_default(),
            result["summary"].take(),
        )
    } else {
        let records = state
            .database(move |storage| storage.probe_overview(hours, now, task_uuid.as_deref()))
            .await?;
        (records, json!([]))
    };
    if let Some(items) = summary.as_array_mut() {
        for item in items {
            if let Some(id) = item["task_id"].as_str().and_then(numeric_task_id) {
                item["task_id"] = json!(id);
            }
        }
    }
    let public_ids: HashSet<u64> = tasks
        .iter()
        .filter_map(|task| task["id"].as_u64())
        .collect();
    let mut records = Vec::new();
    for record in raw {
        let Some(raw_id) = record["task_id"].as_str() else {
            continue;
        };
        let Some(id) = numeric_task_id(raw_id) else {
            continue;
        };
        if !public_ids.contains(&id) {
            continue;
        }
        if task_id.is_some_and(|requested| requested != id) {
            continue;
        }
        let Some(time) = record["received_at_unix_ms"].as_u64() else {
            continue;
        };
        let client = uuid
            .or_else(|| record["node_id"].as_str())
            .unwrap_or_default();
        let (value, loss, count) = counted_ping_value(&record)?;
        records.push(json!({
            "task_id": id,
            "client": client,
            "time": format_timestamp(time),
            "value": value,
            "loss": loss,
            "count": count
        }));
    }
    Ok(json!({"count":records.len(),"records":records,"tasks":tasks,"summary":summary}))
}

// A minute with one failure is not a 100%-failed single probe. Preserve both
// the mean successful latency and its counted failure rate for theme readers.
#[allow(clippy::cast_precision_loss)]
fn counted_ping_value(record: &Value) -> Result<(f64, f64, u64), ApiError> {
    let count = record["samples"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| ApiError::unavailable("invalid counted probe record"))?;
    let failed = record["failed_samples"]
        .as_u64()
        .filter(|n| *n <= count)
        .ok_or_else(|| ApiError::unavailable("invalid counted probe failures"))?;
    Ok((
        record["latency_ms"].as_f64().unwrap_or(-1.0),
        failed as f64 * 100.0 / count as f64,
        count,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counted_minutes_preserve_partial_failures_and_successful_latency() {
        let mixed = json!({"samples":10,"failed_samples":2,"success":false,"latency_ms":12.5});
        assert_eq!(counted_ping_value(&mixed).unwrap(), (12.5, 20.0, 10));
        let failed = json!({"samples":3,"failed_samples":3,"latency_ms":null});
        assert_eq!(counted_ping_value(&failed).unwrap(), (-1.0, 100.0, 3));
        let raw = json!({"samples":1,"failed_samples":0,"latency_ms":7.25});
        assert_eq!(counted_ping_value(&raw).unwrap(), (7.25, 0.0, 1));
        assert!(counted_ping_value(&json!({"samples":1,"failed_samples":2})).is_err());
    }

    #[tokio::test]
    async fn uuid_ping_handler_keeps_numeric_ids_and_counted_records() {
        use senlun_protocol::{ProbeBatch, ProbeKind, ProbeResult};

        let dir = tempfile::tempdir().unwrap();
        let config = crate::ServiceConfig::with_database(dir.path().join("senlun.db"));
        let state = AppState::open(&config).unwrap();
        let storage = &state.storage;
        let node = crate::control_tests::enroll_node(storage);
        let mut task = crate::control::ProbeDefinition {
            id: Uuid::from_u128(42).to_string(),
            name: "ping".into(),
            weight: -3,
            kind: ProbeKind::Tcp,
            target: "127.0.0.1:8080".into(),
            interval_seconds: 5,
            timeout_seconds: 1,
            enabled: true,
            node_ids: vec![node.node_id.clone()],
        };
        storage.save_probe(&mut task).unwrap();
        let at = current_time().unwrap();
        let results = [Some(12.5), None]
            .into_iter()
            .map(|latency| ProbeResult {
                task_id: task.id.clone(),
                sample_id: Uuid::new_v4().to_string(),
                collected_at_unix_ms: at,
                latency_ms: latency,
                success: latency.is_some(),
                error: latency.is_none().then(|| "timeout".into()),
            })
            .collect();
        let batch = ProbeBatch {
            schema_version: 1,
            results,
        };
        storage
            .ingest_probes(&node.agent_token, &batch, at)
            .unwrap();
        let query = PingQuery {
            uuid: Some(node.node_id.clone()),
            hours: Some(4),
            task_id: Some(42),
        };
        let unknown = PingQuery {
            task_id: Some(0),
            uuid: query.uuid.clone(),
            hours: query.hours,
        };
        let Json(unknown) = ping_records(State(state.clone()), Query(unknown))
            .await
            .unwrap();
        let Json(actual) = ping_records(State(state), Query(query)).await.unwrap();
        assert_eq!(
            unknown,
            json!({"status":"success","message":"","data":{
                "count":0,"records":[],"tasks":actual["data"]["tasks"]
            }})
        );
        let time = format_timestamp(at);
        assert_eq!(
            actual,
            json!({"status":"success","message":"","data":{
                "count":2,"records":[
                    {"task_id":42,"client":node.node_id,"time":time,
                        "value":-1.0,"loss":100.0,"count":1},
                    {"task_id":42,"client":node.node_id,"time":time,
                        "value":12.5,"loss":0.0,"count":1}
                ],
                "tasks":[{"id":42,"name":"ping","type":"tcp","interval":5,"weight":-3,
                    "clients":[node.node_id],"default_on":false,"loss":0,"target":""}],
                "summary":[{"task_id":42,"samples":2,"loss_percent":50.0,"avg_latency_ms":12.5,
                    "min_latency_ms":12.5,"max_latency_ms":12.5,"latest_latency_ms":12.5,
                    "p50_latency_ms":12.5,"p95_latency_ms":12.5,"p99_latency_ms":12.5,
                    "p99_p50_ratio":0.0}]
            }})
        );
    }

    #[test]
    fn numeric_ids_are_stable_and_javascript_safe() {
        let id = numeric_task_id("5df0b95a-1d1b-4911-9b9e-a1d274adab41").unwrap();
        assert!(id > 0 && id < (1_u64 << 53));
        assert_eq!(
            id,
            numeric_task_id("5df0b95a-1d1b-4911-9b9e-a1d274adab41").unwrap()
        );
        assert!(numeric_task_id("not-a-uuid").is_none());
    }

    #[test]
    fn task_mapping_matches_luminaplus_schema() {
        let source = json!({"id":"5df0b95a-1d1b-4911-9b9e-a1d274adab41","name":"Test","type":"icmp","interval":60,"weight":-3});
        let mapped = compat_tasks(&[source], false).unwrap();
        assert!(mapped[0]["id"].is_number());
        assert_eq!(mapped[0]["name"], "Test");
        assert_eq!(mapped[0]["clients"], json!([]));
        assert_eq!(mapped[0]["weight"], -3);
    }
}
