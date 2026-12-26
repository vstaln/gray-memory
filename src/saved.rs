use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::distill::{IngestOp, Parsed};
use crate::page::{open, readable};
use crate::store::{MemoryStore, Scope, atomic_write, hint, lock, private_dir, read_text};

const KEPT: usize = 40;
const SHOWN: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Waiting,
    Saved,
    Refused,
}

#[derive(Clone, Serialize, Deserialize)]
struct Change {
    id: u64,
    state: State,
    place: String,
    key: String,
    before: Option<String>,
    after: Option<String>,
}

fn path(home: &Path) -> PathBuf {
    home.join("memory").join("saved.json")
}

fn read(home: &Path) -> anyhow::Result<Vec<Change>> {
    let text = read_text(&path(home))?;
    Ok(text
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

fn change<T>(
    home: &Path,
    f: impl FnOnce(&mut Vec<Change>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let path = path(home);
    private_dir(&home.join("memory"))?;
    let _lock = lock(&path.with_extension("lock"))?;
    let mut all = read(home)?;
    let out = f(&mut all)?;
    let extra = all.len().saturating_sub(KEPT);
    all.drain(..extra);
    atomic_write(&path, &serde_json::to_string(&all)?)?;
    Ok(out)
}

fn push(home: &Path, mut new: Change) -> anyhow::Result<()> {
    change(home, |all| {
        all.retain(|c| {
            c.state != State::Waiting
                || new.state != State::Waiting
                || (&c.place, &c.key) != (&new.place, &new.key)
        });
        new.id = all.iter().map(|c| c.id).max().unwrap_or(0) + 1;
        all.push(new);
        Ok(())
    })
}

pub(crate) fn asks(home: &Path) -> bool {
    home.join("memory").join("distill.ask").exists()
}

pub(crate) fn set_asks(home: &Path, on: bool) -> anyhow::Result<()> {
    let marker = home.join("memory").join("distill.ask");
    private_dir(&home.join("memory"))?;
    if on {
        return Ok(std::fs::write(marker, "")?);
    }
    match std::fs::remove_file(marker) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub(crate) struct Before {
    scope: Scope,
    text: Option<String>,
}

pub(crate) fn before(store: &MemoryStore, cmd: &Parsed) -> Before {
    let asked = if cmd.user_scope {
        Scope::User
    } else {
        Scope::Project
    };
    let scope = match cmd.op {
        IngestOp::Update | IngestOp::Remove => store
            .scope_holding(asked, &cmd.key)
            .ok()
            .flatten()
            .unwrap_or(asked),
        _ => asked,
    };
    let text = store.get(scope, &cmd.key).ok().flatten();
    Before { scope, text }
}

pub(crate) fn note(
    home: &Path,
    store: &MemoryStore,
    cmd: &Parsed,
    before: Before,
) -> anyhow::Result<()> {
    let after = store.get(before.scope, &cmd.key)?;
    if after == before.text {
        return Ok(());
    }
    push(
        home,
        Change {
            id: 0,
            state: State::Saved,
            place: store.place(before.scope),
            key: cmd.key.clone(),
            before: before.text,
            after,
        },
    )
}

pub(crate) fn propose(home: &Path, store: &MemoryStore, cmd: &Parsed) -> anyhow::Result<bool> {
    let before = before(store, cmd);
    let after = match cmd.op {
        IngestOp::Remove => None,
        _ => {
            store.check_ingest(&cmd.key, &cmd.text)?;
            Some(cmd.text.trim().to_string())
        }
    };
    if after == before.text || (cmd.op == IngestOp::Set && before.text.is_some()) {
        return Ok(false);
    }
    push(
        home,
        Change {
            id: 0,
            state: State::Waiting,
            place: store.place(before.scope),
            key: cmd.key.clone(),
            before: before.text,
            after,
        },
    )?;
    Ok(true)
}

fn put(
    home: &Path,
    change: &Change,
    from: &Option<String>,
    to: &Option<String>,
) -> anyhow::Result<()> {
    let (store, scope) = open(home, &change.place)?;
    anyhow::ensure!(
        &store.get(scope, &change.key)? == from,
        "this memory has changed since, so it was left alone"
    );
    match (from, to) {
        (Some(_), Some(text)) => store.edit_here(scope, &change.key, text),
        (Some(_), None) => store.remove_here(scope, &change.key),
        (None, Some(text)) => store.set(scope, &change.key, text).map(|_| ()),
        (None, None) => Ok(()),
    }
}

pub(crate) fn answer(home: &Path, id: &str, yes: bool) -> anyhow::Result<()> {
    let id: u64 = id.parse()?;
    change(home, |all| {
        let c = all
            .iter_mut()
            .find(|c| c.id == id)
            .context("that change is no longer listed")?;
        match (c.state, yes) {
            (State::Waiting, true) => {
                put(home, c, &c.before, &c.after)?;
                c.state = State::Saved;
            }
            (State::Waiting, false) => c.state = State::Refused,
            (State::Saved, false) => {
                put(home, c, &c.after, &c.before)?;
                c.state = State::Refused;
            }
            _ => {}
        }
        Ok(())
    })
}

fn row(c: &Change) -> Value {
    let waiting = c.state == State::Waiting;
    let verb = match (&c.before, &c.after, waiting) {
        (_, None, true) => "Delete",
        (_, None, false) => "Deleted",
        (Some(_), _, true) => "Change",
        (Some(_), _, false) => "Changed",
        (None, _, true) => "Add",
        (None, _, false) => "Added",
    };
    let text = c.after.as_ref().or(c.before.as_ref());
    let id = c.id.to_string();
    json!({
        "id": format!("saved-{id}"),
        "title": format!("{verb}: {}", readable(&c.key)),
        "detail": text.map(|t| hint(&c.key, t)).unwrap_or_default(),
        "actions": if waiting {
            json!([
                {"label": "Allow", "argv": ["page", "allow", id]},
                {"label": "Don't", "argv": ["page", "refuse", id]},
            ])
        } else {
            json!([{"label": "Undo", "argv": ["page", "refuse", id]}])
        },
    })
}

pub(crate) fn sections(home: &Path) -> anyhow::Result<(Vec<Value>, usize)> {
    let all = read(home)?;
    let waiting: Vec<Value> = all
        .iter()
        .rev()
        .filter(|c| c.state == State::Waiting)
        .map(row)
        .collect();
    let saved: Vec<Value> = all
        .iter()
        .rev()
        .filter(|c| c.state == State::Saved)
        .filter(|c| {
            open(home, &c.place)
                .and_then(|(store, scope)| store.get(scope, &c.key))
                .is_ok_and(|now| now == c.after)
        })
        .take(SHOWN)
        .map(row)
        .collect();
    let count = waiting.len();
    let mut out = Vec::new();
    if count > 0 {
        out.push(json!({"id": "waiting", "title": "Waiting for your OK", "rows": waiting}));
    }
    if !saved.is_empty() {
        out.push(json!({"id": "saved", "title": "Saved automatically", "rows": saved}));
    }
    Ok((out, count))
}

pub(crate) fn told(home: &Path) -> String {
    let list = |state| {
        read(home)
            .unwrap_or_default()
            .iter()
            .filter(|c| c.state == state)
            .map(|c| match c.after.as_ref() {
                Some(text) => format!("- {}: {}\n", c.key, hint(&c.key, text)),
                None => format!("- {}: delete it\n", c.key),
            })
            .collect::<String>()
    };
    let mut out = String::new();
    for (title, lines) in [
        (
            "TURNED DOWN BY THE USER, never suggest again:",
            list(State::Refused),
        ),
        (
            "ALREADY WAITING FOR THEIR ANSWER, do not repeat:",
            list(State::Waiting),
        ),
    ] {
        if !lines.is_empty() {
            out.push_str(&format!("{title}\n{lines}\n"));
        }
    }
    out
}
