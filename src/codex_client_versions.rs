use serde::Deserialize;
use std::{path::PathBuf, sync::RwLock, time::Duration};

pub(crate) const RELEASE_URL: &str = "https://api.github.com/repos/openai/codex/releases/latest";

#[derive(Default)]
pub(crate) struct CodexClientVersions {
    path: Option<PathBuf>,
    url: Option<String>,
    latest: RwLock<Option<String>>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

impl Release {
    fn version(&self) -> Option<&str> {
        let version = self.tag_name.strip_prefix("rust-v")?;
        (!self.draft && !self.prerelease && valid_version(version)).then_some(version)
    }
}

impl CodexClientVersions {
    pub(crate) fn load(path: PathBuf, url: Option<String>) -> Self {
        let latest = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
            .filter(|version| valid_version(version));
        Self {
            path: Some(path),
            url,
            latest: RwLock::new(latest),
        }
    }

    pub(crate) fn latest(&self) -> Option<String> {
        self.latest.read().unwrap().clone()
    }

    pub(crate) async fn refresh(&self) {
        let Some(url) = &self.url else { return };
        let result = async {
            reqwest::Client::new()
                .get(url)
                .header("User-Agent", "aiproxy")
                .header("Accept", "application/vnd.github+json")
                .timeout(Duration::from_secs(3))
                .send()
                .await?
                .error_for_status()?
                .json::<Release>()
                .await
        }
        .await;
        let release = match result {
            Ok(release) => release,
            Err(error) => {
                tracing::warn!(%error, "Codex release lookup failed; keeping last known version");
                return;
            }
        };
        let Some(version) = release.version() else {
            tracing::warn!(tag = %release.tag_name, "unexpected Codex stable release tag");
            return;
        };
        if self.latest.read().unwrap().as_deref() == Some(version) {
            return;
        }
        *self.latest.write().unwrap() = Some(version.to_owned());
        if let Some(path) = &self.path {
            let path = path.clone();
            let version = version.to_owned();
            if let Err(error) =
                tokio::task::spawn_blocking(move || crate::aliases::persist_json(&path, &version))
                    .await
                    .map_err(std::io::Error::other)
                    .and_then(|result| result)
            {
                tracing::warn!(%error, "could not persist latest Codex release");
            }
        }
    }
}

pub(crate) fn valid_version(version: &str) -> bool {
    version.len() <= 32
        && version.split('.').count() == 3
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}
