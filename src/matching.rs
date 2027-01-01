use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const TAIL_BYTES: u64 = 512 * 1024;
const ASK_CHARS: usize = 2000;
const TEXT_CHARS: usize = 600;
const MOST: usize = 3;
const KEY_WEIGHT: f64 = 2.0;
const WHY_WEIGHT: f64 = 0.5;
const LEAST: f64 = 6.0;

const COMMON: &[&str] = &[
    "the",
    "and",
    "for",
    "you",
    "your",
    "are",
    "was",
    "were",
    "not",
    "but",
    "can",
    "could",
    "would",
    "should",
    "will",
    "did",
    "does",
    "done",
    "doing",
    "has",
    "have",
    "had",
    "how",
    "what",
    "when",
    "where",
    "which",
    "who",
    "why",
    "with",
    "without",
    "from",
    "into",
    "onto",
    "this",
    "that",
    "these",
    "those",
    "there",
    "their",
    "them",
    "they",
    "then",
    "than",
    "its",
    "our",
    "out",
    "off",
    "all",
    "any",
    "some",
    "just",
    "like",
    "also",
    "too",
    "very",
    "now",
    "new",
    "old",
    "one",
    "two",
    "get",
    "got",
    "let",
    "lets",
    "make",
    "made",
    "use",
    "used",
    "using",
    "user",
    "want",
    "wants",
    "need",
    "please",
    "bro",
    "shit",
    "fuck",
    "fucking",
    "lol",
    "yeah",
    "yes",
    "yep",
    "okay",
    "about",
    "after",
    "before",
    "again",
    "only",
    "never",
    "always",
    "still",
    "more",
    "most",
    "less",
    "here",
    "way",
    "thing",
    "things",
    "stuff",
    "work",
    "works",
    "working",
    "check",
    "look",
    "see",
    "show",
    "tell",
    "know",
    "think",
    "said",
    "say",
    "says",
    "good",
    "bad",
    "same",
    "other",
    "each",
    "every",
    "him",
    "his",
    "she",
    "her",
    "dont",
    "cant",
    "wont",
    "didnt",
    "doesnt",
    "isnt",
    "wtf",
    "gonna",
    "wanna",
    "real",
    "really",
    "right",
    "first",
    "last",
    "time",
    "run",
    "going",
    "gray",
    "nothing",
    "falsified",
    "been",
    "being",
    "because",
    "keep",
    "put",
    "take",
    "add",
    "fix",
    "file",
    "files",
];

fn spoken(ask: &str) -> String {
    let mut out = String::new();
    let mut rest = ask;
    while let Some(at) = rest.find("[image") {
        out.push_str(&rest[..at]);
        rest = rest[at..].split_once(']').map_or("", |(_, after)| after);
    }
    out.push_str(rest);
    out.chars().take(ASK_CHARS).collect()
}

fn words(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3 && !COMMON.contains(w))
        .filter(|w| !w.chars().all(|c| c.is_ascii_digit()))
        .map(stem)
        .collect()
}

fn stem(word: &str) -> String {
    for (end, least) in [("ing", 7), ("ies", 6), ("ed", 6), ("es", 6), ("s", 4)] {
        if word.len() >= least
            && let Some(rest) = word.strip_suffix(end)
            && !rest.ends_with('s')
        {
            return rest.trim_end_matches('e').to_string();
        }
    }
    word.trim_end_matches('e').to_string()
}

pub(crate) fn best<'a>(
    ask: &str,
    notes: &'a [(String, String, String)],
) -> Vec<&'a (String, String, String)> {
    let ask = words(&spoken(ask));
    if ask.is_empty() {
        return Vec::new();
    }
    let weighed: Vec<BTreeMap<String, f64>> = notes
        .iter()
        .map(|(_, key, text)| {
            let (says, why) = text.split_once(" Why:").unwrap_or((text, ""));
            let mut found = BTreeMap::new();
            for (part, weight) in [(why, WHY_WEIGHT), (says, 1.0), (key.as_str(), KEY_WEIGHT)] {
                for word in words(part) {
                    found.insert(word, weight);
                }
            }
            found
        })
        .collect();
    let mut held: BTreeMap<&str, usize> = BTreeMap::new();
    for word in weighed.iter().flat_map(|w| w.keys()) {
        *held.entry(word).or_default() += 1;
    }
    let count = notes.len() as f64;
    let threshold = LEAST.min(3.0 * count.ln_1p());
    let usual = weighed.iter().map(BTreeMap::len).sum::<usize>() as f64 / count.max(1.0);
    let mut scored: Vec<(f64, usize)> = weighed
        .iter()
        .enumerate()
        .filter_map(|(at, note)| {
            let hits: Vec<(f64, f64)> = ask
                .iter()
                .filter_map(|w| {
                    let weight = *note.get(w)?;
                    Some((weight, (1.0 + count / held[w.as_str()] as f64).ln()))
                })
                .collect();
            let named = hits.iter().any(|(weight, _)| *weight == KEY_WEIGHT);
            let size = 0.5 + 0.5 * note.len() as f64 / usual;
            let score =
                hits.iter().map(|(weight, rare)| weight * rare).sum::<f64>() / size.max(0.8);
            (named && hits.len() >= 2 && score >= threshold).then_some((score, at))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let top = scored.first().map_or(0.0, |s| s.0);
    scored
        .into_iter()
        .take(MOST)
        .filter(|(score, _)| *score >= top * 0.6)
        .map(|(_, at)| &notes[at])
        .collect()
}

pub(crate) fn told(key: &str, text: &str) -> String {
    let says = text
        .split_once(" Why:")
        .map_or(text, |(says, _)| says)
        .trim();
    if says.chars().count() <= TEXT_CHARS {
        return format!("- {key}: {says}\n");
    }
    let cut: String = says.chars().take(TEXT_CHARS).collect();
    format!("- {key}: {cut}… (rest: `kit memory --op show --key {key}`)\n")
}

fn tail(transcript: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(transcript)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(limit)))?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn user_message(entry: &serde_json::Value) -> Option<(String, String)> {
    let message = &entry["message"];
    if message["role"] != "user" || message["injected"] == true {
        return None;
    }
    let text = message["content"]
        .as_array()?
        .iter()
        .filter_map(|block| {
            (block["type"] == "text")
                .then(|| block["text"].as_str())
                .flatten()
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() || text.starts_with(['[', '<', '↳']) || text.starts_with("Subagent finished")
    {
        return None;
    }
    Some((
        format!("{}:{}", entry["entry_id"], entry["timestamp"]),
        text,
    ))
}

pub(crate) fn asked(transcript: &Path) -> Option<(String, String)> {
    for line in tail(transcript, TAIL_BYTES).ok()?.rsplit(|b| *b == b'\n') {
        let Ok(entry) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if entry["message"]["role"] == "assistant" {
            return None;
        }
        if let Some(ask) = user_message(&entry) {
            return Some(ask);
        }
    }
    None
}

pub(crate) fn recent(sid: &str, limit: usize) -> anyhow::Result<String> {
    anyhow::ensure!(crate::valid_session_id(sid), "invalid session id");
    let dir = crate::sessions_dir().ok_or_else(|| anyhow::anyhow!("missing session directory"))?;
    let path = dir.join(format!("{sid}.jsonl"));
    let bytes = tail(&path, 4 * 1024 * 1024)?;
    let mut messages: Vec<String> = bytes
        .rsplit(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .filter_map(|entry| user_message(&entry))
        .take(limit)
        .map(|(_, text)| crate::redact::redact_for_disclosure(&text).into_text())
        .collect();
    messages.reverse();
    Ok(messages.join("\n\n"))
}
