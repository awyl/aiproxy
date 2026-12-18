use crate::config::UpstreamConfig;
use crate::provider::{
    Event, Model, ModelSurface, Provider, ProviderError, ProviderStream, RequestContext,
};
use crate::usage::{UsageData, UsageWindow};
use axum::body::Bytes;
use axum::http::header;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};

pub fn extract_openai_limits(resp: &reqwest::Response) -> UsageData {
    let get = |name: &str| -> Option<u64> { resp.headers().get(name)?.to_str().ok()?.parse().ok() };
    let mut windows = Vec::new();
    if let (Some(limit), Some(remaining)) = (
        get("x-ratelimit-limit-requests"),
        get("x-ratelimit-remaining-requests"),
    ) {
        let used_percent = if limit > 0 {
            Some(((limit - remaining) as f64 / limit as f64) * 100.0)
        } else {
            None
        };
        windows.push(UsageWindow {
            label: "requests".into(),
            used_percent,
            reset_secs: get("x-ratelimit-reset-requests"),
            window_minutes: None,
        });
    }
    if let (Some(limit), Some(remaining)) = (
        get("x-ratelimit-limit-tokens"),
        get("x-ratelimit-remaining-tokens"),
    ) {
        let used_percent = if limit > 0 {
            Some(((limit - remaining) as f64 / limit as f64) * 100.0)
        } else {
            None
        };
        windows.push(UsageWindow {
            label: "tokens".into(),
            used_percent,
            reset_secs: get("x-ratelimit-reset-tokens"),
            window_minutes: None,
        });
    }
    UsageData {
        windows,
        pools: vec![],
    }
}

// Read the provider's decimal strings without rounding a tiny price down to zero.
fn openrouter_free(pricing: &Value) -> bool {
    static ZERO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[+-]?(0+(\.0*)?|\.0+)([eE][+-]?[0-9]+)?$").unwrap()
    });
    pricing.as_object().is_some_and(|prices| {
        prices.contains_key("prompt")
            && prices.contains_key("completion")
            && prices
                .values()
                .all(|price| price.as_str().is_some_and(|s| ZERO.is_match(s)))
    })
}

#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    pub id: String,
    pub base_url: String,
    pub api_key: Option<String>,
    client: Client,
    kind: crate::config::UpstreamKind,
}

impl OpenAiProvider {
    pub fn new(cfg: &UpstreamConfig, id: &str) -> Self {
        Self::new_with_key(cfg, id, cfg.api_key())
    }

    pub fn new_with_key(cfg: &UpstreamConfig, id: &str, api_key: Option<String>) -> Self {
        Self {
            id: id.to_string(),
            base_url: cfg.effective_base_url(),
            api_key,
            client: crate::providers::default_http_client(),
            kind: cfg.kind,
        }
    }

    fn authed(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(k) => builder.bearer_auth(k),
            None => builder,
        }
    }
}

#[async_trait::async_trait]
impl Provider for OpenAiProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn free_only_default(&self) -> Option<bool> {
        matches!(
            self.kind,
            crate::config::UpstreamKind::Openrouter | crate::config::UpstreamKind::Nvidia
        )
        .then_some(true)
    }

    fn surface_of(&self, _model: &str) -> ModelSurface {
        ModelSurface::ChatCompletions
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        let resp = self
            .authed(self.client.get(format!("{}/models", self.base_url)))
            .send()
            .await
            .map_err(|e| ProviderError::Transport(e.to_string()))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Transport(e.to_string()))?;
        if !status.is_success() {
            return Err(ProviderError::Http {
                status: status.as_u16(),
                body,
                reset_at: None,
            });
        }
        let previews = if matches!(self.kind, crate::config::UpstreamKind::Nvidia)
            && self.base_url.trim_end_matches('/') == "https://integrate.api.nvidia.com/v1"
        {
            match super::nvidia_preview::free_ids(&self.client, super::nvidia_preview::URL).await {
                Ok(ids) => ids,
                Err(error) => {
                    tracing::warn!(provider = %self.id, %error, "NVIDIA free endpoint classification failed; pricing unknown");
                    Default::default()
                }
            }
        } else {
            Default::default()
        };
        Ok(body["data"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .map(|m| Model {
                        id: m["id"].as_str().unwrap_or_default().to_string(),
                        display_name: None,
                        created_at: m["created"].as_u64().map(|c| c.to_string()),
                        free: match self.kind {
                            crate::config::UpstreamKind::Openrouter => {
                                openrouter_free(&m["pricing"])
                            }
                            crate::config::UpstreamKind::Nvidia => {
                                m["id"].as_str().is_some_and(|id| previews.contains(id))
                            }
                            _ => false,
                        },
                        surface: ModelSurface::ChatCompletions,
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn chat_completions(
        &self,
        req: Bytes,
        ctx: &RequestContext,
    ) -> Result<ProviderStream, ProviderError> {
        let resp = self
            .authed(
                self.client
                    .post(format!("{}/chat/completions", self.base_url)),
            )
            .headers(ctx.forwarded_headers())
            .header(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json"),
            )
            .body(req)
            .send()
            .await
            .map_err(|e| ProviderError::Transport(format!("upstream {}: {e}", ctx.model)))?;
        let status = resp.status();
        if !status.is_success() {
            let headers = resp.headers().clone();
            let body: Value = resp
                .json()
                .await
                .unwrap_or_else(|_| json!({"error": {"message": "upstream error"}}));
            let reset_at = if status.as_u16() == 429 {
                crate::rate_limit::reset_at_from_http(
                    self.kind,
                    &headers,
                    &body,
                    crate::rate_limit::now_unix(),
                )
            } else {
                None
            };
            return Err(ProviderError::Http {
                status: status.as_u16(),
                body,
                reset_at,
            });
        }
        // Extract rate-limit headers before consuming the response
        if let Some(tracker) = &ctx.usage_tracker {
            let snapshot = extract_openai_limits(&resp);
            if !snapshot.windows.is_empty() {
                tracker.update(&self.id, snapshot).await;
            }
        }
        let stream = resp.bytes_stream().map(|chunk| match chunk {
            Ok(b) => Ok(Event(b)),
            Err(e) => Err(ProviderError::Transport(e.to_string())),
        });
        Ok(Box::new(stream))
    }

    async fn messages(
        &self,
        _req: Bytes,
        _ctx: &RequestContext,
    ) -> Result<ProviderStream, ProviderError> {
        Err(ProviderError::Transport(
            "anthropic messages surface is not supported by openai-kind gateway".into(),
        ))
    }

    async fn responses(
        &self,
        _req: Bytes,
        _ctx: &RequestContext,
    ) -> Result<ProviderStream, ProviderError> {
        Err(ProviderError::Transport(
            "openai responses surface is not supported by openai-kind gateway".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::RequestContext;
    use crate::providers::test_mock_upstream::{Capture, SharedCapture, jb, mock_openai_server};
    use futures::StreamExt;
    use serde_json::json;
    use std::sync::Arc;

    async fn spawn_mock() -> (SharedCapture, String) {
        let state = Arc::new(Capture::default());
        let app = mock_openai_server(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (state, format!("http://{addr}"))
    }

    fn provider(base: &str, key: Option<&str>) -> OpenAiProvider {
        let cfg = crate::config::UpstreamConfig {
            discover: false,
            free_models_only: None,
            client_version: None,
            token_env: None,
            surface: None,
            name: Some("mock".into()),
            kind: crate::config::UpstreamKind::Openai,
            base_url: Some(base.into()),
            api_key_env: None,
            models: vec![],
            endpoint_by_model: Default::default(),
            surface_map_url: None,
        };
        OpenAiProvider::new_with_key(&cfg, "mock", key.map(String::from))
    }

    #[tokio::test]
    async fn list_models_parses_upstream() {
        let (_state, base) = spawn_mock().await;
        let p = provider(&format!("{base}/v1"), None);
        let models = p.list_models().await.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-4o");
        assert_eq!(models[0].created_at.as_deref(), Some("1720000000"));
    }

    #[tokio::test]
    async fn chat_completions_sends_key_and_verbatim_body() {
        let (state, base) = spawn_mock().await;
        let p = provider(&format!("{base}/v1"), Some("sk-test"));
        let req = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
        let mut stream = p
            .chat_completions(
                jb(req),
                &RequestContext {
                    model: "gpt-4o".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mut out = Vec::new();
        while let Some(ev) = stream.next().await {
            out.extend_from_slice(&ev.unwrap().0);
        }
        assert_eq!(
            String::from_utf8_lossy(&out),
            "data: {\"id\":\"c1\",\"choices\":[{\"delta\":{\"content\":\"hel\"}}]}\n\ndata: [DONE]\n\n"
        );
        let headers = state.headers.lock().unwrap();
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer sk-test")
        );
        let body: Value =
            serde_json::from_slice(&state.body.lock().unwrap().clone().unwrap()).unwrap();
        assert_eq!(body["model"], "gpt-4o");
    }

    #[tokio::test]
    async fn chat_completions_maps_upstream_error() {
        // base WITHOUT /v1 -> posts to {base}/chat/completions -> mock returns 500 JSON
        let (_state, base) = spawn_mock().await;
        let p = provider(&base, None);
        let err = match p
            .chat_completions(
                jb(json!({"model": "gpt-4o"})),
                &RequestContext {
                    model: "gpt-4o".into(),
                    ..Default::default()
                },
            )
            .await
        {
            Err(e) => e,
            Ok(_) => panic!("expected upstream error"),
        };
        match err {
            ProviderError::Http { status, body, .. } => {
                assert_eq!(status, 500);
                assert_eq!(body["error"]["message"], "upstream boom");
            }
            other => panic!("expected Http, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn chat_completions_429_records_reset_at_and_keeps_body() {
        let app = axum::Router::new().route(
            "/chat/completions",
            axum::routing::post(|| async {
                (
                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                    [(axum::http::header::RETRY_AFTER, "7")],
                    axum::Json(
                        json!({"error": {"message": "slow down", "type": "rate_limit_error"}}),
                    ),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let p = provider(&format!("http://{addr}"), None);
        let err = match p
            .chat_completions(
                jb(json!({"model": "gpt-4o"})),
                &RequestContext {
                    model: "gpt-4o".into(),
                    ..Default::default()
                },
            )
            .await
        {
            Err(e) => e,
            Ok(_) => panic!("expected 429"),
        };
        match err {
            ProviderError::Http {
                status,
                body,
                reset_at,
            } => {
                assert_eq!(status, 429);
                assert_eq!(
                    body,
                    json!({"error": {"message": "slow down", "type": "rate_limit_error"}})
                );
                assert!(reset_at.is_some(), "reset_at={reset_at:?}");
            }
            other => panic!("expected Http, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn surface_is_chat_completions_only() {
        let (_state, base) = spawn_mock().await;
        let p = provider(&format!("{base}/v1"), None);
        assert_eq!(p.surface_of("gpt-4o"), ModelSurface::ChatCompletions);
        let err = p
            .messages(
                jb(json!({"model": "gpt-4o"})),
                &RequestContext {
                    model: "gpt-4o".into(),
                    ..Default::default()
                },
            )
            .await
            .err()
            .expect("expected unsupported-surface error");
        assert!(matches!(err, ProviderError::Transport(_)));
        let err2 = p
            .responses(
                jb(json!({"model": "gpt-4o"})),
                &RequestContext {
                    model: "gpt-4o".into(),
                    ..Default::default()
                },
            )
            .await
            .err()
            .expect("expected unsupported-surface error");
        assert!(matches!(err2, ProviderError::Transport(_)));
    }
}
