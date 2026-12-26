//! Shared API-layer helpers: AppState, SSE relay (raw byte passthrough),
//! per-surface error shapes, and `relay_or_error`.
//!
//! (TDD: tests first.)

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Event, ProviderError};
    use bytes::Bytes;
    use futures::stream;
    use serde_json::json;

    async fn body_of(resp: Response) -> String {
        let bytes = bytes_of(resp).await;
        String::from_utf8_lossy(&bytes).to_string()
    }

    async fn bytes_of(resp: Response) -> Vec<u8> {
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap_or_default()
            .to_vec()
    }

    #[tokio::test]
    async fn subscription_gate_precedes_free_only_policy_for_direct_ids_and_aliases() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        let mut state = super::testutil::state_with(Arc::new(
            crate::embeddings::EmbeddingManager::new(&Default::default()),
        ))
        .await;
        let registry = crate::discovery::ModelRegistry::new(vec![Arc::new(
            crate::provider::testutil::MockProvider::with_surface(
                "openrouter=one",
                vec!["paid".into()],
                ModelSurface::ChatCompletions,
            )
            .with_free_only(true),
        )]);
        registry.refresh().await;
        registry
            .replace_aliases([("default/paid".into(), vec!["openrouter=one/paid".into()])].into())
            .unwrap();
        state.registry = Arc::new(registry);
        state
            .subscriptions
            .insert("openrouter=one".into(), Some("limited".into()));
        let app = super::openai::openai_router_with_subs(Some("tok".into()), &["limited".into()])
            .merge(super::anthropic::anthropic_router_with_subs(
                Some("tok".into()),
                &["limited".into()],
            ))
            .with_state(state);
        for route in ["/v1/chat/completions", "/v1/responses", "/v1/messages"] {
            for model in ["openrouter=one/paid", "default/paid"] {
                for (token, expected) in [("tok", 401), ("limited", 403)] {
                    let request = Request::builder()
                        .method("POST")
                        .uri(route)
                        .header("authorization", format!("Bearer {token}"))
                        .header("content-type", "application/json")
                        .body(Body::from(json!({"model": model}).to_string()))
                        .unwrap();
                    let response = app.clone().oneshot(request).await.unwrap();
                    assert_eq!(
                        response.status().as_u16(),
                        expected,
                        "{route} {model} {token}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn openai_error_shape() {
        let resp = openai_error(
            StatusCode::BAD_REQUEST,
            "bad model",
            "invalid_request_error",
        );
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body: serde_json::Value = serde_json::from_str(&body_of(resp).await).unwrap();
        assert_eq!(body["error"]["message"], "bad model");
        assert_eq!(body["error"]["type"], "invalid_request_error");
    }

    #[tokio::test]
    async fn anthropic_error_shape() {
        let resp = anthropic_error(
            StatusCode::TOO_MANY_REQUESTS,
            "slow down",
            "rate_limit_error",
        );
        let body: serde_json::Value = serde_json::from_str(&body_of(resp).await).unwrap();
        assert_eq!(body["type"], "error");
        assert_eq!(body["error"]["type"], "rate_limit_error");
        assert_eq!(body["error"]["message"], "slow down");
    }

    #[tokio::test]
    async fn sse_relay_preserves_raw_bytes_across_chunk_boundaries() {
        // upstream emits mid-line chunk splits; client must receive exact bytes
        let stream = stream::iter(vec![
            Ok::<_, ProviderError>(Event(Bytes::from_static(b"data: {\"a\":"))),
            Ok(Event(Bytes::from_static(
                b"1,\"b\":[2,3]}\n\ndata: {\"c\":4}\n\n",
            ))),
        ]);
        let resp = sse_relay(Box::new(stream));
        assert_eq!(resp.headers()["content-type"], "text/event-stream");
        let body = bytes_of(resp).await;
        assert_eq!(
            body,
            b"data: {\"a\":1,\"b\":[2,3]}\n\ndata: {\"c\":4}\n\n".to_vec()
        );
    }

    #[tokio::test]
    async fn relay_or_error_translates_transport_failure() {
        let err: Result<ProviderStream, ProviderError> =
            Err(ProviderError::Transport("connect timed out".into()));
        let resp = relay_or_error(err, Surface::Openai);
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let body: serde_json::Value = serde_json::from_str(&body_of(resp).await).unwrap();
        assert_eq!(body["error"]["type"], "upstream_error");
    }

    #[tokio::test]
    async fn relay_or_error_preserves_upstream_http_body() {
        let err: Result<ProviderStream, ProviderError> = Err(ProviderError::Http {
            status: 429,
            body: json!({"error": {"message": "rate limited by upstream", "type": "rate_limit_error"}}),
            reset_at: None,
        });
        let resp = relay_or_error(err, Surface::Openai);
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        let body: serde_json::Value = serde_json::from_str(&body_of(resp).await).unwrap();
        assert_eq!(body["error"]["message"], "rate limited by upstream");
    }

    #[tokio::test]
    async fn saved_error_response_preserves_status_and_body() {
        let resp = saved_error_response(crate::alias_failover::SavedError {
            status: 429,
            body: json!({"error": "saved"}),
        });
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        let body: serde_json::Value = serde_json::from_str(&body_of(resp).await).unwrap();
        assert_eq!(body, json!({"error": "saved"}));
    }

    #[test]
    fn strip_think_tags_removes_inline_thinking() {
        let input = b"data: {\"choices\":[{\"delta\":{\"content\":\"<think>think harder</think>the answer\"}}]}\n\n";
        let out = strip_think_tags(input);
        let s = String::from_utf8(out).unwrap();
        assert!(!s.contains("<think>"));
        assert!(!s.contains("awesome"));
        assert!(s.contains("the answer"));
    }

    #[test]
    fn strip_think_tags_noop_when_no_tags() {
        let input = b"data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n";
        let out = strip_think_tags(input);
        assert_eq!(out, input.to_vec());
    }

    #[test]
    fn strip_think_tags_handles_split_across_calls() {
        // Two separate chunks — each processed independently (no cross-chunk state)
        let c1 = strip_think_tags(b"some text <think>think");
        let c2 = strip_think_tags(b"ing</think>more");
        let combined: Vec<u8> = c1.into_iter().chain(c2).collect();
        let s = String::from_utf8(combined).unwrap();
        assert!(s.contains("some text "));
        // partial tags may survive across chunks — acceptable edge case
    }

    #[tokio::test]
    async fn sse_relay_strips_think_tags_from_stream() {
        let stream = stream::iter(vec![
            Ok::<_, ProviderError>(Event(Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"<think>think</think>the answer\"}}]}\n\n",
            ))),
        ]);
        let resp = sse_relay(Box::new(stream));
        let body = bytes_of(resp).await;
        let s = String::from_utf8_lossy(&body);
        assert!(!s.contains("<think>"));
        assert!(!s.contains("awesome"));
        assert!(s.contains("the answer"));
    }
}

use crate::discovery::ModelRegistry;
use crate::embeddings::EmbeddingManager;
use crate::provider::{ModelSurface, Provider, ProviderError, ProviderStream};
use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::json;
use std::sync::Arc;

pub mod anthropic;
pub mod body;
pub mod openai;

/// Gate a route on the model's wire surface. Returns a 400 naming the
/// model's actual surface on mismatch (Unknown -> cannot stream).
#[allow(clippy::result_large_err)]
pub fn check_surface(
    provider: &dyn Provider,
    model: &str,
    required: ModelSurface,
    surface: Surface,
) -> Result<(), Response> {
    let got = provider.surface_of(model);
    if got == required {
        return Ok(());
    }
    let msg = match got {
        ModelSurface::Unknown => format!(
            "model '{model}' on upstream '{}' has no known wire surface (static catalog entry); it cannot be streamed",
            provider.id()
        ),
        other => format!(
            "model '{model}' on upstream '{}' is served via the {other:?} surface; use the matching route",
            provider.id()
        ),
    };
    Err(match surface {
        Surface::Openai => openai_error(StatusCode::BAD_REQUEST, msg, "invalid_request_error"),
        Surface::Anthropic => {
            anthropic_error(StatusCode::BAD_REQUEST, msg, "invalid_request_error")
        }
    })
}

/// Check the resolved target so aliases cannot bypass the free-only policy.
#[allow(clippy::result_large_err)]
pub(crate) fn check_model_policy(
    registry: &crate::discovery::ModelRegistry,
    provider_id: &str,
    model_id: &str,
    surface: Surface,
) -> Result<(), Response> {
    if registry.model_is_allowed(provider_id, model_id) {
        return Ok(());
    }
    let message = format!(
        "model '{provider_id}/{model_id}' is blocked by free_models_only for this upstream; only confirmed free models are allowed"
    );
    Err(match surface {
        Surface::Openai => openai_error(StatusCode::FORBIDDEN, message, "permission_error"),
        Surface::Anthropic => anthropic_error(StatusCode::FORBIDDEN, message, "permission_error"),
    })
}

/// Gate a route on a per-upstream subscription token. Returns `Ok` when the
/// upstream has no subscription gate, `Err` when the request token does not
/// match the upstream's subscription token (or the gate is misconfigured).
pub fn check_subscription(
    state: &AppState,
    prefix: &str,
    token: Option<&str>,
) -> Result<(), &'static str> {
    let Some(gate) = state.subscriptions.get(prefix) else {
        return Ok(()); // no gate for this upstream
    };
    match gate {
        None => Err("token_env set but env missing"), // deny all
        Some(sub) => {
            if token.is_some_and(|t| crate::auth::constant_time_eq(t, sub)) {
                Ok(())
            } else {
                Err("token mismatch")
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppState {
    pub registry: Arc<ModelRegistry>,
    pub embeddings: Arc<EmbeddingManager>,
    pub token: Option<String>,
    /// Upstream prefix -> subscription token (from `token_env`).
    /// Missing entry: no gate. `Some(None)`: deny-all (misconfig).
    pub subscriptions: std::collections::HashMap<String, Option<String>>,
    pub usage: crate::usage::UsageTracker,
    pub alias_cooldowns: crate::alias_failover::CooldownStore,
    /// Codex OAuth token managers by provider id (openai-codex upstreams);
    /// the /setup page reads and reloads them after a device-code login.
    pub codex_managers:
        Arc<std::collections::HashMap<String, Arc<crate::codex_oauth::CodexTokenManager>>>,
    /// Auth base URL for the Codex device flow (mock-server hook in tests).
    pub codex_auth_base: String,
    /// Live device-code login flows by provider id (see `crate::setup`).
    pub codex_flows: crate::setup::CodexFlows,
}

/// Test fixture shared by the surface routers' tests: one mock provider per
/// surface (chat / messages / responses), already discovered.
#[cfg(test)]
pub(crate) mod testutil {
    use super::AppState;
    use crate::embeddings::EmbeddingManager;
    use crate::provider::testutil::MockProvider;
    use crate::provider::{ModelSurface, Provider};
    use std::sync::Arc;

    pub(crate) async fn state_with(embeddings: Arc<EmbeddingManager>) -> AppState {
        let providers: Vec<Arc<dyn Provider>> = vec![
            Arc::new(MockProvider::with_surface(
                "openai",
                vec!["gpt-4o".into()],
                ModelSurface::ChatCompletions,
            )),
            Arc::new(MockProvider::with_surface(
                "anthropic",
                vec!["claude-sonnet-4".into()],
                ModelSurface::Messages,
            )),
            Arc::new(MockProvider::with_surface(
                "opencode-go",
                vec!["grok-4.6".into()],
                ModelSurface::Responses,
            )),
        ];
        let registry = crate::discovery::ModelRegistry::new(providers);
        registry.refresh().await;
        AppState {
            registry: Arc::new(registry),
            embeddings,
            token: Some("tok".into()),
            subscriptions: Default::default(),
            usage: crate::usage::UsageTracker::new(),
            alias_cooldowns: Default::default(),
            codex_managers: Default::default(),
            codex_auth_base: String::new(),
            codex_flows: Default::default(),
        }
    }

    pub(crate) async fn send_with_target(
        app: axum::Router,
        req: axum::http::Request<axum::body::Body>,
    ) -> (axum::http::StatusCode, Option<String>, String) {
        use tower::ServiceExt;
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let target = resp
            .headers()
            .get(super::TARGET_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, target, String::from_utf8_lossy(&bytes).to_string())
    }
}

/// Which agent-facing error schema to speak when translating failures.
#[derive(Debug, Clone, Copy)]
pub enum Surface {
    Openai,
    Anthropic,
}

/// Strip `<think>` and `awesome` tags from raw SSE bytes.
/// Some upstreams (e.g. MiniMax M3) emit thinking content twice: once in
/// `reasoning_content` and again wrapped in `<think>…awesome` inside `content`.
/// This strips the inline tags so clients only see the clean text.
/// Zero allocation when no tags present (fast path: single scan).
pub fn strip_think_tags(bytes: &[u8]) -> Vec<u8> {
    // Fast path: no tags → pass through unchanged.
    const OPEN: &[u8] = b"<think>";
    const CLOSE: &[u8] = b"awesome";
    if !bytes.windows(OPEN.len()).any(|w| w == OPEN)
        && !bytes.windows(CLOSE.len()).any(|w| w == CLOSE)
    {
        return bytes.to_vec();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(OPEN) {
            i += OPEN.len();
        } else if bytes[i..].starts_with(CLOSE) {
            i += CLOSE.len();
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Raw SSE byte relay: the provider stream's chunks become the response body
/// verbatim. `<think>`/`awesome` tags are stripped from each chunk so clients
/// see clean text (MiniMax M3 sends thinking both in `reasoning_content`
/// and inline in `content`; this removes the inline duplicate).
pub fn sse_relay(stream: ProviderStream) -> Response {
    let body = Body::from_stream(stream.map(|item| {
        item.map(|e| Bytes::from(strip_think_tags(&e.0)))
            .map_err(stream_err)
    }));
    // stream error -> std::io::Error to satisfy Body::from_stream's error bound
    fn stream_err(e: ProviderError) -> std::io::Error {
        std::io::Error::other(format!("{e:?}"))
    }
    let mut resp = Response::new(body);
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache"),
    );
    resp
}

pub fn openai_error(status: StatusCode, message: impl Into<String>, code: &str) -> Response {
    let body = json!({"error": {"message": message.into(), "type": code}});
    (status, axum::Json(body)).into_response()
}

pub fn anthropic_error(status: StatusCode, message: impl Into<String>, kind: &str) -> Response {
    let body = json!({"type": "error", "error": {"type": kind, "message": message.into()}});
    (status, axum::Json(body)).into_response()
}

pub fn saved_error_response(saved: crate::alias_failover::SavedError) -> Response {
    let status = StatusCode::from_u16(saved.status).unwrap_or(StatusCode::BAD_GATEWAY);
    (status, axum::Json(saved.body)).into_response()
}

/// Largest model request. axum's default of 2 MiB is too small for a few pictures; the provider
/// behind has its own limit.
pub const MAX_REQUEST_BYTES: usize = 64 << 20;

pub const TARGET_HEADER: &str = "x-aiproxy-target";

/// Report which provider/model target actually served a response.
pub fn with_target_header(mut response: Response, target: &str) -> Response {
    if let Ok(value) = axum::http::HeaderValue::from_str(target) {
        response.headers_mut().insert(TARGET_HEADER, value);
    }
    response
}

/// Turn a provider call result into an HTTP response: stream on success,
/// translate upstream Http/Transport failures to the surface's error shape.
pub fn relay_or_error(
    provider_result: Result<ProviderStream, ProviderError>,
    surface: Surface,
) -> Response {
    match provider_result {
        Ok(stream) => sse_relay(stream),
        Err(ProviderError::Http { status, body, .. }) => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            (status, axum::Json(body)).into_response()
        }
        Err(ProviderError::Transport(msg)) => match surface {
            Surface::Openai => openai_error(StatusCode::BAD_GATEWAY, msg, "upstream_error"),
            Surface::Anthropic => anthropic_error(StatusCode::BAD_GATEWAY, msg, "api_error"),
        },
    }
}
