use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::store::{MemoryStore, Scope, hint};

const USER: &str = "user";
const LATEST: usize = 8;

fn open(home: &Path, place: &str) -> anyhow::Result<(MemoryStore, Scope)> {
    if place == USER {
        return Ok((MemoryStore::at(home, String::new()), Scope::User));
    }
    anyhow::ensure!(
        place.len() == 64 && place.bytes().all(|b| b.is_ascii_hexdigit()),
        "unknown memory folder"
    );
    Ok((MemoryStore::at(home, place.to_string()), Scope::Project))
}

fn hash(path: &Path) -> String {
    format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()))
}

fn folders(home: &Path) -> Vec<String> {
    let Ok(all) = std::fs::read_dir(home.join("memory")) else {
        return Vec::new();
    };
    all.flatten()
        .filter_map(|f| {
            let name = f.file_name().into_string().ok()?;
            let id = name.strip_prefix("project-")?.strip_suffix(".md")?;
            (id.len() == 64).then(|| id.to_string())
        })
        .collect()
}

fn named(home: &Path, ids: &[String]) -> BTreeMap<String, PathBuf> {
    let mut left: BTreeSet<&String> = ids.iter().collect();
    let mut found = BTreeMap::new();
    let saved = home.join("memory").join("folders.json");
    let known: BTreeMap<String, PathBuf> = std::fs::read_to_string(&saved)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    for (id, path) in &known {
        if left.remove(id) {
            found.insert(id.clone(), path.clone());
        }
    }
    let Some(user) = crate::user_home() else {
        return found;
    };
    let mut look = vec![(user, 0)];
    while let Some((dir, depth)) = look.pop() {
        if left.is_empty() {
            break;
        }
        let id = hash(&dir);
        if left.remove(&id) {
            found.insert(id, dir.clone());
        }
        if depth == 2 {
            continue;
        }
        for child in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let hidden = child.file_name().to_string_lossy().starts_with('.');
            if !hidden && child.file_type().is_ok_and(|t| t.is_dir()) {
                look.push((child.path(), depth + 1));
            }
        }
    }
    found
}

pub fn remember_folder(root: &Path, id: &str, folder: &Path) {
    let path = root.join("folders.json");
    let mut known: BTreeMap<String, PathBuf> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if known.get(id).is_some_and(|p| p == folder) {
        return;
    }
    known.insert(id.to_string(), folder.to_path_buf());
    if let Ok(text) = serde_json::to_string(&known) {
        let _ = crate::store::atomic_write(&path, &text);
    }
}

fn readable(key: &str) -> String {
    let words = key.replace(['-', '_'], " ");
    let mut letters = words.chars();
    letters
        .next()
        .map(|c| c.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

fn rows(store: &MemoryStore, scope: Scope, place: &str) -> anyhow::Result<Vec<Value>> {
    let entries = store.entries(scope)?.into_iter();
    Ok(entries.map(|(key, text)| row(place, &key, &text)).collect())
}

fn row(place: &str, key: &str, text: &str) -> Value {
    json!({
        "id": key,
        "title": readable(key),
        "detail": hint(key, text),
        "actions": [
            {"label": "Edit", "edit": text, "argv": ["page", "edit", place, key]},
            {"label": "Delete", "argv": ["page", "drop", place, key], "confirm": "Really delete"},
        ],
    })
}

fn chat(home: &Path, folder: &Path) -> anyhow::Result<String> {
    let project = crate::find_git_root(folder).unwrap_or_else(|| folder.to_path_buf());
    let mut all = Vec::new();
    for place in [USER.to_string(), hash(&project)] {
        let (store, scope) = open(home, &place)?;
        for (saved, key, text) in store.dated(scope)? {
            all.push((saved, place.clone(), key, text));
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let step = match (crate::enabled(home), crate::distill::automatic(home)) {
        (false, _) => "Not used in chats".to_string(),
        (_, Err(Some(_))) => "Automatic saving is paused".to_string(),
        (_, Err(None)) => "Automatic saving is off".to_string(),
        _ => all.first().map_or_else(
            || "Nothing saved yet".to_string(),
            |(_, _, key, _)| format!("Latest: {}", readable(key)),
        ),
    };
    let rows: Vec<Value> = all
        .iter()
        .take(LATEST)
        .map(|(_, place, key, text)| row(place, key, text))
        .collect();
    Ok(json!({"version": 1, "strip": {
        "icon": "book",
        "title": "Memory",
        "count": if all.is_empty() { String::new() } else { format!("{} saved", all.len()) },
        "step": step,
        "rows": rows,
        "actions": [{"label": "See all memories", "page": ["page"]}],
    }})
    .to_string())
}

pub fn show(home: &Path) -> anyhow::Result<String> {
    let ids = folders(home);
    let names = named(home, &ids);
    let user = crate::user_home();
    let on = crate::enabled(home);
    let auto = crate::distill::automatic(home);
    let mut switches = vec![json!({
        "id": "on", "title": "Use memories in chats", "on": on,
        "toggle": ["page", if on { "off" } else { "on" }],
    })];
    let mut saving = json!({
        "id": "auto", "title": "Save new memories automatically", "on": auto.is_ok(),
        "toggle": ["page", if auto.is_ok() { "auto-off" } else { "auto-on" }],
    });
    if let Err(Some(why)) = &auto {
        saving["detail"] = json!(why);
        saving["tone"] = json!("warn");
    }
    switches.push(saving);
    let mut sections = vec![json!({"id": "switches", "rows": switches})];
    let (store, scope) = open(home, USER)?;
    let mine = rows(&store, scope, USER)?;
    sections
        .push(json!({"id": USER, "title": "Everywhere", "fold": true, "empty": "", "rows": mine}));
    let mut places = Vec::new();
    for id in ids {
        let (store, scope) = open(home, &id)?;
        let rows = rows(&store, scope, &id)?;
        if rows.is_empty() {
            continue;
        }
        let title = match names.get(&id) {
            Some(path) if Some(path) == user.as_ref() => "Home folder".to_string(),
            Some(path) => match user.as_ref().and_then(|u| path.strip_prefix(u).ok()) {
                Some(short) => short.display().to_string(),
                None => path.display().to_string(),
            },
            None => "Unknown folder".to_string(),
        };
        places.push((
            !names.contains_key(&id),
            usize::MAX - rows.len(),
            title,
            id,
            rows,
        ));
    }
    places.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    for (_, _, title, id, rows) in places {
        sections.push(json!({"id": id, "title": title, "fold": true, "rows": rows}));
    }
    let gone = store.removed(20)?;
    let gone: Vec<Value> = gone
        .into_iter()
        .map(|(place, entry)| {
            json!({
                "id": format!("{place}-{}", entry.key),
                "title": readable(&entry.key),
                "detail": hint(&entry.key, &entry.old_text),
                "actions": [{"label": "Restore", "argv": ["page", "restore", place, entry.key]}],
            })
        })
        .collect();
    sections.push(json!({"id": "gone", "title": "Deleted", "fold": true, "rows": gone}));
    Ok(json!({
        "version": 1,
        "actions": [{"label": "Add a memory", "edit": "", "argv": ["page", "add", USER]}],
        "sections": sections,
    })
    .to_string())
}

fn named_after(store: &MemoryStore, scope: Scope, text: &str) -> anyhow::Result<String> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(5)
        .map(str::to_ascii_lowercase)
        .collect();
    let base: String = match words.is_empty() {
        true => "note".into(),
        false => words.join("-").chars().take(48).collect(),
    };
    let base = base.trim_end_matches('-');
    let taken: BTreeSet<String> = store.entries(scope)?.into_iter().map(|(k, _)| k).collect();
    (1..)
        .map(|n| match n {
            1 => base.to_string(),
            n => format!("{base}-{n}"),
        })
        .find(|key| !taken.contains(key))
        .context("no free name")
}

pub fn run(home: &Path, words: &[String]) -> anyhow::Result<String> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    match words.as_slice() {
        [] => return show(home),
        ["chat"] => return chat(home, &std::env::current_dir()?),
        ["on"] => crate::set_enabled(home, true)?,
        ["off"] => crate::set_enabled(home, false)?,
        ["auto-on"] => crate::distill::set_automatic(home, true)?,
        ["auto-off"] => crate::distill::set_automatic(home, false)?,
        ["add", place, text] => {
            let (store, scope) = open(home, place)?;
            let key = named_after(&store, scope, text)?;
            store.set(scope, &key, &line(text))?;
        }
        ["edit", place, key, text] => {
            let (store, scope) = open(home, place)?;
            store.edit_here(scope, key, &line(text))?;
        }
        ["drop", place, key] => {
            let (store, scope) = open(home, place)?;
            store.remove_here(scope, key)?;
        }
        ["restore", place, key] => {
            let (store, scope) = open(home, place)?;
            store.restore_here(scope, key)?;
        }
        _ => anyhow::bail!("unknown memory page action"),
    }
    Ok(String::new())
}
