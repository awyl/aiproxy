use aiproxy::{config::Config, server};
use serde_json::{Value, json};

#[tokio::test]
async fn managed_stdio_is_shared_and_stop_fences_in_flight_calls() {
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("pid");
    let barrier = dir.path().join("barrier");
    let config = Config::from_yaml(
        "bind: 127.0.0.1:0\ntoken: admin-fixture\nupstreams: [{kind: openai, models: [fixture]}]\nmcp:\n  allow_dashboard_stdio: true",
    ).unwrap();
    let (listener, app) = server::build(config, dir.path().join("aiproxy.yaml"))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let daemon = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let request = |method, path: &str| {
        client
            .request(method, format!("{base}{path}"))
            .bearer_auth("admin-fixture")
    };
    let definition = json!({
        "name":"custom", "command": env!("CARGO_BIN_EXE_echo_mcp_server"),
        "env": {"ECHO_MCP_PID": pid_path, "ECHO_MCP_BARRIER": barrier, "DO_NOT_DISPLAY": "fixture-secret"}
    });
    let servers = "/api/mcp/servers";
    let add = || {
        request(reqwest::Method::POST, servers)
            .json(&definition)
            .send()
    };
    let start = || request(reqwest::Method::POST, "/api/mcp/servers/custom/start").send();
    let rpc = |method: &str, params: Value| {
        request(reqwest::Method::POST, "/mcp")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
    };
    let listing = || rpc("tools/list", json!({}));
    assert!(add().await.unwrap().status().is_success());
    let details_path = "/api/mcp/servers/custom/details";
    assert_eq!(
        client
            .get(format!("{base}{details_path}"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        request(reqwest::Method::GET, details_path)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert!(!pid_path.exists(), "viewing details must not launch");
    assert!(
        !listing()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("custom__echo")
    );
    assert!(start().await.unwrap().status().is_success());
    let pid = std::fs::read_to_string(&pid_path).unwrap();
    let details: Value = request(reqwest::Method::GET, details_path)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(details["instructions"], "Echo backend instructions.");
    assert!(details["server"]["name"].is_string());
    assert!(details["server"]["version"].is_string());
    assert!(details["capabilities"]["tools"].is_object());
    assert_eq!(details["tools"][0]["name"], "echo");
    assert_eq!(
        details["tools"][0]["inputSchema"]["properties"]["input"]["type"],
        "string"
    );
    assert!(!details.to_string().contains("fixture-secret"));
    assert_eq!(pid, std::fs::read_to_string(&pid_path).unwrap());
    assert!(
        listing()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("custom__echo")
    );
    let direct = request(reqwest::Method::POST, "/mcp/custom")
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}
        }})).send().await.unwrap().text().await.unwrap();
    assert!(direct.contains("Echo backend instructions."), "{direct}");
    assert_eq!(pid, std::fs::read_to_string(&pid_path).unwrap());
    let status = request(reqwest::Method::GET, servers)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!status.contains("fixture-secret"));
    let active = tokio::spawn(rpc(
        "tools/call",
        json!({"name":"custom__echo","arguments":{"input":"fixture-block"}}),
    ));
    let wait = async {
        while !barrier.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), wait)
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(6),
            request(reqwest::Method::POST, "/api/mcp/servers/custom/stop").send()
        )
        .await
        .unwrap()
        .unwrap()
        .status()
        .is_success()
    );
    let interrupted = active.await.unwrap().unwrap().text().await.unwrap();
    assert!(interrupted.contains("error"));
    #[cfg(target_os = "linux")]
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "owned child still exists"
    );
    assert!(
        !listing()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("custom__echo")
    );
    assert!(
        !request(reqwest::Method::POST, "/mcp/custom")
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        request(reqwest::Method::DELETE, "/api/mcp/servers/custom")
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(add().await.unwrap().status().is_success());
    assert!(start().await.unwrap().status().is_success());
    assert_ne!(pid, std::fs::read_to_string(&pid_path).unwrap());
    assert!(
        request(reqwest::Method::DELETE, "/api/mcp/servers/custom")
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    daemon.abort();
}
