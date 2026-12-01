use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use harness_scope_core::{query::display, Engine};
use serde::Deserialize;
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::Semaphore;

#[derive(Clone)]
struct Reader {
    db: Arc<PathBuf>,
    token: Arc<String>,
    slot: Arc<Semaphore>,
}

pub fn router(engine: &Engine, token: String, sync_token: &str) -> anyhow::Result<Router> {
    anyhow::ensure!(
        token.len() >= 24 && token != sync_token,
        "Use a distinct display token of at least 24 characters"
    );
    let store = engine.lock()?;
    let path = store
        .conn
        .path()
        .ok_or_else(|| anyhow::anyhow!("A file-backed sync database is required"))?;
    display::install(&store.conn)?;
    Ok(Router::new()
        .route("/v1/display/snapshot", get(snapshot))
        .with_state(Reader {
            db: Arc::new(PathBuf::from(path)),
            token: Arc::new(token),
            slot: Arc::new(Semaphore::new(1)),
        }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Params {
    include: Option<String>,
    device_id: Option<String>,
}

async fn snapshot(
    State(state): State<Reader>,
    headers: HeaderMap,
    Query(q): Query<Params>,
) -> super::ApiResult {
    super::auth(&headers, &state.token)?;
    if q.include.as_deref().is_some_and(|s| s != "usageToday")
        || q.device_id
            .as_deref()
            .is_some_and(|s| s.is_empty() || s.len() > 128)
    {
        return Err(super::error("Invalid display query"));
    }
    let slot = state.slot.try_acquire_owned().map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"Display busy"})),
        )
    })?;
    let run = tokio::task::spawn_blocking(move || {
        let _permit = slot;
        display::snapshot(
            &state.db,
            q.include.is_some(),
            q.device_id.as_deref(),
            chrono::Utc::now(),
        )
    })
    .await;
    match run {
        Ok(Ok(value)) => Ok(Json(value)),
        _ => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"Display snapshot unavailable"})),
        )),
    }
}
