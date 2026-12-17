//! Server assembly: providers -> registry -> AppState -> routers, listener.
//! Real MCP hosting lands in Task 12 (placeholder now).

use crate::api::AppState;
use crate::api::anthropic::anthropic_router_with_subs;
use crate::api::openai::openai_router_with_subs;
use crate::config::Config;
use crate::discovery::ModelRegistry;
use crate::mcp_registry::McpRegistry;
use crate::providers::build_providers_with_versions;
use axum::Router;
use axum::routing::{get, post};
use std::sync::Arc;
use thiserror::Error;
use tokio::net::TcpListener;

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("bind failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("mcp setup failed: {0}")]
    Mcp(String),
    #[error("work board setup failed: {0}")]
    WorkBoard(String),
    #[error("skills state setup failed: {0}")]
    Skills(std::io::Error),
    #[error("config error: {0}")]
    Config(#[from] crate::config::ConfigError),
}

/// Codex OAuth endpoints. Defaults come from the env hooks
/// (`AIPROXY_CODEX_AUTH_BASE_URL`, `AIPROXY_CODEX_TOKEN_URL`) so integration
/// tests can point a real daemon at mock servers instead of mutating
/// process-global env mid-run.
#[derive(Debug, Clone)]
pub struct CodexOptions {
    pub auth_base_url: String,
    pub token_url: String,
    pub release_url: Option<String>,
}

impl CodexOptions {
    pub fn from_env() -> Self {
        Self {
            auth_base_url: crate::codex_oauth::auth_base_url(),
            token_url: crate::codex_oauth::token_url(),
            release_url: Some(crate::codex_client_versions::RELEASE_URL.into()),
        }
    }
}

/// Build the app. Binds per `config.bind` unless `port_override` is set
/// (CLI `--port`), which replaces the port portion of the bind string.
/// `config_path` locates on-disk state that sits next to the config file
/// (Codex OAuth tokens).
pub async fn build_with_port(
    config: Config,
    config_path: std::path::PathBuf,
    port_override: Option<u16>,
) -> Result<(TcpListener, Router), ServerError> {
    build_with_options(config, config_path, port_override, CodexOptions::from_env()).await
}

/// `build_with_port` with the Codex endpoints supplied explicitly.
pub async fn build_with_options(
    config: Config,
    config_path: std::path::PathBuf,
    port_override: Option<u16>,
    codex: CodexOptions,
) -> Result<(TcpListener, Router), ServerError> {
    let (listener, app, _) = assemble(config, config_path, port_override, codex).await?;
    Ok((listener, app))
}

async fn assemble(
    config: Config,
    config_path: std::path::PathBuf,
    port_override: Option<u16>,
    codex: CodexOptions,
) -> Result<(TcpListener, Router, Arc<McpRegistry>), ServerError> {
    let (host, port) = config.bind_host_port()?;
    let port = port_override.unwrap_or(port);
    let path = crate::aliases::runtime_state_path(&config_path, "aiproxy-skills.json");
    let skills = Arc::new(crate::skills::SkillsStore::open(path).map_err(ServerError::Skills)?);

    let codex_managers = Arc::new(crate::providers::create_codex_managers(
        &config,
        Some(config_path.as_path()),
        &codex.token_url,
    ));
    let versions = Arc::new(crate::codex_client_versions::CodexClientVersions::load(
        crate::aliases::runtime_state_path(&config_path, "aiproxy-codex-release.json"),
        codex.release_url,
    ));
    let providers = build_providers_with_versions(&config, &codex_managers, versions.clone());
    let mut visibility_defaults = std::collections::BTreeMap::new();
    for (upstream, provider) in config.upstreams.iter().zip(&providers) {
        let Some(default) = provider.free_only_default() else {
            if upstream.free_models_only.is_some() {
                return Err(crate::config::ConfigError::Invalid(format!(
                    "upstream '{}': free_models_only is not supported",
                    provider.id()
                ))
                .into());
            }
            continue;
        };
        // Only these two kinds were covered by the old global setting.
        let inherits_legacy = matches!(
            upstream.kind,
            crate::config::UpstreamKind::Openrouter | crate::config::UpstreamKind::Nvidia
        );
        visibility_defaults.insert(
            provider.id().to_owned(),
            crate::model_visibility::VisibilityDefault {
                state_key: format!("{}={}", upstream.kind.as_str(), upstream.effective_name()),
                free_only: upstream
                    .free_models_only
                    .or(config.free_models_only.filter(|_| inherits_legacy))
                    .unwrap_or(default),
                inherits_legacy,
            },
        );
    }
    let aliases_path = crate::aliases::alias_state_path(&config_path);
    let aliases = crate::aliases::AliasStore::load(aliases_path.clone()).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("alias state {}: {e}", aliases_path.display()),
        )
    })?;
    tracing::info!(path = %aliases_path.display(), "model alias state");
    let mut registry = ModelRegistry::with_aliases(providers, aliases)?;
    registry.codex_versions = versions;
    registry.metadata = crate::model_metadata::ModelMetadata::load(
        crate::aliases::runtime_state_path(&config_path, "aiproxy-model-metadata.json"),
    );
    let visibility_path =
        crate::aliases::runtime_state_path(&config_path, "aiproxy-model-visibility.json");
    registry.visibility = crate::model_visibility::ModelVisibility::load(
        visibility_path.clone(),
        visibility_defaults,
    )
    .map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!(
                "model visibility state {}: {error}",
                visibility_path.display()
            ),
        )
    })?;
    tracing::info!(path = %visibility_path.display(), "model visibility state");
    let registry = Arc::new(registry);
    registry.refresh().await;
    let kinds: std::collections::BTreeSet<_> = config
        .upstreams
        .iter()
        .map(|upstream| upstream.kind.as_str())
        .filter(|kind| crate::model_metadata::KINDS.contains(kind))
        .collect();
    if !kinds.is_empty() {
        let registry = Arc::downgrade(&registry);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(4 * 60 * 60));
            loop {
                tick.tick().await;
                let Some(registry) = registry.upgrade() else {
                    break;
                };
                registry.metadata.refresh(&kinds).await;
            }
        });
    }

    // Codex background refresh: wake up every ~10 min (plus jitter), refresh
    // any access token inside the 60-minute margin. The manager coalesces
    // concurrent refreshes and backs off on failures.
    for manager in codex_managers.values() {
        // Say where credentials are looked for, at boot. "The login vanished
        // after a restart" is almost always this path pointing at a directory
        // that did not survive the restart (e.g. only the config file is
        // mounted), and the log is the only place that shows it.
        let state = manager.status().await;
        tracing::info!(
            path = %manager.state_path().display(),
            logged_in = matches!(state, crate::codex_oauth::CodexStatus::LoggedIn { .. }),
            "codex credentials"
        );
        let manager = manager.clone();
        tokio::spawn(async move {
            loop {
                let jitter = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| u64::from(d.subsec_nanos()) % 60)
                    .unwrap_or(0);
                tokio::time::sleep(std::time::Duration::from_secs(10 * 60 + jitter)).await;
                manager.background_tick().await;
            }
        });
    }

    let refresh_secs = config.model_refresh_secs;
    if refresh_secs > 0 {
        let reg = registry.clone();
        tokio::spawn(async move {
            let period = std::time::Duration::from_secs(refresh_secs);
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            loop {
                tick.tick().await;
                reg.refresh().await;
            }
        });
    }

    let ids = config.provider_ids();
    let mut subscriptions = std::collections::HashMap::new();
    for (u, id) in config.upstreams.iter().zip(&ids) {
        match u.subscription_token() {
            Some(Some(tok)) => {
                subscriptions.insert(id.clone(), Some(tok));
                tracing::info!(upstream = %id, "subscription-gated upstream enabled");
            }
            Some(None) => {
                tracing::error!(
                    upstream = %id,
                    token_env = u.token_env.as_deref().unwrap_or(""),
                    "upstream subscription token_env set but env var missing/empty — upstream is deny-all"
                );
                subscriptions.insert(id.clone(), None);
            }
            None => {}
        }
    }
    let subscription_values: Vec<String> = subscriptions.values().flatten().cloned().collect();

    let token = config.effective_token();
    if token.is_none() && subscription_values.is_empty() {
        tracing::warn!("no auth token configured — API is unauthenticated");
    }
    let usage = crate::usage::UsageTracker::new();
    let state = AppState {
        registry,
        embeddings: std::sync::Arc::new(crate::embeddings::EmbeddingManager::new(
            &config.embeddings,
        )),
        token: token.clone(),
        subscriptions,
        usage: usage.clone(),
        codex_managers: codex_managers.clone(),
        codex_auth_base: codex.auth_base_url.clone(),
        codex_flows: Default::default(),
    };

    // Background usage fetcher for upstreams with billing endpoints.
    let usage_fetchers: Vec<crate::usage::FetcherConfig> = config
        .upstreams
        .iter()
        .zip(ids)
        .filter(|(u, _)| {
            matches!(
                u.kind,
                crate::config::UpstreamKind::Minimax
                    | crate::config::UpstreamKind::Openrouter
                    | crate::config::UpstreamKind::Zai
                    | crate::config::UpstreamKind::OpencodeGo
                    | crate::config::UpstreamKind::OpenAiCodex
            )
        })
        .map(|(u, provider_name)| {
            let codex_manager = if u.kind == crate::config::UpstreamKind::OpenAiCodex {
                codex_managers.get(&provider_name).cloned()
            } else {
                None
            };
            crate::usage::FetcherConfig {
                kind: u.kind.as_str().to_string(),
                provider_name,
                api_key: u.api_key(),
                base_url: u.base_url.clone(),
                codex_manager,
            }
        })
        .collect();
    crate::usage::spawn_refresh(usage, usage_fetchers, 60);

    // Embedding models: idle reaper (unload after idle_ttl_secs).
    let emb = state.embeddings.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            emb.reaper_round().await;
        }
    });

    let mcp_path = crate::aliases::runtime_state_path(&config_path, "aiproxy-mcp-servers.json");
    let mut mcp_registry = crate::mcp_registry::McpRegistry::open(&config.mcp, mcp_path.clone())
        .map_err(|e| ServerError::Mcp(format!("state {}: {e}", mcp_path.display())))?;
    if config.work_board.enabled {
        mcp_registry
            .reserve_work_board()
            .map_err(|e| ServerError::WorkBoard(format!("MCP name collision: {e}")))?;
    }
    let mcp_registry = Arc::new(mcp_registry);
    let mcp_router = crate::mcp::mcp_router(
        mcp_registry.clone(),
        token.clone(),
        &host,
        &config.mcp.allowed_hosts,
    );

    let draft_tokens = crate::skills_mcp::DraftTokens::default();
    // MCP multiplexer: single /mcp endpoint aggregating all servers
    let multiplex_state = crate::mcp_multiplexer::McpMultiplexState {
        registry: mcp_registry.clone(),
        global_token: token.clone(),
        skills: Some(crate::skills_mcp::Handler(
            skills.clone(),
            draft_tokens.clone(),
        )),
    };
    let multiplex_router =
        crate::mcp_multiplexer::mcp_multiplex_route().with_state(multiplex_state);

    let dashboard = crate::dashboard_auth::DashboardAuth::new(
        token
            .clone()
            .filter(|t| !t.trim().is_empty() && !subscription_values.contains(t)),
    );
    let presence = crate::presence::Presence::default();
    let board = if config.work_board.enabled {
        let global = token
            .clone()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                ServerError::WorkBoard("work board requires a nonblank global token".to_owned())
            })?;
        if subscription_values.iter().any(|value| value == &global) {
            return Err(ServerError::WorkBoard(
                "global token must differ from every subscription token".to_owned(),
            ));
        }
        let board_token = if let Some(env) = &config.work_board.token_env {
            let value = std::env::var(env)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    ServerError::WorkBoard(format!(
                        "work board token_env '{env}' is missing or blank"
                    ))
                })?;
            if value == global || subscription_values.iter().any(|item| item == &value) {
                return Err(ServerError::WorkBoard(
                    "work board token must differ from global and subscription tokens".to_owned(),
                ));
            }
            value
        } else {
            global
        };
        let path = config.work_board.state_path.clone().map_or_else(
            || crate::aliases::runtime_state_path(&config_path, "board.json"),
            |path| {
                if path.is_absolute() {
                    path
                } else {
                    config_path
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .unwrap_or(std::path::Path::new("."))
                        .join(path)
                }
            },
        );
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|error| {
                ServerError::WorkBoard(format!("state directory {}: {error}", parent.display()))
            })?;
        }
        let board = crate::work_board::Board::open(path.clone()).map_err(|error| {
            ServerError::WorkBoard(format!("state {}: {error}", path.display()))
        })?;
        Some((Arc::new(board), board_token))
    } else {
        None
    };
    let presence_check_in = crate::auth::apply_auth(
        presence.check_in(),
        crate::auth::auth_state(token.clone(), &subscription_values),
    );
    let presence_dashboard = dashboard.api(presence.dashboard());
    let board_enabled = board.is_some();
    let mut page_routes = Router::new()
        .route(
            "/usage",
            get(move || async move { crate::pages::usage_page_with_board(board_enabled) }),
        )
        .route(
            "/connected",
            get(move || async move {
                crate::pages::with_page_frame(
                    include_str!("connected_page.html"),
                    "/connected",
                    board_enabled,
                )
            }),
        )
        .route(
            "/models",
            get(move || async move { crate::pages::models_page_with_board(board_enabled) }),
        )
        .route(
            "/aliases",
            get(move || async move { crate::aliases::aliases_page_with_board(board_enabled) }),
        )
        .route(
            "/setup",
            get(move || async move { crate::setup::setup_page_with_board(board_enabled) }),
        )
        .route(
            "/mcp",
            get(move || async move {
                crate::pages::with_page_frame(include_str!("mcp_page.html"), "/mcp", board_enabled)
            }),
        )
        .route(
            "/skills",
            get(move || async move {
                crate::pages::with_page_frame(
                    include_str!("skills_page.html"),
                    "/skills",
                    board_enabled,
                )
            }),
        );
    if board_enabled {
        page_routes = page_routes.route("/work-board", get(crate::work_board::web::page));
    }
    let dashboard_pages = dashboard.pages(page_routes);
    let dashboard_api = dashboard
        .api(
            Router::new()
                .route(
                    "/api/aliases",
                    get(crate::aliases::aliases_api).put(crate::aliases::save_aliases),
                )
                .route(
                    "/api/models",
                    get(crate::pages::models_api).put(crate::pages::set_models_visibility),
                )
                .route("/api/reload", post(crate::pages::reload_models))
                .route("/api/codex/start", post(crate::setup::codex_start))
                .route("/api/codex/complete", post(crate::setup::codex_complete))
                .route("/api/codex/status", get(crate::setup::codex_status))
                .route("/api/codex/providers", get(crate::setup::codex_providers)),
        )
        .with_state(state.clone());
    let mcp_admin_api = dashboard.api(crate::mcp_admin::router(mcp_registry.clone()));
    let hosts = crate::mcp::mcp_allowed_hosts(&host, &config.mcp.allowed_hosts);
    let skill_admin_api = dashboard.api(crate::skills_api::router(
        skills.clone(),
        draft_tokens.clone(),
        crate::skills_github::Github::new().map_err(std::io::Error::other)?,
    ));
    let work_board_api = board.as_ref().map(|(board, _)| {
        dashboard.api(crate::work_board::web::api(board.clone(), presence.clone()))
    });
    let work_board_mcp =
        board.map(|(board, token)| crate::work_board::mcp_router(board, token, hosts.clone()));

    let mut app = Router::new()
        .route(
            "/",
            get(|| async { axum::response::Redirect::to("/usage") }),
        )
        .route("/healthz", get(|| async { "ok" }))
        .merge(openai_router_with_subs(token.clone(), &subscription_values))
        .merge(anthropic_router_with_subs(token, &subscription_values))
        .with_state(state)
        .merge(mcp_router)
        .merge(multiplex_router)
        .merge(mcp_admin_api)
        .merge(dashboard_pages)
        .merge(presence_check_in)
        .merge(presence_dashboard)
        .merge(dashboard_api)
        .merge(skill_admin_api)
        .merge(dashboard.routes())
        .merge(crate::skills_mcp::router(skills, draft_tokens, hosts));
    if let Some(router) = work_board_api {
        app = app.merge(router);
    }
    if let Some(router) = work_board_mcp {
        app = app.merge(router);
    }
    let listener = TcpListener::bind((host.as_str(), port)).await?;
    Ok((listener, app, mcp_registry))
}

pub async fn build(
    config: Config,
    config_path: std::path::PathBuf,
) -> Result<(TcpListener, Router), ServerError> {
    build_with_port(config, config_path, None).await
}

pub async fn run(config: Config, config_path: std::path::PathBuf) -> Result<(), ServerError> {
    run_with_port(config, config_path, None).await
}

pub async fn run_with_port(
    config: Config,
    config_path: std::path::PathBuf,
    port_override: Option<u16>,
) -> Result<(), ServerError> {
    let (listener, app, mcp) =
        assemble(config, config_path, port_override, CodexOptions::from_env()).await?;
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let sigterm = async {
        #[cfg(unix)]
        terminate.recv().await;
        #[cfg(not(unix))]
        std::future::pending::<()>().await;
    };
    let (stop_accepting, shutdown) = tokio::sync::oneshot::channel();
    let http = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = shutdown.await;
    });
    let (result, ()) = tokio::join!(http, async {
        tokio::select! {
            _ = sigterm => {}
            result = tokio::signal::ctrl_c() => {
                if let Err(error) = result {
                    tracing::error!(%error, "Ctrl+C signal listener failed");
                }
            }
        }
        let _ = stop_accepting.send(());
        // Cancel MCP calls during the HTTP drain, not after it.
        mcp.shutdown().await;
    });
    result.map_err(Into::into)
}
