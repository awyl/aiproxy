use aiproxy::{config::Config, server};
use serde_json::{Value, json};

mod common;
use common::FakeBackend;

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

#[cfg(target_os = "linux")]
#[tokio::test]
async fn gateway_reaps_stdio_on_sigterm_and_sigint_without_disabling_it() {
    use std::{path::Path, process::Stdio, time::Duration};
    use tokio::{
        process::Command,
        time::{sleep, timeout},
    };

    fn signal_pid(pid: u32, signal: libc::c_int) -> std::io::Result<()> {
        // SAFETY: kill takes integer arguments; a positive PID targets one process.
        if unsafe { libc::kill(pid.try_into().unwrap(), signal) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    struct ChildCleanup(u32);
    impl Drop for ChildCleanup {
        fn drop(&mut self) {
            if Path::new(&format!("/proc/{}", self.0)).exists() {
                let _ = signal_pid(self.0, libc::SIGKILL);
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("aiproxy.yaml");
    let pid_file = dir.path().join("pid");
    let barrier = dir.path().join("barrier");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(&config, format!(
        "bind: 127.0.0.1:{port}\ntoken: admin-fixture\nupstreams: [{{kind: openai, models: [fixture]}}]\nmcp:\n  allow_dashboard_stdio: true\n"
    )).unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let request = |method, path: &str| {
        client
            .request(method, format!("{base}{path}"))
            .bearer_auth("admin-fixture")
    };
    let rpc = |method, params| {
        request(reqwest::Method::POST, "/mcp")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
    };
    let deadline = Duration::from_secs(8);

    for signal in [libc::SIGTERM, libc::SIGINT] {
        let mut gateway = Command::new(env!("CARGO_BIN_EXE_aiproxy"))
            .arg("--config")
            .arg(&config)
            .env("AIPROXY_RUNTIME_DIR", dir.path())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        timeout(deadline, async {
            loop {
                if request(reqwest::Method::GET, "/healthz")
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success())
                {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway did not start");

        if signal == libc::SIGTERM {
            request(reqwest::Method::POST, "/api/mcp/servers")
                .json(&json!({
                    "name": "custom", "command": env!("CARGO_BIN_EXE_echo_mcp_server"),
                    "env": {"ECHO_MCP_PID": pid_file, "ECHO_MCP_BARRIER": barrier}
                }))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            request(reqwest::Method::POST, "/api/mcp/servers/custom/start")
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }

        let listing = rpc("tools/list", json!({}))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            listing.contains("custom__echo"),
            "enabled server must reconnect: {listing}"
        );
        let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().parse().unwrap();
        let _cleanup = ChildCleanup(pid);
        let active = tokio::spawn(
            rpc(
                "tools/call",
                json!({
                    "name": "custom__echo", "arguments": {"input": "fixture-block"}
                }),
            )
            .send(),
        );
        timeout(deadline, async {
            while !barrier.exists() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("tool call did not reach child");

        signal_pid(gateway.id().unwrap(), signal).unwrap();
        let status = timeout(deadline, gateway.wait())
            .await
            .expect("gateway did not exit during active call")
            .unwrap();
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "{signal}: stdio child {pid} survived gateway exit ({status})"
        );
        assert!(status.success(), "{signal}: gateway exited with {status}");
        let response = active.await.unwrap().unwrap().text().await.unwrap();
        assert!(response.contains("error"), "{response}");
        std::fs::remove_file(&barrier).unwrap();
    }
}

#[tokio::test]
async fn per_agent_entry_denies_direct_route_and_admin_probes() {
    let workboard = FakeBackend::start("Workboard instructions.").await;
    workboard.allow("synthetic-dashboard-token");
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_yaml(&format!(
        "bind: 127.0.0.1:0\ntoken: admin-fixture\nupstreams: [{{kind: openai, models: [fixture]}}]\nmcp:\n  servers:\n    - name: workboard\n      url: \"{}\"\n      connection_mode: per-agent\n",
        workboard.url
    ))
    .unwrap();
    let (listener, app) = server::build(config, dir.path().join("aiproxy.yaml"))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let daemon = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let direct = client
        .post(format!("{base}/mcp/workboard"))
        .bearer_auth("admin-fixture")
        .header("x-mcp-upstream-token-workboard", "synthetic-dashboard-token")
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(direct.status(), 503);
    let details = client
        .get(format!("{base}/api/mcp/servers/workboard/details"))
        .bearer_auth("admin-fixture")
        .send()
        .await
        .unwrap();
    assert_eq!(details.status(), 409);
    let start = client
        .post(format!("{base}/api/mcp/servers/workboard/start"))
        .bearer_auth("admin-fixture")
        .send()
        .await
        .unwrap();
    assert_eq!(start.status(), 403);
    let stop = client
        .post(format!("{base}/api/mcp/servers/workboard/stop"))
        .bearer_auth("admin-fixture")
        .send()
        .await
        .unwrap();
    assert_eq!(stop.status(), 403);
    let listing = client
        .get(format!("{base}/api/mcp/servers"))
        .bearer_auth("admin-fixture")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(listing.contains("workboard"));
    assert!(!listing.contains("synthetic-dashboard-token"));
    assert!(
        workboard.requests().is_empty(),
        "bypass probe reached upstream"
    );
    daemon.abort();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn per_agent_shutdown_during_call_cancels_without_replay() {
    use std::{path::Path, process::Stdio, time::Duration};
    use tokio::{
        process::Command,
        time::{sleep, timeout},
    };

    let workboard = FakeBackend::start("Workboard instructions.").await;
    workboard.allow("synthetic-shutdown-token");
    workboard.block_tool("blocked");
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("aiproxy.yaml");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(
        &config,
        format!(
            "bind: 127.0.0.1:{port}\ntoken: admin-fixture\nupstreams: [{{kind: openai, models: [fixture]}}]\nmcp:\n  servers:\n    - name: workboard\n      url: \"{}\"\n      connection_mode: per-agent\n",
            workboard.url
        ),
    )
    .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let mut gateway = Command::new(env!("CARGO_BIN_EXE_aiproxy"))
        .arg("--config")
        .arg(&config)
        .env("AIPROXY_RUNTIME_DIR", dir.path())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let client = reqwest::Client::new();
    let deadline = Duration::from_secs(8);
    timeout(deadline, async {
        loop {
            if client
                .get(format!("{base}/healthz"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("gateway did not start");
    let active_client = client.clone();
    let active_url = format!("{base}/mcp");
    let active = tokio::spawn(async move {
        active_client
            .post(&active_url)
            .header("authorization", "Bearer admin-fixture")
            .header("x-mcp-servers", "workboard")
            .header("x-mcp-upstream-token-workboard", "synthetic-shutdown-token")
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "workboard__blocked", "arguments": {}}
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    });
    timeout(deadline, workboard.wait_block_started())
        .await
        .expect("tool call did not reach upstream");
    let pid = gateway.id().unwrap();
    // SAFETY: kill takes integer arguments; a positive PID targets one process.
    assert_eq!(
        unsafe { libc::kill(pid.try_into().unwrap(), libc::SIGTERM) },
        0
    );
    let status = timeout(deadline, gateway.wait())
        .await
        .expect("gateway did not exit during active call")
        .unwrap();
    assert!(status.success(), "gateway exited with {status}");
    let response = timeout(deadline, active)
        .await
        .expect("active request did not finish")
        .unwrap();
    assert!(response.contains("error"), "{response}");
    assert!(!response.contains("synthetic-shutdown-token"));
    let requests = workboard.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|record| record.method == "tools/call")
            .count(),
        1,
        "shutdown replayed the call: {requests:?}"
    );
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    workboard.release_block();
}
