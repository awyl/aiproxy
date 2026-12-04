use aiproxy::{config::Config, server};
use serde_json::{Value, json};
#[tokio::test]
async fn skills_api_exact_review() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::from_yaml(
        "bind: 127.0.0.1:0
token: admin-secret
upstreams: [{kind: openai, models: [example]}]
",
    )
    .unwrap();
    let (listener, app) = server::build(cfg, dir.path().join("config.yaml"))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::new();
    let login = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .post(format!("{url}/dashboard/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("password=admin-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 303);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    for page in ["usage", "models", "aliases", "setup"] {
        let html = http
            .get(format!("{url}/{page}"))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            html.contains("href=\"/skills\""),
            "no Skills link on /{page}"
        );
    }
    let shell = http
        .get(format!("{url}/skills"))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(shell.status(), 200);
    let get = || http.get(format!("{url}/api/skills"));
    assert_eq!(get().send().await.unwrap().status(), 401);
    assert_eq!(
        get()
            .bearer_auth(std::env::var("HOME").unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let send = |body: Value| {
        http.post(format!("{url}/api/skills/example/actions"))
            .bearer_auth("admin-secret")
            .json(&body)
    };
    let save = send(json!({"action":"save_text_draft","content":"---
name: example
description: Example
---
BODY-CANARY","note":"<img>"}))
    .send()
    .await
    .unwrap();
    assert_eq!(save.status(), 200);
    assert_eq!(save.headers()["cache-control"], "no-store");
    let snapshot: Value = save.json().await.unwrap();
    let id = snapshot["skills"]["example"]["draft"]["id"]
        .as_u64()
        .unwrap();
    assert_eq!(
        send(json!({"action":"publish","draft_revision":id+1}))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let recipe = json!({"package":"aiproxy-fixture","version":"1.2.3","integrity":format!("sha512-{}==", "A".repeat(86)), "mcp":{"bin":"fixture","args":["--stdio"]}});
    let set = |draft, recipe: Value| json!({"action":"set_install_draft","expected_draft_revision":draft,"recipe":recipe});
    let bad = json!({"version":"*","package":"aiproxy-fixture","integrity":recipe["integrity"]});
    assert_eq!(send(set(id, bad)).send().await.unwrap().status(), 400);
    let staged_response = send(set(id, recipe.clone())).send().await.unwrap();
    assert_eq!(
        staged_response.status(),
        200,
        "{:?}",
        staged_response.text().await.unwrap_or_default()
    );
    assert_eq!(
        send(set(id, recipe.clone())).send().await.unwrap().status(),
        409
    );
    let staged: Value = staged_response.json().await.unwrap();
    let draft = &staged["skills"]["example"]["draft"];
    let id = draft["id"].as_u64().unwrap();
    let digest = &draft["install"]["sha256"];
    assert_eq!(draft["install"]["recipe"], recipe);
    assert_eq!(
        send(json!({"action":"publish","draft_revision":id}))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let published: Value =
        send(json!({"action":"publish","draft_revision":id,"install_sha256":digest}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    assert_eq!(published["skills"]["example"]["enabled"], false);
    assert_eq!(published["skills"]["example"]["published"]["note"], "<img>");
    task.abort();
}

#[tokio::test]
async fn skills_dashboard_without_global_token_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::from_yaml(
        "bind: 127.0.0.1:0
upstreams: [{kind: openai, models: [example]}]",
    )
    .unwrap();
    let (listener, app) = server::build(cfg, dir.path().join("config.yaml"))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::new();
    assert_eq!(
        http.get(format!("{url}/skills"))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    let response = http
        .post(format!("{url}/api/skills/draft-token"))
        .bearer_auth("any-token")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("no global token configured")
    );
    task.abort();
}
