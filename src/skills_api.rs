use crate::{
    skills::{Action, AdminSnapshot, SkillsError, SkillsStore},
    skills_mcp::DraftTokens,
};
use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

pub(crate) fn router(
    store: Arc<SkillsStore>,
    draft_tokens: DraftTokens,
    github: crate::skills_github::Github,
) -> Router {
    Router::new()
        .route("/api/skills", get(snapshot))
        .route(
            "/api/skills/draft-token",
            post(issue_draft_token).delete(revoke_draft_token),
        )
        .route("/api/skills/{name}/actions", post(apply))
        .route("/api/skills/discover", post(discover))
        .route("/api/skills/import", post(import))
        .route("/api/skills/import-group", post(import_group))
        .route(
            "/api/skills/groups/{owner}/{repo}/check-update",
            post(check_group),
        )
        .route(
            "/api/skills/groups/{owner}/{repo}/actions",
            post(apply_group),
        )
        .route(
            "/api/skills/groups/{owner}/{repo}/rename",
            post(rename_group),
        )
        .route("/api/skills/{name}/check-update", post(check_update))
        .layer(Extension(github))
        .layer(Extension(draft_tokens))
        .with_state(store)
}
async fn issue_draft_token(Extension(tokens): Extension<DraftTokens>) -> Response {
    match tokens.issue() {
        Ok(grant) => Json(grant).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"could not generate draft token"})),
        )
            .into_response(),
    }
}
async fn revoke_draft_token(Extension(tokens): Extension<DraftTokens>) -> StatusCode {
    tokens.revoke();
    StatusCode::NO_CONTENT
}
async fn snapshot(State(store): State<Arc<SkillsStore>>) -> Json<AdminSnapshot> {
    Json(store.admin_snapshot())
}
async fn apply(
    State(store): State<Arc<SkillsStore>>,
    Path(name): Path<String>,
    Json(action): Json<Action>,
) -> Result<Json<AdminSnapshot>, ApiError> {
    let result = tokio::task::spawn_blocking(move || store.apply(&name, action))
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "skill write failed".into(),
            )
        })?;
    Ok(Json(result?))
}
struct ApiError(StatusCode, String);
impl From<SkillsError> for ApiError {
    fn from(error: SkillsError) -> Self {
        let status = match error {
            SkillsError::Invalid(_) => StatusCode::BAD_REQUEST,
            SkillsError::Unavailable => StatusCode::NOT_FOUND,
            SkillsError::Conflict | SkillsError::Ambiguous(_) => StatusCode::CONFLICT,
            SkillsError::Persist(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, error.to_string())
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}

use crate::skill_names::{self, split, valid_group};
use crate::skills_github::{
    Github, ImportError, Imported, MAX_IMPORT, repository, selected_source,
};
use serde::Deserialize;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportRequest {
    url: String,
    group: String,
    commit: String,
    path: String,
    name: String,
    note: Option<String>,
    pi_entry: Option<String>,
    server: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckRequest {
    revision: u64,
}
impl From<ImportError> for ApiError {
    fn from(error: ImportError) -> Self {
        let status = match error {
            ImportError::Skill(e) => return e.into(),
            ImportError::Upstream(_) => StatusCode::BAD_GATEWAY,
            ImportError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            ImportError::Busy => StatusCode::CONFLICT,
            ImportError::Invalid(_) => StatusCode::BAD_REQUEST,
        };
        Self(status, error.to_string())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoverRequest {
    url: String,
}
#[derive(serde::Serialize)]
struct Discovered {
    group: String,
    group_locked: bool,
    #[serde(flatten)]
    found: crate::skills_github::Discovery,
}
async fn discover(
    State(store): State<Arc<SkillsStore>>,
    Extension(github): Extension<Github>,
    Json(req): Json<DiscoverRequest>,
) -> Result<Json<Discovered>, ApiError> {
    let found = github.discover(&req.url).await?;
    let source = repository(&req.url)?;
    let existing = group_of(&store.admin_snapshot(), &source.owner, &source.repo);
    Ok(Json(Discovered {
        group_locked: existing.is_some(),
        group: existing
            .unwrap_or_else(|| skill_names::default_group(found.plugin.as_deref(), &source.repo)),
        found,
    }))
}

fn group_of(state: &AdminSnapshot, owner: &str, repo: &str) -> Option<String> {
    group_members(state, owner, repo).find_map(|(key, _)| split(key).0.map(String::from))
}

/// The other repository that already uses this group name.
fn group_owner(state: &AdminSnapshot, group: &str, owner: &str, repo: &str) -> Option<String> {
    let this = (owner.to_ascii_lowercase(), repo.to_ascii_lowercase());
    state
        .skills
        .iter()
        .filter(|(key, _)| split(key).0 == Some(group))
        .filter_map(|(_, skill)| skill_names::repository(skill))
        .find(|other| *other != this)
        .map(|(owner, repo)| format!("{owner}/{repo}"))
}

fn check_group_name(
    state: &AdminSnapshot,
    group: &str,
    owner: &str,
    repo: &str,
) -> Result<(), ApiError> {
    if !valid_group(group) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Group names use lowercase letters, digits and single hyphens, up to 64 characters. \"local\" is reserved.".into(),
        ));
    }
    if let Some(other) = group_owner(state, group, owner, repo) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("Group {group} belongs to {other}. Choose another name."),
        ));
    }
    Ok(())
}

/// One repository has one group, and one group has one repository.
fn check_import_group(
    state: &AdminSnapshot,
    group: &str,
    owner: &str,
    repo: &str,
) -> Result<(), ApiError> {
    check_group_name(state, group, owner, repo)?;
    match group_of(state, owner, repo) {
        Some(existing) if existing != group => Err(ApiError(
            StatusCode::CONFLICT,
            format!("{owner}/{repo} already uses the group {existing}. Rename that group instead."),
        )),
        _ => Ok(()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameRequest {
    group: String,
}
async fn rename_group(
    State(store): State<Arc<SkillsStore>>,
    Path((owner, repo)): Path<(String, String)>,
    Json(RenameRequest { group }): Json<RenameRequest>,
) -> Result<Json<AdminSnapshot>, ApiError> {
    check_group_name(&store.admin_snapshot(), &group, &owner, &repo)?;
    Ok(Json(
        group_write(store, move |state| {
            if group_owner(state, &group, &owner, &repo).is_some() {
                return Err(SkillsError::Conflict);
            }
            let keys = group_members(state, &owner, &repo)
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            if keys.is_empty() {
                return Err(SkillsError::Unavailable);
            }
            for key in keys {
                let skill = state.skills.remove(&key).unwrap();
                state
                    .skills
                    .insert(format!("{group}:{}", split(&key).1), skill);
            }
            Ok(true)
        })
        .await?,
    ))
}
fn refuse_existing<'a>(
    state: &AdminSnapshot,
    group: &str,
    names: impl Iterator<Item = &'a String>,
) -> Result<(), ApiError> {
    let existing = names
        .map(|name| format!("{group}:{name}"))
        .filter(|key| state.skills.contains_key(key))
        .collect::<Vec<_>>();
    if existing.is_empty() {
        return Ok(());
    }
    Err(ApiError(
        StatusCode::CONFLICT,
        format!(
            "Already in the registry: {}. Leave out or remove these skills first.",
            existing.join(", ")
        ),
    ))
}
async fn import(
    State(store): State<Arc<SkillsStore>>,
    Extension(github): Extension<Github>,
    Json(req): Json<ImportRequest>,
) -> Result<Json<AdminSnapshot>, ApiError> {
    let source = repository(&req.url)?;
    let before = store.admin_snapshot();
    check_import_group(&before, &req.group, &source.owner, &source.repo)?;
    refuse_existing(&before, &req.group, std::iter::once(&req.name))?;
    let imported = github
        .import(
            &req.url,
            &req.commit,
            &req.path,
            &req.name,
            req.pi_entry,
            req.server,
        )
        .await?;
    stage_new(store, vec![imported], req.group, req.note).await
}
async fn stage_new(
    store: Arc<SkillsStore>,
    imported: Vec<Imported>,
    group: String,
    note: Option<String>,
) -> Result<Json<AdminSnapshot>, ApiError> {
    let staged = group_write(store, move |state| {
        for skill in imported {
            let key = format!("{group}:{}", skill.name);
            let (owner, repo) = (&skill.source.owner, &skill.source.repo);
            if state.skills.contains_key(&key)
                || check_import_group(state, &group, owner, repo).is_err()
            {
                return Err(SkillsError::Conflict);
            }
            SkillsStore::stage_import_to(
                state,
                &key,
                skill.files,
                skill.source,
                None,
                note.clone(),
                skill.install,
            )?;
        }
        SkillsStore::advance(state)?;
        Ok(true)
    });
    Ok(Json(staged.await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    path: String,
    name: String,
    pi_entry: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupImport {
    url: String,
    group: String,
    commit: String,
    skills: Vec<Selection>,
    note: Option<String>,
}

fn group_members<'a>(
    state: &'a AdminSnapshot,
    owner: &str,
    repo: &str,
) -> impl Iterator<Item = (&'a String, &'a crate::skills::Skill)> {
    state.skills.iter().filter(move |(_, skill)| {
        skill
            .published
            .as_ref()
            .or(skill.draft.as_ref())
            .and_then(|revision| revision.source.as_ref())
            .is_some_and(|source| {
                source.owner.eq_ignore_ascii_case(owner) && source.repo.eq_ignore_ascii_case(repo)
            })
    })
}

async fn group_write(
    store: Arc<SkillsStore>,
    run: impl FnOnce(&mut AdminSnapshot) -> Result<bool, SkillsError> + Send + 'static,
) -> Result<AdminSnapshot, ApiError> {
    Ok(tokio::task::spawn_blocking(move || store.transaction(run))
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "skill write failed".into(),
            )
        })??)
}

async fn import_group(
    State(store): State<Arc<SkillsStore>>,
    Extension(github): Extension<Github>,
    Json(req): Json<GroupImport>,
) -> Result<Json<AdminSnapshot>, ApiError> {
    if req.skills.is_empty() || req.skills.len() > MAX_IMPORT {
        return Err(ImportError::Invalid("Select 1–256 skills.").into());
    }
    let mut distinct = std::collections::BTreeSet::new();
    if !req.skills.iter().all(|s| distinct.insert(&s.name)) {
        return Err(ImportError::Invalid("Choose only one folder for each skill name.").into());
    }
    let source = repository(&req.url)?;
    let before = store.admin_snapshot();
    check_import_group(&before, &req.group, &source.owner, &source.repo)?;
    refuse_existing(&before, &req.group, req.skills.iter().map(|s| &s.name))?;
    let members = req
        .skills
        .into_iter()
        .map(|s| {
            let source = selected_source(
                &req.url,
                &req.commit,
                &s.path,
                &s.name,
                s.pi_entry,
                Some(false),
            )?;
            Ok((source, s.name))
        })
        .collect::<Result<Vec<_>, ImportError>>()?;
    let imported = github.copy_group(members, false).await?;
    stage_new(store, imported, req.group, req.note).await
}

fn same_contents(published: &crate::skills::Snapshot, imported: &Imported) -> bool {
    imported
        .install
        .as_ref()
        .is_none_or(|install| published.install.as_ref() == Some(install))
        && published.files.len() == imported.files.len()
        && imported.files.iter().all(|(path, file)| {
            published
                .files
                .get(path)
                .is_some_and(|old| old.data == file.data && old.executable == file.executable)
        })
}

async fn check_group(
    State(store): State<Arc<SkillsStore>>,
    Extension(github): Extension<Github>,
    Path((owner, repo)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let before = store.admin_snapshot();
    let members = group_members(&before, &owner, &repo).collect::<Vec<_>>();
    let first = members.first().ok_or(SkillsError::Unavailable)?;
    let source = first
        .1
        .published
        .as_ref()
        .and_then(|snapshot| snapshot.source.as_ref())
        .ok_or(SkillsError::Conflict)?;
    if members.iter().any(|(_, skill)| {
        skill.draft.is_some()
            || skill
                .published
                .as_ref()
                .and_then(|p| p.source.as_ref())
                .is_none_or(|s| {
                    (!s.tracks_default && s.tracked_ref.is_none())
                        || s.tracked_ref != source.tracked_ref
                })
    }) {
        return Err(ImportError::Invalid(
            "Finish pending reviews first. Group updates require one shared tracked ref.",
        )
        .into());
    }
    let mut expected = BTreeMap::new();
    let mut sources = Vec::new();
    for (name, skill) in &members {
        let published = skill.published.as_ref().unwrap();
        expected.insert((*name).clone(), published.id);
        // The importer compares this name with the one in SKILL.md, which has no group.
        sources.push((published.source.clone().unwrap(), split(name).1.to_string()));
    }
    let imported = github.copy_group(sources, true).await?;
    let mut changed = Vec::new();
    for ((name, skill), imported) in members.iter().zip(imported) {
        let published = skill.published.as_ref().unwrap();
        if !same_contents(published, &imported) {
            changed.push(((*name).clone(), published.id, imported));
        }
    }
    let unchanged = changed.is_empty();
    let now = group_write(store, move |state| {
        let actual = group_members(state, &owner, &repo)
            .map(|(name, skill)| {
                let revision = skill
                    .published
                    .as_ref()
                    .filter(|_| skill.draft.is_none())
                    .ok_or(SkillsError::Conflict)?;
                Ok((name.clone(), revision.id))
            })
            .collect::<Result<BTreeMap<_, _>, SkillsError>>()?;
        if actual != expected {
            return Err(SkillsError::Conflict);
        }
        for (name, base, skill) in changed {
            SkillsStore::stage_import_to(
                state,
                &name,
                skill.files,
                skill.source,
                Some(base),
                None,
                skill.install,
            )?;
        }
        SkillsStore::advance(state)?;
        Ok(!unchanged)
    })
    .await?;
    if unchanged {
        return Ok(
            Json(json!({"skills":now.skills,"message":"No skill changes."})).into_response(),
        );
    }
    Ok(Json(now).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupActions {
    actions: BTreeMap<String, Action>,
}

async fn apply_group(
    State(store): State<Arc<SkillsStore>>,
    Path((owner, repo)): Path<(String, String)>,
    Json(req): Json<GroupActions>,
) -> Result<Json<AdminSnapshot>, ApiError> {
    Ok(Json(
        group_write(store, move |state| {
            let action = req.actions.values().next().ok_or(SkillsError::Conflict)?;
            let eligible: fn(&crate::skills::Skill) -> bool = match action {
                Action::Publish { .. } | Action::Reject { .. } => |skill| skill.draft.is_some(),
                Action::SetEnabled { .. } | Action::SetListed { .. } => {
                    |skill| skill.published.is_some()
                }
                Action::Remove { .. } => |_| true,
                _ => return Err(SkillsError::Invalid("Unsupported group action.")),
            };
            if !req.actions.values().all(|other| match (action, other) {
                (Action::SetEnabled { enabled: a, .. }, Action::SetEnabled { enabled: b, .. }) => {
                    a == b
                }
                _ => std::mem::discriminant(action) == std::mem::discriminant(other),
            }) {
                return Err(SkillsError::Invalid(
                    "Use the same action for every group member.",
                ));
            }
            let members = group_members(state, &owner, &repo)
                .filter(|(_, skill)| eligible(skill))
                .map(|(name, _)| name)
                .collect::<std::collections::BTreeSet<_>>();
            if members != req.actions.keys().collect() {
                return Err(SkillsError::Conflict);
            }
            for (name, action) in req.actions {
                SkillsStore::apply_to(state, &name, action)?;
            }
            SkillsStore::advance(state)?;
            Ok(true)
        })
        .await?,
    ))
}

async fn check_update(
    State(store): State<Arc<SkillsStore>>,
    Extension(github): Extension<Github>,
    Path(name): Path<String>,
    Json(req): Json<CheckRequest>,
) -> Result<Response, ApiError> {
    let before = store.admin_snapshot();
    let skill = before.skills.get(&name).ok_or(SkillsError::Unavailable)?;
    let published = skill.published.as_ref().ok_or(SkillsError::Unavailable)?;
    if published.id != req.revision || skill.draft.is_some() {
        return Err(SkillsError::Conflict.into());
    }
    let source = published
        .source
        .clone()
        .ok_or(ImportError::Invalid("skill has no GitHub source"))?;
    if source.tracked_ref.is_none() && !source.tracks_default {
        return Err(ImportError::Invalid(
            "this import is pinned; remove and re-import with a tracked ref to update",
        )
        .into());
    }
    let imported = github.fetch(source, split(&name).1).await?;
    if same_contents(published, &imported) {
        let now = store.admin_snapshot();
        if now.skills.get(&name).is_none_or(|s| {
            s.draft.is_some() || s.published.as_ref().map(|p| p.id) != Some(req.revision)
        }) {
            return Err(SkillsError::Conflict.into());
        }
        return Ok(
            Json(json!({"skills":now.skills,"message":"No skill changes."})).into_response(),
        );
    }
    let staged = group_write(store, move |state| {
        SkillsStore::stage_import_to(
            state,
            &name,
            imported.files,
            imported.source,
            Some(req.revision),
            None,
            imported.install,
        )?;
        SkillsStore::advance(state)?;
        Ok(true)
    });
    Ok(Json(staged.await?).into_response())
}
