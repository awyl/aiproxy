//! Anthropic API routes (/v1/models, /v1/messages) with surface gating.

use crate::api::body::replace_model_field;
use crate::api::{
    AppState, Surface, anthropic_error, check_surface, relay_or_error, with_target_header,
};
use crate::auth::apply_auth;
use crate::provider::{ModelSurface, ProviderError, RequestContext};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::routing::post;
use serde_json::Value;

pub fn anthropic_router(token: Option<String>) -> Router<AppState> {
    anthropic_router_with_subs(token, &[])
}

/// Router builder that additionally accepts subscription tokens for auth.
pub fn anthropic_router_with_subs(token: Option<String>, subs: &[String]) -> Router<AppState> {
    // NOTE: /v1/models is served once, by the OpenAI router (OpenAI shape).
    // Anthropic clients listing models get the same catalog; the ids are what
    // matter and the two shapes differ only cosmetically.
    apply_auth(
        Router::new().route("/v1/messages", post(messages)).layer(
            axum::extract::DefaultBodyLimit::max(crate::api::MAX_REQUEST_BYTES),
        ),
        crate::auth::auth_state(token, subs),
    )
}

pub async fn messages(
    State(state): State<AppState>,
    Extension(token): Extension<Option<String>>,
    headers: axum::http::HeaderMap,
    raw: Bytes,
) -> axum::response::Response {
    let Ok(req) = serde_json::from_slice::<Value>(&raw) else {
        return anthropic_error(
            StatusCode::BAD_REQUEST,
            "request body is not valid JSON",
            "invalid_request_error",
        );
    };
    let Some(model) = req.get("model").and_then(Value::as_str) else {
        return anthropic_error(
            StatusCode::BAD_REQUEST,
            "missing 'model' field",
            "invalid_request_error",
        );
    };
    let Some(candidates) = state.registry.resolve_candidates(model) else {
        return unknown_model_error(&state, model);
    };
    if !model.starts_with("default/") {
        let (pid, mid) = candidates
            .into_iter()
            .next()
            .expect("direct model has one candidate");
        // Per-upstream subscription gate (see api::check_subscription).
        if crate::api::check_subscription(&state, &pid, token.as_deref()).is_err() {
            return anthropic_error(
                StatusCode::UNAUTHORIZED,
                format!(
                    "upstream '{pid}' is subscription-gated; this token does not own it (or its token_env is not set)"
                ),
                "authentication_error",
            );
        }
        if let Err(resp) =
            crate::api::check_model_policy(&state.registry, &pid, &mid, Surface::Anthropic)
        {
            return resp;
        }
        let provider = state.registry.provider(&pid).unwrap();
        if let Err(resp) = check_surface(
            provider.as_ref(),
            &mid,
            ModelSurface::Messages,
            Surface::Anthropic,
        ) {
            return resp;
        }
        // Byte-faithful relay (see api::body): patch only the model id.
        let target = format!("{pid}/{mid}");
        let stripped = replace_model_field(&raw, &mid).unwrap_or_else(|| raw.to_vec());
        let ctx = RequestContext {
            model: mid,
            client_headers: headers,
            usage_tracker: Some(state.usage.clone()),
        };
        return match provider.messages(Bytes::from(stripped), &ctx).await {
            Ok(stream) => {
                with_target_header(relay_or_error(Ok(stream), Surface::Anthropic), &target)
            }
            Err(ProviderError::Transport(msg)) if msg.contains("surface") => {
                anthropic_error(StatusCode::BAD_REQUEST, msg, "invalid_request_error")
            }
            Err(e) => relay_or_error(Err(e), Surface::Anthropic),
        };
    }

    let mut eligible = Vec::new();
    let mut first_error = None;
    for (pid, mid) in candidates {
        if crate::api::check_subscription(&state, &pid, token.as_deref()).is_err() {
            let resp = anthropic_error(
                StatusCode::UNAUTHORIZED,
                format!(
                    "upstream '{pid}' is subscription-gated; this token does not own it (or its token_env is not set)"
                ),
                "authentication_error",
            );
            if first_error.is_none() {
                first_error = Some(resp);
            }
            continue;
        }
        if let Err(resp) =
            crate::api::check_model_policy(&state.registry, &pid, &mid, Surface::Anthropic)
        {
            if first_error.is_none() {
                first_error = Some(resp);
            }
            continue;
        }
        let Some(provider) = state.registry.provider(&pid) else {
            continue;
        };
        if let Err(resp) = check_surface(
            provider.as_ref(),
            &mid,
            ModelSurface::Messages,
            Surface::Anthropic,
        ) {
            if first_error.is_none() {
                first_error = Some(resp);
            }
            continue;
        }
        eligible.push((pid, mid, provider));
    }
    if eligible.is_empty() {
        return first_error.unwrap_or_else(|| unknown_model_error(&state, model));
    }
    let keys: Vec<String> = eligible
        .iter()
        .map(|(pid, mid, _)| crate::alias_failover::target_key(pid, mid))
        .collect();
    let now = crate::rate_limit::now_unix();
    if keys
        .iter()
        .all(|key| state.alias_cooldowns.get(key, now).is_some())
        && let Some(saved) = state.alias_cooldowns.cooling_error(&keys, now)
    {
        return crate::api::saved_error_response(saved);
    }
    for (pid, mid, provider) in eligible {
        let key = crate::alias_failover::target_key(&pid, &mid);
        if state
            .alias_cooldowns
            .get(&key, crate::rate_limit::now_unix())
            .is_some()
        {
            continue;
        }
        // Byte-faithful relay (see api::body): patch only the model id.
        let target = format!("{pid}/{mid}");
        let stripped = replace_model_field(&raw, &mid).unwrap_or_else(|| raw.to_vec());
        let ctx = RequestContext {
            model: mid,
            client_headers: headers.clone(),
            usage_tracker: Some(state.usage.clone()),
        };
        match provider.messages(Bytes::from(stripped), &ctx).await {
            Ok(stream) => {
                return with_target_header(relay_or_error(Ok(stream), Surface::Anthropic), &target);
            }
            Err(ProviderError::Http {
                status: 429,
                body,
                reset_at,
            }) => {
                let now = crate::rate_limit::now_unix();
                let reset = match reset_at {
                    Some(at) => Some(at),
                    None => state.usage.exhausted_reset_at(&pid, now).await,
                };
                let reset_at = crate::alias_failover::effective_reset_at(reset, now);
                state.alias_cooldowns.record(&key, reset_at, 429, body);
            }
            Err(ProviderError::Transport(msg)) if msg.contains("surface") => {
                return anthropic_error(StatusCode::BAD_REQUEST, msg, "invalid_request_error");
            }
            Err(e) => return relay_or_error(Err(e), Surface::Anthropic),
        }
    }
    let now = crate::rate_limit::now_unix();
    match state.alias_cooldowns.cooling_error(&keys, now) {
        Some(saved) => crate::api::saved_error_response(saved),
        None => unknown_model_error(&state, model),
    }
}

fn unknown_model_error(state: &AppState, model: &str) -> axum::response::Response {
    let prefixes: Vec<&str> = state.registry.prefixes().collect();
    anthropic_error(
        StatusCode::BAD_REQUEST,
        format!(
            "unknown model '{model}'; use a prefixed model id (upstream/model); known prefixes: {}",
            prefixes.join(", ")
        ),
        "invalid_request_error",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{AppState, testutil::send_with_target};
    use crate::provider::Provider;
    use crate::provider::testutil::ScriptedProvider;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn routing_state(
        providers: Vec<Arc<dyn Provider>>,
        aliases: Vec<(&str, Vec<&str>)>,
    ) -> AppState {
        let registry = crate::discovery::ModelRegistry::new(providers);
        registry.refresh().await;
        let aliases = aliases
            .into_iter()
            .map(|(id, targets)| {
                (
                    id.to_string(),
                    targets.into_iter().map(str::to_string).collect(),
                )
            })
            .collect();
        registry.replace_aliases(aliases).unwrap();
        let embeddings = Arc::new(crate::embeddings::EmbeddingManager::new(
            &crate::config::EmbeddingsConfig::default(),
        ));
        let mut state = crate::api::testutil::state_with(embeddings).await;
        state.registry = Arc::new(registry);
        state
    }

    async fn test_state() -> AppState {
        let embeddings = std::sync::Arc::new(crate::embeddings::EmbeddingManager::new(
            &crate::config::EmbeddingsConfig::default(),
        ));
        crate::api::testutil::state_with(embeddings).await
    }

    async fn send(app: axum::Router, req: Request<Body>) -> (StatusCode, String) {
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    fn post(path: &str, body: &str) -> Request<Body> {
        Request::builder()
            .uri(path)
            .method("POST")
            .header("authorization", "Bearer tok")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test]
    async fn requires_auth() {
        let app = anthropic_router(Some("tok".into())).with_state(test_state().await);
        let (status, _) = send(
            app,
            Request::builder()
                .uri("/v1/messages")
                .method("POST")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn messages_streams_relayed_bytes() {
        let app = anthropic_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "anthropic/claude-sonnet-4", "messages": [{"role": "user", "content": "hi"}]});
        let (status, target, body) =
            send_with_target(app, post("/v1/messages", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(target.as_deref(), Some("anthropic/claude-sonnet-4"));
        assert!(body.contains("data: {\"ok\":true}\n\n"));
    }

    #[tokio::test]
    async fn rejects_unknown_prefix() {
        let app = anthropic_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "claude-sonnet-4", "messages": []});
        let (status, body) = send(app, post("/v1/messages", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("prefixed"));
    }

    #[tokio::test]
    async fn messages_route_rejects_chat_surface_model() {
        let app = anthropic_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "openai/gpt-4o", "messages": []});
        let (status, body) = send(app, post("/v1/messages", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("surface"));
    }

    #[tokio::test]
    async fn messages_route_rejects_responses_surface_model() {
        let app = anthropic_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "opencode-go/grok-4.6", "messages": []});
        let (status, body) = send(app, post("/v1/messages", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("surface"));
    }

    #[tokio::test]
    async fn alias_failover_applies_to_chat_responses_and_messages() {
        let now = crate::rate_limit::now_unix();
        let chat_a =
            ScriptedProvider::new("chat-a", vec!["m".into()], ModelSurface::ChatCompletions);
        let chat_b =
            ScriptedProvider::new("chat-b", vec!["m".into()], ModelSurface::ChatCompletions);
        chat_a.push_error(ProviderError::Http {
            status: 429,
            body: json!({"surface": "chat"}),
            reset_at: Some(now + 100),
        });
        chat_b.push_ok();
        let resp_a = ScriptedProvider::new("resp-a", vec!["m".into()], ModelSurface::Responses);
        let resp_b = ScriptedProvider::new("resp-b", vec!["m".into()], ModelSurface::Responses);
        resp_a.push_error(ProviderError::Http {
            status: 429,
            body: json!({"surface": "responses"}),
            reset_at: Some(now + 100),
        });
        resp_b.push_ok();
        let msg_a = ScriptedProvider::new("msg-a", vec!["m".into()], ModelSurface::Messages);
        let msg_b = ScriptedProvider::new("msg-b", vec!["m".into()], ModelSurface::Messages);
        msg_a.push_error(ProviderError::Http {
            status: 429,
            body: json!({"surface": "messages"}),
            reset_at: Some(now + 100),
        });
        msg_b.push_ok();
        let state = routing_state(
            vec![
                Arc::new(chat_a.clone()),
                Arc::new(chat_b.clone()),
                Arc::new(resp_a.clone()),
                Arc::new(resp_b.clone()),
                Arc::new(msg_a.clone()),
                Arc::new(msg_b.clone()),
            ],
            vec![
                ("default/chat", vec!["chat-a/m", "chat-b/m"]),
                ("default/resp", vec!["resp-a/m", "resp-b/m"]),
                ("default/msg", vec!["msg-a/m", "msg-b/m"]),
            ],
        )
        .await;
        let app = crate::api::openai::openai_router(Some("tok".into()))
            .merge(anthropic_router(Some("tok".into())))
            .with_state(state);

        let req = json!({"model": "default/chat", "messages": []});
        let (status, target, body) =
            send_with_target(app.clone(), post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(target.as_deref(), Some("chat-b/m"));
        assert!(body.contains("data: {\"ok\":true}\n\n"), "{body}");
        assert_eq!(chat_a.calls(), 1);
        assert_eq!(chat_b.calls(), 1);

        let req = json!({"model": "default/resp", "input": "hi"});
        let (status, target, body) =
            send_with_target(app.clone(), post("/v1/responses", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(target.as_deref(), Some("resp-b/m"));
        assert!(body.contains("data: {\"ok\":true}\n\n"), "{body}");
        assert_eq!(resp_a.calls(), 1);
        assert_eq!(resp_b.calls(), 1);

        let req = json!({"model": "default/msg", "messages": []});
        let (status, target, body) =
            send_with_target(app, post("/v1/messages", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(target.as_deref(), Some("msg-b/m"));
        assert!(body.contains("data: {\"ok\":true}\n\n"), "{body}");
        assert_eq!(msg_a.calls(), 1);
        assert_eq!(msg_b.calls(), 1);
    }
}
