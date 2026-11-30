//! Bounded read-only compatibility for Komari monitoring themes.
use axum::{Json, extract::State};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::storage::HistoryView;
use crate::{ApiError, AppState, MAX_HISTORY_POINTS, current_time, dashboard_probe_config};

pub(crate) async fn nodes(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let offline_after = state.offline_after_seconds;
    let max_nodes = state.max_nodes;
    let probe_config = dashboard_probe_config(&state).await?;
    let mut projection = state
        .database(move |storage| {
            storage.emerald_clients(offline_after, max_nodes, &probe_config, None)
        })
        .await?;
    crate::ip_info::enrich_projection(&state, &headers, &mut projection).await?;
    let values = projection
        .clients
        .into_iter()
        .map(|(_, value)| value)
        .collect::<Vec<_>>();
    Ok(Json(json!({"status":"success","message":"","data":values})))
}

pub(crate) async fn recent(
    State(state): State<AppState>,
    axum::extract::Path(uuid): axum::extract::Path<String>,
) -> Result<Json<Value>, ApiError> {
    if Uuid::parse_str(&uuid).is_err() {
        return Err(ApiError::bad_request("uuid is invalid"));
    }
    let now = current_time()?;
    let series = state
        .database(move |storage| {
            storage.history(&uuid, 1, MAX_HISTORY_POINTS, now, HistoryView::Full)
        })
        .await?;
    // Komari's recent endpoint uses nested live snapshots. Senlun's flat metric
    // records are returned here only as a documented best-effort fallback.
    Ok(Json(
        json!({"status":"success","message":"","data":series.records}),
    ))
}
