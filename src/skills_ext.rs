//! MCP Skills extension (SEP-2640): serves the registry as `skill://GROUP/NAME/PATH` resources.
use crate::skill_names::{LOCAL, split};
use crate::skills::{AdminSnapshot, Skill, SkillFile, SkillsStore, Snapshot, frontmatter};
use rmcp::model::{CacheScope, ReadResourceResult, ResourceContents};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write;

pub(crate) const EXTENSION: &str = "io.modelcontextprotocol/skills";
pub(crate) const TTL_MS: u64 = 60_000;
const MAIN: &str = "SKILL.md";

/// Enabled and listed skills.
pub(crate) fn list(store: &SkillsStore) -> Value {
    let skills = store.view(|state| {
        state
            .skills
            .iter()
            .filter(|(_, skill)| !skill.unlisted)
            .filter_map(|(key, skill)| Some(entry(key, enabled(skill)?)))
            .collect::<Vec<_>>()
    });
    json!({"resultType":"complete","skills":skills,"ttlMs":TTL_MS,"cacheScope":"public"})
}

/// One enabled skill by the address of its `SKILL.md`, listed or not.
pub(crate) fn get(store: &SkillsStore, uri: &str) -> Option<Value> {
    let skill = store.view(|state| {
        let (key, snapshot, path) = find(state, uri)?;
        (path == MAIN).then(|| entry(key, snapshot))
    })?;
    Some(json!({"resultType":"complete","skill":skill,"ttlMs":TTL_MS,"cacheScope":"public"}))
}

/// One file of an enabled skill.
pub(crate) fn read(store: &SkillsStore, uri: &str) -> Option<ReadResourceResult> {
    let (path, bytes) = store.view(|state| {
        let (key, snapshot, path) = find(state, uri)?;
        let file = files(snapshot).find(|(name, _)| *name == path)?.1;
        Some((path.to_string(), served(key, snapshot, path, file)))
    })?;
    let contents = match String::from_utf8(bytes) {
        Ok(text) => ResourceContents::text(text, uri).with_mime_type(if path.ends_with(".md") {
            "text/markdown"
        } else {
            "text/plain"
        }),
        Err(binary) => {
            use base64::{Engine, engine::general_purpose::STANDARD};
            ResourceContents::blob(STANDARD.encode(binary.as_bytes()), uri)
                .with_mime_type("application/octet-stream")
        }
    };
    Some(
        ReadResourceResult::new(vec![contents])
            .with_ttl_ms(TTL_MS)
            .with_cache_scope(CacheScope::Public),
    )
}

fn enabled(skill: &Skill) -> Option<&Snapshot> {
    skill.published.as_ref().filter(|_| skill.enabled)
}

/// Files in the skill's own folder, by their path in it. A Pi extension import also has
/// files outside that folder; those are only for Pi.
fn files(snapshot: &Snapshot) -> impl Iterator<Item = (&str, &SkillFile)> {
    let folder = snapshot.skill_path().strip_suffix(MAIN).unwrap_or_default();
    snapshot
        .files
        .iter()
        .filter_map(move |(path, file)| Some((path.strip_prefix(folder)?, file)))
}

fn root(key: &str) -> String {
    let (group, name) = split(key);
    format!("skill://{}/{name}/", group.unwrap_or(LOCAL))
}

fn address(key: &str, path: &str) -> String {
    let mut uri = root(key);
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            uri.push(byte.into());
        } else {
            write!(uri, "%{byte:02X}").unwrap();
        }
    }
    uri
}

fn find<'a>(state: &'a AdminSnapshot, uri: &str) -> Option<(&'a str, &'a Snapshot, &'a str)> {
    let (group, rest) = uri.strip_prefix("skill://")?.split_once('/')?;
    let (name, _) = rest.split_once('/')?;
    let key = if group == LOCAL {
        name.into()
    } else {
        format!("{group}:{name}")
    };
    let (key, skill) = state.skills.get_key_value(&key)?;
    let snapshot = enabled(skill)?;
    let (path, _) = files(snapshot).find(|(path, _)| address(key, path) == uri)?;
    Some((key, snapshot, path))
}

/// The approved bytes, with the notes for agents at the end of `SKILL.md`.
fn served(key: &str, snapshot: &Snapshot, path: &str, file: &SkillFile) -> Vec<u8> {
    // Stored files were decoded once already, when the registry was validated.
    let mut bytes = file.bytes().unwrap_or_default();
    if path == MAIN {
        if let Some(note) = &snapshot.note {
            bytes.extend(format!("\n\n## Note to agents\n\n{note}").bytes());
        }
        if let Some(group) = split(key).0 {
            bytes.extend(format!(
                "\n\n## Skill group\n\nA short skill name here, such as other-skill, means skill://{group}/other-skill/SKILL.md on this MCP server. If your skill tool cannot open that address, call the load_skill tool with {group}:other-skill. A path such as ../other-skill/file.md is skill://{group}/other-skill/file.md."
            ).bytes());
        }
    }
    bytes
}

fn entry(key: &str, snapshot: &Snapshot) -> Value {
    let resources = files(snapshot)
        .map(|(path, file)| {
            let bytes = served(key, snapshot, path, file);
            json!({
                "uri":address(key, path),
                "digest":format!("sha256:{:x}", Sha256::digest(&bytes)),
                "size":bytes.len(),
            })
        })
        .collect::<Vec<_>>();
    json!({"uri":address(key, MAIN),"frontmatter":frontmatter(snapshot),"resources":resources})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::{Action, Files, SkillFile, SkillsStore, Source};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    const NOTE: &str = "Ask before installing tools";

    fn source(folder: &str, pi_entry: Option<&str>) -> Source {
        Source {
            owner: "gamedev-skills".into(),
            repo: "pack".into(),
            folder: folder.into(),
            tracked_ref: None,
            tracks_default: true,
            commit: "a".repeat(40),
            pi_entry: pi_entry.map(Into::into),
            server_manifest: None,
        }
    }
    fn text(name: &str) -> String {
        format!(
            "---\nname: {name}\ndescription: 'About: {name}'\nmetadata: {{a: [1, true]}}\n---\nSee [more](notes/more.md)"
        )
    }
    fn files(files: &[(&str, &[u8])]) -> Files {
        files
            .iter()
            .map(|(path, bytes)| (path.to_string(), SkillFile::new(bytes, false, None)))
            .collect()
    }
    fn publish(store: &SkillsStore, key: &str) -> u64 {
        let state = store.admin_snapshot();
        let draft = state.skills[key].draft.as_ref().unwrap();
        let publish = Action::Publish {
            draft_revision: draft.id,
            base_revision: None,
            hook_sha256: draft.pi_hook.as_ref().map(|hook| hook.sha256.clone()),
            install_sha256: None,
        };
        let state = store.apply(key, publish).unwrap();
        let revision = state.skills[key].published.as_ref().unwrap().id;
        let enabled = true;
        store
            .apply(key, Action::SetEnabled { revision, enabled })
            .unwrap();
        revision
    }
    fn fixture() -> (tempfile::TempDir, SkillsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SkillsStore::open(dir.path().join("skills.json")).unwrap();
        let router = files(&[
            ("SKILL.md", text("router").as_bytes()),
            ("notes/more.md", "héllo".as_bytes()),
            ("notes/a #1.bin", &[0, 255]),
        ]);
        let note = Some(NOTE.to_string());
        store
            .stage_import(
                "gamedev:router",
                router,
                source("skills/router", None),
                None,
                note,
            )
            .unwrap();
        publish(&store, "gamedev:router");
        store
            .save_agent_draft("mine", text("mine"), None, None)
            .unwrap();
        publish(&store, "mine");
        (dir, store)
    }
    fn uris(list: &Value) -> Vec<&str> {
        let skills = list["skills"].as_array().unwrap();
        skills.iter().map(|s| s["uri"].as_str().unwrap()).collect()
    }
    /// The bytes a client gets for a resource.
    fn bytes(store: &SkillsStore, uri: &str) -> Vec<u8> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let result = serde_json::to_value(read(store, uri).unwrap()).unwrap();
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["ttlMs"], 60000);
        assert_eq!(result["cacheScope"], "public");
        let content = &result["contents"][0];
        assert_eq!(content["uri"], uri);
        match content["text"].as_str() {
            Some(text) => text.into(),
            None => STANDARD.decode(content["blob"].as_str().unwrap()).unwrap(),
        }
    }

    #[test]
    fn entries_describe_exactly_the_served_bytes() {
        let (_dir, store) = fixture();
        let list = list(&store);
        assert_eq!(list["resultType"], "complete");
        assert_eq!(
            uris(&list),
            [
                "skill://gamedev/router/SKILL.md",
                "skill://local/mine/SKILL.md"
            ]
        );
        let router = &list["skills"][0];
        let resources = router["resources"].as_array().unwrap();
        assert_eq!(resources.len(), 3);
        assert_eq!(
            resources[1]["uri"],
            "skill://gamedev/router/notes/a%20%231.bin"
        );
        for resource in resources {
            let served = bytes(&store, resource["uri"].as_str().unwrap());
            assert_eq!(resource["size"], served.len());
            let digest = format!("sha256:{:x}", Sha256::digest(&served));
            assert_eq!(resource["digest"], digest);
        }
        assert_eq!(
            router["frontmatter"],
            json!({"name":"router","description":"About: router","metadata":{"a":[1,true]}})
        );
        let main = String::from_utf8(bytes(&store, "skill://gamedev/router/SKILL.md")).unwrap();
        assert!(main.starts_with(&text("router")));
        assert!(main.contains(&format!(
            "\n\n## Note to agents\n\n{NOTE}\n\n## Skill group\n\n"
        )));
        assert!(main.contains("means skill://gamedev/other-skill/SKILL.md"));
        assert!(main.contains("load_skill tool with gamedev:other-skill"));
        let mine = String::from_utf8(bytes(&store, "skill://local/mine/SKILL.md")).unwrap();
        assert_eq!(mine, text("mine"));
    }

    #[test]
    fn unlisted_skills_answer_by_address_and_disabled_ones_do_not() {
        let (_dir, store) = fixture();
        let uri = "skill://gamedev/router/SKILL.md";
        let revision = store.admin_snapshot().skills["gamedev:router"]
            .published
            .as_ref()
            .unwrap()
            .id;
        let listed = false;
        store
            .apply("gamedev:router", Action::SetListed { revision, listed })
            .unwrap();
        assert_eq!(uris(&list(&store)), ["skill://local/mine/SKILL.md"]);
        let found = get(&store, uri).unwrap();
        assert_eq!(found["resultType"], "complete");
        assert_eq!(found["skill"]["uri"], uri);
        assert!(read(&store, uri).is_some());

        let enabled = false;
        store
            .apply("gamedev:router", Action::SetEnabled { revision, enabled })
            .unwrap();
        assert!(get(&store, uri).is_none() && read(&store, uri).is_none());
        store
            .save_agent_draft("pending", text("pending"), None, None)
            .unwrap();
        assert!(get(&store, "skill://local/pending/SKILL.md").is_none());
        assert!(read(&store, "skill://local/pending/SKILL.md").is_none());
    }

    #[test]
    fn unknown_addresses_are_refused() {
        let (_dir, store) = fixture();
        for uri in [
            "",
            "skill://gamedev/router",
            "skill://gamedev/router/",
            "skill://gamedev/router/missing.md",
            "skill://gamedev/router/notes/../SKILL.md",
            "skill://gamedev/mine/SKILL.md",
            "skill://router/SKILL.md",
            "skill://local/router/SKILL.md",
            "file://gamedev/router/SKILL.md",
        ] {
            assert!(read(&store, uri).is_none(), "{uri}");
            assert!(get(&store, uri).is_none(), "{uri}");
        }
        // A companion file is readable but is not a skill.
        let file = "skill://gamedev/router/notes/more.md";
        assert!(read(&store, file).is_some() && get(&store, file).is_none());
    }

    #[test]
    fn pi_extension_files_outside_the_skill_folder_are_not_served() {
        let (_dir, store) = fixture();
        let bundle = files(&[
            ("skills/hooked/SKILL.md", text("hooked").as_bytes()),
            ("skills/hooked/notes/more.md", b"more"),
            ("pi/hook.ts", b"export default () => {}"),
        ]);
        let source = source("skills/hooked", Some("pi/hook.ts"));
        store
            .stage_import("gamedev:hooked", bundle, source, None, None)
            .unwrap();
        publish(&store, "gamedev:hooked");
        let found = get(&store, "skill://gamedev/hooked/SKILL.md").unwrap();
        let resources = found["skill"]["resources"].as_array().unwrap();
        let uris = resources.iter().map(|r| r["uri"].as_str().unwrap());
        assert_eq!(
            uris.collect::<Vec<_>>(),
            [
                "skill://gamedev/hooked/SKILL.md",
                "skill://gamedev/hooked/notes/more.md"
            ]
        );
        assert_eq!(
            bytes(&store, "skill://gamedev/hooked/notes/more.md"),
            b"more"
        );
        assert!(read(&store, "skill://gamedev/hooked/pi/hook.ts").is_none());
    }
}
