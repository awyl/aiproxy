#![allow(dead_code)]

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Clone, Debug)]
pub struct Recorded {
    pub token: Option<String>,
    pub auth: Option<String>,
    pub method: String,
    pub session: Option<String>,
    pub tool: Option<String>,
    pub body: String,
}

struct Inner {
    instructions: String,
    tokens: Mutex<HashSet<String>>,
    revoked: Mutex<HashSet<String>>,
    allow_anonymous: AtomicBool,
    sessions: Mutex<HashMap<String, Option<String>>>,
    next_session: AtomicUsize,
    init_counts: Mutex<HashMap<String, usize>>,
    requests: Mutex<Vec<Recorded>>,
    init_delay_ms: AtomicU64,
    block_tool: Mutex<Option<String>>,
    block_all_tools: AtomicBool,
    block_started_count: AtomicUsize,
    block_started: Notify,
    block_release_flag: AtomicBool,
    block_release: Notify,
}

#[derive(Clone)]
pub struct FakeBackend {
    pub url: String,
    inner: Arc<Inner>,
}

impl FakeBackend {
    pub async fn start(instructions: &str) -> Self {
        let inner = Arc::new(Inner {
            instructions: instructions.to_string(),
            tokens: Mutex::new(HashSet::new()),
            revoked: Mutex::new(HashSet::new()),
            allow_anonymous: AtomicBool::new(false),
            sessions: Mutex::new(HashMap::new()),
            next_session: AtomicUsize::new(1),
            init_counts: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
            init_delay_ms: AtomicU64::new(0),
            block_tool: Mutex::new(None),
            block_all_tools: AtomicBool::new(false),
            block_started_count: AtomicUsize::new(0),
            block_started: Notify::new(),
            block_release_flag: AtomicBool::new(false),
            block_release: Notify::new(),
        });
        let app = Router::new()
            .route(
                "/mcp",
                post(post_mcp)
                    .get(|| async { StatusCode::METHOD_NOT_ALLOWED })
                    .delete(delete_mcp),
            )
            .with_state(inner.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url: format!("http://{addr}/mcp"),
            inner,
        }
    }

    pub fn allow(&self, token: &str) {
        self.inner.tokens.lock().unwrap().insert(token.to_string());
        self.inner.revoked.lock().unwrap().remove(token);
    }

    pub fn revoke(&self, token: &str) {
        self.inner.revoked.lock().unwrap().insert(token.to_string());
    }

    pub fn allow_anonymous(&self) {
        self.inner.allow_anonymous.store(true, Ordering::SeqCst);
    }

    pub fn set_init_delay(&self, ms: u64) {
        self.inner.init_delay_ms.store(ms, Ordering::SeqCst);
    }

    pub fn init_count(&self, token: &str) -> usize {
        *self
            .inner
            .init_counts
            .lock()
            .unwrap()
            .get(token)
            .unwrap_or(&0)
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.inner.requests.lock().unwrap().clone()
    }

    pub fn clear_requests(&self) {
        self.inner.requests.lock().unwrap().clear();
    }

    pub fn expire_session(&self, session: &str) {
        self.inner.sessions.lock().unwrap().remove(session);
    }

    pub fn block_tool(&self, tool: &str) {
        *self.inner.block_tool.lock().unwrap() = Some(tool.to_string());
    }

    pub fn block_all_tools(&self) {
        self.inner.block_all_tools.store(true, Ordering::SeqCst);
    }

    pub async fn wait_block_started(&self) {
        self.wait_block_count(1).await;
    }

    pub async fn wait_block_count(&self, count: usize) {
        loop {
            let notified = self.inner.block_started.notified();
            if self.inner.block_started_count.load(Ordering::SeqCst) >= count {
                return;
            }
            notified.await;
        }
    }

    pub fn block_started_count(&self) -> usize {
        self.inner.block_started_count.load(Ordering::SeqCst)
    }

    pub fn release_block(&self) {
        self.inner.block_release_flag.store(true, Ordering::SeqCst);
        self.inner.block_release.notify_waiters();
    }
}

fn record(
    inner: &Inner,
    headers: &HeaderMap,
    body: &Value,
    token: Option<&str>,
    method: &str,
    session: Option<&str>,
) {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let tool = body
        .get("params")
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    inner.requests.lock().unwrap().push(Recorded {
        token: token.map(str::to_string),
        auth,
        method: method.to_string(),
        session: session.map(str::to_string),
        tool,
        body: body.to_string(),
    });
}

async fn post_mcp(
    State(inner): State<Arc<Inner>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let id = body.get("id").cloned().filter(|id| !id.is_null());
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let token = auth
        .as_deref()
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_string);
    let allowed = match &token {
        Some(token) => {
            let allowed = inner.tokens.lock().unwrap().contains(token);
            allowed && !inner.revoked.lock().unwrap().contains(token)
        }
        None => inner.allow_anonymous.load(Ordering::SeqCst),
    };
    let header_session = headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    if !allowed {
        record(
            &inner,
            &headers,
            &body,
            token.as_deref(),
            &method,
            header_session.as_deref(),
        );
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "unauthorized",
        )
            .into_response();
    }
    if method == "initialize" {
        let delay = inner.init_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let sid = format!(
            "fake-session-{}",
            inner.next_session.fetch_add(1, Ordering::SeqCst)
        );
        inner
            .sessions
            .lock()
            .unwrap()
            .insert(sid.clone(), token.clone());
        let key = token.clone().unwrap_or_default();
        *inner.init_counts.lock().unwrap().entry(key).or_insert(0) += 1;
        record(
            &inner,
            &headers,
            &body,
            token.as_deref(),
            &method,
            Some(&sid),
        );
        let mut response = Json(json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "result": {
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "fake-workboard", "version": "1" },
                "instructions": inner.instructions,
            }
        }))
        .into_response();
        response
            .headers_mut()
            .insert("mcp-session-id", HeaderValue::from_str(&sid).unwrap());
        return response;
    }
    if let Some(session) = &header_session {
        let valid = inner
            .sessions
            .lock()
            .unwrap()
            .get(session)
            .is_some_and(|stored| stored == &token);
        if !valid {
            record(
                &inner,
                &headers,
                &body,
                token.as_deref(),
                &method,
                Some(session),
            );
            return StatusCode::NOT_FOUND.into_response();
        }
    }
    record(
        &inner,
        &headers,
        &body,
        token.as_deref(),
        &method,
        header_session.as_deref(),
    );
    if id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    match method.as_str() {
        "ping" => Json(json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "result": {}
        }))
        .into_response(),
        "tools/list" => Json(json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "result": {
                "tools": [
                    {
                        "name": "echo",
                        "description": "Fake echo",
                        "inputSchema": {
                            "type": "object",
                            "properties": { "input": { "type": "string" } }
                        }
                    },
                    {
                        "name": "blocked",
                        "description": "Fake blocked",
                        "inputSchema": { "type": "object" }
                    }
                ]
            }
        }))
        .into_response(),
        "tools/call" => {
            let tool = body
                .get("params")
                .and_then(|params| params.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let block = inner.block_tool.lock().unwrap().clone();
            if inner.block_all_tools.load(Ordering::SeqCst)
                || block.as_deref() == Some(tool.as_str())
            {
                inner.block_started_count.fetch_add(1, Ordering::SeqCst);
                inner.block_started.notify_waiters();
                loop {
                    let notified = inner.block_release.notified();
                    if inner.block_release_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    notified.await;
                }
            }
            if tool == "refused" {
                return Json(json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "error": { "code": -32602, "message": "refused by the server" }
                }))
                .into_response();
            }
            let input = body
                .get("params")
                .and_then(|params| params.get("arguments"))
                .and_then(|args| args.get("input"))
                .and_then(Value::as_str)
                .unwrap_or("");
            Json(json!({
                "jsonrpc": "2.0",
                "id": id.unwrap_or(Value::Null),
                "result": {
                    "content": [{ "type": "text", "text": format!("fake:{tool}:{input}") }],
                    "isError": false
                }
            }))
            .into_response()
        }
        _ => Json(json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "error": { "code": -32601, "message": "method not found" }
        }))
        .into_response(),
    }
}

async fn delete_mcp(State(inner): State<Arc<Inner>>, headers: HeaderMap) -> StatusCode {
    if let Some(session) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        inner.sessions.lock().unwrap().remove(session);
    }
    StatusCode::NO_CONTENT
}

pub struct Redirector {
    pub url: String,
    pub hits: Arc<AtomicUsize>,
}

pub async fn start_redirector(target: String) -> Redirector {
    let hits = Arc::new(AtomicUsize::new(0));
    let state = (target, hits.clone());
    let app = Router::new().fallback(redirect).with_state(Arc::new(state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Redirector {
        url: format!("http://{addr}/mcp"),
        hits,
    }
}

async fn redirect(State(state): State<Arc<(String, Arc<AtomicUsize>)>>) -> Response {
    state.1.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, state.0.clone())],
    )
        .into_response()
}
