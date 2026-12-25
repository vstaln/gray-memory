//! The `gray memory <args>` surface — the store CLI that used to live in
//! gray core's `crates/gray/src/memory.rs`. Reached two ways: `gray memory …`
//! (the host `exec`s this binary with the args) and `/memory …` inside a
//! session (the host routes argv over `command/run`). Both land here;
//! [`run`] returns the text instead of printing so the sidecar can wrap it.

use clap::{Args, Subcommand};

use anyhow::ensure;

use crate::store::{MemoryStore, Scope};

#[derive(Args, Debug, Clone)]
pub struct MemoryArgs {
    /// User preferences or current project's confirmed decisions
    #[arg(long, value_enum, default_value = "project", global = true)]
    pub scope: Scope,
    /// Show each entry's save date and originating session
    #[arg(long, global = true)]
    pub verbose: bool,
    #[command(subcommand)]
    pub command: MemoryCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum MemoryCommand {
    /// Show the current curated entries
    List {
        /// Include entries marked stale by `review`
        #[arg(long)]
        all: bool,
    },
    /// Show one entry
    Show { key: String },
    /// Add or replace a named entry (one line; never credentials)
    Set { key: String, text: String },
    /// Rewrite an existing entry's text (fails when the key is unknown)
    Edit { key: String, text: String },
    /// Forget a named entry for future sessions
    Remove { key: String },
    /// Show which entries would be attached to a message
    Match { message: String },
    /// Forget every entry in the scope
    Clear,
    /// Review entries against the keep/delete rule (advisory; deletes nothing)
    Audit,
    /// Mark entries unused for 30 days or pointing at missing paths stale (drops them from the index; deletes nothing)
    Review {
        /// List candidates without marking them
        #[arg(long)]
        dry_run: bool,
        /// Clear the stale mark on KEY
        #[arg(long, value_name = "KEY")]
        keep: Option<String>,
    },
    /// Daily-ingest add: refuses an existing key (the ingest never overwrites)
    IngestSet { key: String, text: String },
    /// Daily-ingest reconcile: the new text must keep the old one verbatim
    IngestEdit { key: String, text: String },
    /// Daily-ingest replace: overwrite an entry (the old text goes to history)
    #[command(hide = true)]
    IngestUpdate { key: String, text: String },
    /// Daily-ingest delete (the old text goes to history)
    #[command(hide = true)]
    IngestRemove { key: String },
    /// Recent updates and removals, newest last
    History {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Put back the most recent old text for KEY (re-adds it if it was removed)
    Restore { key: String },
    /// Recent distill runs (`gray-memory distill-run` is a manual verb)
    DistillLog,
    /// Serve memory in context again (same toggle as `/memory on`)
    #[command(visible_alias = "enable")]
    On,
    /// Hide memory from the model; entries keep saving (same toggle as `/memory off`)
    #[command(visible_alias = "disable")]
    Off,
}

/// The hard kill-switch (`GRAY_NO_MEMORY`), same shape as core's
/// `memory::disabled`: gates saves; the served path gates on
/// [`crate::enabled`] too.
pub fn disabled() -> bool {
    std::env::var("GRAY_NO_MEMORY").is_ok_and(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        )
    })
}

/// `run_cli`, returning the lines instead of printing so `command/run` can
/// answer with `{text}`.
pub fn run(args: &MemoryArgs) -> anyhow::Result<String> {
    run_at(args, &crate::memory_home()?, &std::env::current_dir()?)
}

/// Testable seam: the same dispatch against explicit home + cwd.
pub fn run_at(
    args: &MemoryArgs,
    home: &std::path::Path,
    cwd: &std::path::Path,
) -> anyhow::Result<String> {
    let store = MemoryStore::new(home, cwd)?;
    let mut out = String::new();
    match &args.command {
        MemoryCommand::List { all } => {
            let text = if args.verbose {
                store.list_detailed(args.scope)?
            } else {
                store.list_filtered(args.scope, *all)?
            };
            if text.trim().is_empty() {
                out.push_str("No memories.\n");
            } else {
                out.push_str(&text);
            }
        }
        MemoryCommand::Show { key } => match store.show(args.scope, key)? {
            Some((_, text)) => out.push_str(&format!("- {key}: {text}\n")),
            None => out.push_str(&format!("No entry named '{key}'.\n")),
        },
        MemoryCommand::Set { key, text } => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            let changed = store.set(args.scope, key, text)?;
            out.push_str(&format!(
                "{}\n",
                if changed {
                    "Memory updated."
                } else {
                    "Memory unchanged."
                }
            ));
            warn_on_growth(&mut out, &store, args.scope, changed);
        }
        MemoryCommand::Edit { key, text } => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            let changed = store.edit(args.scope, key, text)?;
            out.push_str("Memory edited.\n");
            warn_on_growth(&mut out, &store, args.scope, changed);
        }
        MemoryCommand::Remove { key } => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            store.remove(args.scope, key)?;
            out.push_str(
                "Memory removed. Existing sessions and transcripts retain their earlier context.\n",
            );
        }
        MemoryCommand::Clear => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            let dropped = store.clear(args.scope)?;
            out.push_str(&format!(
                "{}\n",
                match dropped {
                    0 => "No memories to clear.".to_string(),
                    1 => "Memory cleared (1 entry).".to_string(),
                    n => format!("Memory cleared ({n} entries)."),
                }
            ));
        }
        MemoryCommand::Match { message } => {
            let found = store.matching(message)?;
            if found.is_empty() {
                out.push_str("No entry matches that message.\n");
            }
            for (_, key, text) in found {
                out.push_str(&crate::matching::told(&key, &text));
            }
        }
        MemoryCommand::Audit => {
            out.push_str(&store.audit(args.scope)?);
        }
        MemoryCommand::Review { dry_run, keep } => {
            out.push_str(&store.review(!dry_run, keep.as_deref())?);
        }
        MemoryCommand::IngestSet { key, text } => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            let changed = store.ingest_set(args.scope, key, text)?;
            out.push_str(&format!(
                "{}\n",
                if changed {
                    "Memory added."
                } else {
                    "Memory unchanged."
                }
            ));
            warn_on_growth(&mut out, &store, args.scope, changed);
        }
        MemoryCommand::IngestEdit { key, text } => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            let changed = store.ingest_edit(args.scope, key, text)?;
            out.push_str(&format!(
                "{}\n",
                if changed {
                    "Memory reconciled (both claims kept)."
                } else {
                    "Memory unchanged."
                }
            ));
            warn_on_growth(&mut out, &store, args.scope, changed);
        }
        MemoryCommand::IngestUpdate { key, text } => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            let changed = store.ingest_update(args.scope, key, text)?;
            out.push_str(&format!(
                "{}\n",
                if changed {
                    "Memory updated."
                } else {
                    "Memory unchanged."
                }
            ));
            warn_on_growth(&mut out, &store, args.scope, changed);
        }
        MemoryCommand::IngestRemove { key } => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            store.remove_logged(args.scope, key)?;
            out.push_str("Memory removed.\n");
        }
        MemoryCommand::History { limit } => {
            let entries = store.history_tail(*limit)?;
            if entries.is_empty() {
                out.push_str("No memory history.\n");
            }
            for entry in entries {
                out.push_str(&format!(
                    "{}  {}  {}  {}\n  old: {}\n",
                    entry.ts, entry.op, entry.scope, entry.key, entry.old_text
                ));
            }
        }
        MemoryCommand::Restore { key } => {
            ensure!(!disabled(), "memory saving disabled by GRAY_NO_MEMORY");
            let (scope, text) = store.restore(key)?;
            out.push_str(&format!(
                "Memory restored to {} scope: - {key}: {text}\n",
                crate::store::scope_label(scope)
            ));
        }
        MemoryCommand::DistillLog => {
            out.push_str(&crate::distill::log_tail(home, 50));
        }
        MemoryCommand::On | MemoryCommand::Off => {
            let on = matches!(args.command, MemoryCommand::On);
            crate::set_enabled(home, on)?;
            out.push_str(if on {
                "\u{2713} memory on \u{2014} back in context\n"
            } else {
                "\u{2713} memory off \u{2014} hidden from the model, gray memory still saves\n"
            });
        }
    }
    Ok(out)
}

/// The ratchet warning, appended after a save that extends a growth streak.
fn warn_on_growth(out: &mut String, store: &MemoryStore, scope: Scope, changed: bool) {
    if changed && let Some(warning) = store.growth_warning(scope) {
        out.push_str(&warning);
        out.push('\n');
    }
}
