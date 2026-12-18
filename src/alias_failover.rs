use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const FALLBACK_COOLDOWN_SECS: u64 = 60;

pub fn target_key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

#[derive(Debug, Clone, PartialEq)]
pub struct SavedError {
    pub status: u16,
    pub body: Value,
}

#[derive(Debug, Clone)]
pub struct Cooldown {
    pub reset_at: u64,
    pub error: SavedError,
}

#[derive(Debug, Clone, Default)]
pub struct CooldownStore {
    entries: Arc<Mutex<HashMap<String, Cooldown>>>,
}

impl CooldownStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, target: &str, now: u64) -> Option<Cooldown> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(target) {
            if entry.reset_at <= now {
                entries.remove(target);
                return None;
            }
            return Some(entry.clone());
        }
        None
    }

    pub fn record(&self, target: &str, reset_at: u64, status: u16, body: Value) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.insert(
            target.to_string(),
            Cooldown {
                reset_at,
                error: SavedError { status, body },
            },
        );
    }

    /// Selects the earliest-reset entry among the listed targets; ties keep
    /// alias order because only a strictly smaller reset replaces the winner.
    pub fn cooling_error(&self, targets: &[String], now: u64) -> Option<SavedError> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut best: Option<(u64, SavedError)> = None;
        for target in targets {
            let Some(entry) = entries.get(target) else {
                continue;
            };
            let reset_at = entry.reset_at;
            if reset_at <= now {
                entries.remove(target);
                continue;
            }
            if best
                .as_ref()
                .is_none_or(|(best_reset_at, _)| reset_at < *best_reset_at)
            {
                best = Some((reset_at, entry.error.clone()));
            }
        }
        best.map(|(_, error)| error)
    }
}

pub fn effective_reset_at(candidate: Option<u64>, now: u64) -> u64 {
    match candidate {
        Some(at) if at > now => at,
        _ => now + FALLBACK_COOLDOWN_SECS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cooldown_expires_and_records_latest_error() {
        let store = CooldownStore::new();
        assert!(store.get("openai/gpt-4o", 100).is_none());
        assert!(
            store
                .cooling_error(&["openai/gpt-4o".to_string()], 100)
                .is_none()
        );
        store.record("openai/gpt-4o", 160, 429, json!({"error": "first"}));
        let got = store
            .get("openai/gpt-4o", 159)
            .expect("still cooling at 159");
        assert_eq!(got.reset_at, 160);
        assert_eq!(got.error.status, 429);
        assert_eq!(got.error.body, json!({"error": "first"}));
        assert!(store.get("openai/gpt-4o", 160).is_none());
        assert!(store.get("openai/gpt-4o", 161).is_none());
        store.record("openai/gpt-4o", 200, 429, json!({"error": "second"}));
        let replaced = store.get("openai/gpt-4o", 170).expect("replaced entry");
        assert_eq!(replaced.reset_at, 200);
        assert_eq!(replaced.error.body, json!({"error": "second"}));
    }

    #[test]
    fn all_cooled_returns_earliest_reset_and_breaks_ties_by_alias_order() {
        let store = CooldownStore::new();
        let targets = vec!["p/a".to_string(), "p/b".to_string(), "p/c".to_string()];
        store.record("p/a", 200, 429, json!({"who": "a"}));
        store.record("p/b", 150, 429, json!({"who": "b"}));
        store.record("p/c", 150, 429, json!({"who": "c"}));
        let err = store.cooling_error(&targets, 100).expect("all cooled");
        assert_eq!(err.status, 429);
        assert_eq!(err.body, json!({"who": "b"}));
        let mixed = vec!["p/a".to_string(), "p/other".to_string()];
        let only_cooling = store
            .cooling_error(&mixed, 100)
            .expect("non-cooling ignored");
        assert_eq!(only_cooling.body, json!({"who": "a"}));
        assert!(store.cooling_error(&[], 100).is_none());
        assert!(store.cooling_error(&targets, 200).is_none());
    }

    #[test]
    fn fallback_is_sixty_seconds_only_for_missing_or_past_resets() {
        assert_eq!(FALLBACK_COOLDOWN_SECS, 60);
        assert_eq!(effective_reset_at(None, 100), 160);
        assert_eq!(effective_reset_at(Some(99), 100), 160);
        assert_eq!(effective_reset_at(Some(100), 100), 160);
        assert_eq!(effective_reset_at(Some(200), 100), 200);
        assert_eq!(target_key("openai", "gpt-4o"), "openai/gpt-4o");
    }
}
