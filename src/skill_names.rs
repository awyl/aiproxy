//! Skill names: `name`, or `group:name` for skills imported from a repository.
use crate::skills::{Skill, valid_name};
use std::collections::{BTreeMap, BTreeSet};

/// Group of skills without one in `skill://` addresses, so no real group may use it.
pub(crate) const LOCAL: &str = "local";

/// The group, if any, and the short name.
pub(crate) fn split(key: &str) -> (Option<&str>, &str) {
    match key.split_once(':') {
        Some((group, name)) => (Some(group), name),
        None => (None, key),
    }
}

pub(crate) fn valid_group(group: &str) -> bool {
    valid_name(group) && group != LOCAL
}

pub(crate) fn valid_key(key: &str) -> bool {
    let (group, name) = split(key);
    group.is_none_or(valid_group) && valid_name(name)
}

pub(crate) fn slug(text: &str) -> String {
    let words = text
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let short = words[..words.len().min(64)].trim_end_matches('-');
    if short.is_empty() { "skills" } else { short }.into()
}

pub(crate) fn default_group(plugin: Option<&str>, repo: &str) -> String {
    let group = slug(plugin.unwrap_or(repo));
    if group == LOCAL {
        "local-skills".into()
    } else {
        group
    }
}

/// Repository a skill was imported from, in lowercase.
pub(crate) fn repository(skill: &Skill) -> Option<(String, String)> {
    let snapshot = skill.published.as_ref().or(skill.draft.as_ref())?;
    let source = snapshot.source.as_ref()?;
    Some((
        source.owner.to_ascii_lowercase(),
        source.repo.to_ascii_lowercase(),
    ))
}

/// Version 1 had no groups: puts each imported skill in one named after its repository.
pub(crate) fn migrate(skills: BTreeMap<String, Skill>) -> BTreeMap<String, Skill> {
    let repositories = skills
        .values()
        .filter_map(repository)
        .collect::<BTreeSet<_>>();
    let mut owners = BTreeMap::<String, usize>::new();
    for (_, repo) in &repositories {
        *owners.entry(default_group(None, repo)).or_default() += 1;
    }
    let mut used = BTreeSet::new();
    let mut groups = BTreeMap::new();
    for (owner, repo) in repositories {
        let mut group = default_group(None, &repo);
        if owners[&group] > 1 {
            group = slug(&format!("{owner}-{repo}"));
        }
        let mut unique = group.clone();
        for n in 2.. {
            if used.insert(unique.clone()) {
                break;
            }
            let suffix = format!("-{n}");
            unique = slug(&group[..group.len().min(64 - suffix.len())]) + &suffix;
        }
        groups.insert((owner, repo), unique);
    }
    skills
        .into_iter()
        .map(|(name, skill)| match repository(&skill) {
            Some(repository) => (format!("{}:{name}", groups[&repository]), skill),
            None => (name, skill),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_at_most_one_group() {
        assert_eq!(
            split("superpowers:brainstorming"),
            (Some("superpowers"), "brainstorming")
        );
        assert_eq!(split("mine"), (None, "mine"));
        for key in ["mine", "g:x", "awesome-gamedev-agent-skills:router"] {
            assert!(valid_key(key), "{key}");
        }
        for key in [
            "a:b:c", ":a", "a:", "local:a", "A:b", "a:B", "", "a b", "a/b:c",
        ] {
            assert!(!valid_key(key), "{key}");
        }
    }

    #[test]
    fn default_groups_come_from_the_plugin_then_the_repository() {
        assert_eq!(slug("Awesome_GameDev.Skills"), "awesome-gamedev-skills");
        assert_eq!(slug("--"), "skills");
        assert_eq!(slug(&format!("{}-b", "a".repeat(63))), "a".repeat(63));
        let repo = "awesome-gamedev-agent-skills";
        assert_eq!(default_group(Some("gamedev"), repo), "gamedev");
        assert_eq!(default_group(None, repo), repo);
        assert_eq!(default_group(None, "local"), "local-skills");
    }
}
