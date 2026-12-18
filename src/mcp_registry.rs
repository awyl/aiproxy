use crate::config::{McpConfig, McpServerConfig};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::PathBuf,
    sync::{Arc, RwLock},
};
use tokio::sync::{Mutex, watch};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedConfig {
    name: String,
    url: Option<String>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    upstream_token: Option<String>,
    token: Option<String>,
}

impl ManagedConfig {
    fn validate(&self) -> Result<(), RegistryError> {
        let name = &self.name;
        if name.is_empty()
            || name.len() > 64
            || name == "skills"
            || name.contains("__")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(RegistryError::Invalid(
                "Use 1–64 letters, digits, hyphens or underscores; 'skills' and '__' are reserved.",
            ));
        }
        match (&self.url, &self.command) {
            (Some(url), None) if self.args.is_empty() && self.env.is_empty() => {
                let url = reqwest::Url::parse(url)
                    .map_err(|_| RegistryError::Invalid("Enter a valid HTTP(S) MCP URL."))?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                {
                    return Err(RegistryError::Invalid(
                        "Use an HTTP(S) URL without embedded credentials or a fragment.",
                    ));
                }
            }
            (None, Some(command))
                if !command.trim().is_empty()
                    && self.upstream_token.is_none()
                    && !command.contains('\0')
                    && self.args.iter().all(|a| !a.contains('\0'))
                    && self.env.iter().all(|(k, v)| {
                        !k.is_empty() && !k.contains(['=', '\0']) && !v.contains('\0')
                    }) => {}
            _ => {
                return Err(RegistryError::Invalid(
                    "Provide either a remote URL or a local command with its arguments and environment.",
                ));
            }
        }
        for token in [&self.token, &self.upstream_token].into_iter().flatten() {
            if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(RegistryError::Invalid(
                    "Tokens must not be empty or contain whitespace.",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    config: ManagedConfig,
    enabled: bool,
}

pub(crate) struct Entry {
    pub cfg: McpServerConfig,
    pub managed: bool,
    pub blocked: Option<&'static str>,
    pub upstream_token: Option<String>,
    pub(crate) generation: watch::Sender<u64>,
    pub(crate) backend: Mutex<Option<crate::mcp::Backend>>,
    pub(crate) per_agent: crate::mcp_per_agent::Pool,
    pub(crate) problem: RwLock<Option<String>>,
}

impl Entry {
    fn configured(cfg: McpServerConfig) -> Self {
        Self::new(cfg, false, None, None, true)
    }

    fn custom(saved: &Saved, blocked: Option<&'static str>) -> Self {
        let managed = &saved.config;
        let cfg = McpServerConfig {
            name: managed.name.clone(),
            url: managed.url.clone(),
            command: managed.command.clone(),
            args: managed.args.clone(),
            env: managed.env.clone(),
            token: managed.token.clone(),
            ..Default::default()
        };
        Self::new(
            cfg,
            true,
            blocked,
            managed.upstream_token.clone(),
            saved.enabled && blocked.is_none(),
        )
    }

    fn new(
        cfg: McpServerConfig,
        managed: bool,
        blocked: Option<&'static str>,
        upstream_token: Option<String>,
        enabled: bool,
    ) -> Self {
        Self {
            cfg,
            managed,
            blocked,
            upstream_token,
            generation: watch::channel(u64::from(enabled)).0,
            backend: Mutex::new(None),
            per_agent: Default::default(),
            problem: RwLock::new(None),
        }
    }

    pub fn enabled(&self) -> bool {
        *self.generation.borrow() % 2 == 1
    }

    fn set_enabled(&self, enabled: bool) {
        if enabled != self.enabled() {
            self.generation.send_modify(|generation| *generation += 1);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RegistryError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("An MCP server already uses that name.")]
    Duplicate,
    #[error("No MCP server with that name.")]
    Missing,
    #[error("YAML-defined MCP servers are read-only.")]
    ReadOnly,
    #[error("{0}")]
    Blocked(&'static str),
    #[error("The MCP registry is shutting down.")]
    ShuttingDown,
    #[error("Could not save MCP settings.")]
    Store(#[from] io::Error),
}

#[derive(Default)]
struct Managed {
    saved: BTreeMap<String, Saved>,
    entries: BTreeMap<String, Arc<Entry>>,
}

pub(crate) struct McpRegistry {
    path: PathBuf,
    allow_stdio: bool,
    yaml: BTreeMap<String, Arc<Entry>>,
    managed: RwLock<Managed>,
    shutting_down: Mutex<bool>,
}

impl McpRegistry {
    pub fn open(config: &McpConfig, path: PathBuf) -> io::Result<Self> {
        let mut registry = Self::new(config, path);
        let saved: BTreeMap<String, Saved> = match fs::read(&registry.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e),
        };
        let mut entries = BTreeMap::new();
        for (name, definition) in &saved {
            definition.config.validate().map_err(io::Error::other)?;
            if name != &definition.config.name {
                return Err(io::Error::other("MCP entry name does not match its key"));
            }
            entries.insert(
                name.clone(),
                Arc::new(Entry::custom(
                    definition,
                    registry.blocked(&definition.config),
                )),
            );
        }
        registry.managed = RwLock::new(Managed { saved, entries });
        Ok(registry)
    }

    pub fn new(config: &McpConfig, path: PathBuf) -> Self {
        Self {
            path,
            allow_stdio: config.allow_dashboard_stdio,
            yaml: config
                .servers
                .iter()
                .map(|cfg| (cfg.name.clone(), Arc::new(Entry::configured(cfg.clone()))))
                .collect(),
            managed: RwLock::default(),
            shutting_down: Mutex::default(),
        }
    }

    pub fn allow_stdio(&self) -> bool {
        self.allow_stdio
    }

    fn per_agent_alias_collision(&self, name: &str) -> bool {
        self.yaml
            .values()
            .any(|entry| entry.cfg.is_per_agent() && entry.cfg.name.eq_ignore_ascii_case(name))
    }

    fn blocked(&self, config: &ManagedConfig) -> Option<&'static str> {
        if self.yaml.contains_key(&config.name) {
            Some("A YAML server now uses this name.")
        } else if self.per_agent_alias_collision(&config.name) {
            Some("A per-agent YAML server uses this name.")
        } else if config.command.is_some() && !self.allow_stdio {
            Some("Dashboard stdio is disabled in YAML.")
        } else {
            None
        }
    }

    pub fn find(&self, name: &str) -> Option<Arc<Entry>> {
        self.yaml.get(name).cloned().or_else(|| {
            self.managed
                .read()
                .unwrap()
                .entries
                .get(name)
                .filter(|entry| entry.blocked.is_none())
                .cloned()
        })
    }

    pub fn entries(&self) -> Vec<Arc<Entry>> {
        self.yaml
            .values()
            .chain(self.managed.read().unwrap().entries.values())
            .cloned()
            .collect()
    }

    fn custom_entry(&self, name: &str) -> Result<Arc<Entry>, RegistryError> {
        self.managed
            .read()
            .unwrap()
            .entries
            .get(name)
            .cloned()
            .ok_or_else(|| {
                if self.yaml.contains_key(name) {
                    RegistryError::ReadOnly
                } else {
                    RegistryError::Missing
                }
            })
    }

    async fn persist(
        &self,
        saved: BTreeMap<String, Saved>,
    ) -> Result<BTreeMap<String, Saved>, RegistryError> {
        let path = self.path.clone();
        Ok(tokio::task::spawn_blocking(move || {
            crate::aliases::persist_json(&path, &saved)?;
            Ok::<_, io::Error>(saved)
        })
        .await
        .map_err(io::Error::other)??)
    }

    async fn while_running(&self) -> Result<tokio::sync::MutexGuard<'_, bool>, RegistryError> {
        let guard = self.shutting_down.lock().await;
        if *guard {
            return Err(RegistryError::ShuttingDown);
        }
        Ok(guard)
    }

    pub async fn shutdown(&self) {
        let mut shutting_down = self.shutting_down.lock().await;
        *shutting_down = true;
        let entries = self.entries();
        for entry in &entries {
            // Invalidate active leases without changing persisted enabled state.
            entry.set_enabled(false);
        }
        drop(shutting_down);
        futures::future::join_all(entries.iter().map(|entry| entry.disconnect())).await;
    }

    pub async fn add(&self, config: ManagedConfig) -> Result<Arc<Entry>, RegistryError> {
        config.validate()?;
        let _update = self.while_running().await?;
        let name = config.name.clone();
        let mut saved = self.managed.read().unwrap().saved.clone();
        if self.yaml.contains_key(&name)
            || saved.contains_key(&name)
            || self.per_agent_alias_collision(&name)
        {
            return Err(RegistryError::Duplicate);
        }
        if let Some(reason) = self.blocked(&config) {
            return Err(RegistryError::Blocked(reason));
        }
        let definition = Saved {
            config,
            enabled: false,
        };
        let entry = Arc::new(Entry::custom(&definition, None));
        saved.insert(name.clone(), definition);
        let saved = self.persist(saved).await?;
        let mut state = self.managed.write().unwrap();
        state.saved = saved;
        state.entries.insert(name, entry.clone());
        Ok(entry)
    }

    pub async fn set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<Arc<Entry>, RegistryError> {
        let _update = self.while_running().await?;
        let entry = self.custom_entry(name)?;
        if let Some(reason) = entry.blocked {
            return Err(RegistryError::Blocked(reason));
        }
        if enabled != entry.enabled() {
            let mut saved = self.managed.read().unwrap().saved.clone();
            saved.get_mut(name).unwrap().enabled = enabled;
            let saved = self.persist(saved).await?;
            self.managed.write().unwrap().saved = saved;
            entry.set_enabled(enabled);
        }
        if !enabled {
            entry.disconnect().await;
        }
        Ok(entry)
    }

    pub async fn remove(&self, name: &str) -> Result<(), RegistryError> {
        let _update = self.while_running().await?;
        let entry = self.custom_entry(name)?;
        let mut saved = self.managed.read().unwrap().saved.clone();
        saved.remove(name);
        let saved = self.persist(saved).await?;
        entry.set_enabled(false);
        entry.disconnect().await;
        let mut state = self.managed.write().unwrap();
        state.saved = saved;
        state.entries.remove(name);
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Lease {
    entry: Arc<Entry>,
    epoch: u64,
    per_agent: Option<crate::mcp_per_agent::PerAgentLease>,
}

impl Entry {
    pub fn lease(self: &Arc<Self>) -> Option<Lease> {
        if self.cfg.is_per_agent() {
            return None;
        }
        let epoch = *self.generation.borrow();
        (epoch % 2 == 1).then(|| Lease {
            entry: self.clone(),
            epoch,
            per_agent: None,
        })
    }

    pub fn per_agent_lease(self: &Arc<Self>, upstream_token: String) -> Option<Lease> {
        if !self.cfg.is_per_agent() {
            return None;
        }
        let epoch = *self.generation.borrow();
        (epoch % 2 == 1).then(|| Lease {
            entry: self.clone(),
            epoch,
            per_agent: Some(crate::mcp_per_agent::PerAgentLease::new(upstream_token)),
        })
    }

    async fn disconnect(&self) {
        if let Some(mut backend) = self.backend.lock().await.take() {
            let _ = backend.client.close().await;
        }
        self.per_agent.close_all().await;
        *self.problem.write().unwrap() = None;
    }
}

impl Lease {
    async fn run_shared<T, F, Fut>(
        &self,
        allow_connect: bool,
        action: F,
    ) -> Result<T, rmcp::ErrorData>
    where
        F: FnOnce(rmcp::Peer<rmcp::RoleClient>) -> Fut,
        Fut: std::future::Future<Output = Result<T, rmcp::ErrorData>> + Send,
    {
        let peer = {
            let mut slot = self.entry.backend.lock().await;
            if allow_connect {
                if slot
                    .as_ref()
                    .is_some_and(|backend| backend.client.is_transport_closed())
                {
                    *slot = None;
                }
                if slot.is_none() {
                    let backend = tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        crate::mcp::connect_backend(&self.entry),
                    )
                    .await
                    .map_err(|_| {
                        rmcp::ErrorData::internal_error("MCP initialization timed out", None)
                    })??;
                    *slot = Some(backend);
                }
            }
            slot.as_ref()
                .filter(|backend| !backend.client.is_transport_closed())
                .map(|backend| backend.client.peer().clone())
                .ok_or_else(|| rmcp::ErrorData::internal_error("No live MCP connection", None))?
        };
        action(peer).await
    }

    async fn run<T, F, Fut>(&self, allow_connect: bool, action: F) -> Result<T, rmcp::ErrorData>
    where
        F: FnOnce(rmcp::Peer<rmcp::RoleClient>) -> Fut,
        Fut: std::future::Future<Output = Result<T, rmcp::ErrorData>> + Send,
    {
        let mut active = self.entry.generation.subscribe();
        let result = tokio::select! {
            biased;
            _ = active.wait_for(|value| *value != self.epoch) => {
                return Err(rmcp::ErrorData::internal_error("MCP server was stopped", None));
            }
            value = async {
                if let Some(lease) = &self.per_agent {
                    self.entry.per_agent.run(
                        &self.entry,
                        lease.key(),
                        lease.token(),
                        allow_connect,
                        action,
                    ).await
                } else {
                    self.run_shared(allow_connect, action).await
                }
            } => value,
        };
        // Re-check under the watch read guard so Stop cannot race a late result.
        let current = self.entry.generation.borrow();
        if *current != self.epoch {
            return Err(rmcp::ErrorData::internal_error(
                "MCP server was stopped",
                None,
            ));
        }
        if allow_connect && self.per_agent.is_none() {
            *self.entry.problem.write().unwrap() =
                result.as_ref().err().map(|e| e.message.to_string());
        }
        result
    }

    pub async fn details(&self) -> Result<serde_json::Value, rmcp::ErrorData> {
        use rmcp::model::PaginatedRequestParams;
        use serde_json::json;
        self.run(false, |peer| async move {
            let info = peer.peer_info()
                .ok_or_else(|| rmcp::ErrorData::internal_error("No MCP initialization metadata", None))?;
            let mut tools = Vec::new();
            let mut problem = None;
            if info.capabilities.tools.is_some() {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
                let mut cursor = None;
                // shortcut: bound dashboard inspection; add UI paging if catalogs exceed 16 pages.
                for page in 0..16 {
                    let params = cursor.take().map(|cursor| PaginatedRequestParams::default().with_cursor(Some(cursor)));
                    match tokio::time::timeout_at(deadline, peer.list_tools(params)).await {
                        Ok(Ok(result)) => {
                            tools.extend(result.tools.into_iter().map(|tool| json!({
                                "name": tool.name,
                                "description": tool.description,
                                "inputSchema": tool.input_schema,
                            })));
                            cursor = result.next_cursor;
                            if cursor.is_none() { break; }
                            if page == 15 { problem = Some("Only the first 16 pages of tools are shown."); }
                        }
                        Ok(Err(_)) => { problem = Some("MCP tool discovery failed."); break; }
                        Err(_) => { problem = Some("MCP tool discovery timed out."); break; }
                    }
                }
            }
            Ok(json!({
                "server": info.server_info.as_ref().map(|server| json!({"name": server.name, "version": server.version})),
                "protocolVersion": info.protocol_version,
                "capabilities": info.capabilities,
                "instructions": info.instructions,
                "tools": tools,
                "toolProblem": problem,
            }))
        }).await
    }

    pub async fn instructions(&self) -> Result<Option<String>, rmcp::ErrorData> {
        if self.per_agent.is_some() {
            self.run(true, |peer| async move {
                // Revalidate revoked credentials before returning cached metadata.
                tokio::time::timeout(std::time::Duration::from_secs(10), peer.list_tools(None))
                    .await
                    .map_err(|_| {
                        rmcp::ErrorData::internal_error("MCP metadata revalidation timed out", None)
                    })?
                    .map_err(|_| {
                        rmcp::ErrorData::internal_error("MCP metadata revalidation failed", None)
                    })?;
                Ok(peer.peer_info().and_then(|info| info.instructions.clone()))
            })
            .await
        } else {
            self.run(true, |peer| async move {
                Ok(peer.peer_info().and_then(|info| info.instructions.clone()))
            })
            .await
        }
    }

    pub async fn list_tools(&self) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        self.run(true, |peer| async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), peer.list_tools(None))
                .await
                .map_err(|_| rmcp::ErrorData::internal_error("MCP tool discovery timed out", None))?
                .map_err(|_| rmcp::ErrorData::internal_error("MCP tool discovery failed", None))
        })
        .await
    }

    pub async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        self.run(true, |peer| async move {
            peer.call_tool(request)
                .await
                .map_err(|_| rmcp::ErrorData::internal_error("MCP tool call failed", None))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(name: &str) -> ManagedConfig {
        serde_json::from_value(
            serde_json::json!({"name": name, "url": "http://127.0.0.1:9000/mcp"}),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn managed_mcp_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        let cfg = McpConfig::default();
        let registry = McpRegistry::open(&cfg, path.clone()).unwrap();
        registry.add(remote("remote")).await.unwrap();
        assert!(!registry.find("remote").unwrap().enabled());
        registry.set_enabled("remote", true).await.unwrap();
        let reopened = McpRegistry::open(&cfg, path.clone()).unwrap();
        assert!(reopened.find("remote").unwrap().enabled());
        reopened.remove("remote").await.unwrap();
        assert!(
            McpRegistry::open(&cfg, path)
                .unwrap()
                .find("remote")
                .is_none()
        );
    }

    #[tokio::test]
    async fn rejects_ambiguous_names_and_unsafe_definitions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        let registry = McpRegistry::open(&McpConfig::default(), path.clone()).unwrap();
        for invalid in ["skills", "two__parts", "../escape", "", "remote:token"] {
            assert!(registry.add(remote(invalid)).await.is_err(), "{invalid}");
        }
        for input in [
            serde_json::json!({"name":"test","url":"https://secret@host/mcp"}),
            serde_json::json!({"name":"test","url":"file:///tmp/mcp"}),
            serde_json::json!({"name":"test","command":"echo"}),
            serde_json::json!({"name":"test","url":"http://127.0.0.1","command":"echo"}),
        ] {
            assert!(
                registry
                    .add(serde_json::from_value(input).unwrap())
                    .await
                    .is_err()
            );
        }
        assert!(
            serde_json::from_value::<ManagedConfig>(serde_json::json!({
                "name":"test","url":"http://127.0.0.1","api_key_env":"SECRET"
            }))
            .is_err()
        );
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn failed_save_preserves_state_and_yaml_name_wins_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        let registry = McpRegistry::open(&McpConfig::default(), path.clone()).unwrap();
        registry.add(remote("remote")).await.unwrap();
        let cfg = McpConfig {
            servers: vec![McpServerConfig {
                name: "remote".into(),
                command: Some("trusted".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let reopened = McpRegistry::open(&cfg, path.clone()).unwrap();
        assert_eq!(
            reopened.find("remote").unwrap().cfg.command.as_deref(),
            Some("trusted")
        );
        assert!(reopened.add(remote("remote")).await.is_err());
        assert!(reopened.set_enabled("remote", false).await.is_err());
        reopened.remove("remote").await.unwrap();
        assert!(reopened.find("remote").unwrap().enabled());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(registry.set_enabled("remote", true).await.is_err());
        assert!(!registry.find("remote").unwrap().enabled());
    }

    #[tokio::test]
    async fn per_agent_auth_registry_blocks_shared_lease_and_reassignment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        let cfg: McpConfig = serde_yaml::from_str(
            "servers:\n  - name: workboard\n    url: http://127.0.0.1:3000/mcp\n    connection_mode: per-agent\n",
        )
        .unwrap();
        let saved = serde_json::json!({
            "WorkBoard": {
                "config": {"name": "WorkBoard", "url": "http://127.0.0.1:9000/mcp"},
                "enabled": true
            }
        });
        std::fs::write(&path, saved.to_string()).unwrap();
        let registry = McpRegistry::open(&cfg, path).unwrap();
        let entry = registry.find("workboard").unwrap();
        assert!(entry.cfg.is_per_agent());
        assert!(entry.lease().is_none());
        assert!(registry.find("WorkBoard").is_none());
        for name in ["WorkBoard", "WORKBOARD"] {
            assert!(registry.add(remote(name)).await.is_err(), "{name}");
        }
        let shared = McpRegistry::new(
            &McpConfig {
                servers: vec![McpServerConfig {
                    name: "shared".into(),
                    url: Some("http://127.0.0.1:9000/mcp".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            dir.path().join("shared.json"),
        );
        assert!(shared.find("shared").unwrap().lease().is_some());
    }
}
