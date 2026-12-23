//! MCP hosting e2e: proxy spins up the echo stdio fixture backend and serves
//! it over streamable HTTP at /mcp/<name>; a real rmcp client connects with
//! the shared token, lists tools, and calls `echo`.

use aiproxy::config::Config;
use aiproxy::server;
use rmcp::model::*;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::json;

mod common;
use common::{FakeBackend, start_redirector};

fn echo_cfg(exe: &str) -> Config {
    let yaml = format!(
        "bind: 127.0.0.1:0\ntoken: mcp-tok\nupstreams:\n  - name: mock\n    kind: openai\n    models: [gpt-4o]\nmcp:\n  servers:\n    - name: echo\n      command: {exe}\n"
    );
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("aiproxy-mcp-{}-{}.yaml", std::process::id(), n));
    std::fs::write(&path, yaml).unwrap();
    let cfg = Config::load(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    cfg
}

#[tokio::test]
async fn stdio_backend_serves_tools_through_http() {
    let exe = env!("CARGO_BIN_EXE_echo_mcp_server");
    let cfg = echo_cfg(exe);
    let (listener, router) = server::build(cfg, std::env::temp_dir().join("aiproxy-mcp-test.yaml"))
        .await
        .expect("daemon build");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(
            format!("http://127.0.0.1:{}/mcp/echo", addr.port()), // loopback: sandbox rejects Host: 0.0.0.0
        )
        .auth_header("mcp-tok"), // reqwest adds the "Bearer " prefix
    );
    let info = ClientInfo::new(
        rmcp::model::ClientCapabilities::default(),
        Implementation::new("mcp-test-client", "0.0.1"),
    );
    let mut client = rmcp::serve_client(info, transport)
        .await
        .expect("mcp client connect");

    assert_eq!(
        client
            .peer_info()
            .expect("peer info")
            .instructions
            .as_deref(),
        Some("Echo backend instructions.")
    );

    let tools = client.list_tools(None).await.expect("list_tools");
    let names: Vec<&str> = tools.tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(names.contains(&"echo"));

    let call_result = client
        .call_tool(
            rmcp::model::CallToolRequestParams::new("echo").with_arguments(
                json!({"input": "hello world"})
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
        )
        .await
        .expect("call_tool");
    let text: String = call_result
        .content
        .iter()
        .filter_map(|c| match c {
            rmcp::model::ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("hello world"), "echoed text: {text}");

    client.close().await.ok();
    handle.abort();
}

/// Multiplexer e2e: the shared /mcp endpoint lists prefixed tools and routes
/// calls through the same cached backend as /mcp/<name>.
#[tokio::test]
async fn multiplexer_lists_and_calls_through_shared_backend() {
    let exe = env!("CARGO_BIN_EXE_echo_mcp_server");
    let cfg = echo_cfg(exe);
    let (listener, router) = server::build(cfg, std::env::temp_dir().join("aiproxy-mcp-test.yaml"))
        .await
        .expect("daemon build");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{}/mcp", addr.port());

    let initialize: serde_json::Value = client
        .post(&url)
        .header("authorization", "Bearer mcp-tok")
        .json(&json!({"jsonrpc": "2.0", "id": 0, "method": "initialize"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let instructions = initialize["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("## skills\nUse list_skills"));
    assert!(instructions.ends_with("## echo\nEcho backend instructions."));

    // tools/list → prefixed tool names
    let list: serde_json::Value = client
        .post(&url)
        .header("authorization", "Bearer mcp-tok")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .expect("tools/list send")
        .json()
        .await
        .expect("tools/list json");
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"echo__echo"), "prefixed tools: {names:?}");
    assert!(
        names.contains(&"skills__list_skills"),
        "built-in tools: {names:?}"
    );

    // tools/call → routed to the echo backend
    let call: serde_json::Value = client
        .post(&url)
        .header("authorization", "Bearer mcp-tok")
        .json(&json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "echo__echo", "arguments": {"input": "via-multiplexer"}}
        }))
        .send()
        .await
        .expect("tools/call send")
        .json()
        .await
        .expect("tools/call json");
    let text = call.to_string();
    assert!(text.contains("via-multiplexer"), "echoed text: {text}");

    handle.abort();
}

#[tokio::test]
async fn initialize_groups_only_selected_authorized_backend_instructions() {
    let mut cfg = echo_cfg(env!("CARGO_BIN_EXE_echo_mcp_server"));
    let mut second = cfg.mcp.servers[0].clone();
    second.name = "second".into();
    second.token = Some("second-tok".into());
    second.env.insert(
        "ECHO_MCP_INSTRUCTIONS".into(),
        "Second instructions.".into(),
    );
    let mut silent = second.clone();
    silent.name = "silent".into();
    silent
        .env
        .insert("ECHO_MCP_INSTRUCTIONS".into(), String::new());
    cfg.mcp.servers.extend([second, silent]);
    let (listener, router) = server::build(cfg, std::env::temp_dir().join("aiproxy-mcp-test.yaml"))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/mcp");
    for (selection, expected) in [
        (
            "echo,second:second-tok",
            Some("## echo\nEcho backend instructions.\n\n## second\nSecond instructions."),
        ),
        ("second:second-tok", Some("## second\nSecond instructions.")),
        ("second:wrong", None),
        ("silent:second-tok", None),
    ] {
        let body: serde_json::Value = client
            .post(&url)
            .header("authorization", "Bearer mcp-tok")
            .header("x-mcp-servers", selection)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["result"]["instructions"].as_str(), expected, "{body}");
        if expected.is_none() {
            assert!(body["result"].get("instructions").is_none(), "{body}");
        }
    }
    // A per-server cold initialize with no instructions must omit the field too.
    let mut peer = rmcp::serve_client(
        ClientInfo::new(
            ClientCapabilities::default(),
            Implementation::new("test", "0"),
        ),
        StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(format!("http://{addr}/mcp/silent"))
                .auth_header("second-tok"),
        ),
    )
    .await
    .unwrap();
    assert!(peer.peer_info().unwrap().instructions.is_none());
    peer.close().await.ok();
    handle.abort();
}

fn per_agent_gateway_cfg(servers: &str) -> Config {
    Config::from_yaml(&format!(
        "bind: 127.0.0.1:0\ntoken: gw-token\nupstreams:\n  - {{ name: mock, kind: openai, models: [gpt-4o] }}\nmcp:\n  servers:\n{servers}"
    ))
    .unwrap()
}

fn per_agent_yaml(name: &str, url: &str) -> String {
    format!("    - name: {name}\n      url: \"{url}\"\n      connection_mode: per-agent\n")
}

struct Gateway {
    url: String,
    handle: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_gateway(cfg: Config) -> Gateway {
    let dir = tempfile::tempdir().unwrap();
    let (listener, router) = server::build(cfg, dir.path().join("aiproxy.yaml"))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Gateway {
        url: format!("http://{addr}/mcp"),
        handle,
        _dir: dir,
    }
}

async fn post_rpc(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, &str)],
    body: serde_json::Value,
) -> serde_json::Value {
    let mut req = client.post(url).json(&body);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    req.send().await.unwrap().json().await.unwrap()
}

fn gateway_headers<'a>(
    selection: &'a str,
    token_header: &'a str,
    token: &'a str,
) -> Vec<(&'a str, &'a str)> {
    vec![
        ("authorization", "Bearer gw-token"),
        ("x-mcp-servers", selection),
        (token_header, token),
    ]
}

fn rpc_body(method: &str) -> serde_json::Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": method})
}

fn rpc_call(tool: &str, input: &str) -> serde_json::Value {
    json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": tool, "arguments": {"input": input}}
    })
}

fn tool_names(body: &serde_json::Value) -> Vec<String> {
    body["result"]["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn wb_session(records: &[common::Recorded], token: &str, method: &str) -> Option<String> {
    records
        .iter()
        .find(|record| record.token.as_deref() == Some(token) && record.method == method)
        .and_then(|record| record.session.clone())
}

fn assert_shared_untouched(shared: &FakeBackend, secrets: &[&str]) {
    let records = shared.requests();
    assert!(!records.is_empty());
    for record in &records {
        assert_eq!(record.token, None, "{record:?}");
        assert_eq!(record.auth, None, "{record:?}");
        for secret in secrets {
            assert!(!record.body.contains(secret), "shared body leaked {secret}");
        }
    }
}

#[tokio::test]
async fn per_agent_backend_isolates_sessions_credentials_and_aliases() {
    let workboard = FakeBackend::start("Workboard instructions.").await;
    workboard.allow("synthetic-workboard-a");
    workboard.allow("synthetic-workboard-b");
    let other = FakeBackend::start("Other instructions.").await;
    other.allow("synthetic-other");
    let shared = FakeBackend::start("Shared instructions.").await;
    shared.allow_anonymous();
    let redirect_target = FakeBackend::start("Redirect target").await;
    redirect_target.allow("synthetic-redirect");
    let redirector = start_redirector(redirect_target.url.clone()).await;

    let shared_yaml = format!("    - name: shared\n      url: \"{}\"\n", shared.url);
    let servers = format!(
        "{}{}{}{}",
        per_agent_yaml("workboard", &workboard.url),
        per_agent_yaml("other", &other.url),
        shared_yaml,
        per_agent_yaml("redirect", &redirector.url),
    );
    let gateway = start_gateway(per_agent_gateway_cfg(&servers)).await;
    let client = reqwest::Client::new();
    let headers = [
        ("authorization", "Bearer gw-token"),
        ("x-mcp-servers", "workboard,other,shared,redirect"),
        ("x-mcp-upstream-token-workboard", "synthetic-workboard-a"),
        ("x-mcp-upstream-token-other", "synthetic-other"),
        ("x-mcp-upstream-token-redirect", "synthetic-redirect"),
    ];
    let body = post_rpc(&client, &gateway.url, &headers, rpc_body("tools/list")).await;
    let names = tool_names(&body);
    assert!(names.contains(&"workboard__echo".into()), "{body}");
    assert!(names.contains(&"other__echo".into()), "{body}");
    assert!(names.contains(&"shared__echo".into()), "{body}");
    assert!(
        names.iter().all(|name| !name.starts_with("redirect__")),
        "{body}"
    );

    let wb_requests = workboard.requests();
    assert!(
        wb_requests
            .iter()
            .all(|record| record.token.as_deref() == Some("synthetic-workboard-a")),
        "workboard got another credential: {wb_requests:?}"
    );
    assert!(
        other.requests().iter().all(|record| {
            record.token.as_deref() == Some("synthetic-other")
                && !record.body.contains("synthetic-workboard-a")
        }),
        "other got another credential"
    );
    assert_shared_untouched(
        &shared,
        &[
            "synthetic-workboard-a",
            "synthetic-workboard-b",
            "synthetic-other",
            "synthetic-redirect",
        ],
    );
    assert!(
        redirect_target.requests().is_empty(),
        "redirect target received a request"
    );
    assert!(redirector.hits.load(std::sync::atomic::Ordering::SeqCst) > 0);

    let headers_a = gateway_headers(
        "workboard",
        "x-mcp-upstream-token-workboard",
        "synthetic-workboard-a",
    );
    post_rpc(&client, &gateway.url, &headers_a, rpc_body("tools/list")).await;
    let call_a = post_rpc(
        &client,
        &gateway.url,
        &headers_a,
        rpc_call("workboard__echo", "from-a"),
    )
    .await;
    assert!(call_a.to_string().contains("fake:echo:from-a"), "{call_a}");
    let headers_b = gateway_headers(
        "workboard",
        "x-mcp-upstream-token-workboard",
        "synthetic-workboard-b",
    );
    let list_b = post_rpc(&client, &gateway.url, &headers_b, rpc_body("tools/list")).await;
    assert!(tool_names(&list_b).contains(&"workboard__echo".into()));
    let call_b = post_rpc(
        &client,
        &gateway.url,
        &headers_b,
        rpc_call("workboard__echo", "from-b"),
    )
    .await;
    assert!(call_b.to_string().contains("fake:echo:from-b"), "{call_b}");

    let wb_requests = workboard.requests();
    let session_a = wb_session(&wb_requests, "synthetic-workboard-a", "tools/list").unwrap();
    let session_b = wb_session(&wb_requests, "synthetic-workboard-b", "tools/list").unwrap();
    assert_ne!(session_a, session_b);
    let a_lists: Vec<_> = wb_requests
        .iter()
        .filter(|record| {
            record.token.as_deref() == Some("synthetic-workboard-a")
                && record.method == "tools/list"
        })
        .collect();
    assert!(a_lists.len() >= 2);
    assert!(
        a_lists
            .iter()
            .all(|record| record.session.as_deref() == Some(session_a.as_str())),
        "A1 != A2"
    );
    let a_calls: Vec<_> = wb_requests
        .iter()
        .filter(|record| {
            record.token.as_deref() == Some("synthetic-workboard-a")
                && record.method == "tools/call"
        })
        .collect();
    assert!(!a_calls.is_empty());
    assert!(
        a_calls
            .iter()
            .all(|record| record.session.as_deref() == Some(session_a.as_str()))
    );
    for record in &wb_requests {
        let expected = match record.token.as_deref() {
            Some("synthetic-workboard-a") => Some("Bearer synthetic-workboard-a"),
            Some("synthetic-workboard-b") => Some("Bearer synthetic-workboard-b"),
            _ => None,
        };
        assert_eq!(record.auth.as_deref(), expected, "{record:?}");
    }
    assert_eq!(workboard.init_count("synthetic-workboard-a"), 1);
    assert_eq!(workboard.init_count("synthetic-workboard-b"), 1);
}

#[tokio::test]
async fn per_agent_backend_concurrent_first_use_initializes_once() {
    let workboard = FakeBackend::start("Workboard instructions.").await;
    workboard.allow("synthetic-concurrent-a");
    workboard.allow("synthetic-concurrent-b");
    workboard.set_init_delay(80);
    let servers = per_agent_yaml("workboard", &workboard.url);
    let gateway = start_gateway(per_agent_gateway_cfg(&servers)).await;
    let client = reqwest::Client::new();
    let mut tasks = Vec::new();
    for token in ["synthetic-concurrent-a", "synthetic-concurrent-b"] {
        for _ in 0..6 {
            let client = client.clone();
            let url = gateway.url.clone();
            let token = token.to_string();
            tasks.push(tokio::spawn(async move {
                let headers = [
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard"),
                    ("x-mcp-upstream-token-workboard", token.as_str()),
                ];
                post_rpc(&client, &url, &headers, rpc_body("tools/list")).await
            }));
        }
    }
    let responses = futures::future::join_all(tasks).await;
    for response in responses {
        let body = response.unwrap();
        assert!(
            tool_names(&body).contains(&"workboard__echo".into()),
            "{body}"
        );
    }
    assert_eq!(workboard.init_count("synthetic-concurrent-a"), 1);
    assert_eq!(workboard.init_count("synthetic-concurrent-b"), 1);
    let records = workboard.requests();
    let session_a = wb_session(&records, "synthetic-concurrent-a", "tools/list").unwrap();
    let session_b = wb_session(&records, "synthetic-concurrent-b", "tools/list").unwrap();
    assert_ne!(session_a, session_b);
    for record in records
        .iter()
        .filter(|record| record.method == "tools/list")
    {
        let expected = if record.token.as_deref() == Some("synthetic-concurrent-a") {
            &session_a
        } else {
            &session_b
        };
        assert_eq!(record.session.as_ref(), Some(expected), "{record:?}");
    }
}

#[tokio::test]
async fn per_agent_backend_keeps_session_after_server_refuses_call() {
    let workboard = FakeBackend::start("Workboard instructions.").await;
    workboard.allow("synthetic-a");
    let gateway = start_gateway(per_agent_gateway_cfg(&per_agent_yaml(
        "workboard",
        &workboard.url,
    )))
    .await;
    let client = reqwest::Client::new();
    let headers = gateway_headers("workboard", "x-mcp-upstream-token-workboard", "synthetic-a");

    let refused = post_rpc(
        &client,
        &gateway.url,
        &headers,
        rpc_call("workboard__refused", ""),
    )
    .await;
    assert!(refused.get("error").is_some(), "{refused}");
    let next = post_rpc(
        &client,
        &gateway.url,
        &headers,
        rpc_call("workboard__echo", "after-refusal"),
    )
    .await;
    assert!(
        next.to_string().contains("fake:echo:after-refusal"),
        "{next}"
    );

    let calls: Vec<_> = workboard
        .requests()
        .into_iter()
        .filter(|record| record.method == "tools/call")
        .collect();
    assert_eq!(calls.len(), 2, "refused call was replayed: {calls:?}");
    assert_eq!(calls[0].session, calls[1].session);
    assert_eq!(workboard.init_count("synthetic-a"), 1);
}

#[tokio::test]
async fn per_agent_backend_revocation_expiry_and_replacement_token() {
    let workboard = FakeBackend::start("Workboard instructions.").await;
    workboard.allow("synthetic-revoke-a");
    workboard.allow("synthetic-healthy-b");
    let shared = FakeBackend::start("Shared instructions.").await;
    shared.allow_anonymous();
    let shared_yaml = format!("    - name: shared\n      url: \"{}\"\n", shared.url);
    let servers = format!(
        "{}{}",
        per_agent_yaml("workboard", &workboard.url),
        shared_yaml
    );
    let gateway = start_gateway(per_agent_gateway_cfg(&servers)).await;
    let client = reqwest::Client::new();
    let headers_a = gateway_headers(
        "workboard,shared",
        "x-mcp-upstream-token-workboard",
        "synthetic-revoke-a",
    );
    let headers_b = gateway_headers(
        "workboard,shared",
        "x-mcp-upstream-token-workboard",
        "synthetic-healthy-b",
    );
    let init_a = post_rpc(&client, &gateway.url, &headers_a, rpc_body("initialize")).await;
    assert!(
        init_a["result"]["instructions"]
            .as_str()
            .unwrap_or("")
            .contains("Workboard instructions."),
        "{init_a}"
    );
    let list_b = post_rpc(&client, &gateway.url, &headers_b, rpc_body("tools/list")).await;
    assert!(tool_names(&list_b).contains(&"workboard__echo".into()));
    assert!(tool_names(&list_b).contains(&"shared__echo".into()));
    let records = workboard.requests();
    let session_b = wb_session(&records, "synthetic-healthy-b", "tools/list").unwrap();

    workboard.revoke("synthetic-revoke-a");
    workboard.clear_requests();
    let warm = post_rpc(&client, &gateway.url, &headers_a, rpc_body("initialize")).await;
    assert!(
        !warm.to_string().contains("Workboard instructions."),
        "revoked token saw cached metadata: {warm}"
    );
    assert!(
        workboard.requests().iter().any(|record| {
            record.token.as_deref() == Some("synthetic-revoke-a") && record.method == "tools/list"
        }),
        "warm initialize did not revalidate upstream"
    );
    let revoked_list = post_rpc(&client, &gateway.url, &headers_a, rpc_body("tools/list")).await;
    assert!(!tool_names(&revoked_list).contains(&"workboard__echo".into()));
    assert!(tool_names(&revoked_list).contains(&"shared__echo".into()));
    let revoked_call = post_rpc(
        &client,
        &gateway.url,
        &headers_a,
        rpc_call("workboard__echo", "revoked"),
    )
    .await;
    assert!(revoked_call.get("error").is_some(), "{revoked_call}");
    assert!(!revoked_call.to_string().contains("synthetic-revoke-a"));
    let shared_after_revoke = post_rpc(
        &client,
        &gateway.url,
        &headers_a,
        rpc_call("shared__echo", "after-revoke"),
    )
    .await;
    assert!(
        shared_after_revoke
            .to_string()
            .contains("fake:echo:after-revoke"),
        "{shared_after_revoke}"
    );

    workboard.clear_requests();
    let healthy_list = post_rpc(&client, &gateway.url, &headers_b, rpc_body("tools/list")).await;
    assert!(tool_names(&healthy_list).contains(&"workboard__echo".into()));
    assert_eq!(
        wb_session(&workboard.requests(), "synthetic-healthy-b", "tools/list").as_deref(),
        Some(session_b.as_str()),
        "healthy B session changed"
    );
    assert_eq!(workboard.init_count("synthetic-healthy-b"), 1);

    workboard.expire_session(&session_b);
    workboard.clear_requests();
    let expired_call = post_rpc(
        &client,
        &gateway.url,
        &headers_b,
        rpc_call("workboard__echo", "expired"),
    )
    .await;
    assert!(expired_call.get("error").is_some(), "{expired_call}");
    let after_expire = workboard.requests();
    assert_eq!(
        after_expire
            .iter()
            .filter(|record| record.method == "tools/call")
            .count(),
        1,
        "expired call was replayed: {after_expire:?}"
    );
    assert!(
        after_expire
            .iter()
            .all(|record| record.method != "initialize"),
        "expired session auto-reinitialized: {after_expire:?}"
    );

    workboard.clear_requests();
    let recovered = post_rpc(&client, &gateway.url, &headers_b, rpc_body("tools/list")).await;
    assert!(tool_names(&recovered).contains(&"workboard__echo".into()));
    let records = workboard.requests();
    let new_session_b = wb_session(&records, "synthetic-healthy-b", "tools/list").unwrap();
    assert_ne!(new_session_b, session_b);
    assert_eq!(workboard.init_count("synthetic-healthy-b"), 2);

    // Enroll Charlie while the same gateway keeps running.
    workboard.allow("synthetic-replacement-c");
    let headers_c = gateway_headers(
        "workboard,shared",
        "x-mcp-upstream-token-workboard",
        "synthetic-replacement-c",
    );
    let list_c = post_rpc(&client, &gateway.url, &headers_c, rpc_body("tools/list")).await;
    assert!(tool_names(&list_c).contains(&"workboard__echo".into()));
    assert!(tool_names(&list_c).contains(&"shared__echo".into()));
    let records = workboard.requests();
    let session_c = wb_session(&records, "synthetic-replacement-c", "tools/list").unwrap();
    assert_ne!(session_c, new_session_b);
    assert!(records.iter().any(|record| {
        record.token.as_deref() == Some("synthetic-replacement-c")
            && record.auth.as_deref() == Some("Bearer synthetic-replacement-c")
    }));

    workboard.clear_requests();
    let mismatched = [
        ("authorization", "Bearer gw-token"),
        ("x-mcp-servers", "workboard"),
        ("x-mcp-upstream-token-workboard", "synthetic-replacement-c"),
        ("mcp-session-id", "downstream-bogus-session"),
    ];
    let list_c_mismatch =
        post_rpc(&client, &gateway.url, &mismatched, rpc_body("tools/list")).await;
    assert!(tool_names(&list_c_mismatch).contains(&"workboard__echo".into()));
    let records = workboard.requests();
    let record = records
        .iter()
        .find(|record| record.method == "tools/list")
        .unwrap();
    assert_eq!(record.token.as_deref(), Some("synthetic-replacement-c"));
    assert_eq!(record.session.as_deref(), Some(session_c.as_str()));
    assert_eq!(
        record.auth.as_deref(),
        Some("Bearer synthetic-replacement-c")
    );

    // Restart the gateway: revoked Alpha stays denied; Bravo and Charlie get fresh sessions.
    workboard.clear_requests();
    drop(gateway);
    let gateway = start_gateway(per_agent_gateway_cfg(&servers)).await;
    let revoked_after_restart =
        post_rpc(&client, &gateway.url, &headers_a, rpc_body("tools/list")).await;
    assert!(
        !tool_names(&revoked_after_restart).contains(&"workboard__echo".into()),
        "{revoked_after_restart}"
    );
    assert!(tool_names(&revoked_after_restart).contains(&"shared__echo".into()));
    assert!(
        !revoked_after_restart
            .to_string()
            .contains("synthetic-revoke-a")
    );
    let revoked_call_after_restart = post_rpc(
        &client,
        &gateway.url,
        &headers_a,
        rpc_call("workboard__echo", "revoked-after-restart"),
    )
    .await;
    assert!(
        revoked_call_after_restart.get("error").is_some(),
        "{revoked_call_after_restart}"
    );
    assert!(
        !revoked_call_after_restart
            .to_string()
            .contains("synthetic-revoke-a")
    );

    workboard.clear_requests();
    let restarted_b = post_rpc(&client, &gateway.url, &headers_b, rpc_body("tools/list")).await;
    assert!(tool_names(&restarted_b).contains(&"workboard__echo".into()));
    assert!(tool_names(&restarted_b).contains(&"shared__echo".into()));
    let restarted_c = post_rpc(&client, &gateway.url, &headers_c, rpc_body("tools/list")).await;
    assert!(tool_names(&restarted_c).contains(&"workboard__echo".into()));
    assert!(tool_names(&restarted_c).contains(&"shared__echo".into()));
    let records = workboard.requests();
    let restarted_session_b = wb_session(&records, "synthetic-healthy-b", "tools/list").unwrap();
    let restarted_session_c =
        wb_session(&records, "synthetic-replacement-c", "tools/list").unwrap();
    assert_ne!(
        restarted_session_b, new_session_b,
        "B session survived restart"
    );
    assert_ne!(restarted_session_c, session_c, "C session survived restart");
    assert_ne!(restarted_session_b, restarted_session_c);
    assert_eq!(workboard.init_count("synthetic-healthy-b"), 3);
    assert_eq!(workboard.init_count("synthetic-replacement-c"), 2);
    assert_eq!(workboard.init_count("synthetic-revoke-a"), 1);
    for record in &records {
        let expected = match record.token.as_deref() {
            Some("synthetic-healthy-b") => Some("Bearer synthetic-healthy-b"),
            Some("synthetic-replacement-c") => Some("Bearer synthetic-replacement-c"),
            _ => None,
        };
        assert_eq!(record.auth.as_deref(), expected, "{record:?}");
    }
    assert_shared_untouched(
        &shared,
        &[
            "synthetic-revoke-a",
            "synthetic-healthy-b",
            "synthetic-replacement-c",
        ],
    );
}

#[tokio::test]
async fn per_agent_backend_bounds_and_invalid_token_cleanup() {
    const MAX_SLOTS: usize = aiproxy::mcp_multiplexer::PER_AGENT_MAX_SLOTS;
    let workboard = FakeBackend::start("Workboard instructions.").await;
    let servers = per_agent_yaml("workboard", &workboard.url);
    let gateway = start_gateway(per_agent_gateway_cfg(&servers)).await;
    let client = reqwest::Client::new();

    for wave in 0..2 {
        let mut invalid_tasks = Vec::new();
        for i in 0..20 {
            let index = wave * 20 + i;
            let client = client.clone();
            let url = gateway.url.clone();
            let token = format!("synthetic-invalid-{index}");
            invalid_tasks.push(tokio::spawn(async move {
                let headers = [
                    ("authorization", "Bearer gw-token"),
                    ("x-mcp-servers", "workboard"),
                    ("x-mcp-upstream-token-workboard", token.as_str()),
                ];
                let body = post_rpc(&client, &url, &headers, rpc_body("tools/list")).await;
                (token, body)
            }));
        }
        for result in futures::future::join_all(invalid_tasks).await {
            let (token, body) = result.unwrap();
            assert!(tool_names(&body).is_empty(), "{body}");
            assert!(!body.to_string().contains(&token));
        }
    }
    let invalid_requests = workboard.requests();
    for i in 0..40 {
        let token = format!("synthetic-invalid-{i}");
        assert_eq!(
            invalid_requests
                .iter()
                .filter(|record| {
                    record.token.as_deref() == Some(token.as_str()) && record.method == "initialize"
                })
                .count(),
            1,
            "invalid token {i} initialized more than once"
        );
    }

    workboard.allow("synthetic-valid-after-flood");
    let headers = gateway_headers(
        "workboard",
        "x-mcp-upstream-token-workboard",
        "synthetic-valid-after-flood",
    );
    let valid = post_rpc(&client, &gateway.url, &headers, rpc_body("tools/list")).await;
    assert!(tool_names(&valid).contains(&"workboard__echo".into()));

    drop(gateway);
    let gateway = start_gateway(per_agent_gateway_cfg(&servers)).await;
    let tokens: Vec<String> = (0..MAX_SLOTS)
        .map(|i| format!("synthetic-cap-{i}"))
        .collect();
    for token in &tokens {
        workboard.allow(token);
        let headers = [
            ("authorization", "Bearer gw-token"),
            ("x-mcp-servers", "workboard"),
            ("x-mcp-upstream-token-workboard", token.as_str()),
        ];
        let body = post_rpc(&client, &gateway.url, &headers, rpc_body("tools/list")).await;
        assert!(tool_names(&body).contains(&"workboard__echo".into()));
    }
    let old_session_0 =
        wb_session(&workboard.requests(), tokens[0].as_str(), "tools/list").unwrap();
    workboard.allow("synthetic-cap-32");
    workboard.clear_requests();
    let newest = [
        ("authorization", "Bearer gw-token"),
        ("x-mcp-servers", "workboard"),
        ("x-mcp-upstream-token-workboard", "synthetic-cap-32"),
    ];
    let newest_body = post_rpc(&client, &gateway.url, &newest, rpc_body("tools/list")).await;
    assert!(tool_names(&newest_body).contains(&"workboard__echo".into()));
    assert!(workboard.requests().iter().any(|record| {
        record.token.as_deref() == Some("synthetic-cap-32") && record.method == "initialize"
    }));
    assert_eq!(workboard.init_count(tokens[0].as_str()), 1);
    workboard.clear_requests();
    let reclaimed = [
        ("authorization", "Bearer gw-token"),
        ("x-mcp-servers", "workboard"),
        ("x-mcp-upstream-token-workboard", tokens[0].as_str()),
    ];
    let reclaimed_body = post_rpc(&client, &gateway.url, &reclaimed, rpc_body("tools/list")).await;
    assert!(tool_names(&reclaimed_body).contains(&"workboard__echo".into()));
    assert_eq!(workboard.init_count(tokens[0].as_str()), 2);
    let new_session_0 =
        wb_session(&workboard.requests(), tokens[0].as_str(), "tools/list").unwrap();
    assert_ne!(new_session_0, old_session_0);

    drop(gateway);
    let workboard = FakeBackend::start("Workboard instructions.").await;
    let servers = per_agent_yaml("workboard", &workboard.url);
    let gateway = start_gateway(per_agent_gateway_cfg(&servers)).await;
    let busy_tokens: Vec<String> = (0..MAX_SLOTS)
        .map(|i| format!("synthetic-busy-{i}"))
        .collect();
    for token in &busy_tokens {
        workboard.allow(token);
        let headers = [
            ("authorization", "Bearer gw-token"),
            ("x-mcp-servers", "workboard"),
            ("x-mcp-upstream-token-workboard", token.as_str()),
        ];
        let body = post_rpc(&client, &gateway.url, &headers, rpc_body("tools/list")).await;
        assert!(tool_names(&body).contains(&"workboard__echo".into()));
    }
    workboard.block_all_tools();
    let mut blocked_tasks = Vec::new();
    for token in &busy_tokens {
        let client = client.clone();
        let url = gateway.url.clone();
        let token = token.clone();
        blocked_tasks.push(tokio::spawn(async move {
            let headers = [
                ("authorization", "Bearer gw-token"),
                ("x-mcp-servers", "workboard"),
                ("x-mcp-upstream-token-workboard", token.as_str()),
            ];
            post_rpc(
                &client,
                &url,
                &headers,
                rpc_call("workboard__blocked", "busy"),
            )
            .await
        }));
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        workboard.wait_block_count(MAX_SLOTS),
    )
    .await
    .expect("all slots did not become busy");
    assert_eq!(workboard.block_started_count(), MAX_SLOTS);
    workboard.allow("synthetic-busy-33");
    workboard.clear_requests();
    let rejected = [
        ("authorization", "Bearer gw-token"),
        ("x-mcp-servers", "workboard"),
        ("x-mcp-upstream-token-workboard", "synthetic-busy-33"),
    ];
    let rejected_body = post_rpc(&client, &gateway.url, &rejected, rpc_body("tools/list")).await;
    assert!(!tool_names(&rejected_body).contains(&"workboard__echo".into()));
    assert!(
        workboard.requests().is_empty(),
        "capacity rejection contacted upstream"
    );
    workboard.release_block();
    for task in blocked_tasks {
        let body = tokio::time::timeout(std::time::Duration::from_secs(10), task)
            .await
            .expect("blocked call did not finish")
            .unwrap();
        assert!(body.to_string().contains("fake:blocked"), "{body}");
    }
    let after = post_rpc(&client, &gateway.url, &rejected, rpc_body("tools/list")).await;
    assert!(tool_names(&after).contains(&"workboard__echo".into()));
}
