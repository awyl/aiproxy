use crate::skill_install::ApprovedInstall;
pub use crate::skill_install::InstallRecipe;
use crate::skill_names::{migrate, split, valid_key};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const MAX_FILE: usize = 512 * 1024;
pub const MAX_BUNDLE: usize = 4 * 1024 * 1024;
pub const MAX_FILES: usize = 256;
// Base64 in the state file inflates stored bundles ~1.33x, so this caps skills before MAX_SKILLS does.
pub(crate) const MAX_STATE: usize = 64 * 1024 * 1024;
const MAX_SKILLS: usize = 1024;
/// Version 2 added groups to the names.
const VERSION: u8 = 2;
pub type Files = BTreeMap<String, SkillFile>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillFile {
    pub data: String,
    pub executable: bool,
    pub blob: Option<String>,
}
impl SkillFile {
    pub fn new(bytes: &[u8], executable: bool, blob: Option<String>) -> Self {
        Self {
            data: STANDARD.encode(bytes),
            executable,
            blob,
        }
    }
    pub fn bytes(&self) -> Result<Vec<u8>, SkillsError> {
        if self.data.len() > MAX_FILE.div_ceil(3) * 4 {
            return Err(invalid("file too large"));
        }
        let bytes = STANDARD
            .decode(&self.data)
            .map_err(|_| invalid("invalid base64"))?;
        if bytes.len() > MAX_FILE {
            return Err(invalid("file too large"));
        }
        Ok(bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub owner: String,
    pub repo: String,
    pub folder: String,
    pub tracked_ref: Option<String>,
    #[serde(default)]
    pub tracks_default: bool,
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_manifest: Option<bool>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: u64,
    pub base_revision: Option<u64>,
    pub files: Files,
    pub note: Option<String>,
    pub metadata: Metadata,
    pub source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_hook: Option<PiHook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<ApprovedInstall>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiHook {
    pub entry: String,
    pub skill_path: String,
    pub sha256: String,
}

impl Source {
    pub(crate) fn skill_path(&self) -> String {
        if self.pi_entry.is_some() && self.folder != "." {
            format!("{}/SKILL.md", self.folder)
        } else {
            "SKILL.md".into()
        }
    }
}

impl Snapshot {
    pub(crate) fn skill_path(&self) -> &str {
        self.pi_hook
            .as_ref()
            .map_or("SKILL.md", |hook| &hook.skill_path)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub enabled: bool,
    /// Left out of the catalog, but still loadable by name while enabled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlisted: bool,
    pub draft: Option<Snapshot>,
    pub published: Option<Snapshot>,
    pub previous: Option<Snapshot>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminSnapshot {
    version: u8,
    next_id: u64,
    pub skills: BTreeMap<String, Skill>,
}
#[derive(Debug, Serialize)]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    pub revision: u64,
}
#[derive(Debug, Serialize)]
pub struct LoadedSkill {
    pub name: String,
    pub revision: u64,
    pub content: String,
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_note: Option<String>,
    pub companion_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pi_hook: Option<PiHookBundle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install: Option<ApprovedInstall>,
}

#[derive(Debug, Serialize)]
pub struct PiHookBundle {
    #[serde(flatten)]
    hook: PiHook,
    files: Vec<PiHookFile>,
}

#[derive(Debug, Serialize)]
struct PiHookFile {
    path: String,
    data: String,
}
#[derive(Debug, Serialize)]
pub(crate) struct LoadedDraft {
    pub name: String,
    pub draft_revision: u64,
    pub base_revision: Option<u64>,
    pub content: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Bundle {
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_path: Option<String>,
    #[serde(deserialize_with = "unique_files")]
    pub files: Files,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    SaveTextDraft {
        content: String,
        note: Option<String>,
        base_revision: Option<u64>,
        expected_draft_revision: Option<u64>,
    },
    SetInstallDraft {
        recipe: Option<InstallRecipe>,
        base_revision: Option<u64>,
        expected_draft_revision: Option<u64>,
    },
    Publish {
        draft_revision: u64,
        base_revision: Option<u64>,
        hook_sha256: Option<String>,
        install_sha256: Option<String>,
    },
    Reject {
        draft_revision: u64,
    },
    SetEnabled {
        revision: u64,
        enabled: bool,
    },
    SetListed {
        revision: u64,
        listed: bool,
    },
    Rollback {
        revision: u64,
    },
    Remove {
        revision: Option<u64>,
        draft_revision: Option<u64>,
    },
}
#[derive(Debug, thiserror::Error)]
pub enum SkillsError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("skill or file not available")]
    Unavailable,
    #[error("{0}")]
    Ambiguous(String),
    #[error("skill changed; reload and try again")]
    Conflict,
    #[error("could not persist skill state")]
    Persist(#[source] io::Error),
}
use SkillsError::Invalid as invalid;

pub struct SkillsStore {
    path: PathBuf,
    state: Mutex<AdminSnapshot>,
}
impl SkillsStore {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let state = match File::open(&path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take((MAX_STATE + 1) as u64).read_to_end(&mut bytes)?;
                if bytes.len() > MAX_STATE {
                    return Err(crate::aliases::invalid("skills state too large"));
                }
                let mut state = serde_json::from_slice::<AdminSnapshot>(&bytes)?;
                validate_state(&state).map_err(|e| crate::aliases::invalid(e.to_string()))?;
                if state.version == 1 {
                    back_up(&path, &bytes)?;
                    state.skills = migrate(state.skills);
                    state.version = VERSION;
                    validate_state(&state).map_err(|e| crate::aliases::invalid(e.to_string()))?;
                }
                state
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => AdminSnapshot {
                version: VERSION,
                next_id: 1,
                skills: BTreeMap::new(),
            },
            Err(e) => return Err(e),
        };
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }
    pub fn admin_snapshot(&self) -> AdminSnapshot {
        self.state.lock().unwrap().clone()
    }
    pub(crate) fn view<T>(&self, read: impl FnOnce(&AdminSnapshot) -> T) -> T {
        read(&self.state.lock().unwrap())
    }
    /// Enabled skills agents should see, or every enabled skill of one group.
    pub fn catalog(&self, group: Option<&str>) -> Vec<CatalogEntry> {
        self.state
            .lock()
            .unwrap()
            .skills
            .iter()
            .filter(|(key, s)| match group {
                None => !s.unlisted,
                Some(group) => split(key).0 == Some(group),
            })
            .filter_map(|(key, s)| {
                let p = s.published.as_ref().filter(|_| s.enabled)?;
                let Metadata {
                    name: _,
                    description,
                    license,
                    compatibility,
                } = p.metadata.clone();
                Some(CatalogEntry {
                    name: key.clone(),
                    description,
                    license,
                    compatibility,
                    revision: p.id,
                })
            })
            .collect()
    }
    pub fn load(&self, name: &str) -> Result<LoadedSkill, SkillsError> {
        self.load_for_host(name, false, false)
    }

    pub(crate) fn load_for_host(
        &self,
        name: &str,
        include_hook: bool,
        include_install: bool,
    ) -> Result<LoadedSkill, SkillsError> {
        let state = self.state.lock().unwrap();
        let (key, p) = current(&state, name, None)?;
        Ok(LoadedSkill {
            name: key.into(),
            group_note: split(key).0.map(group_note),
            revision: p.id,
            content: markdown(&p.files, p.skill_path())?,
            note: p.note.clone(),
            companion_paths: p
                .files
                .keys()
                .filter(|s| s.as_str() != p.skill_path())
                .cloned()
                .collect(),
            install: p.install.as_ref().filter(|_| include_install).cloned(),
            pi_hook: p
                .pi_hook
                .as_ref()
                .filter(|_| include_hook)
                .map(|hook| PiHookBundle {
                    hook: hook.clone(),
                    files: p
                        .files
                        .iter()
                        .map(|(path, file)| PiHookFile {
                            path: path.clone(),
                            data: file.data.clone(),
                        })
                        .collect(),
                }),
        })
    }
    pub(crate) fn read_draft(&self, name: &str) -> Result<LoadedDraft, SkillsError> {
        let state = self.state.lock().unwrap();
        let draft = state
            .skills
            .get(name)
            .filter(|skill| skill.published.is_none() || skill.enabled)
            .and_then(|skill| skill.draft.as_ref())
            .ok_or(SkillsError::Unavailable)?;
        Ok(LoadedDraft {
            name: name.into(),
            draft_revision: draft.id,
            base_revision: draft.base_revision,
            content: markdown(&draft.files, draft.skill_path())?,
        })
    }
    pub fn read_file(
        &self,
        name: &str,
        revision: u64,
        path: &str,
    ) -> Result<SkillFile, SkillsError> {
        let state = self.state.lock().unwrap();
        current(&state, name, Some(revision))?
            .1
            .files
            .get(path)
            .cloned()
            .ok_or(SkillsError::Unavailable)
    }
    pub fn bundle(&self, name: &str, revision: u64) -> Result<Bundle, SkillsError> {
        let state = self.state.lock().unwrap();
        let (_, p) = current(&state, name, Some(revision))?;
        Ok(Bundle {
            revision,
            skill_path: p.pi_hook.as_ref().map(|hook| hook.skill_path.clone()),
            files: p.files.clone(),
        })
    }
    pub fn apply(&self, name: &str, action: Action) -> Result<AdminSnapshot, SkillsError> {
        self.change(name, |state| Self::apply_to(state, name, action))
    }

    pub(crate) fn apply_to(
        state: &mut AdminSnapshot,
        name: &str,
        action: Action,
    ) -> Result<(), SkillsError> {
        let id = state.next_id;
        if let Action::SaveTextDraft {
            content,
            note,
            base_revision,
            expected_draft_revision,
        } = action
        {
            return stage_text(
                state,
                name,
                content,
                Some(note),
                base_revision,
                expected_draft_revision,
            );
        }
        let skill = state.skills.get_mut(name).ok_or(SkillsError::Unavailable)?;
        let published = skill.published.as_ref().map(|p| p.id);
        let draft = skill.draft.as_ref().map(|p| p.id);
        match action {
            Action::SaveTextDraft { .. } => unreachable!(),
            Action::SetInstallDraft {
                recipe,
                base_revision,
                expected_draft_revision,
            } => {
                check(base_revision, published)?;
                check(expected_draft_revision, draft)?;
                let current = skill
                    .draft
                    .as_ref()
                    .or(skill.published.as_ref())
                    .ok_or(SkillsError::Unavailable)?;
                if current.source.is_some() {
                    return Err(invalid(
                        "GitHub-imported skills are read-only; check for an upstream update",
                    ));
                }
                let mut next = current.clone();
                if draft.is_some() {
                    check(base_revision, next.base_revision)?;
                }
                next.id = id;
                next.base_revision = published;
                next.install = recipe.map(InstallRecipe::approve).transpose()?;
                skill.draft = Some(next);
            }
            Action::Publish {
                draft_revision,
                base_revision,
                hook_sha256,
                install_sha256,
            } => {
                let mut next = skill
                    .draft
                    .as_ref()
                    .filter(|d| {
                        d.id == draft_revision
                            && d.base_revision == base_revision
                            && published == base_revision
                    })
                    .ok_or(SkillsError::Conflict)?
                    .clone();
                if next.pi_hook.as_ref().map(|hook| hook.sha256.as_str()) != hook_sha256.as_deref()
                    || next.install.as_ref().map(|install| install.sha256.as_str())
                        != install_sha256.as_deref()
                {
                    return Err(SkillsError::Conflict);
                }
                next.id = id;
                skill.previous = skill.published.replace(next);
                skill.draft = None;
            }
            Action::Reject { draft_revision } => {
                check(Some(draft_revision), draft)?;
                skill.draft = None;
                if published.is_none() {
                    state.skills.remove(name);
                }
            }
            Action::SetEnabled { revision, enabled } => {
                check(Some(revision), published)?;
                skill.enabled = enabled;
            }
            Action::SetListed { revision, listed } => {
                check(Some(revision), published)?;
                skill.unlisted = !listed;
            }
            Action::Rollback { revision } => {
                check(Some(revision), published)?;
                let mut p = skill.previous.take().ok_or(SkillsError::Unavailable)?;
                p.id = id;
                p.base_revision = published;
                skill.previous = skill.published.replace(p);
            }
            Action::Remove {
                revision,
                draft_revision,
            } => {
                check(revision, published)?;
                check(draft_revision, draft)?;
                state.skills.remove(name);
            }
        }
        Ok(())
    }
    pub fn save_agent_draft(
        &self,
        name: &str,
        content: String,
        base: Option<u64>,
        draft: Option<u64>,
    ) -> Result<u64, SkillsError> {
        let state = self.change(name, |state| {
            if state
                .skills
                .get(name)
                .is_some_and(|s| s.published.is_some() && !s.enabled)
            {
                return Err(SkillsError::Unavailable);
            }
            stage_text(state, name, content, None, base, draft)
        })?;
        Ok(state.skills[name].draft.as_ref().unwrap().id)
    }
    pub fn stage_import(
        &self,
        name: &str,
        files: Files,
        source: Source,
        base: Option<u64>,
        note: Option<String>,
    ) -> Result<AdminSnapshot, SkillsError> {
        self.stage_import_with_recipe(name, files, source, base, note, None)
    }

    pub fn stage_import_with_recipe(
        &self,
        name: &str,
        files: Files,
        source: Source,
        base: Option<u64>,
        note: Option<String>,
        install: Option<ApprovedInstall>,
    ) -> Result<AdminSnapshot, SkillsError> {
        self.change(name, |state| {
            Self::stage_import_to(state, name, files, source, base, note, install)
        })
    }

    pub(crate) fn stage_import_to(
        state: &mut AdminSnapshot,
        name: &str,
        files: Files,
        source: Source,
        base: Option<u64>,
        note: Option<String>,
        install: Option<ApprovedInstall>,
    ) -> Result<(), SkillsError> {
        if let Some(install) = &install
            && install.recipe.validated_digest()? != install.sha256
        {
            return Err(invalid("invalid install recipe digest"));
        }
        let id = state.next_id;
        let skill = draft_target(state, name, base, None)?;
        let note = note.or_else(|| skill.published.as_ref().and_then(|p| p.note.clone()));
        let mut next = snapshot(name, id, base, files, note, Some(source))?;
        next.install = install.or_else(|| skill.published.as_ref().and_then(|p| p.install.clone()));
        skill.draft = Some(next);
        Ok(())
    }
    pub(crate) fn advance(state: &mut AdminSnapshot) -> Result<(), SkillsError> {
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or(invalid("revision IDs exhausted"))?;
        Ok(())
    }

    fn change(
        &self,
        name: &str,
        operation: impl FnOnce(&mut AdminSnapshot) -> Result<(), SkillsError>,
    ) -> Result<AdminSnapshot, SkillsError> {
        if !valid_key(name) {
            return Err(invalid("invalid skill name"));
        }
        self.transaction(|state| {
            operation(state)?;
            Self::advance(state)?;
            Ok(true)
        })
    }

    pub(crate) fn transaction(
        &self,
        operation: impl FnOnce(&mut AdminSnapshot) -> Result<bool, SkillsError>,
    ) -> Result<AdminSnapshot, SkillsError> {
        let mut live = self.state.lock().unwrap();
        let mut candidate = live.clone();
        if !operation(&mut candidate)? {
            return Ok(candidate);
        }
        if serde_json::to_vec_pretty(&candidate)
            .map_err(|e| SkillsError::Persist(e.into()))?
            .len()
            > MAX_STATE
        {
            return Err(invalid("skills state too large"));
        }
        crate::aliases::persist_json(&self.path, &candidate).map_err(SkillsError::Persist)?;
        *live = candidate.clone();
        Ok(candidate)
    }
}
fn check(expected: Option<u64>, actual: Option<u64>) -> Result<(), SkillsError> {
    if expected == actual {
        Ok(())
    } else {
        Err(SkillsError::Conflict)
    }
}
/// Finds an enabled skill by its full name, or by a short name that only one group uses.
fn current<'a>(
    state: &'a AdminSnapshot,
    name: &str,
    revision: Option<u64>,
) -> Result<(&'a str, &'a Snapshot), SkillsError> {
    let enabled = |(key, s): (&'a String, &'a Skill)| {
        let p = s.published.as_ref().filter(|_| s.enabled)?;
        Some((key.as_str(), p))
    };
    let mut found = state
        .skills
        .get_key_value(name)
        .and_then(enabled)
        .map_or_else(Vec::new, |exact| vec![exact]);
    if found.is_empty() && !name.contains(':') {
        found = state
            .skills
            .iter()
            .filter(|(key, _)| split(key).1 == name)
            .filter_map(enabled)
            .collect();
    }
    let (key, p) = match found[..] {
        [] => return Err(SkillsError::Unavailable),
        [one] => one,
        _ => {
            let keys = found.iter().map(|(key, _)| *key).collect::<Vec<_>>();
            return Err(SkillsError::Ambiguous(format!(
                "several skills are named {name}: {}; use a full name",
                keys.join(", ")
            )));
        }
    };
    if revision.is_some_and(|r| r != p.id) {
        return Err(SkillsError::Conflict);
    }
    Ok((key, p))
}
fn group_note(group: &str) -> String {
    format!(
        "This skill belongs to the group {group}. A short skill name in its text, such as other-skill, means {group}:other-skill: load it with that name. A path such as ../other-skill/file.md means file.md in {group}:other-skill: load that skill first, then read the file."
    )
}
/// Keeps the bytes of a version 1 file beside it. Never replaces an older, different backup.
fn back_up(path: &Path, bytes: &[u8]) -> io::Result<()> {
    for n in 1.. {
        let mut backup = path.as_os_str().to_owned();
        backup.push(if n == 1 {
            ".v1.bak".into()
        } else {
            format!(".v1-{n}.bak")
        });
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&backup) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                file.sync_all()?;
                break;
            }
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) if std::fs::read(&backup)? == bytes => break,
            Err(_) => {}
        }
    }
    Ok(())
}
fn draft_target<'a>(
    state: &'a mut AdminSnapshot,
    name: &str,
    base: Option<u64>,
    draft: Option<u64>,
) -> Result<&'a mut Skill, SkillsError> {
    if !state.skills.contains_key(name) && state.skills.len() >= MAX_SKILLS {
        return Err(invalid("skills registry is full"));
    }
    let s = state.skills.entry(name.into()).or_default();
    check(base, s.published.as_ref().map(|p| p.id))?;
    check(draft, s.draft.as_ref().map(|d| d.id))?;
    if s.draft.as_ref().is_some_and(|d| d.base_revision != base) {
        return Err(SkillsError::Conflict);
    }
    Ok(s)
}
fn stage_text(
    state: &mut AdminSnapshot,
    name: &str,
    content: String,
    note: Option<Option<String>>,
    base: Option<u64>,
    draft: Option<u64>,
) -> Result<(), SkillsError> {
    if name.contains(':') && !state.skills.contains_key(name) {
        return Err(invalid(
            "only skills imported from GitHub have a group; use a name without a colon",
        ));
    }
    let id = state.next_id;
    let skill = draft_target(state, name, base, draft)?;
    let existing = skill.draft.as_ref().or(skill.published.as_ref());
    if existing.is_some_and(|p| p.source.is_some()) {
        return Err(invalid(
            "GitHub-imported skills are read-only; check for an upstream update",
        ));
    }
    let mut files = existing.map(|p| p.files.clone()).unwrap_or_default();
    let skill_path = existing.map_or("SKILL.md", Snapshot::skill_path);
    if files
        .get(skill_path)
        .map(|f| f.bytes())
        .transpose()?
        .as_deref()
        != Some(content.as_bytes())
    {
        let executable = files.get(skill_path).is_some_and(|f| f.executable);
        files.insert(
            skill_path.into(),
            SkillFile::new(content.as_bytes(), executable, None),
        );
    }
    let note = note.unwrap_or_else(|| existing.and_then(|p| p.note.clone()));
    let mut next = snapshot(name, id, base, files, note, None)?;
    next.install = existing.and_then(|p| p.install.clone());
    skill.draft = Some(next);
    Ok(())
}
fn snapshot(
    name: &str,
    id: u64,
    base_revision: Option<u64>,
    files: Files,
    note: Option<String>,
    source: Option<Source>,
) -> Result<Snapshot, SkillsError> {
    let (metadata, pi_hook) = validate_snapshot(name, &files, note.as_deref(), source.as_ref())?;
    Ok(Snapshot {
        id,
        base_revision,
        files,
        note,
        metadata,
        source,
        pi_hook,
        install: None,
    })
}
fn validate_snapshot(
    name: &str,
    files: &Files,
    note: Option<&str>,
    source: Option<&Source>,
) -> Result<(Metadata, Option<PiHook>), SkillsError> {
    validate_files(files)?;
    if note.is_some_and(|s| s.len() > 8192) {
        return Err(invalid("note too large"));
    }
    let skill_path = source.map_or_else(|| "SKILL.md".into(), Source::skill_path);
    let metadata = parse_metadata(&markdown(files, &skill_path)?)?;
    if metadata.name != split(name).1 {
        return Err(invalid("frontmatter name must match skill name"));
    }
    let pi_hook = if let Some(entry) = source.and_then(|s| s.pi_entry.as_ref()) {
        if !files.contains_key(entry)
            || !["js", "mjs", "cjs", "ts", "mts", "cts"].iter().any(|ext| {
                entry
                    .rsplit_once('.')
                    .is_some_and(|(_, suffix)| suffix == *ext)
            })
        {
            return Err(invalid("missing or unsupported Pi entry"));
        }
        let mut hash = Sha256::new();
        for (path, file) in files {
            if path.split('/').any(|part| {
                part.eq_ignore_ascii_case(".git") || part.eq_ignore_ascii_case("node_modules")
            }) {
                return Err(invalid("unsafe Pi module path"));
            }
            hash.update(path.as_bytes());
            hash.update([0]);
            hash.update(file.data.as_bytes());
            hash.update(b"\n");
        }
        Some(PiHook {
            entry: entry.clone(),
            skill_path,
            sha256: format!("{:x}", hash.finalize()),
        })
    } else {
        None
    };
    Ok((metadata, pi_hook))
}
fn validate_state(state: &AdminSnapshot) -> Result<(), SkillsError> {
    if !(1..=VERSION).contains(&state.version)
        || state.next_id == 0
        || state.skills.len() > MAX_SKILLS
    {
        return Err(invalid("invalid skills registry"));
    }
    for (name, skill) in &state.skills {
        if !valid_key(name) {
            return Err(invalid("invalid skill name"));
        }
        // A group change gives all its skills the same revision, so IDs are unique per skill only.
        let mut ids = BTreeSet::new();
        if (skill.enabled || skill.previous.is_some() || skill.draft.is_none())
            && skill.published.is_none()
        {
            return Err(invalid("invalid skill state"));
        }
        for p in [&skill.draft, &skill.published, &skill.previous]
            .into_iter()
            .flatten()
        {
            if p.id == 0
                || p.id >= state.next_id
                || !ids.insert(p.id)
                || p.base_revision
                    .is_some_and(|base| base == 0 || base >= p.id)
            {
                return Err(invalid("invalid revision id"));
            }
            let (metadata, pi_hook) =
                validate_snapshot(name, &p.files, p.note.as_deref(), p.source.as_ref())?;
            if let Some(install) = &p.install
                && install.recipe.validated_digest()? != install.sha256
            {
                return Err(invalid("invalid install recipe digest"));
            }
            if metadata != p.metadata || pi_hook != p.pi_hook {
                return Err(invalid("invalid skill metadata"));
            }
        }
    }
    Ok(())
}
pub(crate) fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.split('-').all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}
fn markdown(files: &Files, path: &str) -> Result<String, SkillsError> {
    let file = files.get(path).ok_or(invalid("SKILL.md is required"))?;
    String::from_utf8(file.bytes()?).map_err(|_| invalid("SKILL.md must be UTF-8"))
}
/// The YAML between the `---` lines of a `SKILL.md`.
fn frontmatter_yaml(content: &str) -> Result<String, SkillsError> {
    let mut lines = content.lines();
    if lines.next() != Some("---") {
        return Err(invalid("expected SKILL.md frontmatter"));
    }
    let mut yaml = String::new();
    for line in lines {
        if line == "---" {
            return Ok(yaml);
        }
        if yaml.len() + line.len() + 1 > 8192 {
            break;
        }
        yaml.push_str(line);
        yaml.push('\n');
    }
    Err(invalid("unterminated or oversized frontmatter"))
}
pub fn parse_metadata(content: &str) -> Result<Metadata, SkillsError> {
    let m: Metadata = serde_yaml::from_str(&frontmatter_yaml(content)?)
        .map_err(|_| invalid("invalid SKILL.md frontmatter"))?;
    if !valid_name(&m.name)
        || m.description.trim().is_empty()
        || m.description.len() > 1024
        || [&m.license, &m.compatibility]
            .into_iter()
            .flatten()
            .any(|s| s.len() > 1024)
    {
        return Err(invalid("invalid skill metadata"));
    }
    Ok(m)
}
/// Every frontmatter field of a `SKILL.md`, unchanged.
pub(crate) fn frontmatter(snapshot: &Snapshot) -> serde_json::Value {
    markdown(&snapshot.files, snapshot.skill_path())
        .and_then(|text| frontmatter_yaml(&text))
        .ok()
        .and_then(|yaml| serde_yaml::from_str(&yaml).ok())
        // YAML that JSON cannot hold, such as a list as a key.
        .unwrap_or_else(|| {
            let Metadata {
                name, description, ..
            } = &snapshot.metadata;
            serde_json::json!({"name":name,"description":description})
        })
}
pub fn validate_files(files: &Files) -> Result<(), SkillsError> {
    if files.len() > MAX_FILES {
        return Err(invalid("too many files"));
    }
    let mut components = BTreeMap::new();
    let mut total = 0;
    for (path, file) in files {
        if path.len() > 512 {
            return Err(invalid("path too long"));
        }
        let mut prefix = String::new();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_lowercase();
            let device = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
                || ["com", "lpt"].iter().any(|p| {
                    stem.strip_prefix(p)
                        .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
                });
            if part.is_empty()
                || part.len() > 128
                || part.ends_with(['.', ' '])
                || device
                || !part
                    .bytes()
                    .all(|c| (c.is_ascii_graphic() || c == b' ') && !b"\\:<>\"|?*".contains(&c))
            {
                return Err(invalid("unsafe file path"));
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let entry = (prefix.clone(), parts.peek().is_none());
            if components
                .insert(prefix.to_ascii_lowercase(), entry.clone())
                .is_some_and(|old| old != entry)
            {
                return Err(invalid("file path collision"));
            }
        }
        total += file.bytes()?.len();
        if total > MAX_BUNDLE {
            return Err(invalid("bundle too large"));
        }
    }
    Ok(())
}

fn unique_files<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Files, D::Error> {
    struct FileMap;
    impl<'de> serde::de::Visitor<'de> for FileMap {
        type Value = Files;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object of unique file paths")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Files, A::Error> {
            let mut files = Files::new();
            while let Some((path, file)) = map.next_entry()? {
                if files.len() >= MAX_FILES || files.insert(path, file).is_some() {
                    return Err(serde::de::Error::custom("duplicate path or too many files"));
                }
            }
            Ok(files)
        }
    }
    de.deserialize_map(FileMap)
}
