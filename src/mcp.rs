//! Streamable HTTP MCP endpoints backed by the shared runtime registry.

use crate::mcp_registry::{Entry, McpRegistry};
use axum::{
    Router,
    extract::{Path, Request},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::any,
};
use rmcp::model::*;
use rmcp::service::{RequestContext, RoleServer, RunningService};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{ErrorData, ServerHandler};
use std::sync::Arc;
use tokio::process::Command;

pub(crate) struct Backend {
    pub client: RunningService<rmcp::RoleClient, ClientInfo>,
}

#[derive(Debug)]
struct NoRetry;

impl rmcp::transport::common::client_side_sse::SseRetryPolicy for NoRetry {
    fn retry(&self, _current_times: usize) -> Option<std::time::Duration> {
        None
    }
}

pub(crate) async fn connect_backend(entry: &Entry) -> Result<Backend, ErrorData> {
    let cfg = &entry.cfg;
    let info = ClientInfo::new(
        ClientCapabilities::default(),
        Implementation::new("aiproxy", env!("CARGO_PKG_VERSION")),
    );
    let client = if let Some(cmd) = &cfg.command {
        let mut command = Command::new(cmd);
        // If initialization is canceled before a backend is registered, still kill the child.
        command.args(&cfg.args).envs(&cfg.env).kill_on_drop(true);
        let transport = TokioChildProcess::builder(command)
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| {
                ErrorData::internal_error(format!("stdio launch failed ({})", e.kind()), None)
            })?
            .0;
        rmcp::serve_client(info, transport)
            .await
            .map_err(|_| ErrorData::internal_error("stdio MCP initialization failed", None))?
    } else if let Some(url) = &cfg.url {
        let config = StreamableHttpClientTransportConfig::with_uri(url.clone());
        let token = entry.upstream_token.clone().or_else(|| cfg.api_key());
        let config = match token {
            Some(key) => config.auth_header(key),
            None => config,
        };
        let transport = StreamableHttpClientTransport::from_config(config);
        rmcp::serve_client(info, transport).await.map_err(|_| {
            ErrorData::internal_error("remote MCP connection or initialization failed", None)
        })?
    } else {
        return Err(ErrorData::invalid_params(
            "server has neither command nor url",
            None,
        ));
    };
    Ok(Backend { client })
}

pub(crate) async fn connect_per_agent_backend(
    entry: &Entry,
    token: &str,
) -> Result<Backend, ErrorData> {
    let cfg = &entry.cfg;
    let Some(url) = &cfg.url else {
        return Err(ErrorData::invalid_params(
            "per-agent server has no url",
            None,
        ));
    };
    let info = ClientInfo::new(
        ClientCapabilities::default(),
        Implementation::new("aiproxy", env!("CARGO_PKG_VERSION")),
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|_| ErrorData::internal_error("remote MCP client setup failed", None))?;
    let mut config = StreamableHttpClientTransportConfig::with_uri(url.clone());
    config.auth_header = Some(token.to_string());
    config.reinit_on_expired_session = false;
    config.retry_config = Arc::new(NoRetry);
    let transport = StreamableHttpClientTransport::with_client(client, config);
    let client = rmcp::serve_client(info, transport).await.map_err(|_| {
        ErrorData::internal_error("remote MCP connection or initialization failed", None)
    })?;
    Ok(Backend { client })
}

pub(crate) fn mcp_router(
    registry: Arc<McpRegistry>,
    global_token: Option<String>,
    bind_host: &str,
    allowed_hosts: &[String],
) -> Router {
    let allowed = Arc::new(mcp_allowed_hosts(bind_host, allowed_hosts));
    Router::new().route(
        "/mcp/{name}",
        any(move |Path(name): Path<String>, req: Request| {
            let (registry, allowed, token) =
                (registry.clone(), allowed.clone(), global_token.clone());
            async move { direct(registry, &allowed, token, &name, req).await }
        }),
    )
}

async fn direct(
    registry: Arc<McpRegistry>,
    allowed: &[String],
    token: Option<String>,
    name: &str,
    req: Request,
) -> Response {
    let Some(entry) = registry.find(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let provided = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if !check_server_auth(provided, &entry.cfg.effective_token(&token)) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let Some(lease) = entry.lease() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "MCP server is stopped").into_response();
    };
    let mut config = StreamableHttpServerConfig::default();
    config.allowed_hosts = allowed.to_vec();
    config.legacy_session_mode = false;
    let service = StreamableHttpService::new(
        move || Ok(ProxyHandler(lease.clone())),
        LocalSessionManager::default().into(),
        config,
    );
    service.handle(req).await.into_response()
}

#[derive(Clone)]
struct ProxyHandler(crate::mcp_registry::Lease);

impl ServerHandler for ProxyHandler {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        let mut info = self.get_info();
        info.instructions = self.0.instructions().await?;
        context.peer.set_peer_info(request.clone());
        if self
            .supported_protocol_versions()
            .contains(&request.protocol_version)
        {
            info.protocol_version = request.protocol_version;
        }
        Ok(info)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.0.list_tools().await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.0.call_tool(request).await.map(CallToolResponse::from)
    }
}

// ── MCP multiplexer: aggregate multiple backends under /mcp ────────────────

/// Parsed entry from X-MCP-Servers header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerEntry {
    pub name: String,
    pub token: Option<String>,
}

/// Parse `X-MCP-Servers` header value.
/// Format: `name:token,name,name:token`
/// - `name:token` → token provided
/// - `name` → no token (use auth fallback)
pub fn parse_mcp_servers_header(value: &str) -> Vec<McpServerEntry> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|entry| match entry.split_once(':') {
            Some((name, token)) => McpServerEntry {
                name: name.trim().to_string(),
                token: Some(token.trim().to_string()),
            },
            None => McpServerEntry {
                name: entry.to_string(),
                token: None,
            },
        })
        .collect()
}

/// Resolve the token to check against a server's effective_token.
/// Priority: header token > Authorization header fallback.
pub fn resolve_check_token(entry: &McpServerEntry, auth_header: Option<&str>) -> Option<String> {
    entry
        .token
        .clone()
        .or_else(|| auth_header.map(String::from))
}

/// Check if a token grants access to a server.
pub fn check_server_auth(check_token: Option<&str>, effective_token: &Option<String>) -> bool {
    match effective_token {
        // Server is open (no token required) → always grant
        None => true,
        // Server requires token → check match
        Some(required) => match check_token {
            Some(provided) => crate::auth::constant_time_eq(provided, required),
            None => false,
        },
    }
}

pub(crate) fn mcp_allowed_hosts(bind_host: &str, allowed_hosts: &[String]) -> Vec<String> {
    let mut allowed = if allowed_hosts.is_empty() {
        vec!["localhost".into(), "127.0.0.1".into(), "::1".into()]
    } else {
        allowed_hosts.to_vec()
    };
    if !allowed.iter().any(|h| h == bind_host) {
        allowed.push(bind_host.into());
    }
    allowed
}

#[cfg(test)]
mod multiplexer_tests {
    use super::*;

    #[test]
    fn parse_single_server_with_token() {
        let entries = parse_mcp_servers_header("searxng:my_secret");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "searxng");
        assert_eq!(entries[0].token.as_deref(), Some("my_secret"));
    }

    #[test]
    fn parse_single_server_without_token() {
        let entries = parse_mcp_servers_header("ctx7");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "ctx7");
        assert_eq!(entries[0].token, None);
    }

    #[test]
    fn parse_multiple_servers_mixed() {
        let entries = parse_mcp_servers_header("searxng:tok_a,ctx7,grep:tok_b");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "searxng");
        assert_eq!(entries[0].token.as_deref(), Some("tok_a"));
        assert_eq!(entries[1].name, "ctx7");
        assert_eq!(entries[1].token, None);
        assert_eq!(entries[2].name, "grep");
        assert_eq!(entries[2].token.as_deref(), Some("tok_b"));
    }

    #[test]
    fn parse_empty_header() {
        let entries = parse_mcp_servers_header("");
        assert!(entries.is_empty());
    }

    #[test]
    fn parse_whitespace_handling() {
        let entries = parse_mcp_servers_header(" searxng : tok_a , ctx7 ");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "searxng");
        assert_eq!(entries[0].token.as_deref(), Some("tok_a"));
        assert_eq!(entries[1].name, "ctx7");
    }

    #[test]
    fn resolve_token_header_over_auth() {
        let entry = McpServerEntry {
            name: "x".into(),
            token: Some("header_tok".into()),
        };
        assert_eq!(
            resolve_check_token(&entry, Some("auth_tok")),
            Some("header_tok".into())
        );
    }

    #[test]
    fn resolve_token_fallback_to_auth() {
        let entry = McpServerEntry {
            name: "x".into(),
            token: None,
        };
        assert_eq!(
            resolve_check_token(&entry, Some("auth_tok")),
            Some("auth_tok".into())
        );
    }

    #[test]
    fn resolve_token_no_token_anywhere() {
        let entry = McpServerEntry {
            name: "x".into(),
            token: None,
        };
        assert_eq!(resolve_check_token(&entry, None), None);
    }

    #[test]
    fn auth_open_server_always_grants() {
        assert!(check_server_auth(None, &None));
        assert!(check_server_auth(Some("anything"), &None));
    }

    #[test]
    fn auth_required_token_match() {
        assert!(check_server_auth(Some("secret"), &Some("secret".into())));
        assert!(!check_server_auth(Some("wrong"), &Some("secret".into())));
    }

    #[test]
    fn auth_required_no_token_denies() {
        assert!(!check_server_auth(None, &Some("secret".into())));
    }
}
