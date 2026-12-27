use axum::{Router, routing::get};
use serde_json::json;
use std::{path::Path, process::Output};

async fn fetch(body: String, path: &Path) -> Output {
    fetch_named("example", body, path).await
}
async fn fetch_named(name: &'static str, body: String, path: &Path) -> Output {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/api/skills/{name}/bundle",
        get(
            move |axum::extract::Path(requested): axum::extract::Path<String>,
                  headers: axum::http::HeaderMap,
                  axum::extract::RawQuery(query): axum::extract::RawQuery| async move {
                assert_eq!(requested, name);
                assert!(!headers.contains_key("authorization"));
                assert_eq!(query.as_deref(), Some("revision=7"));
                body
            },
        ),
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_aiproxy"))
        .args([
            "skills",
            "fetch",
            name,
            "--revision",
            "7",
            "--base-url",
            &url,
            "--output",
        ])
        .arg(path)
        .env_remove("AIPROXY_SKILLS_TOKEN")
        .output()
        .await
        .unwrap();
    task.abort();
    output
}
fn file(bytes: &[u8], executable: bool) -> aiproxy::skills::SkillFile {
    aiproxy::skills::SkillFile::new(bytes, executable, None)
}
#[tokio::test]
async fn skills_fetch_layout() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("bundle");
    let script = b"#!/bin/sh
touch ran
";
    let body = json!({"revision":7,"files":{"SKILL.md":file(b"instructions",false),"scripts/run.sh":file(script,true),"assets/data.bin":file(&[0,255],false)}}).to_string();
    let result = fetch(body.clone(), &out).await;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(std::fs::read(out.join("scripts/run.sh")).unwrap(), script);
    assert_eq!(
        std::fs::read(out.join("assets/data.bin")).unwrap(),
        [0, 255]
    );
    assert!(!out.join("ran").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            std::fs::metadata(out.join("scripts/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o100,
            0
        );
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&out, &link).unwrap();
        assert!(!fetch(body.clone(), &link).await.status.success());
    }
    assert!(!fetch(body, &out).await.status.success());
    assert_eq!(std::fs::read(out.join("scripts/run.sh")).unwrap(), script);
}
#[tokio::test]
async fn skills_fetch_bad_paths() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("bundle");
    let item = serde_json::to_string(&file(b"fixture", false)).unwrap();
    for (rev, extra) in [
        (7, "../escape"),
        (7, "/absolute"),
        (7, "SKILL.md"),
        (7, "SKILL.md/child"),
        (8, "normal"),
    ] {
        let body =
            format!(r#"{{"revision":{rev},"files":{{"SKILL.md":{item},"{extra}":{item}}}}}"#);
        assert!(!fetch(body, &out).await.status.success(), "{rev}: {extra}");
        assert!(!out.exists(), "{rev}: {extra}");
        assert!(!dir.path().join("escape").exists());
    }
}

#[tokio::test]
async fn skills_fetch_preserves_the_nested_skill_entrypoint_for_pi_imports() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("bundle");
    let markdown = "skills/example/SKILL.md";
    let body = json!({"revision":7,"skill_path":markdown,"files":{markdown:file(b"instructions",false),"pi/index.js":file(b"export default () => {}",false)}}).to_string();
    let result = fetch(body, &out).await;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(std::fs::read(out.join(markdown)).unwrap(), b"instructions");
    assert!(!out.join("SKILL.md").exists());
}

#[tokio::test]
async fn skills_fetch_accepts_a_group_name() {
    let dir = tempfile::tempdir().unwrap();
    let body = json!({"revision":7,"files":{"SKILL.md":file(b"instructions",false)}}).to_string();
    let out = dir.path().join("x");
    let result = fetch_named("g:x", body.clone(), &out).await;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let bad = fetch_named("a:b:c", body, &dir.path().join("bad")).await;
    assert!(!bad.status.success());
}
