//! `gray-memory` sidecar + CLI, one binary:
//!
//! - `gray-memory manifest` → manifest JSON on stdout (install probe;
//!   answering registers `cli_argv`, so `gray memory …` `exec`s back here)
//! - `gray-memory <memory-args>` → the `gray memory` CLI surface
//! - `gray-memory` (no args, spawned by the host) → wire v1.1 NDJSON loop:
//!   `prompt/context` serves the per-session frozen snapshot and
//!   `command/run` carries `/memory …`.
//!
//! The former gray-learn lives in `mods/learn.rs` as a part that is off unless
//! switched on. It keeps its tools, `/learn`, `/harness` and `~/.gray/harness/`
//! store. It asks the host questions and waits for the answers, so it runs on
//! a thread of its own.
//!
//! Blocking std I/O, same shape as `gray-questions`; no async runtime.

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;

use clap::Parser;

use gray_memory::cli::{self, MemoryArgs};
use gray_memory::store::MemoryStore;

#[path = "mods/learn.rs"]
mod learn;
mod parts;

const PARTS: &[parts::Part] = &[parts::Part {
    name: "learn",
    default: false,
    description: "lessons the model saves as it works, kept apart from your memory entries",
}];

#[derive(Parser)]
#[command(name = "gray-memory", about = "Curated cross-session memory", version)]
struct Cli {
    #[command(flatten)]
    args: MemoryArgs,
}

fn manifest(parts: &parts::Parts) -> serde_json::Value {
    let mut m = serde_json::json!({
        "name": gray_memory::PLUGIN_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": gray_memory::PROTOCOL,
        "tools": [gray_memory::tool_definition()],
        "description": "curated notes shared across sessions",
        "commands": gray_memory::COMMANDS,
        "command_descriptions": {"/memory": "curated notes shared across sessions"},
        "hooks": ["prompt/context", "compact/before", "turn_end"],
        "pages": [
            {"id": "memories", "title": "Memory", "description": "What Gray remembers about you and your work",
             "icon": "book", "argv": ["page"]},
        ],
        "completion": [
            {"arg": "list", "description": "list memory entries"},
            {"arg": "show", "description": "print one entry in full"},
            {"arg": "set", "description": "add an entry"},
            {"arg": "edit", "description": "rewrite an entry"},
            {"arg": "remove", "description": "delete an entry"},
            {"arg": "match", "description": "test what a message would bring up"},
            {"arg": "clear", "description": "delete every entry"},
            {"arg": "audit", "description": "check entries against the code"},
            {"arg": "review", "description": "mark unused or broken entries stale"},
            {"arg": "history", "description": "every change made to an entry"},
            {"arg": "restore", "description": "bring back a removed entry"},
            {"arg": "ingest-set", "description": "import notes from another assistant"},
            {"arg": "ingest-edit", "description": "import and edit an entry"},
            {"arg": "distill-log", "description": "mint entries from today's log"},
            {"arg": "on", "description": "inject memory into every turn"},
            {"arg": "off", "description": "stop injecting memory"},
        ],
        "parts": parts.manifest(PARTS),
    });
    if parts.on("learn") {
        let part = learn::manifest();
        for key in ["tools", "commands"] {
            if let (Some(all), Some(more)) = (m[key].as_array_mut(), part[key].as_array()) {
                all.extend(more.iter().cloned());
            }
        }
        for name in ["/learn", "/harness"] {
            m["command_descriptions"][name] = part["command_descriptions"][name].clone();
        }
        m["capabilities"] = part["capabilities"].clone();
        m["subcommands"] = part["subcommands"].clone();
    }
    m
}

/// Whether a request belongs to the learn part.
fn for_learn(req: &serde_json::Value) -> bool {
    let name = req["params"]["name"].as_str().unwrap_or("");
    match req["method"].as_str().unwrap_or("") {
        "tool/call" => name == "learn" || name.starts_with("harness_"),
        "command/run" => matches!(name, "/learn" | "/harness"),
        _ => false,
    }
}

/// The learn part on its own thread: requests go in, replies go to stdout.
struct Learn {
    requests: std::sync::mpsc::Sender<serde_json::Value>,
    pending: learn::harness::Pending,
}

impl Learn {
    fn start() -> Self {
        let shared = learn::harness::Shared::new();
        let pending = shared.pending.clone();
        let (requests, inbox) = std::sync::mpsc::channel::<serde_json::Value>();
        std::thread::spawn(move || {
            for req in inbox {
                if let (Some(reply), _) = learn::handle(&shared, &req) {
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "{reply}").and_then(|()| out.flush());
                }
            }
        });
        Self { requests, pending }
    }

    /// Take a frame that is this part's alone: an answer from the host, or one
    /// of its own tools and commands. Turn events stay with memory: gray-learn
    /// never asked Gray for them, so its review after every 25 turns, which
    /// costs a model call, has never run on its own and doesn't start here.
    fn take(&self, frame: &serde_json::Value) -> bool {
        if frame.get("method").is_none() {
            let waiting = frame["id"]
                .as_str()
                .and_then(|id| self.pending.lock().ok()?.remove(id));
            return waiting.is_some_and(|tx| tx.send(frame.clone()).is_ok());
        }
        if for_learn(frame) {
            return self.requests.send(frame.clone()).is_ok();
        }
        false
    }
}

/// Memory's context with the lessons after it. Turning memory off hides the
/// entries, not the lessons: those have their own switch.
fn with_lessons(mut context: serde_json::Value, lessons: Option<String>) -> serde_json::Value {
    if let Some(lessons) = lessons {
        let text = match context["text"].as_str().filter(|t| !t.is_empty()) {
            Some(memory) => format!("{memory}\n\n{lessons}"),
            None => lessons,
        };
        context["text"] = text.into();
    }
    context
}

/// `prompt/context`: the frozen per-session snapshot under the policy line,
/// or nothing when memory is off (`/memory off`, legacy `memory_auto: false`)
/// or killed (`GRAY_NO_MEMORY`). Empty/absent `session.id` is the anonymous
/// case: a fresh capture that leaves no snapshot file.
fn prompt_context(home: &Path, params: &serde_json::Value) -> serde_json::Value {
    if cli::disabled() || !gray_memory::enabled(home) {
        return serde_json::json!({});
    }
    let session = params["session"]["id"].as_str().unwrap_or("");
    let cwd = params["session"]["cwd"]
        .as_str()
        .or_else(|| params["cwd"].as_str())
        .unwrap_or("");
    let cwd = if cwd.is_empty() {
        std::env::current_dir().unwrap_or_default()
    } else {
        Path::new(cwd).to_path_buf()
    };
    let transcript = (!session.is_empty() && gray_memory::valid_session_id(session))
        .then(gray_memory::sessions_dir)
        .flatten()
        .map(|d| d.join(format!("{session}.jsonl")));
    let snapshot = MemoryStore::new(home, &cwd).and_then(|store| {
        store.serve(
            if session.is_empty() {
                None
            } else {
                Some(session)
            },
            transcript.as_deref(),
        )
    });
    match snapshot {
        Ok(served) => serde_json::json!({ "text": gray_memory::served_text(&served) }),
        // Never fail a turn over memory: serve nothing and let the next turn
        // retry. stderr is the sidecar's log channel — say why.
        Err(e) => {
            eprintln!("gray-memory: prompt/context snapshot failed: {e:#}");
            serde_json::json!({})
        }
    }
}

/// `/memory …`: `on|off|enable|disable` flips the plugin marker; bare reports
/// state; anything else runs the store command against the session's cwd.
fn command_run(home: &Path, params: &serde_json::Value) -> serde_json::Value {
    let argv: Vec<String> = params
        .get("argv")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| e.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let switch = argv.first().map(String::as_str).filter(|_| argv.len() == 1);
    if let Some(word) = switch
        && matches!(
            word.to_ascii_lowercase().as_str(),
            "on" | "enable" | "off" | "disable"
        )
    {
        let on = matches!(word.to_ascii_lowercase().as_str(), "on" | "enable");
        return match gray_memory::set_enabled(home, on) {
            Ok(()) => serde_json::json!({ "text": if on {
                "✓ memory on — back in context".to_string()
            } else {
                "✓ memory off — hidden from the model, gray memory still saves".to_string()
            }}),
            Err(e) => serde_json::json!({ "text": format!("memory: {e:#}") }),
        };
    }
    let cwd = params["session"]["cwd"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    if argv.is_empty() {
        let entries = MemoryStore::new(home, &cwd)
            .map(|s| s.entry_count())
            .unwrap_or(0);
        let mut text = format!(
            "memory {} — {entries} entries · /memory off hides them from the model (entries keep saving)",
            if gray_memory::enabled(home) {
                "on"
            } else {
                "off"
            }
        );
        if let Some(line) = gray_memory::distill::last_status_line(home) {
            text.push_str(&format!(" · {line}"));
        }
        return serde_json::json!({ "text": text });
    }
    match Cli::try_parse_from(std::iter::once("memory".to_string()).chain(argv)) {
        Ok(cli) => match cli::run_at(&cli.args, home, &cwd) {
            Ok(text) => serde_json::json!({ "text": text }),
            Err(e) => serde_json::json!({ "text": format!("memory: {e:#}") }),
        },
        Err(e) => serde_json::json!({ "text": e.to_string() }),
    }
}

/// `tool/call`: the `memory` tool — the immediate write lane. Updates and
/// removals log the old text first; the reply never echoes store contents.
fn tool_call(home: &Path, params: &serde_json::Value) -> serde_json::Value {
    let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
    if name != gray_memory::TOOL_NAME {
        return serde_json::json!({
            "content": format!("unknown tool: {name}"),
            "is_error": true,
        });
    }
    if cli::disabled() {
        return serde_json::json!({
            "content": "memory saving disabled by GRAY_NO_MEMORY",
            "is_error": true,
        });
    }
    let cwd = params["session"]["cwd"]
        .as_str()
        .or_else(|| params["cwd"].as_str())
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let args = params
        .get("args")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    match MemoryStore::new(home, &cwd) {
        Ok(store) => {
            let (content, is_error) = gray_memory::tool_call(&store, &args);
            serde_json::json!({ "content": content, "is_error": is_error })
        }
        Err(e) => serde_json::json!({ "content": format!("memory: {e:#}"), "is_error": true }),
    }
}

fn sidecar_loop() -> anyhow::Result<()> {
    let home = gray_memory::memory_home()?;
    let parts = parts::Parts::load("memory", PARTS);
    let learn = parts.on("learn").then(Learn::start);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if v.get("method").and_then(|m| m.as_str()) == Some("plugin/shutdown") {
            break;
        }
        if v.get("method").and_then(|m| m.as_str()) == Some("event/notify")
            && v["params"]["type"] == "turn_end"
            && let Err(e) = gray_memory::distill::on_turn_end(&home, &v["params"])
        {
            eprintln!("gray-memory: turn_end: {e:#}");
        }
        if learn.as_ref().is_some_and(|l| l.take(&v)) {
            continue;
        }
        // Notifications (no id) need no reply.
        let Some(id) = v.get("id").and_then(|i| i.as_u64()) else {
            continue;
        };
        let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = v.get("params").cloned().unwrap_or(serde_json::Value::Null);
        let reply = match method {
            "plugin/manifest" => serde_json::json!({ "id": id, "result": manifest(&parts) }),
            "prompt/context" => {
                let lessons = learn
                    .is_some()
                    .then(|| learn::context_text(&learn::req_cwd(&params)))
                    .flatten();
                let context = with_lessons(prompt_context(&home, &params), lessons);
                serde_json::json!({ "id": id, "result": context })
            }
            "command/run" => serde_json::json!({ "id": id, "result": command_run(&home, &params) }),
            "tool/call" => serde_json::json!({ "id": id, "result": tool_call(&home, &params) }),
            // Reply only after the transcript is captured: the host waits
            // for this before it compacts. Never fail a compaction over memory.
            "compact/before" => {
                if let Err(e) = gray_memory::distill::pre_compact(&home, &params) {
                    eprintln!("gray-memory: compact/before: {e:#}");
                }
                serde_json::json!({ "id": id, "result": {} })
            }
            other => {
                serde_json::json!({ "id": id, "error": { "code": -32601, "message": format!("method not found: {other}") } })
            }
        };
        let mut o = stdout.lock();
        writeln!(o, "{reply}")?;
        o.flush()?;
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("manifest") {
        println!("{}", manifest(&parts::Parts::load("memory", PARTS)));
        return;
    }
    if matches!(args.first().map(String::as_str), Some("learn" | "harness"))
        && parts::Parts::load("memory", PARTS).on("learn")
    {
        println!("{}", learn::cli(&args));
        return;
    }
    // `gray-memory distill-run --session SID --cwd DIR [--model M]
    // [--transcript FILE]`: one distill pass, either the detached runner
    // the sidecar spawns every few turns or on `compact/before`, or a manual run.
    if args.first().map(String::as_str) == Some("distill-run") {
        let mut sid = String::new();
        let mut cwd: Option<std::path::PathBuf> = None;
        let mut model: Option<String> = None;
        let mut transcript: Option<std::path::PathBuf> = None;
        let mut it = args.iter().skip(1);
        while let Some(a) = it.next() {
            match a.as_str() {
                "--session" => sid = it.next().cloned().unwrap_or_default(),
                "--cwd" => cwd = it.next().map(std::path::PathBuf::from),
                "--model" => model = it.next().cloned(),
                "--transcript" => transcript = it.next().map(std::path::PathBuf::from),
                _ => {}
            }
        }
        let home = match gray_memory::memory_home() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("gray-memory distill-run: {e:#}");
                std::process::exit(1);
            }
        };
        let cwd = cwd.unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        gray_memory::distill::run(&home, &sid, &cwd, model.as_deref(), transcript.as_deref());
        return;
    }
    if args.first().map(String::as_str) == Some("page") {
        match gray_memory::memory_home().and_then(|h| gray_memory::page::run(&h, &args[1..])) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("{e:#}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.is_empty() {
        // A TTY human gets the hint; a pipe/host gets the wire loop.
        if std::io::stdin().is_terminal() {
            eprintln!(
                "gray-memory is a plugin sidecar — drive it via `gray memory …` or install with `gray plugin install`"
            );
            return;
        }
        if let Err(e) = sidecar_loop() {
            eprintln!("gray-memory: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    match Cli::try_parse_from(std::iter::once("gray-memory".to_string()).chain(args)) {
        Ok(cli) => match cli::run(&cli.args) {
            Ok(text) => print!("{text}"),
            Err(e) => {
                eprintln!("{e:#}");
                std::process::exit(1);
            }
        },
        Err(e) => e.exit(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(v: &serde_json::Value) -> Vec<&str> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().or(t.as_str()).unwrap())
            .collect()
    }

    #[test]
    fn lessons_are_offered_only_while_the_part_is_on() {
        let m = manifest(&parts::Parts::with(&[]));
        assert_eq!(names(&m["tools"]), ["memory"]);
        assert!(m.get("capabilities").is_none());
        assert_eq!(m["parts"][0]["default"], false);

        let m = manifest(&parts::Parts::with(&["learn"]));
        let tools = names(&m["tools"]);
        assert_eq!(tools[..2], ["memory", "learn"]);
        assert!(tools[2..].iter().all(|t| t.starts_with("harness_")));
        assert!(names(&m["commands"]).contains(&"/learn"));
        assert!(names(&m["commands"]).contains(&"/harness"));
        assert_eq!(m["capabilities"], json!(["host.turn", "host.say"]));
        // Every tool the part offers is one the router hands to it.
        for tool in &tools[1..] {
            assert!(for_learn(
                &json!({"id": 1, "method": "tool/call", "params": {"name": tool}})
            ));
        }
        assert!(!for_learn(
            &json!({"id": 1, "method": "tool/call", "params": {"name": "memory"}})
        ));
    }

    #[test]
    fn lessons_follow_memory_and_stand_alone_without_it() {
        let both = with_lessons(json!({"text": "entries"}), Some("lessons".into()));
        assert_eq!(both["text"], "entries\n\nlessons");
        let alone = with_lessons(json!({}), Some("lessons".into()));
        assert_eq!(alone["text"], "lessons");
        assert_eq!(with_lessons(json!({}), None), json!({}));
    }

    #[test]
    fn host_answers_reach_the_lesson_that_is_waiting() {
        let (requests, _inbox) = std::sync::mpsc::channel();
        let learn = Learn {
            requests,
            pending: Default::default(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        learn.pending.lock().unwrap().insert("h1".into(), tx);
        assert!(learn.take(&json!({"id": "h1", "result": {"text": "ok"}})));
        assert_eq!(rx.recv().unwrap()["result"]["text"], "ok");
        assert!(!learn.take(&json!({"id": "h9", "result": {}})));
        assert!(!learn.take(&json!({"id": 4, "method": "plugin/manifest"})));
    }
}
