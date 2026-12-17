#[cfg(test)]
mod tests {
    use super::Board;
    use std::io::ErrorKind;

    #[test]
    fn migrates_spike_snapshot_and_preserves_assignment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.json");
        let snapshot = br#"[
          {"id":7,"project":"inventory","title":"Backfill","status":"active","owner":"pi-a","thread":[
            {"author":null,"text":"started","at":"2026-12-16T12:00:00Z"},
            ["operator","legacy note"]
          ]}
        ]"#;
        std::fs::write(&path, snapshot).unwrap();

        let board = Board::open(path.clone()).unwrap();
        assert_eq!(board.cards()[0].id, 7);
        assert_eq!(board.cards()[0].owner.as_deref(), Some("pi-a"));
        assert!(
            board
                .claim_for("inventory", "pi-b", Some(7))
                .unwrap()
                .is_none()
        );
        drop(board);

        let reopened = Board::open(path).unwrap();
        assert_eq!(reopened.cards()[0].id, 7);
        assert_eq!(reopened.cards()[0].owner.as_deref(), Some("pi-a"));
    }

    #[test]
    fn owns_exclusive_lock_and_rejects_invalid_existing_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.json");
        let board = Board::open(path.clone()).unwrap();
        assert_eq!(
            Board::open(path.clone()).err().unwrap().kind(),
            ErrorKind::WouldBlock
        );
        drop(board);

        let invalid = dir.path().join("invalid.json");
        let invalid_bytes = b"not json";
        std::fs::write(&invalid, invalid_bytes).unwrap();
        assert!(Board::open(invalid.clone()).is_err());
        assert_eq!(std::fs::read(invalid).unwrap(), invalid_bytes);
    }

    #[test]
    fn atomically_updates_and_unions_sorted_projects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.json");
        let board = Board::open(path.clone()).unwrap();
        let card = board.create("zeta", "Ship it").unwrap();
        assert_eq!(card.id, 1);
        assert_eq!(
            board
                .projects(["alpha".into(), "zeta".into(), "beta".into()])
                .into_iter()
                .collect::<Vec<_>>(),
            vec!["alpha", "beta", "zeta"]
        );
        drop(board);
        let reopened = Board::open(path).unwrap();
        assert_eq!(reopened.cards()[0].title, "Ship it");
    }
}
mod mcp;
#[doc(hidden)]
pub(crate) mod web;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tempfile::NamedTempFile;

pub(crate) use mcp::mcp_router;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Card {
    pub(crate) id: usize,
    pub(crate) project: String,
    pub(crate) title: String,
    pub(crate) status: String,
    pub(crate) owner: Option<String>,
    pub(crate) thread: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Entry {
    Current {
        author: Option<String>,
        text: String,
        at: DateTime<Utc>,
    },
    Legacy((String, String)),
}

impl Card {
    fn entry(&mut self, author: Option<&str>, text: impl Into<String>) {
        self.thread.push(Entry::Current {
            author: author.map(str::to_owned),
            text: text.into(),
            at: Utc::now(),
        });
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Outcome {
    Done,
    Blocked,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Reply {
    pub(crate) text: String,
    pub(crate) outcome: Option<Outcome>,
    #[serde(default)]
    pub(crate) resume: bool,
    #[serde(default)]
    pub(crate) reopen: bool,
}

pub(crate) type Fault = (axum::http::StatusCode, &'static str);
pub(crate) const MISSING: Fault = (axum::http::StatusCode::NOT_FOUND, "No such card");
pub(crate) const CONFLICT: Fault = (
    axum::http::StatusCode::CONFLICT,
    "Card cannot transition from its current state",
);
pub(crate) const INVALID: Fault = (
    axum::http::StatusCode::BAD_REQUEST,
    "Invalid project, title, or message",
);

pub(crate) struct Board {
    file: PathBuf,
    cards: Mutex<Vec<Card>>,
    _lock: File,
}

impl Board {
    pub(crate) fn open(file: PathBuf) -> io::Result<Self> {
        let mut lock_path = file.as_os_str().to_os_string();
        lock_path.push(".lock");
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Board state is already in use",
                ));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }

        let cards = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            file,
            cards: Mutex::new(cards),
            _lock: lock,
        })
    }

    pub(crate) fn cards(&self) -> Vec<Card> {
        self.cards.lock().unwrap().clone()
    }

    pub(crate) fn projects(&self, connected: impl IntoIterator<Item = String>) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = self
            .cards
            .lock()
            .unwrap()
            .iter()
            .map(|card| card.project.clone())
            .collect();
        names.extend(connected.into_iter().filter(|name| valid_name(name)));
        names
    }

    pub(crate) fn create(&self, project: &str, title: &str) -> Result<Card, Fault> {
        if !valid_name(project) {
            return Err(INVALID);
        }
        let title = bounded(title.to_owned())?;
        self.update(|cards| {
            let card = Card {
                id: cards.len() + 1,
                project: project.to_owned(),
                title,
                status: "idea".into(),
                owner: None,
                thread: Vec::new(),
            };
            cards.push(card.clone());
            Ok(card)
        })
    }

    pub(crate) fn ready(&self, id: usize) -> Result<Card, Fault> {
        self.update(|cards| {
            let card = cards.iter_mut().find(|card| card.id == id).ok_or(MISSING)?;
            if card.status != "idea" && card.status != "blocked" {
                return Err(CONFLICT);
            }
            card.status = "ready".into();
            card.owner = None;
            Ok(card.clone())
        })
    }

    pub(crate) fn recover(&self, id: usize) -> Result<Card, Fault> {
        self.update(|cards| {
            let card = cards.iter_mut().find(|card| card.id == id).ok_or(MISSING)?;
            if card.status != "active" {
                return Err(CONFLICT);
            }
            card.status = "blocked".into();
            card.owner = None;
            card.entry(None, "Recovered after confirming the worker stopped");
            Ok(card.clone())
        })
    }

    pub(crate) fn ready_for(&self, project: &str, worker: &str) -> Vec<Card> {
        self.cards
            .lock()
            .unwrap()
            .iter()
            .filter(|card| {
                card.project == project
                    && card.status == "ready"
                    && card.owner.as_deref().is_none_or(|owner| owner == worker)
            })
            .cloned()
            .collect()
    }

    pub(crate) fn claim_for(
        &self,
        project: &str,
        worker: &str,
        id: Option<usize>,
    ) -> Result<Option<Card>, Fault> {
        if !self
            .cards
            .lock()
            .unwrap()
            .iter()
            .any(|card| card.project == project && card.status == "ready")
        {
            return Ok(None);
        }
        self.update(|cards| {
            if cards
                .iter()
                .any(|card| card.owner.as_deref() == Some(worker) && card.status == "active")
            {
                return Ok(None);
            }
            let Some(card) = cards.iter_mut().find(|card| {
                card.project == project
                    && id.is_none_or(|wanted| card.id == wanted)
                    && card.status == "ready"
                    && card.owner.as_deref().is_none_or(|owner| owner == worker)
            }) else {
                return Ok(None);
            };
            let resuming = card.owner.is_some();
            card.status = "active".into();
            card.owner = Some(worker.into());
            card.entry(
                None,
                if resuming {
                    "Work resumed"
                } else {
                    "Work started"
                },
            );
            Ok(Some(card.clone()))
        })
    }

    pub(crate) fn reply_as(
        &self,
        worker: Option<(&str, &str)>,
        id: usize,
        body: Reply,
    ) -> Result<Card, Fault> {
        self.update(|cards| {
            let card = cards.iter_mut().find(|card| card.id == id).ok_or(MISSING)?;
            let author = if let Some((name, project)) = worker {
                if body.resume || body.reopen || project != card.project {
                    return Err(if project != card.project {
                        MISSING
                    } else {
                        INVALID
                    });
                }
                if let Some(outcome) = body.outcome {
                    if card.owner.as_deref() != Some(name) || card.status != "active" {
                        return Err(CONFLICT);
                    }
                    card.status = match outcome {
                        Outcome::Done => "done",
                        Outcome::Blocked => "blocked",
                    }
                    .into();
                }
                name
            } else {
                if body.outcome.is_some() {
                    return Err(INVALID);
                }
                if body.resume || body.reopen {
                    let expected = if body.reopen { "done" } else { "blocked" };
                    if body.resume && body.reopen || card.status != expected || card.owner.is_none()
                    {
                        return Err(CONFLICT);
                    }
                    card.status = "ready".into();
                }
                "operator"
            };
            card.entry(Some(author), bounded(body.text)?);
            if body.reopen {
                card.entry(None, "Work reopened");
            }
            if let Some(outcome) = body.outcome {
                card.entry(
                    None,
                    match outcome {
                        Outcome::Done => "Work completed",
                        Outcome::Blocked => "Worker paused for a reply",
                    },
                );
            }
            Ok(card.clone())
        })
    }

    fn update<T>(
        &self,
        change: impl FnOnce(&mut Vec<Card>) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let mut cards = self.cards.lock().unwrap();
        let mut next = cards.clone();
        let result = change(&mut next)?;
        self.save(&next).map_err(|error| {
            tracing::error!(%error, "work board save failed");
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save board",
            )
        })?;
        *cards = next;
        Ok(result)
    }

    fn save(&self, cards: &[Card]) -> io::Result<()> {
        let parent = self
            .file
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut tmp = NamedTempFile::new_in(parent)?;
        serde_json::to_writer(tmp.as_file_mut(), cards).map_err(io::Error::other)?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.file).map_err(|error| error.error)?;
        Ok(())
    }
}

pub(crate) fn valid_name(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value.len() <= 100
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn bounded(text: String) -> Result<String, Fault> {
    let text = text.trim();
    if text.is_empty() || text.len() > 4000 {
        return Err(INVALID);
    }
    Ok(text.into())
}
