//! Model registry + discovery: parallel per-provider model fetch, prefixed
//! catalog, prefix resolution for the API layer.

use crate::provider::{Model, ModelSurface, Provider};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::task::JoinSet;

pub struct ModelRegistry {
    pub(crate) visibility: crate::model_visibility::ModelVisibility,
    aliases: crate::aliases::AliasStore,
    providers: Vec<Arc<dyn Provider>>,
    pub(crate) metadata: crate::model_metadata::ModelMetadata,
    pub(crate) codex_versions: Arc<crate::codex_client_versions::CodexClientVersions>,
    refresh_lock: tokio::sync::Mutex<()>,
    catalog: RwLock<BTreeMap<String, Vec<Model>>>,
    /// Last probe failure per provider, kept so the `/models` page can show why
    /// a provider has no models (a failed probe retains last-known entries, so
    /// the count alone does not say a probe failed).
    last_errors: RwLock<BTreeMap<String, String>>,
}

impl std::fmt::Debug for ModelRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelRegistry")
            .field(
                "provider_ids",
                &self.providers.iter().map(|p| p.id()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// One provider's slice of the catalog, for the `/models` page: the models as
/// stored (no `{prefix}/`), plus why the last probe failed if it did.
#[derive(Debug, Clone)]
pub struct ProviderCatalog {
    pub id: String,
    pub models: Vec<Model>,
    pub error: Option<String>,
    pub client_version: Option<String>,
}

/// Next error map for a discovery round: a provider that answered clears its
/// error, a failure sets it, and a provider not in this round keeps what it had.
fn merge_errors(
    prev: &BTreeMap<String, String>,
    failed: &[(String, String)],
    answered: &[String],
) -> BTreeMap<String, String> {
    let mut next = prev.clone();
    for id in answered {
        next.remove(id);
    }
    for (id, error) in failed {
        next.insert(id.clone(), error.clone());
    }
    next
}

/// Outcome of one provider's discovery round (`refresh_report`).
#[derive(Debug, Clone)]
pub struct RefreshOutcome {
    pub id: String,
    /// Models now in the catalog for this provider (last-known count if the
    /// probe failed).
    pub models: usize,
    /// `None` when the probe answered; the failure otherwise.
    pub error: Option<String>,
}

// Use the first matching entry, just as the flattened catalog does.
fn find_model<'a>(
    catalog: &'a BTreeMap<String, Vec<Model>>,
    provider: &str,
    model: &str,
) -> Option<&'a Model> {
    catalog
        .get(provider)?
        .iter()
        .find(|entry| entry.id == model)
}

impl ModelRegistry {
    pub fn new(providers: Vec<Arc<dyn Provider>>) -> Self {
        Self {
            visibility: crate::model_visibility::ModelVisibility::memory(
                providers
                    .iter()
                    .filter_map(|provider| {
                        let free_only = provider.free_only_default()?;
                        Some((
                            provider.id().to_owned(),
                            crate::model_visibility::VisibilityDefault {
                                state_key: provider.id().to_owned(),
                                free_only,
                                inherits_legacy: false,
                            },
                        ))
                    })
                    .collect(),
            ),
            aliases: crate::aliases::AliasStore::memory(),
            providers,
            metadata: Default::default(),
            codex_versions: Arc::default(),
            refresh_lock: tokio::sync::Mutex::new(()),
            catalog: RwLock::new(BTreeMap::new()),
            last_errors: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn with_aliases(
        providers: Vec<Arc<dyn Provider>>,
        aliases: crate::aliases::AliasStore,
    ) -> std::io::Result<Self> {
        if providers.iter().any(|p| p.id() == "default") {
            return Err(crate::aliases::invalid(
                "provider prefix 'default' is reserved for aliases",
            ));
        }
        let mut registry = Self::new(providers);
        registry.aliases = aliases;
        Ok(registry)
    }

    pub fn aliases(&self) -> &crate::aliases::AliasStore {
        &self.aliases
    }

    pub fn replace_aliases(
        &self,
        map: BTreeMap<String, crate::aliases::AliasTargets>,
    ) -> std::io::Result<()> {
        self.aliases.replace_checked(map, |old, next| {
            let catalog = self.catalog.read().unwrap();
            for (id, targets) in next {
                // an unchanged mapping keeps any unavailable targets it already had
                if old.get(id) == Some(targets) {
                    continue;
                }
                let mut surface = None;
                for target in targets {
                    let entry = target.split_once('/')
                        .and_then(|(provider, model)| find_model(&catalog, provider, model))
                        .filter(|entry| entry.surface != ModelSurface::Unknown)
                        .ok_or_else(|| crate::aliases::invalid(format!("target '{target}' is not an available inference model with a known wire surface")))?;
                    if surface.is_some_and(|seen| seen != entry.surface) {
                        return Err(crate::aliases::invalid(format!("alias '{id}' mixes wire surfaces; every target must share one surface")));
                    }
                    surface = Some(entry.surface);
                }
            }
            Ok(())
        })
    }

    pub fn alias_models(&self) -> Vec<(Model, String)> {
        self.alias_models_from(&self.models())
    }

    /// Resolve aliases against the same sorted snapshot used for the model list.
    pub(crate) fn alias_models_from(&self, models: &[Model]) -> Vec<(Model, String)> {
        self.aliases
            .snapshot()
            .into_iter()
            .filter_map(|(id, targets)| {
                let (index, target) = targets.into_iter().find_map(|target| {
                    let index = models.binary_search_by(|m| m.id.cmp(&target)).ok()?;
                    (models[index].surface != ModelSurface::Unknown).then_some((index, target))
                })?;
                let mut model = models[index].clone();
                model.id = id.clone();
                model.display_name = Some(id);
                Some((model, target))
            })
            .collect()
    }

    /// Fetch every provider's model list in parallel, with a per-provider
    /// timeout. Failing providers are logged and skipped; last-known
    /// catalog entries for them are retained.
    pub async fn refresh(&self) {
        let _ = self.refresh_report().await;
    }

    /// One discovery round, reporting per provider what happened — the same
    /// work as `refresh`, but the failures come back to the caller instead of
    /// only reaching the log (`POST /api/reload` shows them).
    pub async fn refresh_report(&self) -> Vec<RefreshOutcome> {
        let _guard = self.refresh_lock.lock().await;
        if self
            .providers
            .iter()
            .any(|provider| provider.needs_codex_release())
        {
            self.codex_versions.refresh().await;
        }
        let mut set = JoinSet::new();
        for p in &self.providers {
            let p = p.clone();
            set.spawn(async move {
                // NVIDIA also fetches a filtered web catalog and its remaining
                // pages. Preserve the usual discovery deadline for other kinds.
                let secs = if p.id().split('=').next() == Some("nvidia") {
                    30
                } else {
                    10
                };
                let deadline = tokio::time::timeout(Duration::from_secs(secs), p.probe_models());
                match deadline.await {
                    Ok(Ok(models)) => (p.id().to_string(), Some(models), None),
                    Ok(Err((e, fallback))) => {
                        tracing::warn!(provider = %p.id(), "model discovery failed: {e:?}");
                        (
                            p.id().to_string(),
                            (!fallback.is_empty()).then_some(fallback),
                            Some(format!("{e:?}")),
                        )
                    }
                    Err(_) => {
                        tracing::warn!(provider = %p.id(), "model discovery timed out");
                        (
                            p.id().to_string(),
                            None,
                            Some(format!("timed out after {secs}s")),
                        )
                    }
                }
            });
        }
        let mut updated: BTreeMap<String, Vec<Model>> = BTreeMap::new();
        let mut failed: Vec<(String, String)> = Vec::new();
        let mut fallbacks = BTreeMap::new();
        while let Some(res) = set.join_next().await {
            if let Ok((id, models, error)) = res {
                if let Some(error) = error {
                    if let Some(models) = models {
                        fallbacks.insert(id.clone(), models);
                    }
                    failed.push((id, error));
                } else if let Some(models) = models {
                    updated.insert(id, models);
                }
            }
        }
        // retain last-known entries for providers that failed this round
        {
            let cat = self.catalog.read().unwrap();
            for (id, models) in cat.iter() {
                updated.entry(id.clone()).or_insert_with(|| {
                    let mut models = models.clone();
                    // Availability can be retained, but a free offer may have expired.
                    for model in &mut models {
                        model.free = false;
                    }
                    models
                });
            }
        }
        for (id, models) in fallbacks {
            updated.entry(id).or_insert(models);
        }
        // counts come after the retain, so they show what a client will actually
        // see (a failed probe keeps serving last-known models)
        let mut report: Vec<RefreshOutcome> = updated
            .iter()
            .map(|(id, models)| RefreshOutcome {
                id: id.clone(),
                models: models.len(),
                error: None,
            })
            .collect();
        for (id, error) in &failed {
            match report.iter_mut().find(|r| &r.id == id) {
                Some(entry) => entry.error = Some(error.clone()),
                None => report.push(RefreshOutcome {
                    id: id.clone(),
                    models: 0,
                    error: Some(error.clone()),
                }),
            }
        }
        report.sort_by(|a, b| a.id.cmp(&b.id));
        *self.catalog.write().unwrap() = updated;
        // `updated` also holds the retained entries of providers that failed, so
        // pass only the ids that actually answered this round.
        let answered: Vec<String> = report
            .iter()
            .filter(|r| r.error.is_none())
            .map(|r| r.id.clone())
            .collect();
        let next = {
            let errors = self.last_errors.read().unwrap();
            merge_errors(&errors, &failed, &answered)
        };
        *self.last_errors.write().unwrap() = next;
        report
    }

    /// Catalog as served, grouped by provider (models keep their bare ids), with
    /// the last probe error. One entry per configured provider, in registry
    /// order — a provider with nothing discovered still appears, which is the
    /// case worth looking at.
    pub fn catalog_snapshot(&self) -> Vec<ProviderCatalog> {
        let cat = self.catalog.read().unwrap();
        let errors = self.last_errors.read().unwrap();
        self.providers
            .iter()
            .map(|p| {
                let id = p.id().to_string();
                ProviderCatalog {
                    models: cat.get(&id).cloned().unwrap_or_default(),
                    error: errors.get(&id).cloned(),
                    client_version: p.codex_client_version(),
                    id,
                }
            })
            .collect()
    }

    /// Flattened prefixed catalog, sorted by id, deduplicated.
    pub fn models(&self) -> Vec<Model> {
        let cat = self.catalog.read().unwrap();
        let mut out: Vec<Model> = cat
            .iter()
            .flat_map(|(pid, models)| {
                models.iter().map(move |m| Model {
                    id: format!("{pid}/{}", m.id),
                    display_name: m.display_name.clone(),
                    created_at: m.created_at.clone(),
                    free: m.free,
                    surface: m.surface,
                })
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out.dedup_by(|a, b| a.id == b.id);
        out
    }

    /// Apply the listing policy to a resolved inference target, failing closed
    /// for restricted models whose free status is absent or unverified.
    pub(crate) fn model_is_allowed(&self, provider_id: &str, model_id: &str) -> bool {
        if !self.visibility.free_only(provider_id) {
            return true;
        }
        find_model(&self.catalog.read().unwrap(), provider_id, model_id)
            .is_some_and(|model| model.free)
    }

    pub fn provider(&self, id: &str) -> Option<Arc<dyn Provider>> {
        self.providers.iter().find(|p| p.id() == id).cloned()
    }

    pub fn prefixes(&self) -> impl Iterator<Item = &str> {
        self.providers.iter().map(|p| p.id())
    }

    /// Every usable `(provider, model)` for the request, in alias order; direct
    /// IDs yield one candidate. Unavailable alias targets are skipped.
    pub fn resolve_candidates(&self, requested: &str) -> Option<Vec<(String, String)>> {
        let Some(targets) = requested
            .strip_prefix("default/")
            .map(|_| self.aliases.targets(requested))
        else {
            let (pid, model) = requested.split_once('/')?;
            return self
                .prefixes()
                .any(|id| id == pid)
                .then(|| vec![(pid.to_string(), model.to_string())]);
        };
        let catalog = self.catalog.read().unwrap();
        let candidates: Vec<_> = targets?
            .into_iter()
            .filter_map(|target| {
                let (pid, model) = target.split_once('/')?;
                let available = find_model(&catalog, pid, model)
                    .is_some_and(|entry| entry.surface != ModelSurface::Unknown)
                    && self.prefixes().any(|id| id == pid);
                available.then(|| (pid.to_string(), model.to_string()))
            })
            .collect();
        (!candidates.is_empty()).then_some(candidates)
    }

    /// Split "{prefix}/{model}" if the prefix names a known provider; for an
    /// alias, the first available candidate.
    pub fn resolve(&self, prefixed: &str) -> Option<(String, String)> {
        self.resolve_candidates(prefixed)?.into_iter().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Provider;
    use crate::provider::testutil::MockProvider;
    use std::sync::Arc;

    #[test]
    fn request_policy_uses_confirmed_free_status_and_exact_provider_scope() {
        let supported = [
            "openrouter",
            "openrouter=one",
            "nvidia",
            "nvidia=gpu",
            "future-provider",
        ];
        let registry = ModelRegistry::new(
            supported
                .iter()
                .map(|id| {
                    Arc::new(MockProvider::new(id, vec![]).with_free_only(true))
                        as Arc<dyn Provider>
                })
                .collect(),
        );
        for provider in supported {
            registry.catalog.write().unwrap().insert(
                provider.into(),
                vec![Model {
                    id: "vendor/free".into(),
                    display_name: None,
                    created_at: None,
                    surface: ModelSurface::ChatCompletions,
                    free: true,
                }],
            );
            assert!(registry.model_is_allowed(provider, "vendor/free"));
            assert!(!registry.model_is_allowed(provider, "vendor/unknown"));
            registry.catalog.write().unwrap().get_mut(provider).unwrap()[0].free = false;
            assert!(!registry.model_is_allowed(provider, "vendor/free"));
        }
        for provider in ["openai", "opencode-go", "opencode-go=one", "nvidia-other"] {
            assert!(registry.model_is_allowed(provider, "uncataloged"));
        }
        registry
            .visibility
            .set(crate::model_visibility::VisibilitySetting {
                provider: "openrouter=one".into(),
                free_models_only: false,
            })
            .unwrap();
        assert!(registry.model_is_allowed("openrouter=one", "uncataloged"));
        assert!(!registry.model_is_allowed("openrouter", "uncataloged"));
    }

    #[test]
    fn alias_lookup_keeps_nested_model_ids_and_first_catalog_entry() {
        let registry = ModelRegistry::new(vec![Arc::new(MockProvider::new("test", vec![]))]);
        let entry = |id: &str, surface| Model {
            id: id.into(),
            display_name: None,
            created_at: None,
            surface,
            free: false,
        };
        registry.catalog.write().unwrap().insert(
            "test".into(),
            vec![
                entry("vendor/model", ModelSurface::ChatCompletions),
                entry("vendor/duplicate", ModelSurface::Unknown),
                entry("vendor/duplicate", ModelSurface::ChatCompletions),
            ],
        );
        registry
            .replace_aliases([("default/nested".into(), vec!["test/vendor/model".into()])].into())
            .unwrap();
        assert_eq!(
            registry.resolve("default/nested"),
            Some(("test".into(), "vendor/model".into()))
        );
        assert!(
            registry
                .replace_aliases(
                    [(
                        "default/duplicate".into(),
                        vec!["test/vendor/duplicate".into()]
                    )]
                    .into()
                )
                .is_err()
        );
    }

    fn providers() -> Vec<Arc<dyn Provider>> {
        vec![
            Arc::new(MockProvider::new(
                "openai",
                vec!["gpt-4o".into(), "gpt-4o-mini".into()],
            )),
            Arc::new(MockProvider::new(
                "anthropic",
                vec!["claude-sonnet-4".into()],
            )),
        ]
    }

    #[tokio::test]
    async fn refresh_report_names_each_provider_and_its_failure() {
        let reg = ModelRegistry::new(vec![
            Arc::new(MockProvider::new("openai", vec!["gpt-4o".into()])),
            Arc::new(MockProvider::failing("openai-codex")),
        ]);
        let report = reg.refresh_report().await;
        assert_eq!(report.len(), 2, "one entry per provider");
        let openai = report.iter().find(|r| r.id == "openai").unwrap();
        assert_eq!(openai.models, 1);
        assert_eq!(openai.error, None);
        let codex = report.iter().find(|r| r.id == "openai-codex").unwrap();
        assert_eq!(codex.models, 0);
        assert!(
            codex
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("mock failure"),
            "a failed probe must be reported, not silent: {codex:?}"
        );
        // the failing provider's last-known entries are still retained
        assert!(reg.models().iter().any(|m| m.id == "openai/gpt-4o"));
    }

    #[tokio::test]
    async fn catalog_snapshot_lists_every_provider_its_models_and_last_error() {
        let reg = ModelRegistry::new(vec![
            Arc::new(MockProvider::with_surface(
                "openai",
                vec!["gpt-4o".into()],
                ModelSurface::ChatCompletions,
            )),
            Arc::new(MockProvider::failing("openai-codex")),
            Arc::new(MockProvider::new("empty", vec![])),
        ]);
        // before the first round: every provider is listed, nothing is known yet
        let snap = reg.catalog_snapshot();
        assert_eq!(
            snap.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["openai", "openai-codex", "empty"]
        );
        assert!(
            snap.iter()
                .all(|p| p.models.is_empty() && p.error.is_none())
        );

        reg.refresh().await;
        let snap = reg.catalog_snapshot();
        let openai = snap.iter().find(|p| p.id == "openai").unwrap();
        assert_eq!(
            openai
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["gpt-4o"],
            "unprefixed ids: the page shows the model, not the routing key"
        );
        assert_eq!(openai.models[0].surface, ModelSurface::ChatCompletions);
        assert_eq!(openai.error, None);
        let codex = snap.iter().find(|p| p.id == "openai-codex").unwrap();
        assert!(
            codex
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("mock failure"),
            "the probe's failure belongs next to its (empty) model list: {codex:?}"
        );
        // a provider that answered with nothing is still listed
        assert_eq!(snap.iter().find(|p| p.id == "empty").unwrap().error, None);
    }

    #[test]
    fn merge_errors_clears_providers_that_recovered() {
        let prev = BTreeMap::from([
            ("stale".to_string(), "boom".to_string()),
            ("failing".to_string(), "old".to_string()),
        ]);
        let merged = merge_errors(
            &prev,
            &[("failing".to_string(), "new".to_string())],
            &["stale".to_string()],
        );
        assert_eq!(
            merged.get("stale"),
            None,
            "a provider that answered this round has no error to show"
        );
        assert_eq!(merged.get("failing").map(String::as_str), Some("new"));
        assert_eq!(merged.len(), 1);
    }

    #[tokio::test]
    async fn refresh_merges_and_prefixes_catalog() {
        let reg = ModelRegistry::new(providers());
        reg.refresh().await;
        let models = reg.models();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "anthropic/claude-sonnet-4",
                "openai/gpt-4o",
                "openai/gpt-4o-mini"
            ]
        );
    }

    #[tokio::test]
    async fn failing_provider_does_not_block_others() {
        let bad = MockProvider::failing("bad");
        let reg = ModelRegistry::new(vec![
            Arc::new(MockProvider::new("good", vec!["a".into()])),
            Arc::new(bad),
        ]);
        reg.refresh().await;
        let models = reg.models();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["good/a"]);
    }

    #[test]
    fn resolve_prefix_and_provider_lookup() {
        let reg = ModelRegistry::new(providers());
        assert_eq!(
            reg.resolve("openai/gpt-4o"),
            Some(("openai".into(), "gpt-4o".into()))
        );
        assert_eq!(reg.resolve("gpt-4o"), None);
        assert_eq!(reg.resolve("unknown/gpt-4o"), None);
        assert_eq!(reg.resolve("openai/"), Some(("openai".into(), "".into())));
        assert!(reg.provider("openai").is_some());
        assert!(reg.provider("unknown").is_none());
        assert_eq!(
            reg.prefixes().collect::<Vec<_>>(),
            vec!["openai", "anthropic"]
        ); // insertion order
    }

    #[tokio::test]
    async fn alias_candidates_keep_order_and_skip_unavailable_targets() {
        let store = crate::aliases::AliasStore::memory();
        store
            .replace(BTreeMap::from([(
                "default/fast".to_string(),
                vec![
                    "openai/gpt-4o".to_string(),
                    "missing/model".to_string(),
                    "openai/gpt-4o-2".to_string(),
                ],
            )]))
            .unwrap();
        let registry = ModelRegistry::with_aliases(
            vec![
                Arc::new(MockProvider::with_surface(
                    "openai",
                    vec!["gpt-4o".into(), "gpt-4o-2".into()],
                    ModelSurface::ChatCompletions,
                )),
                Arc::new(MockProvider::with_surface(
                    "anthropic",
                    vec!["claude-sonnet-4".into()],
                    ModelSurface::Messages,
                )),
            ],
            store,
        )
        .unwrap();
        registry.refresh().await;
        assert_eq!(
            registry.resolve_candidates("default/fast"),
            Some(vec![
                ("openai".into(), "gpt-4o".into()),
                ("openai".into(), "gpt-4o-2".into()),
            ])
        );
        // mixed surfaces are rejected without changing the active mapping
        assert!(
            registry
                .replace_aliases(BTreeMap::from([(
                    "default/fast".to_string(),
                    vec![
                        "openai/gpt-4o".to_string(),
                        "anthropic/claude-sonnet-4".to_string()
                    ],
                )]))
                .is_err()
        );
        assert_eq!(
            registry.aliases().snapshot().get("default/fast"),
            Some(&vec![
                "openai/gpt-4o".to_string(),
                "missing/model".to_string(),
                "openai/gpt-4o-2".to_string(),
            ])
        );
    }

    #[tokio::test]
    async fn alias_resolution_uses_first_available_candidate() {
        let store = crate::aliases::AliasStore::memory();
        store
            .replace(BTreeMap::from([(
                "default/fast".to_string(),
                vec![
                    "missing/model".to_string(),
                    "openai/gpt-4o".to_string(),
                    "openai/gpt-4o-2".to_string(),
                ],
            )]))
            .unwrap();
        let registry = ModelRegistry::with_aliases(
            vec![Arc::new(MockProvider::with_surface(
                "openai",
                vec!["gpt-4o".into(), "gpt-4o-2".into()],
                ModelSurface::ChatCompletions,
            ))],
            store,
        )
        .unwrap();
        registry.refresh().await;
        assert_eq!(
            registry.resolve("default/fast"),
            Some(("openai".into(), "gpt-4o".into()))
        );
        assert_eq!(
            registry.resolve_candidates("default/fast"),
            Some(vec![
                ("openai".into(), "gpt-4o".into()),
                ("openai".into(), "gpt-4o-2".into()),
            ])
        );
        let models = registry.alias_models();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].0.surface, ModelSurface::ChatCompletions);
        assert_eq!(models[0].1, "openai/gpt-4o");
    }
}
