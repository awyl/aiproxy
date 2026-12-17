use super::{Board, Card, Fault, INVALID, Reply};
use crate::presence::Presence;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Clone)]
struct WebState {
    board: Arc<Board>,
    presence: Presence,
}

#[derive(Debug, Deserialize)]
struct NewCard {
    project: String,
    title: String,
}

pub(crate) fn api(board: Arc<Board>, presence: Presence) -> Router {
    let state = WebState { board, presence };
    Router::new()
        .route("/api/work-board/projects", get(projects))
        .route("/api/work-board/cards", get(cards).post(create))
        .route("/api/work-board/cards/{id}/ready", post(ready))
        .route("/api/work-board/cards/{id}/recover", post(recover))
        .route("/api/work-board/cards/{id}/reply", post(reply))
        .with_state(state)
}

pub(crate) async fn page() -> axum::response::Html<String> {
    crate::pages::with_page_frame_options(
        include_str!("../work_board_page.html"),
        "/work-board",
        true,
    )
}

async fn projects(State(state): State<WebState>) -> Json<serde_json::Value> {
    let names = state.board.projects(state.presence.project_names());
    Json(json!({"names": names, "available": true}))
}

async fn cards(State(state): State<WebState>) -> Json<Vec<Card>> {
    Json(state.board.cards())
}

async fn create(State(state): State<WebState>, Json(body): Json<NewCard>) -> Response {
    if !state
        .board
        .projects(state.presence.project_names())
        .contains(&body.project)
    {
        return fault_response(INVALID);
    }
    state
        .board
        .create(&body.project, &body.title)
        .map(card_json)
        .unwrap_or_else(fault_response)
}

async fn ready(
    State(state): State<WebState>,
    Path(id): Path<usize>,
    _body: Option<Json<serde_json::Value>>,
) -> Response {
    state
        .board
        .ready(id)
        .map(card_json)
        .unwrap_or_else(fault_response)
}

async fn recover(
    State(state): State<WebState>,
    Path(id): Path<usize>,
    _body: Option<Json<serde_json::Value>>,
) -> Response {
    state
        .board
        .recover(id)
        .map(card_json)
        .unwrap_or_else(fault_response)
}

async fn reply(
    State(state): State<WebState>,
    Path(id): Path<usize>,
    Json(body): Json<Reply>,
) -> Response {
    state
        .board
        .reply_as(None, id, body)
        .map(card_json)
        .unwrap_or_else(fault_response)
}

fn card_json(card: Card) -> Response {
    (StatusCode::OK, Json(card)).into_response()
}

fn fault_response((status, message): Fault) -> Response {
    (status, Json(json!({"error": {"message": message}}))).into_response()
}
