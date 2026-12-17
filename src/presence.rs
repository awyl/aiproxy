use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(65);
const MAX_SESSIONS: usize = 4096;

#[derive(Clone, Default)]
pub(crate) struct Presence(Arc<Mutex<BTreeMap<String, (Instant, Session)>>>);

#[derive(Clone, Serialize)]
struct Session {
    project: Option<String>,
    label: String,
    connected_since: DateTime<Utc>,
    last_seen: DateTime<Utc>,
}

#[derive(Deserialize)]
struct Heartbeat {
    id: String,
    project: Option<String>,
    label: String,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

impl Presence {
    pub(crate) fn check_in(&self) -> Router {
        Router::new()
            .route("/v1/presence", post(heartbeat))
            .route("/v1/presence/{id}", delete(disconnect))
            .with_state(self.clone())
    }

    pub(crate) fn dashboard(&self) -> Router {
        Router::new()
            .route("/api/connected", get(list))
            .with_state(self.clone())
    }

    pub(crate) fn project_names(&self) -> std::collections::BTreeSet<String> {
        let mut sessions = self.0.lock().unwrap();
        let now = Instant::now();
        sessions.retain(|_, (seen, _)| now.duration_since(*seen) < TTL);
        sessions
            .values()
            .filter_map(|(_, session)| session.project.clone())
            .collect()
    }
}

async fn heartbeat(State(presence): State<Presence>, Json(body): Json<Heartbeat>) -> StatusCode {
    if !valid_id(&body.id)
        || body.project.as_deref().is_some_and(|p| !valid_id(p))
        || body.label.trim().is_empty()
        || body.label.chars().count() > 100
        || body.label.chars().any(char::is_control)
    {
        return StatusCode::BAD_REQUEST;
    }
    let mut sessions = presence.0.lock().unwrap();
    let now = Instant::now();
    sessions.retain(|_, (seen, _)| now.duration_since(*seen) < TTL);
    if sessions.len() >= MAX_SESSIONS && !sessions.contains_key(&body.id) {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    let utc = Utc::now();
    let connected_since = sessions
        .get(&body.id)
        .map_or(utc, |(_, s)| s.connected_since);
    sessions.insert(
        body.id,
        (
            now,
            Session {
                project: body.project,
                label: body.label,
                connected_since,
                last_seen: utc,
            },
        ),
    );
    StatusCode::NO_CONTENT
}

async fn disconnect(State(presence): State<Presence>, Path(id): Path<String>) -> StatusCode {
    if !valid_id(&id) {
        return StatusCode::BAD_REQUEST;
    }
    presence.0.lock().unwrap().remove(&id);
    StatusCode::NO_CONTENT
}

async fn list(State(presence): State<Presence>) -> Json<Vec<Session>> {
    let mut sessions = presence.0.lock().unwrap();
    let now = Instant::now();
    sessions.retain(|_, (seen, _)| now.duration_since(*seen) < TTL);
    Json(
        sessions
            .values()
            .map(|(_, session)| session.clone())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn list_drops_expired_sessions() {
        let state = Presence::default();
        let utc = Utc::now();
        state.0.lock().unwrap().insert(
            "expired".into(),
            (
                Instant::now() - TTL,
                Session {
                    project: None,
                    label: "Pi".into(),
                    connected_since: utc,
                    last_seen: utc,
                },
            ),
        );
        assert!(list(State(state.clone())).await.0.is_empty());
        assert!(state.0.lock().unwrap().is_empty());
    }
}
