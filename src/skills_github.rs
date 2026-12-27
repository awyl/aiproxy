//! Public GitHub repository imports through the pinned official skills library.
use crate::skill_install::{ApprovedInstall, InstallRecipe};
use crate::skills::{
    Files, MAX_STATE, SkillsError, Source, parse_metadata, valid_name, validate_files,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
};

pub(crate) const MAX_IMPORT: usize = 256;
const MAX_REPLY: usize = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ImportError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    Upstream(String),
    #[error(
        "Repository imports require Node.js 22.20+, git, and the skills-import helper with its dependencies. Run npm ci --ignore-scripts in skills-import."
    )]
    Unavailable,
    #[error("another skill discovery, import or update is running")]
    Busy,
    #[error(transparent)]
    Skill(#[from] SkillsError),
}
#[derive(Clone)]
pub(crate) struct Github {
    helper: PathBuf,
    gate: Arc<Semaphore>,
}
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Choice {
    pub name: String,
    pub description: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pi_entries: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Discovery {
    pub commit: String,
    pub skills: Vec<Choice>,
    /// Only read from the helper; the API answers with a group name made from it.
    #[serde(default, skip_serializing)]
    pub plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_warning: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ServerChoice {
    name: String,
    path: Option<String>,
    recipe: InstallRecipe,
}
pub(crate) struct Imported {
    pub name: String,
    pub files: Files,
    pub source: Source,
    pub install: Option<ApprovedInstall>,
}
#[derive(Deserialize)]
struct Copied {
    name: String,
    files: Files,
    commit: String,
    recipe: Option<InstallRecipe>,
}
#[derive(Deserialize)]
struct CopiedGroup {
    skills: Vec<Copied>,
}
fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn folder(s: &str) -> bool {
    s == "." || (s.len() <= 512 && s.split('/').all(slug))
}
fn file_path(s: &str) -> bool {
    s != "." && folder(s)
}
fn sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(crate) fn repository(url: &str) -> Result<Source, ImportError> {
    let invalid =
        ImportError::Invalid("Enter a public HTTPS GitHub repository URL, not a skill-folder URL.");
    let path = url.strip_prefix("https://github.com/").ok_or(invalid)?;
    let (owner, repo) = path
        .trim_end_matches('/')
        .split_once('/')
        .ok_or(ImportError::Invalid(
            "expected https://github.com/OWNER/REPO",
        ))?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if !slug(owner) || !slug(repo) {
        return Err(ImportError::Invalid("invalid GitHub repository URL"));
    }
    Ok(Source {
        owner: owner.into(),
        repo: repo.into(),
        folder: ".".into(),
        tracked_ref: None,
        tracks_default: true,
        commit: String::new(),
        pi_entry: None,
        server_manifest: None,
    })
}

pub(crate) fn selected_source(
    url: &str,
    commit: &str,
    path: &str,
    name: &str,
    pi_entry: Option<String>,
    server: Option<bool>,
) -> Result<Source, ImportError> {
    let mut source = repository(url)?;
    if !sha(commit) || !folder(path) || !valid_name(name) {
        return Err(ImportError::Invalid(
            "Invalid skill selection; use Find skills again.",
        ));
    }
    source.folder = path.into();
    source.commit = commit.into();
    source.pi_entry = pi_entry;
    source.server_manifest = server;
    Ok(source)
}

fn check_source(source: &Source, name: &str) -> Result<(), ImportError> {
    if !slug(&source.owner)
        || !slug(&source.repo)
        || !folder(&source.folder)
        || !valid_name(name)
        || !sha(&source.commit)
        || source
            .pi_entry
            .as_deref()
            .is_some_and(|path| !file_path(path))
        || source
            .tracked_ref
            .as_ref()
            .is_some_and(|r| r.len() > 256 || !r.split('/').all(slug))
    {
        return Err(ImportError::Invalid("invalid saved skill source"));
    }
    Ok(())
}

fn verify_copy(
    mut source: Source,
    name: &str,
    update: bool,
    copied: Copied,
) -> Result<Imported, ImportError> {
    if copied.name != name || !sha(&copied.commit) || (!update && copied.commit != source.commit) {
        return Err(ImportError::Upstream(
            "Skill name or commit did not match the selection.".into(),
        ));
    }
    validate_files(&copied.files)?;
    let markdown = copied
        .files
        .get(&source.skill_path())
        .ok_or(ImportError::Invalid("missing SKILL.md"))?
        .bytes()?;
    if parse_metadata(
        std::str::from_utf8(&markdown)
            .map_err(|_| ImportError::Invalid("SKILL.md must be UTF-8"))?,
    )?
    .name
        != name
    {
        return Err(ImportError::Invalid("upstream changed the skill name"));
    }
    let install = copied.recipe.map(InstallRecipe::approve).transpose()?;
    if source.server_manifest == Some(true) && install.is_none() {
        return Err(ImportError::Upstream(
            "Server import did not return a recipe.".into(),
        ));
    }
    source.commit = copied.commit;
    Ok(Imported {
        name: name.into(),
        files: copied.files,
        source,
        install,
    })
}

impl Github {
    pub fn new() -> Result<Self, std::io::Error> {
        let installed = std::env::current_exe()?
            .parent()
            .unwrap()
            .join("../share/aiproxy/skills-import/helper.mjs");
        let helper = if installed.is_file() {
            installed
        } else {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("skills-import/helper.mjs")
        };
        Ok(Self {
            helper,
            gate: Arc::new(Semaphore::new(1)),
        })
    }

    pub async fn discover(&self, url: &str) -> Result<Discovery, ImportError> {
        let source = repository(url)?;
        let result: Discovery = self.run(json!({"action":"discover","url":format!("https://github.com/{}/{}",source.owner,source.repo)}), MAX_REPLY).await?;
        let mut seen = BTreeSet::new();
        if !sha(&result.commit)
            || (result.skills.is_empty()
                && result.server.is_none()
                && result.server_warning.is_none())
            || result.server.as_ref().is_some_and(|server| {
                !valid_name(&server.name)
                    || server.path.as_deref().is_some_and(|path| !folder(path))
                    || server.recipe.validated_digest().is_err()
            })
            || result.skills.len() > MAX_IMPORT
            || result.skills.iter().any(|s| {
                !valid_name(&s.name)
                    || !folder(&s.path)
                    || s.description.len() > 16384
                    || s.pi_entries.len() > 16
                    || s.pi_entries.iter().any(|path| !file_path(path))
                    || !seen.insert((&s.name, &s.path))
            })
        {
            return Err(ImportError::Upstream(
                "Invalid discovered skill metadata.".into(),
            ));
        }
        Ok(result)
    }

    pub async fn import(
        &self,
        url: &str,
        commit: &str,
        path: &str,
        name: &str,
        pi_entry: Option<String>,
        server: Option<bool>,
    ) -> Result<Imported, ImportError> {
        let source = selected_source(url, commit, path, name, pi_entry, server)?;
        self.copy(source, name, false).await
    }

    pub async fn fetch(&self, source: Source, name: &str) -> Result<Imported, ImportError> {
        if !source.tracks_default && source.tracked_ref.is_none() {
            return Err(ImportError::Invalid(
                "This skill is commit-pinned and has no moving update ref.",
            ));
        }
        self.copy(source, name, true).await
    }

    /// Copies every member from one checkout in one helper run, so the group holds the
    /// importer once. All members must share a repository, commit and tracked ref.
    pub(crate) async fn copy_group(
        &self,
        members: Vec<(Source, String)>,
        update: bool,
    ) -> Result<Vec<Imported>, ImportError> {
        for (source, name) in &members {
            check_source(source, name)?;
        }
        let first = &members
            .first()
            .ok_or(ImportError::Invalid("Select 1–256 skills."))?
            .0;
        let copied: CopiedGroup = self
            .run(
                json!({
                    "action":"group",
                    "url":format!("https://github.com/{}/{}",first.owner,first.repo),
                    "commit":(!update).then_some(&first.commit), "ref":first.tracked_ref,
                    "skills":members.iter().map(|(source, name)| json!({
                        "path":source.folder, "name":name, "pi_entry":source.pi_entry, "server":source.server_manifest,
                    })).collect::<Vec<_>>(),
                }),
                MAX_STATE,
            )
            .await?;
        if copied.skills.len() != members.len()
            || copied
                .skills
                .iter()
                .any(|skill| skill.commit != copied.skills[0].commit)
        {
            return Err(ImportError::Upstream(
                "Importer returned a different group.".into(),
            ));
        }
        members
            .into_iter()
            .zip(copied.skills)
            .map(|((source, name), copied)| verify_copy(source, &name, update, copied))
            .collect()
    }

    async fn copy(
        &self,
        source: Source,
        name: &str,
        update: bool,
    ) -> Result<Imported, ImportError> {
        check_source(&source, name)?;
        let copied: Copied = self
            .run(json!({
                "action":if update {"update"} else {"import"},
                "url":format!("https://github.com/{}/{}",source.owner,source.repo),
                "commit":source.commit, "ref":source.tracked_ref,
                "path":source.folder, "name":name, "pi_entry":source.pi_entry, "server":source.server_manifest,
            }), MAX_REPLY)
            .await?;
        verify_copy(source, name, update, copied)
    }

    async fn run<T: DeserializeOwned>(&self, input: Value, limit: usize) -> Result<T, ImportError> {
        let _permit = self.gate.try_acquire().map_err(|_| ImportError::Busy)?;
        let dir = tempfile::tempdir().map_err(|_| ImportError::Unavailable)?;
        let path = std::env::join_paths(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|entry| entry.is_absolute()),
        )
        .map_err(|_| ImportError::Unavailable)?;
        let mut command = Command::new("node");
        command
            .arg(&self.helper)
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", path)
            .env("HOME", dir.path())
            .env("TMPDIR", dir.path())
            .env("DISABLE_TELEMETRY", "1")
            .env("DO_NOT_TRACK", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            // Disable inherited hooks, credentials and submodule initialization.
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "core.hooksPath")
            .env("GIT_CONFIG_VALUE_0", "/dev/null")
            .env("GIT_CONFIG_KEY_1", "submodule.active")
            .env("GIT_CONFIG_VALUE_1", ":(exclude)**")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for key in [
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|_| ImportError::Unavailable)?;
        #[cfg(unix)]
        let _group = ProcessGroup(child.id().unwrap() as i32);
        let operation = async {
            let bytes = serde_json::to_vec(&input).unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&bytes)
                .await
                .map_err(|_| ImportError::Unavailable)?;
            let mut stdout = child.stdout.take().unwrap().take(limit as u64 + 1);
            let mut output = Vec::new();
            stdout
                .read_to_end(&mut output)
                .await
                .map_err(|_| ImportError::Unavailable)?;
            if output.len() > limit {
                return Err(ImportError::Upstream(
                    "Importer response exceeds the size limit.".into(),
                ));
            }
            let status = child.wait().await.map_err(|_| ImportError::Unavailable)?;
            if !status.success() {
                let error: Value =
                    serde_json::from_slice(&output).map_err(|_| ImportError::Unavailable)?;
                return Err(ImportError::Upstream(
                    error
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("Repository import failed.")
                        .chars()
                        .take(1024)
                        .collect(),
                ));
            }
            serde_json::from_slice(&output)
                .map_err(|_| ImportError::Upstream("Invalid importer response.".into()))
        };
        tokio::time::timeout(Duration::from_secs(120), operation)
            .await
            .map_err(|_| {
                ImportError::Upstream("Repository operation timed out after 120 seconds.".into())
            })?
    }
}

#[cfg(unix)]
struct ProcessGroup(i32);
#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // Each helper has its own process group. Also stop git descendants on cancellation.
        unsafe {
            libc::kill(-self.0, libc::SIGKILL);
        }
    }
}

pub(crate) async fn bounded_body(mut response: reqwest::Response, limit: usize) -> Option<Vec<u8>> {
    if !response.status().is_success()
        || response.content_length().is_some_and(|n| n > limit as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > limit {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::{Action, SkillsStore};
    use axum::{Router, body::Body, http::Request};
    use tower::ServiceExt;

    const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    fn fixture() -> (tempfile::TempDir, Github) {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("helper.mjs");
        std::fs::write(dir.path().join("mode"), "old").unwrap();
        std::fs::write(&helper,r#"
import {readFile,writeFile,access} from 'node:fs/promises';
import {spawn} from 'node:child_process';
const root=new URL('.',import.meta.url);
let text=''; for await(const chunk of process.stdin) text+=chunk;
const input=JSON.parse(text);
await writeFile(new URL('request.json',root),JSON.stringify(input));
let mode=(await readFile(new URL('mode',root),'utf8')).trim();
if(mode==='pause'){
 const descendant=spawn(process.execPath,['-e','setInterval(()=>{},1000)'],{stdio:'ignore'});
 await writeFile(new URL('descendant',root),String(descendant.pid));
 await writeFile(new URL('started',root),String(process.pid));
 while(true){try{await access(new URL('resume',root));break;}catch{}await new Promise(r=>setTimeout(r,10));}
 descendant.kill('SIGTERM');
 mode='delete';
}
if(mode==='invalid'){console.log('{}');process.exit(0);}
if(mode==='flood'){await new Promise(done=>process.stdout.write('x'.repeat(5*1024*1024),done));process.exit(0);}
const commit='a'.repeat(40);
if(input.action==='discover'){
 console.log(JSON.stringify({commit,...(mode==='plugin'?{plugin:'My Plugin'}:{}),skills:[{name:'example',description:'Example',path:'skill',...(mode==='hook'?{pi_entries:['pi/hook.ts']}:{} )}]}));
}else{
 if(input.action==='group'){
  const skills=input.skills.map(({name})=>{
   const files={'SKILL.md':{data:Buffer.from('---\nname: '+name+'\ndescription: Example\n---\nBODY-TEST\n').toString('base64'),executable:false,blob:null}};
   if(mode==='old' || (mode==='group-update' && name==='second')) files['whole-app.md']={data:Buffer.from('Companion').toString('base64'),executable:false,blob:null};
   return {name,files,commit:input.commit ?? 'b'.repeat(40)};
  });
  await new Promise(done=>process.stdout.write(JSON.stringify({skills}),done));process.exit(0);
 }
 const name=input.name;
 const data=Buffer.from('---\nname: '+name+'\ndescription: Example\n---\nBODY-TEST\n').toString('base64');
 const files={'SKILL.md':{data,executable:false,blob:null}};
 if(mode.startsWith('recipe')){
   const recipe={package:'example-server',version:mode==='recipe2'?'2.0.0':'1.0.0',
    integrity:'sha512-'+Buffer.alloc(64).toString('base64'),mcp:{bin:'example-server',args:['mcp']}};
   console.log(JSON.stringify({name:'example',commit,files,...(input.server!==false && {recipe})}));
   process.exit(0);
 }
 if(mode==='old') files['whole-app.md']={data:Buffer.from('Companion').toString('base64'),executable:false,blob:null};
 if(input.pi_entry==='pi/hook.ts'){
  const hook={entry:input.pi_entry,skill_path:'skill/SKILL.md'};
  const code=Buffer.from('export default function(){ /* '+mode+' */ }').toString('base64');
  console.log(JSON.stringify({name:'example',commit,files:{'skill/SKILL.md':files['SKILL.md'],'pi/hook.ts':{data:code,executable:false}},hook}));
 } else console.log(JSON.stringify({name,commit,files}));
}
"#).unwrap();
        let importer = Github {
            helper,
            gate: Arc::new(Semaphore::new(1)),
        };
        (dir, importer)
    }
    async fn request(app: &Router, path: &str, body: Value) -> (u16, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::post(path)
                    .header("authorization", "Bearer admin")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes))),
        )
    }
    #[tokio::test]
    async fn group_import_stages_together_and_members_keep_their_load_names() {
        let (dir, github) = fixture();
        let store = Arc::new(SkillsStore::open(dir.path().join("store.json")).unwrap());
        let app = crate::skills_api::router(store.clone(), Default::default(), github);
        let import = json!({"url":"https://github.com/test/repo","group":"repo","commit":COMMIT,"skills":[
            {"name":"example","path":"skill"},{"name":"second","path":"second"}
        ]});
        let (status, staged) = request(&app, "/api/skills/import-group", import.clone()).await;
        assert_eq!(status, 200, "{staged}");
        // One helper run copies the whole group, and the group takes one revision number.
        let request_path = dir.path().join("request.json");
        let sent: Value = serde_json::from_slice(&std::fs::read(&request_path).unwrap()).unwrap();
        assert_eq!(sent["skills"].as_array().unwrap().len(), 2);
        for name in ["repo:example", "repo:second"] {
            assert_eq!(staged["skills"][name]["draft"]["id"], 1);
        }
        assert_eq!(staged["next_id"], 2);
        let publish = |bad| {
            json!({"actions":{
                "repo:example":{"action":"publish","draft_revision":staged["skills"]["repo:example"]["draft"]["id"],"base_revision":null},
                "repo:second":{"action":"publish","draft_revision":if bad {json!(999)} else {staged["skills"]["repo:second"]["draft"]["id"].clone()},"base_revision":null}
            }})
        };
        assert_eq!(
            request(&app, "/api/skills/groups/test/repo/actions", publish(true))
                .await
                .0,
            409
        );
        assert!(
            store.admin_snapshot().skills["repo:example"]
                .published
                .is_none()
        );
        assert_eq!(
            request(&app, "/api/skills/groups/test/repo/actions", publish(false))
                .await
                .0,
            200
        );
        let reopened = SkillsStore::open(dir.path().join("store.json")).unwrap();
        for name in ["repo:example", "repo:second"] {
            let skills = reopened.admin_snapshot().skills;
            assert_eq!(skills[name].published.as_ref().unwrap().id, 2);
            let rev = store.admin_snapshot().skills[name]
                .published
                .as_ref()
                .unwrap()
                .id;
            store
                .apply(
                    name,
                    Action::SetEnabled {
                        revision: rev,
                        enabled: true,
                    },
                )
                .unwrap();
            assert!(store.load(name).is_ok());
        }
        let list_only = |names: &[(&str, bool)]| {
            let actions = names
                .iter()
                .map(|(name, listed)| {
                    let action = json!({"action":"set_listed","revision":2,"listed":listed});
                    (name.to_string(), action)
                })
                .collect::<serde_json::Map<_, _>>();
            json!({"actions":actions})
        };
        let actions = "/api/skills/groups/test/repo/actions";
        let mixed = list_only(&[("repo:example", true), ("repo:second", false)]);
        assert_eq!(request(&app, actions, mixed).await.0, 200);
        assert_eq!(store.catalog(None).len(), 1);
        let partial = list_only(&[("repo:second", true)]);
        assert_eq!(request(&app, actions, partial).await.0, 409);
        // A name clash is reported by name before anything is downloaded.
        std::fs::remove_file(&request_path).unwrap();
        let (status, body) = request(&app, "/api/skills/import-group", import).await;
        assert_eq!(status, 409);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("repo:example, repo:second"),
            "{body}"
        );
        assert!(!request_path.exists());
        std::fs::write(dir.path().join("mode"), "group-update").unwrap();
        let (status, updated) =
            request(&app, "/api/skills/groups/test/repo/check-update", json!({})).await;
        assert_eq!(status, 200, "{updated}");
        assert_eq!(
            updated["skills"]["repo:example"]["draft"]["source"]["commit"],
            "b".repeat(40)
        );
        assert!(updated["skills"]["repo:second"]["draft"].is_null());

        let path = "/api/skills/groups/test/repo/actions";
        let toggle = |enabled| {
            json!({"actions":{
                "repo:example":{"action":"set_enabled","revision":updated["skills"]["repo:example"]["published"]["id"],"enabled":enabled},
                "repo:second":{"action":"set_enabled","revision":updated["skills"]["repo:second"]["published"]["id"],"enabled":enabled}
            }})
        };
        assert_eq!(request(&app, path, toggle(false)).await.0, 200);
        assert!(store.load("example").is_err() && store.load("second").is_err());
        assert_eq!(request(&app, path, toggle(true)).await.0, 200);
        assert!(store.load("example").is_ok() && store.load("second").is_ok());
        assert!(
            store.admin_snapshot().skills["repo:example"]
                .draft
                .is_some()
        );
        let remove = |stale: bool| {
            json!({"actions":{
                "repo:example":{"action":"remove","revision":updated["skills"]["repo:example"]["published"]["id"],"draft_revision":updated["skills"]["repo:example"]["draft"]["id"]},
                "repo:second":{"action":"remove","revision":if stale {json!(999)} else {updated["skills"]["repo:second"]["published"]["id"].clone()},"draft_revision":null}
            }})
        };
        assert_eq!(request(&app, path, remove(true)).await.0, 409);
        assert!(store.load("example").is_ok() && store.load("second").is_ok());
        assert_eq!(request(&app, path, remove(false)).await.0, 200);
        assert!(store.admin_snapshot().skills.is_empty());
    }

    #[tokio::test]
    async fn repositories_get_their_own_group() {
        let (dir, github) = fixture();
        let path = dir.path().join("store.json");
        let store = Arc::new(SkillsStore::open(path.clone()).unwrap());
        let app = crate::skills_api::router(store.clone(), Default::default(), github);
        let body = |repo: &str, group: &str, name: &str| json!({"url":format!("https://github.com/{repo}"),"group":group,"commit":COMMIT,"path":"skill","name":name});
        let discover = |repo: &str| json!({"url":format!("https://github.com/{repo}")});
        std::fs::write(dir.path().join("mode"), "plugin").unwrap();
        let (_, found) = request(&app, "/api/skills/discover", discover("test/repo")).await;
        assert_eq!(found["group"], "my-plugin");
        assert_eq!(found["group_locked"], false);
        assert!(found.get("plugin").is_none());
        std::fs::write(dir.path().join("mode"), "old").unwrap();
        let (_, found) = request(&app, "/api/skills/discover", discover("test/repo")).await;
        assert_eq!(found["group"], "repo");

        let import = "/api/skills/import";
        for group in ["local", "Bad Name", "a:b", ""] {
            let (status, reply) = request(&app, import, body("test/repo", group, "example")).await;
            assert_eq!(status, 400, "{group}: {reply}");
        }
        assert_eq!(
            request(&app, import, body("test/repo", "g", "example"))
                .await
                .0,
            200
        );
        let (_, found) = request(&app, "/api/skills/discover", discover("Test/Repo")).await;
        assert_eq!(found["group"], "g");
        assert_eq!(found["group_locked"], true);

        let (status, reply) = request(&app, import, body("other/repo", "g", "example")).await;
        assert_eq!(status, 409);
        assert_eq!(
            reply["error"],
            "Group g belongs to test/repo. Choose another name."
        );
        let (status, reply) = request(&app, import, body("test/repo", "h", "second")).await;
        assert_eq!(status, 409);
        assert!(reply["error"].as_str().unwrap().contains("group g"));
        // The same short name fits in another group.
        assert_eq!(
            request(&app, import, body("other/repo", "h", "example"))
                .await
                .0,
            200
        );
        assert_eq!(
            request(&app, import, body("test/repo", "g", "second"))
                .await
                .0,
            200
        );

        let revision = |key: &str| {
            let state = store.admin_snapshot();
            let draft_revision = state.skills[key].draft.as_ref().unwrap().id;
            let publish = Action::Publish {
                draft_revision,
                base_revision: None,
                hook_sha256: None,
                install_sha256: None,
            };
            let state = store.apply(key, publish).unwrap();
            state.skills[key].published.as_ref().unwrap().id
        };
        let (example, second) = (revision("g:example"), revision("g:second"));
        let enabled = true;
        store
            .apply(
                "g:example",
                Action::SetEnabled {
                    revision: example,
                    enabled,
                },
            )
            .unwrap();
        let listed = false;
        store
            .apply(
                "g:second",
                Action::SetListed {
                    revision: second,
                    listed,
                },
            )
            .unwrap();
        let before = store.admin_snapshot().skills;
        let rename = "/api/skills/groups/test/repo/rename";
        assert_eq!(request(&app, rename, json!({"group":"h"})).await.0, 409);
        assert_eq!(request(&app, rename, json!({"group":"local"})).await.0, 400);
        let missing = "/api/skills/groups/no/repo/rename";
        assert_eq!(request(&app, missing, json!({"group":"n"})).await.0, 404);
        assert_eq!(request(&app, rename, json!({"group":"new"})).await.0, 200);
        let after = SkillsStore::open(path).unwrap().admin_snapshot().skills;
        assert_eq!(
            after.keys().collect::<Vec<_>>(),
            ["h:example", "new:example", "new:second"]
        );
        for name in ["example", "second"] {
            assert_eq!(after[&format!("new:{name}")], before[&format!("g:{name}")]);
        }
        let update = "/api/skills/groups/test/repo/check-update";
        std::fs::write(dir.path().join("mode"), "group-update").unwrap();
        let (status, updated) = request(&app, update, json!({})).await;
        assert_eq!(status, 200, "{updated}");
        assert!(updated["skills"]["new:example"]["draft"].is_object());
    }

    #[tokio::test]
    async fn group_import_takes_every_skill_discovery_can_list() {
        let (dir, github) = fixture();
        let path = dir.path().join("store.json");
        let store = Arc::new(SkillsStore::open(path.clone()).unwrap());
        let app = crate::skills_api::router(store, Default::default(), github);
        let import = |count| {
            let skills = (0..count)
                .map(|i| json!({"name":format!("skill-{i}"),"path":format!("skills/skill-{i}")}))
                .collect::<Vec<_>>();
            json!({"url":"https://github.com/test/repo","group":"repo","commit":COMMIT,"skills":skills})
        };
        let url = "/api/skills/import-group";
        assert_eq!(request(&app, url, import(MAX_IMPORT + 1)).await.0, 400);
        let (status, body) = request(&app, url, import(MAX_IMPORT)).await;
        assert_eq!(status, 200, "{body}");
        let reopened = SkillsStore::open(path).unwrap().admin_snapshot();
        assert_eq!(reopened.skills.len(), MAX_IMPORT);
    }

    #[tokio::test]
    async fn manifest_recipe_updates_stage_without_markdown_changes() {
        let (dir, github) = fixture();
        let store = Arc::new(SkillsStore::open(dir.path().join("skills.json")).unwrap());
        let app = crate::dashboard_auth::DashboardAuth::new(Some("admin".into())).api(
            crate::skills_api::router(
                store.clone(),
                crate::skills_mcp::DraftTokens::default(),
                github,
            ),
        );
        let url = "https://github.com/test/repo";
        let mode = dir.path().join("mode");
        std::fs::write(&mode, "recipe1").unwrap();
        let (status, body) = request(
            &app,
            "/api/skills/import",
            json!({"url":url,"group":"repo","commit":COMMIT,"path":"skill","name":"example","server":true}),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let draft = &body["skills"]["repo:example"]["draft"];
        assert_eq!(draft["install"]["recipe"]["version"], "1.0.0");
        let id = &draft["id"];
        let actions = "/api/skills/repo:example/actions";
        assert_eq!(
            request(
                &app,
                actions,
                json!({"action":"publish","draft_revision":id})
            )
            .await
            .0,
            409
        );
        let (status,body)=request(&app,actions,json!({"action":"publish","draft_revision":id,"install_sha256":draft["install"]["sha256"]})).await;
        assert_eq!(status, 200, "{body}");
        let published = &body["skills"]["repo:example"]["published"];
        let revision = &published["id"];
        let update = "/api/skills/repo:example/check-update";
        let (status, body) = request(&app, update, json!({"revision":revision})).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["message"], "No skill changes.");
        std::fs::write(&mode, "recipe2").unwrap();
        let (status, body) = request(&app, update, json!({"revision":revision})).await;
        assert_eq!(status, 200, "{body}");
        let candidate = &body["skills"]["repo:example"];
        assert_eq!(candidate["draft"]["files"], published["files"]);
        assert_eq!(candidate["draft"]["install"]["recipe"]["version"], "2.0.0");
        assert_eq!(
            candidate["published"]["install"]["recipe"]["version"],
            "1.0.0"
        );
        assert_eq!(candidate["enabled"], false);
    }

    #[tokio::test]
    async fn legacy_import_gets_a_recipe_but_explicit_instructions_only_does_not() {
        for mode in [None, Some(false)] {
            let (dir, github) = fixture();
            let store = Arc::new(SkillsStore::open(dir.path().join("skills.json")).unwrap());
            let app = crate::dashboard_auth::DashboardAuth::new(Some("admin".into())).api(
                crate::skills_api::router(
                    store.clone(),
                    crate::skills_mcp::DraftTokens::default(),
                    github,
                ),
            );
            let url = "https://github.com/test/repo";
            std::fs::write(dir.path().join("mode"), "delete").unwrap();
            let (status, body) = request(
                &app,
                "/api/skills/import",
                json!({"url":url,"group":"repo","commit":COMMIT,"path":"skill","name":"example","server":mode}),
            )
            .await;
            assert_eq!(status, 200, "{body}");
            let id = &body["skills"]["repo:example"]["draft"]["id"];
            let (status, body) = request(
                &app,
                "/api/skills/repo:example/actions",
                json!({"action":"publish","draft_revision":id}),
            )
            .await;
            assert_eq!(status, 200, "{body}");
            let revision = &body["skills"]["repo:example"]["published"]["id"];
            std::fs::write(dir.path().join("mode"), "recipe1").unwrap();
            let (status, body) = request(
                &app,
                "/api/skills/repo:example/check-update",
                json!({"revision":revision}),
            )
            .await;
            assert_eq!(status, 200, "{body}");
            if mode.is_none() {
                assert_eq!(
                    body["skills"]["repo:example"]["draft"]["install"]["recipe"]["version"],
                    "1.0.0"
                );
            } else {
                assert_eq!(body["message"], "No skill changes.");
            }
        }
    }

    #[tokio::test]
    async fn hook_import_requires_exact_code_approval_and_stages_hook_only_update() {
        let (dir, github) = fixture();
        std::fs::write(dir.path().join("mode"), "hook").unwrap();
        let state_path = dir.path().join("skills.json");
        let store = Arc::new(SkillsStore::open(state_path.clone()).unwrap());
        let app = crate::dashboard_auth::DashboardAuth::new(Some("admin".into())).api(
            crate::skills_api::router(
                store.clone(),
                crate::skills_mcp::DraftTokens::default(),
                github,
            ),
        );
        let url = "https://github.com/test/repo";
        let (status, found) = request(&app, "/api/skills/discover", json!({"url":url})).await;
        assert_eq!(status, 200);
        assert_eq!(found["skills"][0]["pi_entries"], json!(["pi/hook.ts"]));
        let (status, imported) = request(&app, "/api/skills/import", json!({"url":url,"group":"repo","commit":COMMIT,"path":"skill","name":"example","pi_entry":"pi/hook.ts"})).await;
        assert_eq!(status, 200, "{imported}");
        let draft = &imported["skills"]["repo:example"]["draft"];
        let id = draft["id"].as_u64().unwrap();
        let digest = draft["pi_hook"]["sha256"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert_eq!(draft["pi_hook"]["skill_path"], "skill/SKILL.md");
        let actions = "/api/skills/repo:example/actions";
        for payload in [
            json!({"action":"publish","draft_revision":id}),
            json!({"action":"publish","draft_revision":id,"hook_sha256":"wrong"}),
        ] {
            assert_eq!(request(&app, actions, payload).await.0, 409);
        }
        let (status, published) = request(
            &app,
            actions,
            json!({"action":"publish","draft_revision":id,"hook_sha256":digest}),
        )
        .await;
        assert_eq!(status, 200, "{published}");
        let revision = published["skills"]["repo:example"]["published"]["id"]
            .as_u64()
            .unwrap();
        assert_eq!(
            request(
                &app,
                actions,
                json!({"action":"set_enabled","revision":revision,"enabled":true})
            )
            .await
            .0,
            200
        );
        let reopened = SkillsStore::open(state_path).unwrap();
        assert!(
            reopened
                .load("example")
                .unwrap()
                .content
                .contains("BODY-TEST")
        );
        std::fs::write(dir.path().join("mode"), "changed-hook").unwrap();
        let (status, updated) = request(
            &app,
            "/api/skills/repo:example/check-update",
            json!({"revision":revision}),
        )
        .await;
        assert_eq!(status, 200, "{updated}");
        let skill = &updated["skills"]["repo:example"];
        assert_eq!(skill["published"]["pi_hook"]["sha256"], digest);
        assert_ne!(skill["draft"]["pi_hook"]["sha256"], digest);
    }
    async fn started(dir: &std::path::Path) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !dir.join("started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    #[test]
    fn only_public_repository_urls_and_safe_paths_are_accepted() {
        for url in [
            "file:///etc",
            "http://github.com/a/b",
            "https://user:token@github.com/a/b",
            "https://github.com/a/b/tree/main/skill",
            "https://evil.test/a/b",
        ] {
            assert!(repository(url).is_err(), "{url}");
        }
        assert_eq!(
            repository("https://github.com/test/repo.git/")
                .unwrap()
                .repo,
            "repo"
        );
        assert!(!folder("../secret"));
        assert!(!folder("folder/../secret"));
        assert!(folder("."));
    }
    #[tokio::test]
    async fn discovery_import_update_and_open_draft_race() {
        let (dir, github) = fixture();
        let store = Arc::new(SkillsStore::open(dir.path().join("skills.json")).unwrap());
        let app = crate::dashboard_auth::DashboardAuth::new(Some("admin".into())).api(
            crate::skills_api::router(
                store.clone(),
                crate::skills_mcp::DraftTokens::default(),
                github,
            ),
        );
        let (status, found) = request(
            &app,
            "/api/skills/discover",
            json!({"url":"https://github.com/test/repo"}),
        )
        .await;
        assert_eq!(status, 200, "{found}");
        assert_eq!(found["commit"], COMMIT);
        assert_eq!(found["skills"][0]["path"], "skill");
        assert!(!found.to_string().contains("BODY-TEST"));
        let (status,snapshot)=request(&app,"/api/skills/import",json!({"url":"https://github.com/test/repo","group":"repo","commit":COMMIT,"path":"skill","name":"example","note":"Check local tools"})).await;
        assert_eq!(status, 200, "{snapshot}");
        assert_eq!(
            snapshot["skills"]["repo:example"]["draft"]["note"],
            "Check local tools"
        );
        let draft = snapshot["skills"]["repo:example"]["draft"]["id"]
            .as_u64()
            .unwrap();
        let published = store
            .apply(
                "repo:example",
                Action::Publish {
                    draft_revision: draft,
                    base_revision: None,
                    hook_sha256: None,
                    install_sha256: None,
                },
            )
            .unwrap();
        let revision = published.skills["repo:example"]
            .published
            .as_ref()
            .unwrap()
            .id;
        store
            .apply(
                "repo:example",
                Action::SetEnabled {
                    revision,
                    enabled: true,
                },
            )
            .unwrap();
        let check = json!({"revision":revision});
        let (status, body) =
            request(&app, "/api/skills/repo:example/check-update", check.clone()).await;
        assert_eq!(status, 200);
        assert_eq!(body["message"], "No skill changes.");
        std::fs::write(dir.path().join("mode"), "invalid").unwrap();
        assert_eq!(
            request(&app, "/api/skills/repo:example/check-update", check.clone())
                .await
                .0,
            502
        );
        assert!(
            store.admin_snapshot().skills["repo:example"]
                .draft
                .is_none()
        );
        std::fs::write(dir.path().join("mode"), "pause").unwrap();
        let (app2, check2) = (app.clone(), check.clone());
        let pending = tokio::spawn(async move {
            request(&app2, "/api/skills/repo:example/check-update", check2).await
        });
        started(dir.path()).await;
        let published = published.skills["repo:example"].published.as_ref().unwrap();
        let concurrent = store
            .stage_import(
                "repo:example",
                published.files.clone(),
                published.source.clone().unwrap(),
                Some(revision),
                None,
            )
            .unwrap();
        let other_draft = concurrent.skills["repo:example"].draft.as_ref().unwrap().id;
        std::fs::write(dir.path().join("resume"), "").unwrap();
        assert_eq!(pending.await.unwrap().0, 409);
        assert_eq!(
            store.admin_snapshot().skills["repo:example"]
                .draft
                .as_ref()
                .unwrap()
                .id,
            other_draft
        );
        store
            .apply(
                "repo:example",
                Action::Reject {
                    draft_revision: other_draft,
                },
            )
            .unwrap();
        std::fs::write(dir.path().join("mode"), "delete").unwrap();
        let (status, _) = request(&app, "/api/skills/repo:example/check-update", check).await;
        assert_eq!(status, 200);
        let snapshot = store.admin_snapshot();
        let draft = snapshot.skills["repo:example"].draft.as_ref().unwrap();
        assert_eq!(draft.note.as_deref(), Some("Check local tools"));
        assert!(!draft.files.contains_key("whole-app.md"));
        assert!(store.read_file("example", revision, "whole-app.md").is_ok());
    }
    #[tokio::test]
    async fn legacy_sources_keep_their_tracked_branch_and_imports_verify_the_commit() {
        let (dir, github) = fixture();
        let source = Source {
            owner: "test".into(),
            repo: "repo".into(),
            folder: "skill".into(),
            tracked_ref: Some("feature/port".into()),
            tracks_default: false,
            commit: COMMIT.into(),
            pi_entry: None,
            server_manifest: None,
        };
        let fetched = github.fetch(source.clone(), "example").await.unwrap();
        assert_eq!(fetched.source, source);
        let request: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("request.json")).unwrap())
                .unwrap();
        assert_eq!(request["ref"], "feature/port");
        assert_eq!(request["path"], "skill");
        assert!(
            github
                .import(
                    "https://github.com/test/repo",
                    &"b".repeat(40),
                    "skill",
                    "example",
                    None,
                    None,
                )
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn oversized_helper_output_is_rejected_and_job_slot_is_released() {
        let (dir, github) = fixture();
        std::fs::write(dir.path().join("mode"), "flood").unwrap();
        let error = github
            .discover("https://github.com/test/repo")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("size limit"), "{error}");
        std::fs::write(dir.path().join("mode"), "old").unwrap();
        assert!(
            github
                .discover("https://github.com/test/repo")
                .await
                .is_ok()
        );
    }
    #[tokio::test]
    async fn unavailable_helper_fails_only_repository_operations() {
        let github = Github {
            helper: "/missing/aiproxy/skills-helper.mjs".into(),
            gate: Arc::new(Semaphore::new(1)),
        };
        assert!(matches!(
            github.discover("https://github.com/test/repo").await,
            Err(ImportError::Unavailable)
        ));
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_import_kills_helper_and_descendants_and_releases_job_slot() {
        let (dir, github) = fixture();
        std::fs::write(dir.path().join("mode"), "pause").unwrap();
        let worker = github.clone();
        let pending =
            tokio::spawn(async move { worker.discover("https://github.com/test/repo").await });
        started(dir.path()).await;
        let pid: i32 = std::fs::read_to_string(dir.path().join("started"))
            .unwrap()
            .parse()
            .unwrap();
        assert!(matches!(
            github.discover("https://github.com/test/repo").await,
            Err(ImportError::Busy)
        ));
        let descendant: i32 = std::fs::read_to_string(dir.path().join("descendant"))
            .unwrap()
            .parse()
            .unwrap();
        pending.abort();
        let _ = pending.await;
        let stopped = tokio::time::timeout(Duration::from_secs(5), async {
            for pid in [pid, descendant] {
                loop {
                    let running = unsafe { libc::kill(pid, 0) } == 0;
                    // A killed orphan can briefly remain a zombie until the host reaps it.
                    let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                        .is_ok_and(|stat| stat.split_whitespace().nth(2) == Some("Z"));
                    if !running || zombie {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        })
        .await;
        unsafe {
            libc::kill(descendant, libc::SIGKILL);
        }
        stopped.unwrap();
        std::fs::write(dir.path().join("mode"), "old").unwrap();
        assert!(
            github
                .discover("https://github.com/test/repo")
                .await
                .is_ok()
        );
    }
}
