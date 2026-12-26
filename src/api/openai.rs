//! OpenAI API routes (/v1/models, /v1/chat/completions, /v1/responses) with
//! surface gating. Handlers resolve the prefixed model, strip the prefix,
//! verify the wire surface, then relay the provider's SSE stream.

use crate::api::body::replace_model_field;
use crate::api::{
    AppState, Surface, check_surface, openai_error, relay_or_error, with_target_header,
};
use crate::auth::apply_auth;
use crate::provider::{
    Model, ModelSurface, Provider, ProviderError, ProviderStream, RequestContext,
};
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::Future;
use serde_json::{Value, json};
use std::pin::Pin;
use std::sync::Arc;

pub fn openai_router(token: Option<String>) -> Router<AppState> {
    openai_router_with_subs(token, &[])
}

/// Router builder that additionally accepts subscription tokens for auth.
pub fn openai_router_with_subs(token: Option<String>, subs: &[String]) -> Router<AppState> {
    let auth_state = crate::auth::auth_state(token, subs);
    let usage_router = Router::new().route("/v1/usage", get(usage_handler));
    apply_auth(
        Router::new()
            .route("/v1/models", get(list_models))
            .route("/v1/chat/completions", post(chat_completions))
            .route("/v1/responses", post(responses))
            .route("/v1/embeddings", post(embeddings))
            .layer(axum::extract::DefaultBodyLimit::max(
                crate::api::MAX_REQUEST_BYTES,
            )),
        auth_state.clone(),
    )
    .merge(usage_router)
}

pub async fn list_models(State(state): State<AppState>) -> axum::response::Response {
    let policy = state.registry.visibility.snapshot();
    let listed = |id: &str, free| {
        free || !policy
            .get(id.split('/').next().unwrap_or_default())
            .copied()
            .unwrap_or(false)
    };
    let metadata = state.registry.metadata.snapshot();
    let models = state.registry.models();
    let aliases = state.registry.alias_models_from(&models);
    let mut data: Vec<Value> = models
        .into_iter()
        .filter(|m| listed(&m.id, m.free))
        .map(|m| {
            let meta = crate::model_metadata::lookup(&metadata, &m.id);
            model_entry(m, None, meta)
        })
        .collect();
    data.extend(
        aliases
            .into_iter()
            .filter(|(m, target)| listed(target, m.free))
            .map(|(m, target)| {
                let meta = crate::model_metadata::lookup(&metadata, &target);
                model_entry(m, Some(target), meta)
            }),
    );
    // Fake local-embeddings provider: config-driven, never discovered.
    for id in state.embeddings.model_ids() {
        data.push(json!({
            "id": format!("embeddings-local/{id}"),
            "object": "model",
            "created": null,
            "owned_by": "",
            "display_name": null,
            "surface": "embedding",
        }));
    }
    (
        StatusCode::OK,
        Json(json!({"object": "list", "data": data})),
    )
        .into_response()
}

fn model_entry(
    model: Model,
    target: Option<String>,
    metadata: Option<&serde_json::Map<String, Value>>,
) -> Value {
    let mut entry = json!({
        "id": model.id,
        "object": "model",
        "created": model.created_at,
        "owned_by": "",
        "display_name": model.display_name,
        "surface": model.surface.as_str(),
    });
    if let Some(target) = target {
        entry["target"] = json!(target);
    }
    if let Some(metadata) = metadata {
        entry["metadata"] = json!(metadata);
    }
    if model.free {
        entry["free"] = json!(true);
    }
    entry
}

async fn usage_handler(State(state): State<AppState>) -> axum::response::Response {
    axum::Json(state.usage.snapshot().await).into_response()
}

/// Resolve prefixed model -> provider + stripped id, verify the wire surface,
/// then invoke the provider method (passed as a closure to share this prelude
/// between the chat and responses handlers).
async fn route_one(
    state: &AppState,
    raw: Bytes,
    token: Option<String>,
    client_headers: axum::http::HeaderMap,
    required: ModelSurface,
    surface: Surface,
    mut call: impl FnMut(
        Arc<dyn Provider>,
        Bytes,
        String,
        axum::http::HeaderMap,
    )
        -> Pin<Box<dyn Future<Output = Result<ProviderStream, ProviderError>> + Send>>,
) -> Result<(ProviderStream, String), Box<axum::response::Response>> {
    let Ok(req) = serde_json::from_slice::<Value>(&raw) else {
        return Err(Box::new(openai_error(
            StatusCode::BAD_REQUEST,
            "request body is not valid JSON",
            "invalid_request_error",
        )));
    };
    let Some(model) = req.get("model").and_then(Value::as_str) else {
        return Err(Box::new(openai_error(
            StatusCode::BAD_REQUEST,
            "missing 'model' field",
            "invalid_request_error",
        )));
    };
    let Some(candidates) = state.registry.resolve_candidates(model) else {
        return Err(Box::new(unknown_model_error(state, model)));
    };
    if !model.starts_with("default/") {
        let (pid, mid) = candidates
            .into_iter()
            .next()
            .expect("direct model has one candidate");
        // Per-upstream subscription gate: subscription tokens (token_env) lock
        // each upstream to the holder. Global auth already accepted this request;
        // this checks the subscription-scoped token.
        if crate::api::check_subscription(state, &pid, token.as_deref()).is_err() {
            return Err(Box::new(openai_error(
                StatusCode::UNAUTHORIZED,
                format!(
                    "upstream '{pid}' is subscription-gated; this token does not own it (or its token_env is not set)"
                ),
                "authentication_error",
            )));
        }
        crate::api::check_model_policy(&state.registry, &pid, &mid, surface).map_err(Box::new)?;
        let provider = state.registry.provider(&pid).unwrap();
        check_surface(provider.as_ref(), &mid, required, surface).map_err(Box::new)?;
        // Byte-faithful relay: patch only the model id in the raw body so the
        // upstream sees the client's exact serialization (key order, spacing,
        // number formatting) — some upstreams key request caching on it.
        let target = format!("{pid}/{mid}");
        let stripped = replace_model_field(&raw, &mid).unwrap_or_else(|| raw.to_vec());
        return call(provider, Bytes::from(stripped), mid, client_headers)
            .await
            .map(|stream| (stream, target))
            .map_err(|e| Box::new(provider_error_response(e, surface)));
    }

    let mut eligible = Vec::new();
    let mut first_error: Option<axum::response::Response> = None;
    for (pid, mid) in candidates {
        if crate::api::check_subscription(state, &pid, token.as_deref()).is_err() {
            let resp = openai_error(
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
        if let Err(resp) = crate::api::check_model_policy(&state.registry, &pid, &mid, surface) {
            if first_error.is_none() {
                first_error = Some(resp);
            }
            continue;
        }
        let Some(provider) = state.registry.provider(&pid) else {
            continue;
        };
        if let Err(resp) = check_surface(provider.as_ref(), &mid, required, surface) {
            if first_error.is_none() {
                first_error = Some(resp);
            }
            continue;
        }
        eligible.push((pid, mid, provider));
    }
    if eligible.is_empty() {
        return Err(Box::new(
            first_error.unwrap_or_else(|| unknown_model_error(state, model)),
        ));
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
        return Err(Box::new(crate::api::saved_error_response(saved)));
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
        let target = format!("{pid}/{mid}");
        let stripped = replace_model_field(&raw, &mid).unwrap_or_else(|| raw.to_vec());
        let result = call(provider, Bytes::from(stripped), mid, client_headers.clone()).await;
        match result {
            Ok(stream) => return Ok((stream, target)),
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
            Err(error) => return Err(Box::new(provider_error_response(error, surface))),
        }
    }
    let now = crate::rate_limit::now_unix();
    match state.alias_cooldowns.cooling_error(&keys, now) {
        Some(saved) => Err(Box::new(crate::api::saved_error_response(saved))),
        None => Err(Box::new(unknown_model_error(state, model))),
    }
}

fn provider_error_response(e: ProviderError, surface: Surface) -> axum::response::Response {
    match e {
        ProviderError::Transport(msg) if msg.contains("surface") => {
            openai_error(StatusCode::BAD_REQUEST, msg, "invalid_request_error")
        }
        // upstream Http/transport failures translate to the surface's error shape
        other => relay_error(other, surface),
    }
}

fn unknown_model_error(state: &AppState, model: &str) -> axum::response::Response {
    let prefixes: Vec<&str> = state.registry.prefixes().collect();
    openai_error(
        StatusCode::BAD_REQUEST,
        format!(
            "unknown model '{model}'; use a prefixed model id (upstream/model); known prefixes: {}",
            prefixes.join(", ")
        ),
        "invalid_request_error",
    )
}

/// Non-streaming variant of `relay_or_error` for the error path of `route_one`.
fn relay_error(e: ProviderError, surface: Surface) -> axum::response::Response {
    match e {
        ProviderError::Http { status, body, .. } => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            (status, axum::Json(body)).into_response()
        }
        ProviderError::Transport(msg) => match surface {
            Surface::Openai => openai_error(StatusCode::BAD_GATEWAY, msg, "upstream_error"),
            Surface::Anthropic => {
                crate::api::anthropic_error(StatusCode::BAD_GATEWAY, msg, "api_error")
            }
        },
    }
}

async fn chat_completions(
    State(state): State<AppState>,
    Extension(token): Extension<Option<String>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let usage = state.usage.clone();
    match route_one(
        &state,
        body,
        token,
        headers,
        ModelSurface::ChatCompletions,
        Surface::Openai,
        |p, body, model, client_headers| {
            let usage = usage.clone();
            Box::pin(async move {
                p.chat_completions(
                    body,
                    &RequestContext {
                        model,
                        client_headers,
                        usage_tracker: Some(usage),
                    },
                )
                .await
            })
        },
    )
    .await
    {
        Ok((stream, target)) => {
            with_target_header(relay_or_error(Ok(stream), Surface::Openai), &target)
        }
        Err(resp) => *resp,
    }
}

async fn responses(
    State(state): State<AppState>,
    Extension(token): Extension<Option<String>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let usage = state.usage.clone();
    match route_one(
        &state,
        body,
        token,
        headers,
        ModelSurface::Responses,
        Surface::Openai,
        |p, body, model, client_headers| {
            let usage = usage.clone();
            Box::pin(async move {
                p.responses(
                    body,
                    &RequestContext {
                        model,
                        client_headers,
                        usage_tracker: Some(usage),
                    },
                )
                .await
            })
        },
    )
    .await
    {
        Ok((stream, target)) => {
            with_target_header(relay_or_error(Ok(stream), Surface::Openai), &target)
        }
        Err(resp) => *resp,
    }
}

/// Fake `embeddings-local` provider: relay a /v1/embeddings request to the
/// in-process fastembed backend for the model.
async fn embeddings(
    State(state): State<AppState>,
    Json(req): Json<Value>,
) -> axum::response::Response {
    let Some(model) = req.get("model").and_then(Value::as_str) else {
        return openai_error(
            StatusCode::BAD_REQUEST,
            "missing 'model' field",
            "invalid_request_error",
        );
    };
    let Some(mid) = model.strip_prefix("embeddings-local/") else {
        return openai_error(
            StatusCode::BAD_REQUEST,
            format!("unknown model '{model}'; use embeddings-local/<id> for embedding models"),
            "invalid_request_error",
        );
    };
    match state.embeddings.embed(mid, &req).await {
        Ok(v) => (StatusCode::OK, axum::Json(v)).into_response(),
        Err(e) => match e {
            crate::embeddings::EmbedError::UnknownModel(id) => openai_error(
                StatusCode::BAD_REQUEST,
                format!("unknown embedding model '{id}'"),
                "invalid_request_error",
            ),
            crate::embeddings::EmbedError::LoadFailed(id, msg) => openai_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("embedding model '{id}' failed to load: {msg}"),
                "upstream_error",
            ),
            crate::embeddings::EmbedError::EmbedFailed(id, msg) => openai_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("embedding model '{id}' embed failed: {msg}"),
                "upstream_error",
            ),
        },
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{AppState, testutil::send_with_target};
    use crate::provider::Provider;
    use crate::provider::testutil::ScriptedProvider;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use futures::StreamExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn routing_state(
        providers: Vec<std::sync::Arc<dyn Provider>>,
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
        let embeddings = std::sync::Arc::new(crate::embeddings::EmbeddingManager::new(
            &crate::config::EmbeddingsConfig::default(),
        ));
        let mut state = crate::api::testutil::state_with(embeddings).await;
        state.registry = std::sync::Arc::new(registry);
        state
    }

    async fn send_stream(app: axum::Router, req: Request<Body>) -> (StatusCode, Vec<u8>, bool) {
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let body = resp.into_body().into_data_stream();
        let mut body = std::pin::pin!(body);
        let mut bytes = Vec::new();
        let mut errored = false;
        while let Some(item) = body.next().await {
            match item {
                Ok(chunk) => bytes.extend_from_slice(&chunk),
                Err(_) => {
                    errored = true;
                    break;
                }
            }
        }
        (status, bytes, errored)
    }

    async fn test_state() -> AppState {
        let (embed, _backend) = crate::embeddings::testutil::manager_with_fake(3600, &["nomic"]);
        crate::api::testutil::state_with(std::sync::Arc::new(embed)).await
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

    fn post_with_token(path: &str, body: &str, token: &str) -> Request<Body> {
        Request::builder()
            .uri(path)
            .method("POST")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn state_with_subscriptions(subs: Vec<(&str, Option<String>)>) -> AppState {
        let mut state = test_state().await;
        state.subscriptions = subs.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        state
    }

    #[tokio::test]
    async fn models_endpoint_lists_prefixed_catalog() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let (status, body) = send(
            app,
            Request::builder()
                .uri("/v1/models")
                .header("authorization", "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_str(&body).unwrap();
        let ids: Vec<&str> = v["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                "anthropic/claude-sonnet-4",
                "openai/gpt-4o",
                "opencode-go/grok-4.6",
                "embeddings-local/nomic"
            ]
        );
        assert_eq!(v["data"][0]["object"], "model");
        assert_eq!(v["data"][3]["surface"], "embedding");
    }

    #[tokio::test]
    async fn requires_auth() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let (status, _) = send(
            app,
            Request::builder()
                .uri("/v1/chat/completions")
                .method("POST")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn chat_completions_streams_relayed_bytes() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let req: Value =
            json!({"model": "openai/gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
        let (status, target, body) =
            send_with_target(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(target.as_deref(), Some("openai/gpt-4o"));
        assert!(body.contains("data: {\"ok\":true}\n\n"));
    }

    #[tokio::test]
    async fn subscription_gate_accepts_owner_and_rejects_others() {
        let state = state_with_subscriptions(vec![("openai", Some("alice-tok".into()))]).await;
        let app =
            openai_router_with_subs(Some("tok".into()), &["alice-tok".into()]).with_state(state);
        let req = json!({"model": "openai/gpt-4o", "messages": [{"role":"user","content":"hi"}]});

        // owner token -> relayed to mock upstream (200)
        let (status, body) = send(
            app.clone(),
            post_with_token("/v1/chat/completions", &req.to_string(), "alice-tok"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "owner token must pass: {body}");

        // global token but NOT the subscription token -> 401
        let (status, body) =
            send(app.clone(), post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.contains("subscription"), "{body}");

        // no bearer token at all -> 401
        let (status, _) = send(
            app.clone(),
            Request::builder()
                .uri("/v1/chat/completions")
                .method("POST")
                .header("content-type", "application/json")
                .body(Body::from(req.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn subscription_gate_without_token_env_is_deny_all() {
        let state = state_with_subscriptions(vec![("openai", None)]).await;
        let app = openai_router_with_subs(Some("tok".into()), &[]).with_state(state);
        let req = json!({"model": "openai/gpt-4o", "messages": []});
        let (status, body) = send(
            app,
            post_with_token("/v1/chat/completions", &req.to_string(), "anything"),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "misconfig must deny: {body}"
        );
    }

    #[tokio::test]
    async fn un_gated_upstream_ignores_subscription() {
        let state = test_state().await; // no subscriptions
        let app = openai_router(Some("tok".into())).with_state(state);
        let req = json!({"model": "openai/gpt-4o", "messages": [{"role":"user","content":"hi"}]});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "no gate = global token suffices: {body}"
        );
    }

    #[tokio::test]
    async fn list_models_emits_surface_and_display_name() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let (status, body) = send(
            app,
            Request::builder()
                .uri("/v1/models")
                .header("authorization", "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("\"surface\":\"responses\""),
            "go grok model surface"
        );
        assert!(
            body.contains("\"surface\":\"chat\""),
            "openai model surface"
        );
        assert!(
            body.contains("\"surface\":\"messages\""),
            "anthropic model surface"
        );
        assert!(
            body.contains("\"display_name\":null"),
            "display_name present"
        );
    }

    #[tokio::test]
    async fn embeddings_relays_to_local_backend() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "embeddings-local/nomic", "input": "hello"});
        let (status, body) = send(app, post("/v1/embeddings", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["data"][0]["embedding"], json!([1.0, 2.0, 3.0]));
    }

    #[tokio::test]
    async fn embeddings_rejects_non_embedding_or_unknown_model() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        // chat-upstream model id on the embeddings route
        let req: Value = json!({"model": "openai/gpt-4o", "input": "hi"});
        let (status, body) = send(app.clone(), post("/v1/embeddings", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("embedding models"), "{body}");
        // unknown embedding id
        let req: Value = json!({"model": "embeddings-local/nope", "input": "hi"});
        let (status, body) = send(app.clone(), post("/v1/embeddings", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("nope"), "{body}");
    }

    #[tokio::test]
    async fn responses_streams_relayed_bytes() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "opencode-go/grok-4.6", "input": "hi"});
        let (status, target, body) =
            send_with_target(app, post("/v1/responses", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(target.as_deref(), Some("opencode-go/grok-4.6"));
        assert!(body.contains("data: {\"ok\":true}\n\n"));
    }

    #[tokio::test]
    async fn rejects_unknown_prefix() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "gpt-4o", "messages": []});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("prefixed"));
    }

    #[tokio::test]
    async fn chat_route_rejects_messages_surface_model() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "anthropic/claude-sonnet-4", "messages": []});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("surface"));
    }

    #[tokio::test]
    async fn chat_route_rejects_responses_surface_model() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "opencode-go/grok-4.6", "messages": []});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("surface"));
    }

    /// axum's own limit is 2 MiB, which a few pictures exceed.
    #[tokio::test]
    async fn large_bodies_reach_every_model_route() {
        let state = test_state().await;
        let app = openai_router(Some("tok".into()))
            .merge(crate::api::anthropic::anthropic_router(Some("tok".into())))
            .with_state(state);
        let req = json!({"model": "no/such", "input": "x".repeat(3 << 20)}).to_string();
        for path in ["/v1/chat/completions", "/v1/responses", "/v1/messages"] {
            let (status, body) = send(app.clone(), post(path, &req)).await;
            assert_ne!(status, StatusCode::PAYLOAD_TOO_LARGE, "{path}: {body}");
            assert!(body.contains("no/such"), "{path}: {body}");
        }
    }

    #[tokio::test]
    async fn responses_route_rejects_chat_surface_model() {
        let app = openai_router(Some("tok".into())).with_state(test_state().await);
        let req: Value = json!({"model": "openai/gpt-4o", "input": "hi"});
        let (status, body) = send(app, post("/v1/responses", &req.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("surface"));
    }

    #[tokio::test]
    async fn alias_429_falls_back_and_all_cooling_returns_earliest_saved_body() {
        let now = crate::rate_limit::now_unix();
        let primary = ScriptedProvider::new("p", vec!["m".into()], ModelSurface::ChatCompletions);
        let secondary = ScriptedProvider::new("s", vec!["m".into()], ModelSurface::ChatCompletions);
        primary.push_error(ProviderError::Http {
            status: 429,
            body: json!({"who": "A"}),
            reset_at: Some(now + 100),
        });
        secondary.push_ok();
        let state = routing_state(
            vec![Arc::new(primary.clone()), Arc::new(secondary.clone())],
            vec![("default/fast", vec!["p/m", "s/m"])],
        )
        .await;
        let app = openai_router(Some("tok".into())).with_state(state);
        let req = json!({"model": "default/fast", "messages": []});
        let (status, target, body) =
            send_with_target(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(target.as_deref(), Some("s/m"));
        assert!(body.contains("data: {\"ok\":true}\n\n"), "{body}");
        assert_eq!(primary.calls(), 1);
        assert_eq!(secondary.calls(), 1);

        let primary = ScriptedProvider::new("p", vec!["m".into()], ModelSurface::ChatCompletions);
        let secondary = ScriptedProvider::new("s", vec!["m".into()], ModelSurface::ChatCompletions);
        primary.push_error(ProviderError::Http {
            status: 429,
            body: json!({"who": "A"}),
            reset_at: Some(now + 100),
        });
        secondary.push_error(ProviderError::Http {
            status: 429,
            body: json!({"who": "B"}),
            reset_at: Some(now + 50),
        });
        let state = routing_state(
            vec![Arc::new(primary.clone()), Arc::new(secondary.clone())],
            vec![("default/fast", vec!["p/m", "s/m"])],
        )
        .await;
        let app = openai_router(Some("tok".into())).with_state(state);
        let (status, body) =
            send(app.clone(), post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"who": "B"})
        );
        assert_eq!(primary.calls(), 1);
        assert_eq!(secondary.calls(), 1);
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"who": "B"})
        );
        assert_eq!(primary.calls(), 1);
        assert_eq!(secondary.calls(), 1);
    }

    #[tokio::test]
    async fn alias_non_429_and_direct_requests_do_not_fail_over() {
        let primary = ScriptedProvider::new("p", vec!["m".into()], ModelSurface::ChatCompletions);
        let secondary = ScriptedProvider::new("s", vec!["m".into()], ModelSurface::ChatCompletions);
        primary.push_error(ProviderError::Http {
            status: 500,
            body: json!({"error": "boom"}),
            reset_at: None,
        });
        secondary.push_ok();
        let state = routing_state(
            vec![Arc::new(primary.clone()), Arc::new(secondary.clone())],
            vec![("default/fast", vec!["p/m", "s/m"])],
        )
        .await;
        let app = openai_router(Some("tok".into())).with_state(state.clone());
        let req = json!({"model": "default/fast", "messages": []});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"error": "boom"})
        );
        assert_eq!(primary.calls(), 1);
        assert_eq!(secondary.calls(), 0);
        assert!(
            state
                .alias_cooldowns
                .get("p/m", crate::rate_limit::now_unix())
                .is_none()
        );

        let now = crate::rate_limit::now_unix();
        let direct = ScriptedProvider::new("d", vec!["m".into()], ModelSurface::ChatCompletions);
        direct.push_error(ProviderError::Http {
            status: 429,
            body: json!({"who": "direct"}),
            reset_at: Some(now + 100),
        });
        let state = routing_state(vec![Arc::new(direct.clone())], vec![]).await;
        let app = openai_router(Some("tok".into())).with_state(state.clone());
        let req = json!({"model": "d/m", "messages": []});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"who": "direct"})
        );
        assert_eq!(direct.calls(), 1);
        assert!(
            state
                .alias_cooldowns
                .get("d/m", crate::rate_limit::now_unix())
                .is_none()
        );
    }

    #[tokio::test]
    async fn alias_after_expiry_retries_top_target_and_switches_back() {
        let now = crate::rate_limit::now_unix();
        let primary = ScriptedProvider::new("p", vec!["m".into()], ModelSurface::ChatCompletions);
        let secondary = ScriptedProvider::new("s", vec!["m".into()], ModelSurface::ChatCompletions);
        primary.push_ok();
        secondary.push_ok();
        let state = routing_state(
            vec![Arc::new(primary.clone()), Arc::new(secondary.clone())],
            vec![("default/fast", vec!["p/m", "s/m"])],
        )
        .await;
        state
            .alias_cooldowns
            .record("p/m", now + 100, 429, json!({"cooling": true}));
        let app = openai_router(Some("tok".into())).with_state(state.clone());
        let req = json!({"model": "default/fast", "messages": []});
        let (status, body) =
            send(app.clone(), post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(primary.calls(), 0);
        assert_eq!(secondary.calls(), 1);

        state
            .alias_cooldowns
            .record("p/m", now.saturating_sub(1), 429, json!({"old": true}));
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(primary.calls(), 1);
        assert_eq!(secondary.calls(), 1);
    }

    #[tokio::test]
    async fn alias_mid_stream_429_never_retries_or_cools() {
        let now = crate::rate_limit::now_unix();
        let primary = ScriptedProvider::new("p", vec!["m".into()], ModelSurface::ChatCompletions);
        let secondary = ScriptedProvider::new("s", vec!["m".into()], ModelSurface::ChatCompletions);
        primary.push_stream_error(ProviderError::Http {
            status: 429,
            body: json!({"mid": "429"}),
            reset_at: Some(now + 100),
        });
        secondary.push_ok();
        let state = routing_state(
            vec![Arc::new(primary.clone()), Arc::new(secondary.clone())],
            vec![("default/fast", vec!["p/m", "s/m"])],
        )
        .await;
        let app = openai_router(Some("tok".into())).with_state(state.clone());
        let req = json!({"model": "default/fast", "messages": []});
        let (status, bytes, errored) =
            send_stream(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("\"partial\":true"), "{text:?}");
        assert!(errored, "mid-stream error must propagate");
        assert_eq!(primary.calls(), 1);
        assert_eq!(secondary.calls(), 0);
        let now = crate::rate_limit::now_unix();
        assert!(state.alias_cooldowns.get("p/m", now).is_none());
        assert!(
            state
                .alias_cooldowns
                .cooling_error(&["p/m".into(), "s/m".into()], now)
                .is_none()
        );
    }

    #[tokio::test]
    async fn alias_shared_target_uses_same_cooldown_across_aliases() {
        let now = crate::rate_limit::now_unix();
        let primary = ScriptedProvider::new("p", vec!["m".into()], ModelSurface::ChatCompletions);
        let secondary = ScriptedProvider::new("s", vec!["m".into()], ModelSurface::ChatCompletions);
        primary.push_error(ProviderError::Http {
            status: 429,
            body: json!({"who": "A"}),
            reset_at: Some(now + 100),
        });
        secondary.push_ok();
        secondary.push_ok();
        let state = routing_state(
            vec![Arc::new(primary.clone()), Arc::new(secondary.clone())],
            vec![
                ("default/one", vec!["p/m", "s/m"]),
                ("default/two", vec!["p/m", "s/m"]),
            ],
        )
        .await;
        let app = openai_router(Some("tok".into())).with_state(state.clone());
        for alias in ["default/one", "default/two"] {
            let req = json!({"model": alias, "messages": []});
            let (status, body) =
                send(app.clone(), post("/v1/chat/completions", &req.to_string())).await;
            assert_eq!(status, StatusCode::OK, "{alias}: {body}");
        }
        assert_eq!(primary.calls(), 1);
        assert_eq!(secondary.calls(), 2);
        assert!(
            state
                .alias_cooldowns
                .get("p/m", crate::rate_limit::now_unix())
                .is_some()
        );
    }

    #[tokio::test]
    async fn alias_429_uses_usage_reset_when_response_has_none() {
        let primary = ScriptedProvider::new("p", vec!["m".into()], ModelSurface::ChatCompletions);
        primary.push_error(ProviderError::Http {
            status: 429,
            body: json!({"rate": "none"}),
            reset_at: None,
        });
        let state = routing_state(
            vec![Arc::new(primary.clone())],
            vec![("default/fast", vec!["p/m"])],
        )
        .await;
        state
            .usage
            .update(
                "p",
                crate::usage::UsageData {
                    windows: vec![crate::usage::UsageWindow {
                        label: "5h".into(),
                        used_percent: Some(100.0),
                        reset_secs: Some(120),
                        window_minutes: Some(300),
                    }],
                    pools: vec![],
                },
            )
            .await;
        let before = crate::rate_limit::now_unix();
        let app = openai_router(Some("tok".into())).with_state(state.clone());
        let req = json!({"model": "default/fast", "messages": []});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        let after = crate::rate_limit::now_unix();
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"rate": "none"})
        );
        let entry = state
            .alias_cooldowns
            .get("p/m", after)
            .expect("cooling entry");
        assert!(
            entry.reset_at >= before + 118 && entry.reset_at <= after + 122,
            "reset {} outside expected usage window (before {before}, after {after})",
            entry.reset_at
        );
        assert!(
            entry.reset_at > after + 90,
            "used 60s fallback instead of usage reset"
        );
        assert_eq!(entry.error.status, 429);
        assert_eq!(entry.error.body, json!({"rate": "none"}));
    }

    #[tokio::test]
    async fn alias_failover_respects_subscription_and_policy_per_candidate() {
        let denied =
            ScriptedProvider::new("sub-a", vec!["m".into()], ModelSurface::ChatCompletions);
        let allowed =
            ScriptedProvider::new("sub-b", vec!["m".into()], ModelSurface::ChatCompletions);
        denied.push_ok();
        allowed.push_ok();
        let mut state = routing_state(
            vec![Arc::new(denied.clone()), Arc::new(allowed.clone())],
            vec![
                ("default/sub", vec!["sub-a/m", "sub-b/m"]),
                ("default/denied", vec!["sub-a/m"]),
            ],
        )
        .await;
        state
            .subscriptions
            .insert("sub-a".into(), Some("other".into()));
        let app = openai_router_with_subs(Some("tok".into()), &["other".into()]).with_state(state);
        let req = json!({"model": "default/sub", "messages": []});
        let (status, body) =
            send(app.clone(), post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(denied.calls(), 0);
        assert_eq!(allowed.calls(), 1);
        let req = json!({"model": "default/denied", "messages": []});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.contains("subscription"), "{body}");
        assert_eq!(denied.calls(), 0);

        let paid = ScriptedProvider::new("paid", vec!["m".into()], ModelSurface::ChatCompletions)
            .with_free_only(true);
        let allowed =
            ScriptedProvider::new("allowed", vec!["m".into()], ModelSurface::ChatCompletions);
        paid.push_ok();
        allowed.push_ok();
        let state = routing_state(
            vec![Arc::new(paid.clone()), Arc::new(allowed.clone())],
            vec![
                ("default/policy", vec!["paid/m", "allowed/m"]),
                ("default/blocked", vec!["paid/m"]),
            ],
        )
        .await;
        let app = openai_router(Some("tok".into())).with_state(state);
        let req = json!({"model": "default/policy", "messages": []});
        let (status, body) =
            send(app.clone(), post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(paid.calls(), 0);
        assert_eq!(allowed.calls(), 1);
        let req = json!({"model": "default/blocked", "messages": []});
        let (status, body) = send(app, post("/v1/chat/completions", &req.to_string())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.contains("free_models_only"), "{body}");
        assert_eq!(paid.calls(), 0);
    }
}
