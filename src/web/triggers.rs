//! Typed handlers for web mode triggers

use super::state::AppState;
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use serde::Deserialize;

use crate::state::PresetScope;
use crate::worker::SessionEvent;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/heartbeat", post(heartbeat))
        .route("/begin_shutdown", post(begin_shutdown))
        .route("/end_shutdown", post(end_shutdown))
        .route("/write_preset", post(write_preset))
}

#[derive(Deserialize)]
struct Beacon {
    client_id: String,
}

async fn heartbeat(State(state): State<AppState>, Json(body): Json<Beacon>) -> StatusCode {
    state.keep_alive(body.client_id);
    StatusCode::OK
}

async fn begin_shutdown(State(state): State<AppState>, Json(body): Json<Beacon>) -> StatusCode {
    state.last_rites(body.client_id);
    StatusCode::OK
}

async fn end_shutdown(State(state): State<AppState>, Json(body): Json<Beacon>) -> StatusCode {
    state.keep_alive(body.client_id);
    StatusCode::OK
}

#[derive(Deserialize)]
struct WritePresetRequest {
    scope: PresetScope,
    name: String,
    value: Option<String>,
}

async fn write_preset(
    State(state): State<AppState>,
    Json(body): Json<WritePresetRequest>,
) -> StatusCode {
    match state.worker_tx.send(SessionEvent::WritePreset {
        scope: body.scope,
        name: body.name,
        value: body.value,
    }) {
        Ok(()) => StatusCode::OK,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
