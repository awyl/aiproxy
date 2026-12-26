use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, RwLock},
    time::Duration,
};

pub(crate) const KINDS: &[&str] = &[
    "opencode-go",
    "minimax",
    "zai",
    "openrouter",
    "nvidia",
    "openai-codex",
];
type Catalog = BTreeMap<String, BTreeMap<String, Map<String, Value>>>;

#[derive(Default)]
pub(crate) struct ModelMetadata {
    path: Option<PathBuf>,
    snapshot: RwLock<Arc<Catalog>>,
}

fn allowed(entry: &Map<String, Value>) -> Map<String, Value> {
    [
        "name",
        "reasoning",
        "thinkingLevelMap",
        "input",
        "cost",
        "contextWindow",
        "maxTokens",
        "compat",
        "inputLimits",
    ]
    .into_iter()
    .filter_map(|key| {
        let value = entry.get(key)?;
        let valid = match key {
            "name" => value.is_string(),
            "reasoning" => value.is_boolean(),
            "input" => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
            "contextWindow" | "maxTokens" => value.as_u64().is_some_and(|n| n > 0),
            _ => value.is_object(),
        };
        valid.then(|| (key.into(), value.clone()))
    })
    .collect()
}

fn parse(value: Value) -> BTreeMap<String, Map<String, Value>> {
    let entries = match value {
        Value::Array(entries) => entries,
        Value::Object(mut entries) => match entries.remove("models") {
            Some(Value::Array(models)) => models,
            Some(Value::Object(models)) => models.into_values().collect(),
            Some(_) => return BTreeMap::new(),
            None => entries.into_values().collect(),
        },
        _ => return BTreeMap::new(),
    };
    entries
        .iter()
        .filter_map(|entry| {
            let object = entry.as_object()?;
            let id = object.get("id")?.as_str()?;
            let meta = allowed(object);
            (!id.is_empty() && !meta.is_empty()).then(|| (id.into(), meta))
        })
        .collect()
}

impl ModelMetadata {
    pub(crate) fn load(path: PathBuf) -> Self {
        let mut catalog: Catalog = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        for models in catalog.values_mut() {
            models.retain(|_, fields| {
                *fields = allowed(fields);
                !fields.is_empty()
            });
        }
        Self {
            path: Some(path),
            snapshot: RwLock::new(Arc::new(catalog)),
        }
    }

    pub(crate) fn snapshot(&self) -> Arc<Catalog> {
        self.snapshot.read().unwrap().clone()
    }

    pub(crate) async fn refresh(&self, kinds: &BTreeSet<&'static str>) {
        let client = reqwest::Client::new();
        let mut tasks = tokio::task::JoinSet::new();
        for &kind in kinds {
            let client = client.clone();
            tasks.spawn(async move {
                let result = async {
                    client
                        .get(format!("https://pi.dev/api/models/providers/{kind}"))
                        .timeout(Duration::from_secs(4))
                        .send()
                        .await?
                        .error_for_status()?
                        .json::<Value>()
                        .await
                }
                .await;
                (kind, result)
            });
        }
        let old = self.snapshot();
        let mut next = (*old).clone();
        while let Some(Ok((kind, result))) = tasks.join_next().await {
            match result {
                Ok(value) => {
                    let models = parse(value);
                    if !models.is_empty() {
                        next.insert(kind.into(), models);
                    }
                }
                Err(error) => tracing::warn!(%kind, %error, "model metadata refresh failed"),
            }
        }
        if *old == next {
            return;
        }
        let next = Arc::new(next);
        *self.snapshot.write().unwrap() = next.clone();
        if let Some(path) = &self.path {
            let path = path.clone();
            match tokio::task::spawn_blocking(move || crate::aliases::persist_json(&path, &*next))
                .await
            {
                Ok(Ok(())) => {}
                error => tracing::warn!(?error, "could not persist model metadata"),
            }
        }
    }
}

pub(crate) fn lookup<'a>(catalog: &'a Catalog, target: &str) -> Option<&'a Map<String, Value>> {
    let (provider, model) = target.split_once('/')?;
    catalog.get(provider.split('=').next()?)?.get(model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_provider_catalog_and_looks_up_nested_account_target_without_routing_fields() {
        let data = parse(json!({"nested/model": {
            "id": "nested/model", "reasoning": true, "api": "unsafe",
            "inputLimits": {"images": {"resize": {"maxWidth": 2000}}},
            "baseUrl": "https://other.example", "headers": {"Authorization": "secret"}
        }}));
        let catalog = Catalog::from([("openai-codex".into(), data)]);
        assert_eq!(
            lookup(&catalog, "openai-codex=alice/nested/model").unwrap(),
            json!({
                "reasoning": true,
                "inputLimits": {"images": {"resize": {"maxWidth": 2000}}}
            })
            .as_object()
            .unwrap()
        );
        assert!(lookup(&catalog, "openai-codex/unknown").is_none());
    }
}
