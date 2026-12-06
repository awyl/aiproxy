//! End-to-end Codex path: real daemon (server::build) + mock ChatGPT auth
//! server + mock Codex backend. Device-code login through /api/codex/*, then a
//! streamed /v1/responses call with `openai-codex/<model>`.

use aiproxy::config::Config;
use aiproxy::server;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const SSE: &str = "event: response.output_text.delta\ndata: {\"delta\":\"hel\"}\n\nevent: response.completed\ndata: {\"response\":{\"status\":\"completed\"}}\n\ndata: [DONE]\n\n";

#[derive(Default)]
struct Backend {
    calls: AtomicUsize,
    seen: Mutex<Vec<(std::collections::HashMap<String, String>, Value)>>,
}

async fn spawn(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn access_token() -> String {
    let payload = json!({
        "https://api.openai.com/auth": {"chatgpt_account_id": "acct_e2e"}
    });
    format!(
        "e2e-header.{}.e2e-sig",
        aiproxy::codex_oauth::base64_url_encode(payload.to_string().as_bytes())
    )
}

/// Mock ChatGPT auth server: device code, device token, OAuth token.
async fn spawn_auth_server() -> String {
    let poll_calls = Arc::new(AtomicUsize::new(0));
    let token = access_token();
    let app = Router::new()
        .route(
            "/api/accounts/deviceauth/usercode",
            post(|| async {
                json_response(json!({
                    "device_auth_id": "dev_e2e",
                    "user_code": "E2E1-2345",
                    "interval": "1"
                }))
            }),
        )
        .route(
            "/api/accounts/deviceauth/token",
            post(move || {
                let poll_calls = poll_calls.clone();
                async move {
                    if poll_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        (
                            StatusCode::FORBIDDEN,
                            axum::Json(
                                json!({"error": {"code": "deviceauth_authorization_pending"}}),
                            ),
                        )
                            .into_response()
                    } else {
                        json_response(json!({
                            "authorization_code": "ac_e2e",
                            "code_verifier": "cv_e2e"
                        }))
                        .into_response()
                    }
                }
            }),
        )
        .route(
            "/oauth/token",
            post(move || {
                let token = token.clone();
                async move {
                    json_response(json!({
                        "access_token": token,
                        "refresh_token": "rt_e2e",
                        "expires_in": 86_400
                    }))
                }
            }),
        )
        .route("/codex/device", get(|| async { "device page" }));
    spawn(app).await
}

fn json_response(value: Value) -> axum::response::Response {
    (StatusCode::OK, axum::Json(value)).into_response()
}

/// Mock Codex backend at /codex/responses.
async fn spawn_codex_backend(backend: Arc<Backend>) -> String {
    let app = Router::new().route(
        "/codex/responses",
        post(move |headers: HeaderMap, body: String| {
            let backend = backend.clone();
            async move {
                backend.calls.fetch_add(1, Ordering::SeqCst);
                let seen_headers = headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
                    .collect();
                let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                backend.seen.lock().unwrap().push((seen_headers, parsed));
                axum::response::Response::builder()
                    .status(200)
                    .header("content-type", "text/event-stream")
                    .body(Body::from(SSE))
                    .unwrap()
            }
        }),
    );
    spawn(app).await
}

async fn wait_for_login(base: &str) {
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let resp = reqwest::Client::new()
            .get(format!("{base}/api/codex/status"))
            .bearer_auth("e2e-tok")
            .send()
            .await
            .expect("status request");
        let body: Value = resp.json().await.expect("status json");
        match body["state"].as_str() {
            Some("logged_in") => return,
            Some("failed") => panic!("login failed: {body}"),
            _ => {}
        }
    }
    panic!("device login did not complete");
}

/// Real daemon + mock ChatGPT auth server + mock Codex backend.
struct Stack {
    base: String,
    auth: String,
    backend: Arc<Backend>,
    _dir: tempfile::TempDir,
}

async fn spawn_stack() -> Stack {
    let auth = spawn_auth_server().await;
    let backend = Arc::new(Backend::default());
    let codex_base = spawn_codex_backend(backend.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("aiproxy.yaml");
    std::fs::write(
        &config_path,
        format!(
            "bind: 127.0.0.1:0\ntoken: e2e-tok\nupstreams:\n  - kind: openai-codex\n    models: [gpt-5.6-sol]\n    base_url: {codex_base}\n"
        ),
    )
    .unwrap();
    let cfg = Config::load(&config_path).unwrap();
    // Mock auth server, supplied explicitly rather than through
    // process-global env hooks.
    let options = server::CodexOptions {
        auth_base_url: auth.clone(),
        token_url: format!("{auth}/oauth/token"),
    };
    let (listener, router) = server::build_with_options(cfg, config_path.clone(), None, options)
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Stack {
        base: format!("http://{addr}"),
        auth,
        backend,
        _dir: dir,
    }
}

/// The upstream wire-shape assertions shared by both login flows.
fn assert_codex_wire(backend: &Backend) {
    let seen = backend.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (headers, body) = &seen[0];
    assert_eq!(
        headers.get("authorization").map(String::as_str),
        Some(format!("Bearer {}", access_token()).as_str())
    );
    assert_eq!(
        headers.get("chatgpt-account-id").map(String::as_str),
        Some("acct_e2e")
    );
    assert_eq!(headers.get("originator").map(String::as_str), Some("pi"));
    assert_eq!(
        headers.get("openai-beta").map(String::as_str),
        Some("responses=experimental")
    );
    assert_eq!(
        headers.get("session-id").map(String::as_str),
        Some("e2e-session")
    );
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert_eq!(body["instructions"], "You are a helpful assistant.");
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["text"], json!({"verbosity": "low"}));
    assert!(body.get("max_output_tokens").is_none());
}

/// One streamed /v1/responses call, relayed verbatim.
async fn streamed_responses_call(base: &str) -> String {
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .bearer_auth("e2e-tok")
        .json(&json!({
            "model": "openai-codex/gpt-5.6-sol",
            "input": [{"role": "user", "content": "hi"}],
            "max_output_tokens": 1234,
            "prompt_cache_key": "e2e-session"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    resp.text().await.unwrap()
}

#[tokio::test]
async fn codex_browser_login_then_responses_relay_end_to_end() {
    let Stack {
        base,
        auth: _auth,
        backend,
        _dir,
    } = spawn_stack().await;

    // pre-login: 502 with the /setup hint, and no upstream traffic
    let pre = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .bearer_auth("e2e-tok")
        .json(&json!({"model": "openai-codex/gpt-5.6-sol", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(pre.status(), 502);
    let pre_body: Value = pre.json().await.unwrap();
    assert!(
        pre_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("/setup"),
        "got {pre_body}"
    );
    assert_eq!(backend.calls.load(Ordering::SeqCst), 0);

    // browser login: the pasted redirect URL finishes it
    let start: Value = reqwest::Client::new()
        .post(format!("{base}/api/codex/start"))
        .bearer_auth("e2e-tok")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(start["state"], "authorizing", "got {start}");
    assert_eq!(start["method"], "browser");
    let auth_url = start["auth_url"].as_str().unwrap();
    // authorize URL follows the (mocked) auth base and carries the reference
    // parameters
    assert!(auth_url.contains("/oauth/authorize?"), "got {auth_url}");
    for expected in [
        "response_type=code",
        "client_id=app_EMoamEEZ73f0CkXaXp7hrann",
        "code_challenge_method=S256",
        "codex_cli_simplified_flow=true",
        "originator=pi",
    ] {
        assert!(
            auth_url.contains(expected),
            "missing {expected}: {auth_url}"
        );
    }
    // No loopback listener: the redirect URI is the fixed 1455 callback the
    // user pastes back after the browser fails to load it.
    let redirect_uri = start["redirect_uri"].as_str().unwrap().to_string();
    assert_eq!(redirect_uri, "http://localhost:1455/auth/callback");
    let state = auth_url
        .split("state=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .unwrap();

    let complete = reqwest::Client::new()
        .post(format!("{base}/api/codex/complete"))
        .bearer_auth("e2e-tok")
        .json(&json!({"input": format!("{redirect_uri}?code=ac_e2e_browser&state={state}")}))
        .send()
        .await
        .expect("paste-back");
    assert_eq!(complete.status(), 200, "got {complete:?}");

    let status: Value = reqwest::Client::new()
        .get(format!("{base}/api/codex/status"))
        .bearer_auth("e2e-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["state"], "logged_in", "got {status}");

    // Token file: owner-only, at the path the proxy itself reports (the state dir
    // is resolved from env, so reading it from the response keeps this test
    // independent of where that lands).
    let state_path = std::path::PathBuf::from(status["state_path"].as_str().unwrap());
    assert_eq!(
        state_path.file_name().unwrap().to_str().unwrap(),
        "openai-codex-oauth-openai-codex.json",
        "an unnamed upstream is named after its kind"
    );
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(stored["refresh"], "rt_e2e");
    assert_eq!(stored["access"], access_token());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // the streamed relay, and the Codex wire shape the backend saw
    assert_eq!(streamed_responses_call(&base).await, SSE);
    assert_codex_wire(&backend);

    // chat surface stays closed for a codex model
    let chat = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth("e2e-tok")
        .json(&json!({"model": "openai-codex/gpt-5.6-sol", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(chat.status(), 400);
    let chat_body: Value = chat.json().await.unwrap();
    assert!(
        chat_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Responses surface"),
        "got {chat_body}"
    );
    assert_eq!(
        backend.calls.load(Ordering::SeqCst),
        1,
        "no extra upstream calls"
    );
}

#[tokio::test]
async fn codex_device_login_then_responses_relay_end_to_end() {
    let Stack {
        base,
        auth,
        backend,
        _dir,
    } = spawn_stack().await;

    // catalog exposes the codex model on the responses surface
    let models: Value = reqwest::Client::new()
        .get(format!("{base}/v1/models"))
        .bearer_auth("e2e-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entry = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "openai-codex/gpt-5.6-sol")
        .expect("codex model in catalog");
    assert_eq!(entry["surface"], "responses");

    // device-code fallback: the proxy polls, so this finishes on its own
    let start: Value = reqwest::Client::new()
        .post(format!("{base}/api/codex/start?method=device"))
        .bearer_auth("e2e-tok")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(start["state"], "pending", "got {start}");
    assert_eq!(start["user_code"], "E2E1-2345");
    assert_eq!(start["verification_uri"], format!("{auth}/codex/device"));
    wait_for_login(&base).await;

    assert_eq!(streamed_responses_call(&base).await, SSE);
    assert_codex_wire(&backend);
}

#[tokio::test]
async fn dashboard_changes_only_selected_codex_discovery_version_and_persists_it() {
    use axum::extract::RawQuery;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = (hold.clone(), started.clone(), release.clone());
    let backend = spawn(Router::new().route(
        "/codex/models",
        get(move |headers: HeaderMap, RawQuery(query): RawQuery| {
            let requests = requests.clone();
            let (hold, started, release) = gate.clone();
            async move {
                let version = query
                    .unwrap()
                    .strip_prefix("client_version=")
                    .unwrap()
                    .to_owned();
                let account = headers["chatgpt-account-id"].to_str().unwrap();
                if account == "alice" && version == "1.2.3" && hold.swap(false, Ordering::SeqCst) {
                    started.notify_one();
                    release.notified().await;
                }
                requests.lock().unwrap().push((
                    headers["chatgpt-account-id"].to_str().unwrap().to_owned(),
                    version.clone(),
                ));
                if version == "9.9.9" {
                    return (StatusCode::BAD_GATEWAY, "catalog unavailable").into_response();
                }
                json_response(
                    json!({"models": [{"slug": format!("model-{version}"), "visibility": "list"}]}),
                )
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("aiproxy.yaml");
    let yaml = format!(
        "bind: 127.0.0.1:0\ntoken: e2e-tok\nupstreams:\n  - {{kind: openai-codex, name: alice, discover: true, models: [fallback], base_url: {backend}, client_version: 1.2.3}}\n  - {{kind: openai-codex, name: bob, discover: true, base_url: {backend}, client_version: 2.3.4}}\n  - {{kind: openai-codex, name: static, discover: false, models: [fixed], base_url: {backend}, client_version: 3.4.5}}\n  - {{kind: openai, models: [other]}}"
    );
    let expires_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        + 86_400_000;
    for name in ["alice", "bob"] {
        let payload = json!({"https://api.openai.com/auth": {"chatgpt_account_id": name}});
        let access = format!(
            "header.{}.sig",
            aiproxy::codex_oauth::base64_url_encode(payload.to_string().as_bytes())
        );
        std::fs::write(
            dir.path().join(format!("openai-codex-oauth-{name}.json")),
            json!({"access": access, "refresh": "fixture", "expires_at_ms": expires_at_ms})
                .to_string(),
        )
        .unwrap();
    }
    async fn gateway(yaml: &str, config: &std::path::Path) -> String {
        let (listener, app) = server::build(Config::from_yaml(yaml).unwrap(), config.to_owned())
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }
    let base = gateway(&yaml, &config).await;
    assert_eq!(seen.lock().unwrap().len(), 2);
    let client = reqwest::Client::new();
    let set = |provider: &str, version: Value| {
        client
            .put(format!("{base}/api/codex/client-version"))
            .json(&json!({"provider": provider, "client_version": version}))
    };
    let alice = "openai-codex=alice";
    assert_eq!(
        set(alice, json!("4.5.6")).send().await.unwrap().status(),
        401
    );
    for (provider, version) in [("openai", json!("4.5.6")), (alice, json!("4.5.6&x=y"))] {
        assert_eq!(
            set(provider, version)
                .bearer_auth("e2e-tok")
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        client
            .put(format!("{base}/api/codex/client-version"))
            .bearer_auth("e2e-tok")
            .json(&json!({"provider": alice}))
            .send()
            .await
            .unwrap()
            .status(),
        422
    );
    assert_eq!(seen.lock().unwrap().len(), 2);
    let save = |version| set(alice, version).bearer_auth("e2e-tok").send();
    let saved = save(json!("4.5.6"))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(saved["client_version"], "4.5.6");
    assert_eq!(saved["discovery_error"], Value::Null);
    assert_eq!(
        &seen.lock().unwrap()[2..],
        &[("alice".into(), "4.5.6".into())]
    );

    let failed = save(json!("9.9.9"))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(failed["client_version"], "9.9.9");
    assert!(failed["discovery_error"].is_string());
    let catalog = client
        .get(format!("{base}/api/models"))
        .bearer_auth("e2e-tok")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(catalog["providers"][0]["client_version"], "9.9.9");
    assert_eq!(catalog["providers"][0]["models"][0]["id"], "model-4.5.6");
    assert_eq!(catalog["providers"][1]["client_version"], "2.3.4");
    assert!(catalog["providers"][3].get("client_version").is_none());

    save(json!("4.5.6"))
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    set("openai-codex=static", json!("6.7.8"))
        .bearer_auth("e2e-tok")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 5);
    let stored: Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("aiproxy-codex-client-versions.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        stored,
        json!({"openai-codex=alice": "4.5.6", "openai-codex=static": "6.7.8"})
    );
    let restarted = gateway(&yaml, &config).await;
    assert!(seen.lock().unwrap()[5..].contains(&("alice".into(), "4.5.6".into())));
    let cleared: Value = client
        .put(format!("{restarted}/api/codex/client-version"))
        .bearer_auth("e2e-tok")
        .json(&json!({"provider": alice, "client_version": null}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cleared["client_version"], "1.2.3");
    assert_eq!(cleared["client_version_override"], Value::Null);
    assert_eq!(
        seen.lock().unwrap().last().unwrap(),
        &("alice".into(), "1.2.3".into())
    );

    hold.store(true, Ordering::SeqCst);
    let reload = tokio::spawn(
        client
            .post(format!("{restarted}/api/reload"))
            .bearer_auth("e2e-tok")
            .send(),
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    let newer = client
        .put(format!("{restarted}/api/codex/client-version"))
        .bearer_auth("e2e-tok")
        .json(&json!({"provider": alice, "client_version": "7.8.9"}))
        .send();
    tokio::pin!(newer);
    let waited = tokio::time::timeout(std::time::Duration::from_millis(150), &mut newer).await;
    release.notify_one();
    assert!(
        waited.is_err(),
        "save returned before the old refresh finished"
    );
    reload.await.unwrap().unwrap().error_for_status().unwrap();
    newer.await.unwrap().error_for_status().unwrap();
    let latest: Value = client
        .get(format!("{restarted}/api/models"))
        .bearer_auth("e2e-tok")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest["providers"][0]["models"][0]["id"], "model-7.8.9");
}
