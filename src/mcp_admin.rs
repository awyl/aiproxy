use crate::mcp_registry::{Entry, ManagedConfig, McpRegistry, RegistryError};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde_json::{Value, json};
use std::sync::Arc;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

pub(crate) fn router(registry: Arc<McpRegistry>) -> Router {
    Router::new()
        .route("/api/mcp/servers", get(list).post(add))
        .route("/api/mcp/servers/{name}/details", get(details))
        .route("/api/mcp/servers/{name}/start", post(start))
        .route("/api/mcp/servers/{name}/stop", post(stop))
        .route("/api/mcp/servers/{name}", delete(remove))
        .with_state(registry)
}

fn card(entry: &Entry) -> Value {
    let enabled = entry.enabled();
    let problem = entry
        .blocked
        .map(str::to_owned)
        .or_else(|| entry.problem.read().unwrap().clone());
    let status = if entry.blocked.is_some() {
        "blocked"
    } else if !enabled {
        "stopped"
    } else if problem.is_some() {
        "error"
    } else if let Ok(slot) = entry.backend.try_lock() {
        match slot.as_ref() {
            Some(b) if !b.client.is_transport_closed() => "connected",
            _ => "disconnected",
        }
    } else {
        "connecting"
    };
    // URLs can contain secrets in their path or query, and argv can contain secrets.
    let (transport, endpoint) = if entry.cfg.command.is_some() {
        ("stdio", None)
    } else {
        (
            "http",
            entry
                .cfg
                .url
                .as_deref()
                .and_then(|url| reqwest::Url::parse(url).ok())
                .map(|url| url.origin().ascii_serialization()),
        )
    };
    json!({
        "name": entry.cfg.name, "source": if entry.managed { "dashboard" } else { "yaml" },
        "transport": transport, "endpoint": endpoint, "enabled": enabled,
        "status": status, "problem": problem,
    })
}

fn api_error(error: RegistryError) -> (StatusCode, Json<Value>) {
    let status = match error {
        RegistryError::Invalid(_) => StatusCode::BAD_REQUEST,
        RegistryError::Duplicate | RegistryError::Blocked(_) => StatusCode::CONFLICT,
        RegistryError::ReadOnly => StatusCode::FORBIDDEN,
        RegistryError::Missing => StatusCode::NOT_FOUND,
        RegistryError::ShuttingDown => StatusCode::SERVICE_UNAVAILABLE,
        RegistryError::Store(ref cause) => {
            tracing::error!(%cause, "saving MCP registry failed");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    (status, Json(json!({"error":{"message":error.to_string()}})))
}

// Keep the disk write and corresponding runtime mutation together even if
// a browser closes its request before the operation completes.
async fn mutate(
    op: impl Future<Output = Result<Value, RegistryError>> + Send + 'static,
) -> ApiResult {
    tokio::spawn(op)
        .await
        .map_err(|error| api_error(RegistryError::Store(std::io::Error::other(error))))?
        .map(Json)
        .map_err(api_error)
}

async fn list(State(registry): State<Arc<McpRegistry>>) -> Json<Value> {
    let servers: Vec<_> = registry.entries().iter().map(|entry| card(entry)).collect();
    Json(json!({"allow_stdio":registry.allow_stdio(),"servers":servers}))
}

async fn details(State(registry): State<Arc<McpRegistry>>, Path(name): Path<String>) -> ApiResult {
    let entry = registry
        .find(&name)
        .ok_or_else(|| api_error(RegistryError::Missing))?;
    fn unavailable(message: &str) -> (StatusCode, Json<Value>) {
        (
            StatusCode::CONFLICT,
            Json(json!({"error":{"message":message}})),
        )
    }
    let lease = entry
        .lease()
        .ok_or_else(|| unavailable("MCP server is stopped"))?;
    lease
        .details()
        .await
        .map(Json)
        .map_err(|error| unavailable(error.message.as_ref()))
}

async fn add(
    State(registry): State<Arc<McpRegistry>>,
    Json(config): Json<ManagedConfig>,
) -> ApiResult {
    mutate(async move { Ok(card(&*registry.add(config).await?)) }).await
}

async fn start(State(registry): State<Arc<McpRegistry>>, Path(name): Path<String>) -> ApiResult {
    mutate(async move {
        let entry = registry.set_enabled(&name, true).await?;
        if let Some(lease) = entry.lease() {
            let _ = lease.list_tools().await;
        }
        Ok(card(&entry))
    })
    .await
}

async fn stop(State(registry): State<Arc<McpRegistry>>, Path(name): Path<String>) -> ApiResult {
    mutate(async move { Ok(card(&*registry.set_enabled(&name, false).await?)) }).await
}

async fn remove(State(registry): State<Arc<McpRegistry>>, Path(name): Path<String>) -> ApiResult {
    mutate(async move {
        registry.remove(&name).await?;
        Ok(json!({"removed":true}))
    })
    .await
}
