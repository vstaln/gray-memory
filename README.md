<p align="center">
  <img src="assets/gray-logo.svg" alt="gray" width="96">
</p>
<h1 align="center">gray-memory</h1>
<p align="center">Curated cross-session memory for the gray agent.</p>
<p align="center">
  <a href="https://github.com/vstaln/gray-memory/blob/main/LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="gray plugin" src="https://img.shields.io/badge/gray-plugin-7aa2f7.svg">
  <img alt="rust" src="https://img.shields.io/badge/built%20with-rust-orange.svg">
</p>

Gray keeps short notes about decisions and preferences that matter across chats.

## What gets saved

The plugin asks Gray to act on lasting corrections in the same turn. It should
revise an existing note, preserve the parts that still apply and remove a rule
the user retracts. A one-off exception, a guess about the user or something
visible in the code belongs outside memory. If a tool or skill could prevent a
recurring mistake, Gray should suggest that fix.

The model decides when to call `kit memory`. It can miss a correction. The
Memory page shows recent changes and lets you undo them. Turn on **Ask before
saving** to review chat and background changes before they take effect. You can
also edit entries directly from the page or CLI.

## How it works

Gray gets an index of project and user notes when a chat begins and after
compaction. The plugin ranks hints by relevance and recency and caps them at
1 KiB for the project and 3 KiB for the user. It lists additional keys by name.
As you work, it sends changes and attaches up to three relevant notes to a
message. Use `gray memory match "your message"` to check what matches.

Every 20 turns and on a pre-compaction hook, a separate Gray process reviews
up to 20 recent user messages from the current session. It reads the last
4 MiB of the local transcript, skips injected context and tool results, applies
the disclosure redactor and limits the excerpt to 48 KiB. The worker sees
that excerpt and the relevant project's and user's notes. It runs with
`--bare --lean` and `GRAY_NO_MEMORY=1`. The plugin validates the proposed
changes, checks that the note still matches the version reviewed and always
asks before applying a background deletion.

Use `/memory` to see the last review or `gray memory distill-log` to inspect
recent runs. The plugin executable also accepts
`distill-run --session SID --cwd DIR [--model M]`.

## Commands

```sh
gray memory [--scope user] set KEY TEXT   # add or replace an entry
gray memory list [--all] [--verbose]      # curated entries (--all: include stale)
gray memory show KEY / edit KEY TEXT / remove KEY / clear
gray memory audit                         # advisory; deletes nothing
gray memory review [--dry-run]            # mark unused (30 days) or broken-path entries stale
gray memory review --keep KEY             # clear a stale mark
gray memory ingest-set / ingest-edit      # the daily-ingest contract
```

The store is `~/.gray/memory/` — `user.md` plus one `project-<hash>.md`
per repo (git root), with `<!-- gray:saved=…;source=… -->` provenance
trailers the model never sees, `snapshots/<session>.json` per-session
index state, `meta.json` (last use and stale marks),
and `GRAY_NO_MEMORY=1` as the hard save kill-switch.

## Install

```sh
cargo install --path .        # or: cargo build --release
gray plugin install ~/.cargo/bin/gray-memory
gray plugin enable --global memory
```

The global setting enables prompt context in Gray. Start a new chat after installation.

## Notes

The plugin keeps its store in `GRAY_MEMORY_HOME`, then `GRAY_USER_HOME`, then
`~/.gray` in order of preference. It reads the current session from
`GRAY_HOME/sessions` or `~/.gray/sessions`.

See [NOTICE.md](NOTICE.md) for the redactor and the memory practices adapted
from Brainmaxxing.

---

Part of the [gray](https://github.com/vstaln/gray) plugin ecosystem —
the open-source AI agent harness. <https://gray.alignment.id>
