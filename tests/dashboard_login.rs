use aiproxy::{config::Config, server};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use tower::ServiceExt;

async fn app(dir: &tempfile::TempDir, token: &str) -> Router {
    let yaml = format!(
        "bind: 127.0.0.1:0
{token}
upstreams: [{{kind: openai, models: [demo]}}]"
    );
    server::build(
        Config::from_yaml(&yaml).unwrap(),
        dir.path().join("aiproxy.yaml"),
    )
    .await
    .unwrap()
    .1
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "proxy.test");
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    app.clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn legacy_board_config_does_not_enable_routes_or_open_state() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("board.json");
    std::fs::write(&state, "unreadable legacy snapshot").unwrap();
    let app = app(
        &dir,
        "token: fixture-global-secret\nwork_board: {enabled: true, state_path: board.json}",
    )
    .await;
    let auth = [("authorization", "Bearer fixture-global-secret")];
    for (method, path) in [
        ("GET", "/work-board"),
        ("GET", "/api/work-board/cards"),
        ("POST", "/mcp/work-board"),
    ] {
        assert_eq!(
            send(&app, method, path, &auth, "").await.status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(state).unwrap(),
        "unreadable legacy snapshot"
    );

    let connected = send(&app, "GET", "/api/connected", &auth, "").await;
    assert_eq!(connected.status(), StatusCode::OK);
}

#[tokio::test]
async fn one_login_protects_all_pages_and_management_and_sign_out_revokes_it() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir, "token: fixture-global-secret").await;
    let setup = send(&app, "GET", "/setup?provider=openai-codex%3Dalice", &[], "").await;
    assert_eq!(
        setup.headers()[header::LOCATION],
        "/dashboard/login?next=%2Fsetup%3Fprovider%3Dopenai-codex%253Dalice"
    );
    let pages = [
        "/usage",
        "/models",
        "/aliases",
        "/setup",
        "/skills",
        "/mcp",
        "/connected",
    ];
    for page in pages {
        let res = send(&app, "GET", page, &[], "").await;
        assert_eq!(res.status(), 303, "{page} must require dashboard login");
        assert!(
            res.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .starts_with("/dashboard/login")
        );
        if page == "/mcp" {
            assert_eq!(
                res.headers()[header::LOCATION],
                "/dashboard/login?next=%2Fmcp"
            );
        }
    }
    for (method, path) in [
        ("GET", "/api/models"),
        ("GET", "/api/connected"),
        ("POST", "/v1/presence"),
        ("DELETE", "/v1/presence/first"),
        ("GET", "/api/mcp/servers"),
        ("POST", "/api/mcp/servers"),
        ("POST", "/api/mcp/servers/custom/start"),
        ("POST", "/api/mcp/servers/custom/stop"),
        ("DELETE", "/api/mcp/servers/custom"),
        ("GET", "/api/aliases"),
        ("GET", "/api/codex/providers"),
        ("GET", "/api/codex/status"),
        ("POST", "/api/codex/start"),
        ("POST", "/api/codex/complete"),
        ("POST", "/api/reload"),
        ("GET", "/api/skills"),
        ("POST", "/api/skills/draft-token"),
    ] {
        assert_eq!(
            send(&app, method, path, &[], "").await.status(),
            401,
            "{path}"
        );
    }
    let protocol = send(
        &app,
        "POST",
        "/mcp",
        &[("content-type", "application/json")],
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
    )
    .await;
    assert_eq!(protocol.status(), 200);
    assert!(
        String::from_utf8_lossy(&to_bytes(protocol.into_body(), 1_000_000).await.unwrap())
            .contains("protocolVersion")
    );
    let form = [
        ("content-type", "application/x-www-form-urlencoded"),
        ("origin", "https://proxy.test"),
    ];
    for password in ["wrong", "restricted-key"] {
        let res = send(
            &app,
            "POST",
            "/dashboard/login",
            &form,
            &format!("password={password}"),
        )
        .await;
        assert_eq!(res.status(), 401);
        assert!(!res.headers().contains_key(header::SET_COOKIE));
    }
    let res = send(
        &app,
        "POST",
        "/dashboard/login",
        &form,
        "password=fixture-global-secret&next=%2Fskills",
    )
    .await;
    assert_eq!(res.status(), 303);
    assert_eq!(res.headers()[header::LOCATION], "/skills");
    let set = res.headers()[header::SET_COOKIE].to_str().unwrap();
    for attribute in ["HttpOnly", "SameSite=Strict", "Secure"] {
        assert!(set.contains(attribute));
    }
    assert!(!set.contains("fixture-global-secret"));
    let cookie = set.split(';').next().unwrap();
    for id in ["first", "second", "first"] {
        let ping = send(
            &app,
            "POST",
            "/v1/presence",
            &[
                ("authorization", "Bearer fixture-global-secret"),
                ("content-type", "application/json"),
            ],
            &format!(r#"{{"id":"{id}","project":"aiproxy","label":"{id}"}}"#),
        )
        .await;
        assert_eq!(ping.status(), 204);
    }
    let listed = send(&app, "GET", "/api/connected", &[("cookie", cookie)], "").await;
    let rows: serde_json::Value =
        serde_json::from_slice(&to_bytes(listed.into_body(), 1_000_000).await.unwrap()).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["project"], "aiproxy");
    let auth = [("authorization", "Bearer fixture-global-secret")];
    for (id, status) in [("bad%20id", 400), ("first", 204), ("first", 204)] {
        let path = format!("/v1/presence/{id}");
        assert_eq!(
            send(&app, "DELETE", &path, &auth, "").await.status(),
            status
        );
    }
    let listed = send(&app, "GET", "/api/connected", &[("cookie", cookie)], "").await;
    let rows: serde_json::Value =
        serde_json::from_slice(&to_bytes(listed.into_body(), 1_000_000).await.unwrap()).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["label"], "second");
    let create = r#"{"name":"remote","url":"http://127.0.0.1:9/mcp"}"#;
    for (origin, expected) in [("https://other.test", 403), ("https://proxy.test", 200)] {
        let result = send(
            &app,
            "POST",
            "/api/mcp/servers",
            &[
                ("cookie", cookie),
                ("content-type", "application/json"),
                ("origin", origin),
            ],
            create,
        )
        .await;
        assert_eq!(result.status(), expected);
    }
    for page in pages {
        let res = send(&app, "GET", page, &[("cookie", cookie)], "").await;
        assert_eq!(res.status(), 200, "{page}");
        let html = String::from_utf8(to_bytes(res.into_body(), 1_000_000).await.unwrap().to_vec())
            .unwrap();
        assert!(!html.contains(r#"action="/dashboard/login""#), "{page}");
        assert!(html.contains("Sign out"));
    }
    assert_eq!(
        send(
            &app,
            "PUT",
            "/api/aliases",
            &[
                ("cookie", cookie),
                ("content-type", "application/json"),
                ("origin", "https://proxy.test")
            ],
            r#"{"aliases":{}}"#
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/skills/draft-token",
            &[("cookie", cookie), ("origin", "https://other.test")],
            ""
        )
        .await
        .status(),
        403
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/skills/draft-token",
            &[("cookie", cookie)],
            ""
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        send(&app, "GET", "/v1/models", &[("cookie", cookie)], "")
            .await
            .status(),
        401
    );
    assert_eq!(
        send(
            &app,
            "GET",
            "/v1/models",
            &[("authorization", "Bearer fixture-global-secret")],
            ""
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/dashboard/logout",
            &[("cookie", cookie), ("origin", "https://proxy.test")],
            ""
        )
        .await
        .status(),
        303
    );
    assert_eq!(
        send(&app, "GET", "/api/models", &[("cookie", cookie)], "")
            .await
            .status(),
        401
    );
    assert_eq!(
        send(
            &app,
            "GET",
            "/api/models",
            &[("authorization", "Bearer fixture-global-secret")],
            ""
        )
        .await
        .status(),
        200
    );
}

#[tokio::test]
async fn no_global_token_keeps_dashboard_locked_without_stopping_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir, "").await;
    assert_eq!(
        send(&app, "GET", "/dashboard/login", &[], "")
            .await
            .status(),
        503
    );
    assert_eq!(
        send(&app, "POST", "/api/reload", &[], "").await.status(),
        401
    );
    assert_eq!(
        send(&app, "GET", "/healthz", &[], "").await.status(),
        StatusCode::OK
    );
    assert_eq!(send(&app, "GET", "/v1/usage", &[], "").await.status(), 200);
}

#[tokio::test]
async fn bare_dashboard_address_reaches_password_form() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir, "token: fixture-global-secret").await;
    let mut path = "/".to_owned();
    for _ in 0..3 {
        let response = send(&app, "GET", &path, &[], "").await;
        if response.status().is_redirection() {
            path = response.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .to_owned();
            continue;
        }
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        let html = String::from_utf8(
            to_bytes(response.into_body(), 100_000)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("Sign in to aiproxy"));
        assert!(html.contains(r#"type="password""#));
        return;
    }
    panic!("dashboard did not reach sign-in form");
}
