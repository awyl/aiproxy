use std::{collections::BTreeMap, fs, io, path::PathBuf, sync::RwLock};

#[derive(Default)]
pub(crate) struct CodexClientVersions {
    path: Option<PathBuf>,
    overrides: RwLock<BTreeMap<String, String>>,
}

impl CodexClientVersions {
    pub(crate) fn load(path: PathBuf) -> io::Result<Self> {
        let overrides = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            path: Some(path),
            overrides: RwLock::new(overrides),
        })
    }

    pub(crate) fn get(&self, id: &str) -> Option<String> {
        self.overrides.read().unwrap().get(id).cloned()
    }

    pub(crate) fn set(&self, id: String, version: Option<String>) -> io::Result<()> {
        let mut current = self.overrides.write().unwrap();
        let mut next = current.clone();
        match version {
            Some(version) => {
                next.insert(id, version);
            }
            None => {
                next.remove(&id);
            }
        }
        if let Some(path) = &self.path {
            crate::aliases::persist_json(path, &next)?;
        }
        *current = next;
        Ok(())
    }
}

pub(crate) fn valid_version(version: &str) -> bool {
    version.len() <= 32
        && version.split('.').count() == 3
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_write_keeps_previous_override() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("versions.json");
        let store = CodexClientVersions::load(path.clone()).unwrap();
        store.set("alice".into(), Some("1.2.3".into())).unwrap();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(store.set("alice".into(), Some("2.3.4".into())).is_err());
        assert_eq!(store.get("alice").as_deref(), Some("1.2.3"));
    }
}
