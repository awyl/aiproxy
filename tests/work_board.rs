use aiproxy::{config::Config, server};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::time::{Duration, sleep, timeout};
use tower::ServiceExt;

fn yaml(extra: &str) -> String {
    format!(
        "bind: 127.0.0.1:0\ntoken: global-fixture\nupstreams: [{{kind: openai, models: [fixture]}}]\n{extra}"
    )
}

async fn login(client: &reqwest::Client, base: &str) -> String {
    let response = client
        .post(format!("{base}/dashboard/login"))
        .header("origin", base)
        .header("content-type", "application/x-www-form-urlencoded")
        .body("password=global-fixture&next=%2Fwork-board")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    response
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

async fn rpc(
    client: &reqwest::Client,
    base: &str,
    token: Option<&str>,
    id: u64,
    method: &str,
    params: Value,
) -> reqwest::Response {
    let mut request = client
        .post(format!("{base}/mcp/work-board"))
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request.send().await.unwrap()
}

async fn text_result(response: reqwest::Response) -> Value {
    let body: Value = response.json().await.unwrap();
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn disabled_board_does_not_open_state_or_route() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_yaml(&yaml(
        "work_board:\n  enabled: false\n  state_path: disabled-board.json\n",
    ))
    .unwrap();
    let (_, app) = server::build(config, dir.path().join("aiproxy.yaml"))
        .await
        .unwrap();
    let response = app
        .oneshot(
            Request::builder()
                .uri("/work-board")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    assert!(!dir.path().join("disabled-board.json.lock").exists());
}

#[tokio::test]
async fn dashboard_sidebar_links_work_board_only_when_enabled() {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for enabled in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::from_yaml(&yaml(&format!(
            "work_board:\n  enabled: {enabled}\n  state_path: board.json\n"
        )))
        .unwrap();
        let (listener, app) = server::build(config, dir.path().join("aiproxy.yaml"))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let daemon = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cookie = login(&client, &base).await;
        for path in [
            "/usage",
            "/models",
            "/aliases",
            "/setup",
            "/skills",
            "/mcp",
            "/connected",
        ] {
            let response = client
                .get(format!("{base}{path}"))
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200, "{path}");
            let html = response.text().await.unwrap();
            assert_eq!(html.contains(r#"href="/work-board""#), enabled, "{path}");
        }
        daemon.abort();
    }
}

#[tokio::test]
async fn board_dashboard_presence_mcp_and_restart_share_state() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("aiproxy.yaml");
    let config = Config::from_yaml(&yaml(
        "work_board:\n  enabled: true\n  state_path: board.json\n",
    ))
    .unwrap();
    let (listener, app) = server::build(config, config_path.clone()).await.unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let daemon = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    assert_eq!(
        client
            .get(format!("{base}/work-board"))
            .send()
            .await
            .unwrap()
            .status(),
        303
    );
    assert_eq!(
        client
            .get(format!("{base}/work-board"))
            .send()
            .await
            .unwrap()
            .headers()["location"],
        "/dashboard/login?next=%2Fwork-board"
    );
    let cookie = login(&client, &base).await;
    let page = client
        .get(format!("{base}/work-board"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    let html = page.text().await.unwrap();
    assert!(!html.contains(r#"type="password""#));
    assert!(html.contains("/api/work-board"));
    let reserved = client
        .post(format!("{base}/api/mcp/servers"))
        .header("cookie", &cookie)
        .header("origin", &base)
        .json(&json!({"name":"work-board","url":"http://127.0.0.1:9/mcp"}))
        .send()
        .await
        .unwrap();
    assert_eq!(reserved.status(), 409);

    let aggregate: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth("global-fixture")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!aggregate.to_string().contains("list_ready_work"));

    let cross_origin = client
        .post(format!("{base}/api/work-board/cards"))
        .header("cookie", &cookie)
        .header("origin", "https://other.test")
        .json(&json!({"project":"inventory","title":"Count monitors"}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), 403);
    assert_eq!(
        client
            .get(format!("{base}/api/work-board/cards"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    let heartbeat = client
        .post(format!("{base}/v1/presence"))
        .bearer_auth("global-fixture")
        .json(&json!({"id":"pi-a","project":"inventory","label":"Pi A"}))
        .send()
        .await
        .unwrap();
    assert_eq!(heartbeat.status(), 204);
    let invalid_presence = client
        .post(format!("{base}/v1/presence"))
        .bearer_auth("global-fixture")
        .json(&json!({"id":"pi-b","project":"-bad","label":"Pi B"}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_presence.status(), 204);
    let projects: Value = client
        .get(format!("{base}/api/work-board/projects"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(projects["names"], json!(["inventory"]));

    let unknown = client
        .post(format!("{base}/api/work-board/cards"))
        .header("cookie", &cookie)
        .header("origin", &base)
        .json(&json!({"project":"unknown","title":"Should reject"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 400);

    let card: Value = client
        .post(format!("{base}/api/work-board/cards"))
        .header("cookie", &cookie)
        .header("origin", &base)
        .json(&json!({"project":"inventory","title":"Count monitors"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(card["id"], 1);
    assert_eq!(
        client
            .post(format!("{base}/api/work-board/cards/1/ready"))
            .header("cookie", &cookie)
            .header("origin", &base)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let initialize = rpc(
        &client,
        &base,
        Some("global-fixture"),
        1,
        "initialize",
        json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}),
    )
    .await;
    assert_eq!(initialize.status(), 200);
    let listed: Value = rpc(
        &client,
        &base,
        Some("global-fixture"),
        2,
        "tools/list",
        json!({}),
    )
    .await
    .json()
    .await
    .unwrap();
    let names: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["list_ready_work", "claim_work", "report_work"]);
    let claimed = text_result(
        rpc(
            &client,
            &base,
            Some("global-fixture"),
            3,
            "tools/call",
            json!({"name":"claim_work","arguments":{"project":"inventory","worker":"pi-a","id":1}}),
        )
        .await,
    )
    .await;
    assert_eq!(claimed["status"], "active");
    let reported = text_result(
        rpc(
            &client,
            &base,
            Some("global-fixture"),
            4,
            "tools/call",
            json!({"name":"report_work","arguments":{"project":"inventory","worker":"pi-a","id":1,"text":"blocked","outcome":"blocked"}}),
        )
        .await,
    )
    .await;
    assert_eq!(reported["status"], "blocked");
    let resumed: Value = client
        .post(format!("{base}/api/work-board/cards/1/reply"))
        .header("cookie", &cookie)
        .header("origin", &base)
        .json(&json!({"text":"Continue","resume":true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resumed["owner"], "pi-a");
    assert_eq!(
        text_result(
            rpc(
                &client,
                &base,
                Some("global-fixture"),
                5,
                "tools/call",
                json!({"name":"claim_work","arguments":{"project":"inventory","worker":"pi-a","id":1}}),
            )
            .await,
        )
        .await["owner"],
        "pi-a"
    );

    let disconnected = client
        .delete(format!("{base}/v1/presence/pi-a"))
        .bearer_auth("global-fixture")
        .send()
        .await
        .unwrap();
    assert_eq!(disconnected.status(), 204);
    let disconnected_card = client
        .post(format!("{base}/api/work-board/cards"))
        .header("cookie", &cookie)
        .header("origin", &base)
        .json(&json!({"project":"inventory","title":"After disconnect"}))
        .send()
        .await
        .unwrap();
    assert_eq!(disconnected_card.status(), 200);
    let projects: Value = client
        .get(format!("{base}/api/work-board/projects"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(projects["names"], json!(["inventory"]));

    daemon.abort();
    let config = Config::from_yaml(&yaml(
        "work_board:\n  enabled: true\n  state_path: board.json\n",
    ))
    .unwrap();
    let (listener, app) = server::build(config, config_path).await.unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let daemon = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cookie = login(&client, &base).await;
    let cards: Vec<Value> = client
        .get(format!("{base}/api/work-board/cards"))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cards[0]["id"], 1);
    assert_eq!(cards[0]["owner"], "pi-a");
    assert!(cards[0]["thread"].as_array().unwrap().len() >= 4);
    daemon.abort();
}

#[tokio::test]
async fn enabled_board_reserves_mcp_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::from_yaml(&yaml("work_board:\n  enabled: true\n")).unwrap();
    config.mcp.servers.push(aiproxy::config::McpServerConfig {
        name: "work-board".into(),
        url: Some("http://127.0.0.1:9/mcp".into()),
        ..Default::default()
    });
    let error = server::build(config, dir.path().join("aiproxy.yaml"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("work-board"));
}

#[tokio::test]
async fn enabled_board_requires_global_token_and_exclusive_state() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_yaml(
        "bind: 127.0.0.1:0\nupstreams: [{kind: openai, models: [fixture]}]\nwork_board:\n  enabled: true\n",
    )
    .unwrap();
    let error = server::build(config, dir.path().join("aiproxy.yaml"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("nonblank global token"));

    let config = Config::from_yaml(&yaml("work_board:\n  enabled: true\n")).unwrap();
    let (listener, app) = server::build(config.clone(), dir.path().join("aiproxy.yaml"))
        .await
        .unwrap();
    drop(listener);
    let error = server::build(config, dir.path().join("aiproxy.yaml"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already in use"));
    drop(app);
}

#[tokio::test]
async fn blank_global_and_missing_board_override_fail_startup() {
    let dir = tempfile::tempdir().unwrap();
    let blank = Config::from_yaml(
        "bind: 127.0.0.1:0\ntoken: '   '\nupstreams: [{kind: openai, models: [fixture]}]\nwork_board:\n  enabled: true\n",
    )
    .unwrap();
    let error = server::build(blank, dir.path().join("blank.yaml"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("nonblank global token"));

    let config_path = dir.path().join("missing-override.yaml");
    std::fs::write(
        &config_path,
        yaml("work_board:\n  enabled: true\n  token_env: AIPROXY_TEST_WORK_BOARD_MISSING\n"),
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_aiproxy"))
        .arg("--config")
        .arg(&config_path)
        .env("AIPROXY_RUNTIME_DIR", dir.path())
        .env_remove("AIPROXY_TEST_WORK_BOARD_MISSING")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("missing or blank"), "{stderr}");

    let collision_path = dir.path().join("collision.yaml");
    std::fs::write(
        &collision_path,
        "bind: 127.0.0.1:0\ntoken: global-fixture\nupstreams: [{kind: openai, token_env: AIPROXY_TEST_SUBSCRIPTION}]\nwork_board:\n  enabled: true\n  token_env: AIPROXY_TEST_WORK_BOARD\n",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_aiproxy"))
        .arg("--config")
        .arg(&collision_path)
        .env("AIPROXY_RUNTIME_DIR", dir.path())
        .env("AIPROXY_TEST_WORK_BOARD", "same-secret")
        .env("AIPROXY_TEST_SUBSCRIPTION", "same-secret")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("must differ"), "{stderr}");
}

#[tokio::test]
async fn dedicated_board_key_is_only_accepted_by_board_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config_path = dir.path().join("aiproxy.yaml");
    std::fs::write(
        &config_path,
        format!(
            "bind: 127.0.0.1:{port}\ntoken: global-fixture\nupstreams: [{{kind: openai, token_env: AIPROXY_TEST_SUBSCRIPTION}}]\nwork_board:\n  enabled: true\n  state_path: board.json\n  token_env: AIPROXY_TEST_BOARD_KEY\n"
        ),
    )
    .unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_aiproxy"))
        .arg("--config")
        .arg(&config_path)
        .env("AIPROXY_RUNTIME_DIR", dir.path().join("runtime"))
        .env("AIPROXY_TEST_SUBSCRIPTION", "subscription-fixture")
        .env("AIPROXY_TEST_BOARD_KEY", "dedicated-fixture")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    timeout(Duration::from_secs(8), async {
        loop {
            if client
                .get(format!("{base}/healthz"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                panic!("gateway exited before health check: {status}");
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("gateway did not start");

    for token in [None, Some("subscription-fixture"), Some("global-fixture")] {
        assert_eq!(
            rpc(&client, &base, token, 1, "initialize", json!({}))
                .await
                .status(),
            401
        );
    }
    assert_eq!(
        rpc(
            &client,
            &base,
            Some("dedicated-fixture"),
            2,
            "initialize",
            json!({}),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{base}/api/work-board/cards"))
            .bearer_auth("dedicated-fixture")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    child.kill().await.unwrap();
}

#[tokio::test]
async fn persisted_dashboard_backend_collision_fails_before_board_lock() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::write(
        runtime.join("aiproxy-mcp-servers.json"),
        r#"{"work-board":{"config":{"name":"work-board","url":"http://127.0.0.1:9/mcp","command":null,"args":[],"env":{},"upstream_token":null,"token":null},"enabled":false}}"#,
    )
    .unwrap();
    let config_path = dir.path().join("aiproxy.yaml");
    std::fs::write(
        &config_path,
        yaml("work_board:\n  enabled: true\n  state_path: board.json\n"),
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_aiproxy"))
        .arg("--config")
        .arg(&config_path)
        .env("AIPROXY_RUNTIME_DIR", &runtime)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("MCP name collision"), "{stderr}");
    assert!(!dir.path().join("board.json.lock").exists());
}
