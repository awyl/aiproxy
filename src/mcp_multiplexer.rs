// ── MCP multiplexer: aggregate multiple backends under /mcp ────────────────

use crate::config::McpServerConfig;
use crate::mcp::{
    McpServerEntry, check_server_auth, parse_mcp_servers_header, resolve_check_token,
};
pub use crate::mcp_per_agent::{
    IDLE_TIMEOUT as PER_AGENT_IDLE_TIMEOUT, MAX_SLOTS as PER_AGENT_MAX_SLOTS,
};
use crate::mcp_registry::McpRegistry;
use axum::Router;
use axum::extract::{Json, State};
use axum::http::HeaderMap;
use axum::http::{HeaderName, StatusCode};
use axum::response::IntoResponse;
use rmcp::model::CallToolRequestParams;
use serde_json::{Value, json};
use std::sync::Arc;

/// Shared state for the multiplexed /mcp endpoint.
#[derive(Clone)]
pub struct McpMultiplexState {
    pub(crate) registry: Arc<McpRegistry>,
    pub global_token: Option<String>,
    pub(crate) skills: Option<crate::skills_mcp::Handler>,
}

/// Extract auth token from Authorization header (Bearer <token>).
fn extract_auth_token(headers: &HeaderMap) -> Option<String> {
    let val = headers
        .get(HeaderName::from_static("authorization"))?
        .to_str()
        .ok()?;
    val.strip_prefix("Bearer ").map(String::from)
}

/// Maximum accepted length in bytes of one X-MCP-Upstream-Token-<alias> value.
pub(crate) const MAX_UPSTREAM_TOKEN_HEADER_BYTES: usize = 1024;

/// Result of the per-request authorization gate.
#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(crate) enum ServerAccess {
    Shared,
    PerAgent { upstream_token: String },
}

fn per_agent_upstream_token(headers: &HeaderMap, alias: &str) -> Option<String> {
    let name = HeaderName::from_bytes(format!("x-mcp-upstream-token-{alias}").as_bytes()).ok()?;
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let value = value.to_str().ok()?;
    if value.is_empty()
        || value.len() > MAX_UPSTREAM_TOKEN_HEADER_BYTES
        || value.contains(',')
        || !value.bytes().all(|b| b.is_ascii_graphic())
    {
        return None;
    }
    Some(value.to_string())
}

/// Authorize one selected server before any lease is obtained. Shared entries
/// keep the existing gateway policy; per-agent entries require a nonempty
/// effective gateway token matching the Authorization bearer, explicit alias
/// selection, and exactly one well-formed alias-scoped upstream token header.
pub(crate) fn authorize_server(
    cfg: &McpServerConfig,
    entry: &McpServerEntry,
    auth_token: Option<&str>,
    global_token: &Option<String>,
    headers: &HeaderMap,
    explicitly_selected: bool,
) -> Option<ServerAccess> {
    let effective = cfg.effective_token(global_token);
    if cfg.is_per_agent() {
        if !explicitly_selected || entry.token.is_some() {
            return None;
        }
        let required = effective.filter(|token| !token.is_empty())?;
        if !check_server_auth(auth_token, &Some(required)) {
            return None;
        }
        let upstream_token = per_agent_upstream_token(headers, &cfg.name)?;
        Some(ServerAccess::PerAgent { upstream_token })
    } else {
        let check_token = resolve_check_token(entry, auth_token);
        check_server_auth(check_token.as_deref(), &effective).then_some(ServerAccess::Shared)
    }
}

/// Build the multiplexed /mcp route.
pub fn mcp_multiplex_route() -> Router<McpMultiplexState> {
    Router::new()
        .route("/mcp", axum::routing::post(mcp_multiplex_handler))
        .layer(axum::middleware::from_fn(crate::skills_mcp::no_store))
}

/// POST /mcp — aggregate MCP endpoint with per-server auth via X-MCP-Servers header.
async fn mcp_multiplex_handler(
    State(state): State<McpMultiplexState>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> axum::response::Response {
    let auth_token = extract_auth_token(&headers);

    // Parse X-MCP-Servers header (or default to all servers)
    let explicitly_selected = headers.get("x-mcp-servers").is_some();
    let entries = match headers.get("x-mcp-servers") {
        Some(val) => {
            let s = val.to_str().unwrap_or("");
            parse_mcp_servers_header(s)
        }
        None => state
            .registry
            .entries()
            .into_iter()
            .filter(|entry| entry.enabled())
            .map(|entry| McpServerEntry {
                name: entry.cfg.name.clone(),
                token: None,
            })
            .chain(state.skills.iter().map(|_| McpServerEntry {
                name: "skills".into(),
                token: None,
            }))
            .collect(),
    };

    // Skills reads are public; draft access is checked by the shared handler per call.
    let skills = state
        .skills
        .as_ref()
        .filter(|_| entries.iter().any(|entry| entry.name == "skills"));

    // Resolve which servers the client has access to
    let matched: Vec<_> = entries
        .iter()
        .filter_map(|entry| {
            let server = state.registry.find(&entry.name)?;
            let lease = match authorize_server(
                &server.cfg,
                entry,
                auth_token.as_deref(),
                &state.global_token,
                &headers,
                explicitly_selected,
            )? {
                ServerAccess::Shared => server.lease()?,
                ServerAccess::PerAgent { upstream_token } => {
                    server.per_agent_lease(upstream_token)?
                }
            };
            Some((&entry.name, lease))
        })
        .collect();

    // Dispatch MCP request
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id");

    match method {
        "initialize" => {
            let mut result = json!({
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": {
                    "name": "aiproxy",
                    "version": env!("CARGO_PKG_VERSION")
                }
            });
            let mut instructions = Vec::new();
            if skills.is_some() {
                instructions.push(format!("## skills\n{}", crate::skills_mcp::INSTRUCTIONS));
            }
            for (name, lease) in &matched {
                if let Ok(Some(text)) = lease.instructions().await
                    && !text.trim().is_empty()
                {
                    instructions.push(format!("## {name}\n{text}"));
                }
            }
            if !instructions.is_empty() {
                result["instructions"] = json!(instructions.join("\n\n"));
            }
            jsonrpc_response(id, &result)
        }
        "tools/list" => {
            let mut all_tools: Vec<Value> = Vec::new();
            if skills.is_some() {
                for tool in crate::skills_mcp::Handler::tools() {
                    all_tools.push(json!({
                        "name": format!("skills__{}", tool.name),
                        "description": tool.description,
                        "inputSchema": tool.input_schema,
                    }));
                }
            }
            for (name, lease) in &matched {
                if let Ok(result) = lease.list_tools().await {
                    for tool in result.tools {
                        all_tools.push(json!({
                            "name": format!("{name}__{}", tool.name),
                            "description": tool.description,
                            "inputSchema": tool.input_schema,
                        }));
                    }
                }
            }
            let result = json!({ "tools": all_tools });
            jsonrpc_response(id, &result)
        }
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(json!({}));
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");

            // Parse prefix: "searxng__search" -> ("searxng", "search")
            let (prefix, real_name) = match tool_name.split_once("__") {
                Some((p, n)) => (p, n),
                None => {
                    return jsonrpc_error(
                        id,
                        -32602,
                        &format!("tool name must be prefixed: <server>__<tool>, got '{tool_name}'"),
                    );
                }
            };

            if prefix == "skills" {
                let Some(handler) = skills else {
                    return jsonrpc_error(
                        id,
                        -32602,
                        "no access to server 'skills' (check X-MCP-Servers header)",
                    );
                };
                let mut call = CallToolRequestParams::new(real_name.to_string());
                if let Some(arguments) = params.get("arguments").and_then(Value::as_object) {
                    call = call.with_arguments(arguments.clone());
                }
                let result = handler.call(call).await;
                return jsonrpc_response(id, &serde_json::to_value(result).unwrap());
            }

            let Some((_, lease)) = matched.iter().find(|(name, _)| name.as_str() == prefix) else {
                return jsonrpc_error(
                    id,
                    -32602,
                    &format!("no access to server '{prefix}' (check X-MCP-Servers header)"),
                );
            };
            let arguments = params.get("arguments").and_then(Value::as_object).cloned();
            let mut call_params = CallToolRequestParams::new(real_name.to_string());
            if let Some(args) = arguments {
                call_params = call_params.with_arguments(args);
            }
            match lease.call_tool(call_params).await {
                Ok(call_result) => {
                    let val = serde_json::to_value(&call_result).unwrap_or(json!({}));
                    jsonrpc_response(id, &val)
                }
                Err(e) => jsonrpc_error(id, -32603, &format!("backend call failed: {e}")),
            }
        }
        _ => jsonrpc_error(id, -32601, &format!("method not found: {method}")),
    }
}

fn jsonrpc_response(id: Option<&Value>, result: &Value) -> axum::response::Response {
    let resp = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(&Value::Null),
        "result": result,
    });
    (StatusCode::OK, Json(resp)).into_response()
}

fn jsonrpc_error(id: Option<&Value>, code: i64, message: &str) -> axum::response::Response {
    let resp = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(&Value::Null),
        "error": { "code": code, "message": message },
    });
    (StatusCode::OK, Json(resp)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    use crate::config::{McpConfig, McpServerConfig};

    fn test_state(servers: Vec<McpServerConfig>, token: Option<String>) -> McpMultiplexState {
        McpMultiplexState {
            registry: Arc::new(McpRegistry::new(
                &McpConfig {
                    servers,
                    ..Default::default()
                },
                Default::default(),
            )),
            global_token: token,
            skills: None,
        }
    }

    fn test_server(name: &str) -> McpServerConfig {
        McpServerConfig {
            name: name.to_string(),
            command: Some("echo".to_string()),
            args: vec![],
            env: Default::default(),
            url: None,
            api_key_env: None,
            token: None,
            token_env: None,
            ..Default::default()
        }
    }

    fn test_server_with_token(name: &str, token: &str) -> McpServerConfig {
        McpServerConfig {
            token: Some(token.to_string()),
            ..test_server(name)
        }
    }

    async fn send(app: axum::Router<()>, req: Request<Body>) -> (StatusCode, Value) {
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(json!({}));
        (status, body)
    }

    fn mcp_request(method: &str) -> Request<Body> {
        mcp_request_with_headers(method, &[])
    }

    fn mcp_request_with_headers(method: &str, headers: &[(&str, &str)]) -> Request<Body> {
        let mut builder = Request::builder()
            .uri("/mcp")
            .method("POST")
            .header("content-type", "application/json");
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        builder
            .body(Body::from(
                json!({"jsonrpc": "2.0", "id": 1, "method": method}).to_string(),
            ))
            .unwrap()
    }

    #[tokio::test]
    async fn initialize_returns_capabilities() {
        let state = test_state(vec![], None);
        let app = mcp_multiplex_route().with_state(state);
        let (status, body) = send(app, mcp_request("initialize")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["result"]["serverInfo"]["name"], "aiproxy");
    }

    #[tokio::test]
    async fn unknown_method_returns_error() {
        let state = test_state(vec![], None);
        let app = mcp_multiplex_route().with_state(state);
        let (status, body) = send(app, mcp_request("bogus")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("not found")
        );
    }

    #[tokio::test]
    async fn tools_list_no_servers_returns_empty() {
        let state = test_state(vec![], None);
        let app = mcp_multiplex_route().with_state(state);
        let (status, body) = send(app, mcp_request("tools/list")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["tools"], json!([]));
    }

    #[tokio::test]
    async fn x_mcp_servers_header_filters_servers() {
        let servers = vec![test_server("a"), test_server("b"), test_server("c")];
        let state = test_state(servers, None);
        let app = mcp_multiplex_route().with_state(state);
        let req = mcp_request_with_headers("tools/list", &[("x-mcp-servers", "a,c")]);
        let (status, _body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn auth_rejects_wrong_token() {
        let servers = vec![test_server_with_token("sec", "right-token")];
        let state = test_state(servers, Some("global-tok".into()));
        let app = mcp_multiplex_route().with_state(state);
        let req = mcp_request_with_headers("tools/list", &[("x-mcp-servers", "sec:wrong-token")]);
        let (status, body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["tools"], json!([]));
    }

    #[tokio::test]
    async fn auth_accepts_correct_token() {
        let servers = vec![test_server_with_token("sec", "right-token")];
        let state = test_state(servers, Some("global-tok".into()));
        let app = mcp_multiplex_route().with_state(state);
        let req = mcp_request_with_headers("tools/list", &[("x-mcp-servers", "sec:right-token")]);
        let (status, _body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn no_header_uses_auth_fallback() {
        let servers = vec![test_server_with_token("sec", "my-tok")];
        let state = test_state(servers, None);
        let app = mcp_multiplex_route().with_state(state);
        let req = mcp_request_with_headers("tools/list", &[("authorization", "Bearer my-tok")]);
        let (status, _body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn header_token_overrides_auth_header() {
        let servers = vec![test_server_with_token("sec", "header-tok")];
        let state = test_state(servers, None);
        let app = mcp_multiplex_route().with_state(state);
        let req = mcp_request_with_headers(
            "tools/list",
            &[
                ("x-mcp-servers", "sec:header-tok"),
                ("authorization", "Bearer auth-tok"),
            ],
        );
        let (status, _body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn open_server_always_included() {
        let servers = vec![test_server("open")];
        let state = test_state(servers, Some("global-tok".into()));
        let app = mcp_multiplex_route().with_state(state);
        let req = mcp_request("tools/list");
        let (status, _body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn tools_call_requires_prefix() {
        let state = test_state(vec![], None);
        let app = mcp_multiplex_route().with_state(state);
        let req = Request::builder()
            .uri("/mcp")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "no_prefix"}
                })
                .to_string(),
            ))
            .unwrap();
        let (status, body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("prefixed")
        );
    }

    #[tokio::test]
    async fn tools_call_unknown_server() {
        let state = test_state(vec![], None);
        let app = mcp_multiplex_route().with_state(state);
        let req = Request::builder()
            .uri("/mcp")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "unknown__tool"}
                })
                .to_string(),
            ))
            .unwrap();
        let (status, body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("no access")
        );
    }

    fn per_agent_server(name: &str, url: &str) -> McpServerConfig {
        serde_yaml::from_str(&format!(
            "name: {name}\nurl: \"{url}\"\nconnection_mode: per-agent\n"
        ))
        .unwrap()
    }

    fn shared_http_server(name: &str, url: &str) -> McpServerConfig {
        serde_yaml::from_str(&format!("name: {name}\nurl: \"{url}\"\n")).unwrap()
    }

    async fn counting_fixture() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf).await;
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        )
                        .await;
                });
            }
        });
        (format!("http://{addr}/mcp"), hits)
    }

    fn tools_call_request(tool: &str, headers: &[(&str, &str)]) -> Request<Body> {
        let mut builder = Request::builder()
            .uri("/mcp")
            .method("POST")
            .header("content-type", "application/json");
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        builder
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": tool}
                })
                .to_string(),
            ))
            .unwrap()
    }

    #[tokio::test]
    async fn per_agent_auth_invalid_requests_never_connect() {
        use std::sync::atomic::Ordering;
        let (url, hits) = counting_fixture().await;
        let state = test_state(
            vec![per_agent_server("workboard", &url)],
            Some("gw-token".into()),
        );
        let oversized = "a".repeat(1025);
        let cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
            (
                "missing gateway auth",
                vec![
                    ("x-mcp-servers", "workboard"),
                    ("x-mcp-upstream-token-workboard", "synthetic-device-token"),
                ],
            ),
            (
                "wrong gateway bearer",
                vec![
                    ("authorization", "Bearer wrong-token"),
                    ("x-mcp-servers", "workboard"),
                    ("x-mcp-upstream-token-workboard", "synthetic-device-token"),
                ],
            ),
            (
                "missing explicit selection",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-upstream-token-workboard", "synthetic-device-token"),
                ],
            ),
            (
                "unselected alias",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "other"),
                    ("x-mcp-upstream-token-workboard", "synthetic-device-token"),
                ],
            ),
            (
                "inline alias token",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard:gw-token"),
                    ("x-mcp-upstream-token-workboard", "synthetic-device-token"),
                ],
            ),
            (
                "missing upstream header",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard"),
                ],
            ),
            (
                "empty upstream header",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard"),
                    ("x-mcp-upstream-token-workboard", ""),
                ],
            ),
            (
                "malformed bearer prefix",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard"),
                    (
                        "x-mcp-upstream-token-workboard",
                        "Bearer synthetic-device-token",
                    ),
                ],
            ),
            (
                "comma joined values",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard"),
                    ("x-mcp-upstream-token-workboard", "synthetic-a,synthetic-b"),
                ],
            ),
            (
                "oversized header",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard"),
                    ("x-mcp-upstream-token-workboard", oversized.as_str()),
                ],
            ),
            (
                "unknown alias header",
                vec![
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard"),
                    ("x-mcp-upstream-token-other", "synthetic-device-token"),
                ],
            ),
        ];
        for (label, headers) in cases {
            let app = mcp_multiplex_route().with_state(state.clone());
            let (status, body) = send(app, mcp_request_with_headers("tools/list", &headers)).await;
            assert_eq!(status, StatusCode::OK, "{label}");
            assert_eq!(body["result"]["tools"], json!([]), "{label}");
            let app = mcp_multiplex_route().with_state(state.clone());
            let (_, body) = send(app, tools_call_request("workboard__ping", &headers)).await;
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("no access"),
                "{label}: {body}"
            );
            assert_eq!(hits.load(Ordering::SeqCst), 0, "{label}");
        }
    }

    #[tokio::test]
    async fn per_agent_auth_duplicate_case_insensitive_headers_never_connect() {
        use std::sync::atomic::Ordering;
        let (url, hits) = counting_fixture().await;
        let state = test_state(
            vec![per_agent_server("workboard", &url)],
            Some("gw-token".into()),
        );
        let headers = [
            ("authorization", "Bearer gw-token"),
            ("x-mcp-servers", "workboard"),
            ("X-MCP-Upstream-Token-Workboard", "synthetic-a"),
            ("x-mcp-upstream-token-workboard", "synthetic-b"),
        ];
        let app = mcp_multiplex_route().with_state(state.clone());
        let (status, body) = send(app, mcp_request_with_headers("tools/list", &headers)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["tools"], json!([]));
        let app = mcp_multiplex_route().with_state(state);
        let (_, body) = send(app, tools_call_request("workboard__ping", &headers)).await;
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("no access")
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn per_agent_auth_requires_nonempty_effective_gateway_token() {
        use std::sync::atomic::Ordering;
        let (url, hits) = counting_fixture().await;
        let state = test_state(vec![per_agent_server("workboard", &url)], None);
        let headers = [
            ("authorization", "Bearer anything"),
            ("x-mcp-servers", "workboard"),
            ("x-mcp-upstream-token-workboard", "synthetic-device-token"),
        ];
        let app = mcp_multiplex_route().with_state(state.clone());
        let (status, body) = send(app, mcp_request_with_headers("tools/list", &headers)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["tools"], json!([]));
        let app = mcp_multiplex_route().with_state(state);
        let (_, body) = send(app, tools_call_request("workboard__ping", &headers)).await;
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("no access")
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn per_agent_auth_alias_scoped_header_not_reused_across_aliases() {
        use std::sync::atomic::Ordering;
        let (workboard_url, workboard_hits) = counting_fixture().await;
        let (other_url, other_hits) = counting_fixture().await;
        let state = test_state(
            vec![
                per_agent_server("workboard", &workboard_url),
                per_agent_server("other", &other_url),
            ],
            Some("gw-token".into()),
        );
        let headers = [
            ("authorization", "Bearer gw-token"),
            ("x-mcp-servers", "workboard,other"),
            ("x-mcp-upstream-token-other", "synthetic-other-token"),
        ];
        let app = mcp_multiplex_route().with_state(state.clone());
        let (status, body) = send(app, mcp_request_with_headers("tools/list", &headers)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["tools"], json!([]));
        let app = mcp_multiplex_route().with_state(state);
        let (_, body) = send(app, tools_call_request("workboard__ping", &headers)).await;
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("no access")
        );
        assert_eq!(workboard_hits.load(Ordering::SeqCst), 0);
        assert!(other_hits.load(Ordering::SeqCst) > 0);
    }

    #[tokio::test]
    async fn per_agent_auth_shared_dispatch_still_works() {
        use std::sync::atomic::Ordering;
        let (shared_url, shared_hits) = counting_fixture().await;
        let (per_agent_url, per_agent_hits) = counting_fixture().await;
        let state = test_state(
            vec![
                shared_http_server("shared", &shared_url),
                per_agent_server("workboard", &per_agent_url),
            ],
            Some("gw-token".into()),
        );
        let headers = [
            ("authorization", "Bearer gw-token"),
            ("x-mcp-servers", "shared,workboard"),
            ("x-mcp-upstream-token-workboard", "synthetic-device-token"),
        ];
        let app = mcp_multiplex_route().with_state(state);
        let (status, _) = send(app, mcp_request_with_headers("tools/list", &headers)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(shared_hits.load(Ordering::SeqCst) > 0);
        assert!(per_agent_hits.load(Ordering::SeqCst) > 0);
    }

    #[tokio::test]
    async fn per_agent_auth_direct_route_and_admin_probe_cannot_take_shared_lease() {
        use std::sync::atomic::Ordering;
        let (url, hits) = counting_fixture().await;
        let state = test_state(
            vec![per_agent_server("workboard", &url)],
            Some("gw-token".into()),
        );
        let app = crate::mcp::mcp_router(
            state.registry.clone(),
            Some("gw-token".into()),
            "127.0.0.1",
            &[],
        );
        let req = Request::builder()
            .uri("/mcp/workboard")
            .method("POST")
            .header("authorization", "Bearer gw-token")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let app = crate::mcp_admin::router(state.registry.clone());
        let req = Request::builder()
            .uri("/api/mcp/servers/workboard/details")
            .method("GET")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    fn gate_headers(entries: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in entries {
            headers.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    }

    fn selected(name: &str, inline: Option<&str>) -> McpServerEntry {
        McpServerEntry {
            name: name.into(),
            token: inline.map(str::to_string),
        }
    }

    #[test]
    fn per_agent_auth_gate_authorizes_valid_request() {
        let cfg = per_agent_server("workboard", "http://127.0.0.1:3000/mcp");
        let headers = gate_headers(&[("X-MCP-Upstream-Token-Workboard", "synthetic-device-token")]);
        assert_eq!(
            authorize_server(
                &cfg,
                &selected("workboard", None),
                Some("gw-token"),
                &Some("gw-token".into()),
                &headers,
                true,
            ),
            Some(ServerAccess::PerAgent {
                upstream_token: "synthetic-device-token".into()
            })
        );
        let unknown =
            gate_headers(&[("x-mcp-upstream-token-workboard", "opaque-unknown-token-123")]);
        assert_eq!(
            authorize_server(
                &cfg,
                &selected("workboard", None),
                Some("gw-token"),
                &Some("gw-token".into()),
                &unknown,
                true,
            ),
            Some(ServerAccess::PerAgent {
                upstream_token: "opaque-unknown-token-123".into()
            }),
            "unknown well-formed tokens pass the local gate for upstream validation"
        );
    }

    #[test]
    fn per_agent_auth_gate_two_aliases_keep_tokens_separate() {
        let workboard = per_agent_server("workboard", "http://127.0.0.1:3000/mcp");
        let other = per_agent_server("other", "http://127.0.0.1:3001/mcp");
        let headers = gate_headers(&[
            ("x-mcp-upstream-token-workboard", "synthetic-workboard"),
            ("x-mcp-upstream-token-other", "synthetic-other"),
        ]);
        let global = Some("gw-token".into());
        assert_eq!(
            authorize_server(
                &workboard,
                &selected("workboard", None),
                Some("gw-token"),
                &global,
                &headers,
                true,
            ),
            Some(ServerAccess::PerAgent {
                upstream_token: "synthetic-workboard".into()
            })
        );
        assert_eq!(
            authorize_server(
                &other,
                &selected("other", None),
                Some("gw-token"),
                &global,
                &headers,
                true,
            ),
            Some(ServerAccess::PerAgent {
                upstream_token: "synthetic-other".into()
            })
        );
        let only_other = gate_headers(&[("x-mcp-upstream-token-other", "synthetic-other")]);
        assert_eq!(
            authorize_server(
                &workboard,
                &selected("workboard", None),
                Some("gw-token"),
                &global,
                &only_other,
                true,
            ),
            None
        );
    }

    #[test]
    fn per_agent_auth_gate_rejects_invalid_gateway() {
        let cfg = per_agent_server("workboard", "http://127.0.0.1:3000/mcp");
        let headers = gate_headers(&[("x-mcp-upstream-token-workboard", "synthetic-device-token")]);
        let entry = selected("workboard", None);
        assert_eq!(
            authorize_server(&cfg, &entry, Some("gw-token"), &None, &headers, true),
            None,
            "no effective gateway token must fail closed"
        );
        assert_eq!(
            authorize_server(
                &cfg,
                &entry,
                Some("gw-token"),
                &Some(String::new()),
                &headers,
                true
            ),
            None,
            "empty gateway token must fail closed"
        );
        assert_eq!(
            authorize_server(&cfg, &entry, None, &Some("gw-token".into()), &headers, true),
            None
        );
        assert_eq!(
            authorize_server(
                &cfg,
                &entry,
                Some("wrong"),
                &Some("gw-token".into()),
                &headers,
                true
            ),
            None
        );
        assert_eq!(
            authorize_server(
                &cfg,
                &entry,
                Some("gw-token"),
                &Some("gw-token".into()),
                &headers,
                false
            ),
            None,
            "explicit alias selection is required"
        );
        assert_eq!(
            authorize_server(
                &cfg,
                &selected("workboard", Some("gw-token")),
                Some("gw-token"),
                &Some("gw-token".into()),
                &headers,
                true
            ),
            None,
            "inline per-agent alias token is rejected"
        );
        assert_eq!(
            authorize_server(
                &cfg,
                &selected("workboard", Some("gw-token")),
                None,
                &Some("gw-token".into()),
                &headers,
                true
            ),
            None,
            "inline token cannot replace Authorization bearer"
        );
        let per_server_token = per_agent_server("workboard", "http://127.0.0.1:3000/mcp");
        let mut per_server_token = per_server_token;
        per_server_token.token = Some("server-gw-token".into());
        assert_eq!(
            authorize_server(
                &per_server_token,
                &entry,
                Some("server-gw-token"),
                &Some("gw-token".into()),
                &headers,
                true
            ),
            Some(ServerAccess::PerAgent {
                upstream_token: "synthetic-device-token".into()
            }),
            "effective per-server gateway token is accepted"
        );
    }

    #[test]
    fn per_agent_auth_gate_rejects_bad_upstream_headers() {
        let cfg = per_agent_server("workboard", "http://127.0.0.1:3000/mcp");
        let entry = selected("workboard", None);
        let global = Some("gw-token".into());
        let oversized = "a".repeat(1025);
        let cases: Vec<(&str, HeaderMap)> = vec![
            ("missing", gate_headers(&[])),
            (
                "empty",
                gate_headers(&[("x-mcp-upstream-token-workboard", "")]),
            ),
            (
                "bearer prefix",
                gate_headers(&[(
                    "x-mcp-upstream-token-workboard",
                    "Bearer synthetic-device-token",
                )]),
            ),
            (
                "whitespace",
                gate_headers(&[("x-mcp-upstream-token-workboard", "synthetic device token")]),
            ),
            (
                "comma joined",
                gate_headers(&[("x-mcp-upstream-token-workboard", "synthetic-a,synthetic-b")]),
            ),
            (
                "oversized",
                gate_headers(&[("x-mcp-upstream-token-workboard", oversized.as_str())]),
            ),
            (
                "duplicate same case",
                gate_headers(&[
                    ("x-mcp-upstream-token-workboard", "synthetic-a"),
                    ("x-mcp-upstream-token-workboard", "synthetic-b"),
                ]),
            ),
            (
                "duplicate case-insensitive",
                gate_headers(&[
                    ("X-MCP-Upstream-Token-Workboard", "synthetic-a"),
                    ("x-mcp-upstream-token-workboard", "synthetic-b"),
                ]),
            ),
            (
                "other alias",
                gate_headers(&[("x-mcp-upstream-token-other", "synthetic-other")]),
            ),
        ];
        for (label, headers) in cases {
            assert_eq!(
                authorize_server(&cfg, &entry, Some("gw-token"), &global, &headers, true),
                None,
                "{label}"
            );
        }
    }

    #[test]
    fn per_agent_auth_gate_shared_unchanged() {
        let open = test_server("shared");
        let headers = gate_headers(&[("x-mcp-upstream-token-workboard", "synthetic-device-token")]);
        assert_eq!(
            authorize_server(
                &open,
                &selected("shared", None),
                None,
                &None,
                &headers,
                false
            ),
            Some(ServerAccess::Shared)
        );
        let locked = test_server_with_token("shared", "server-token");
        assert_eq!(
            authorize_server(
                &locked,
                &selected("shared", Some("server-token")),
                None,
                &Some("gw-token".into()),
                &headers,
                true
            ),
            Some(ServerAccess::Shared),
            "inline shared gateway token still works"
        );
        assert_eq!(
            authorize_server(
                &locked,
                &selected("shared", None),
                Some("server-token"),
                &Some("gw-token".into()),
                &headers,
                true
            ),
            Some(ServerAccess::Shared)
        );
        assert_eq!(
            authorize_server(
                &locked,
                &selected("shared", Some("wrong")),
                Some("server-token"),
                &Some("gw-token".into()),
                &headers,
                true
            ),
            None
        );
    }
}
