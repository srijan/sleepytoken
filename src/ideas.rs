use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::OnceLock;

use chrono::{DateTime, Local};
use regex::Regex;
use serde::Serialize;

use crate::sources::Item;
use crate::util;

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: usize,
    pub text: String,
    pub sources: Vec<String>,
    pub locations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_with: Option<String>,
    pub mentions: usize,
    pub last_seen: String,
    #[serde(skip)]
    pub score: f64,
    #[serde(skip)]
    pub when: DateTime<Local>,
}

fn strong() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)\b(ideas?|someday|backlog|wishlist|follow[- ]?ups?|todo|next steps?|not done|later|would be (?:cool|nice|great)|we should (?:build|make|add|try|write)|i want to (?:build|make|write|try|learn)|let'?s (?:build|make)|new (?:product|tool|app|project)|side project|could build|fikir|ileride|sonra bak)\b",
        )
        .ok()
    })
    .as_ref()
}

fn medium() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(should|maybe|eventually|explore|research|look into|try out|prototype|experiment)\b")
            .ok()
    })
    .as_ref()
}

pub fn starts_like_idea(line: &str) -> bool {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:[-*]\s+)?(?:\*\*|__)?(?:todo|idea|ideas|next|next steps?|later|someday|follow[- ]?ups?|backlog|not done|wishlist|open questions?|fikir)\b\s*(?:\*\*|__)?\s*[:\-–]",
        )
        .ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(line))
}

pub fn idea_heading(heading: &str) -> bool {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(ideas?|todo|to do|next steps?|later|someday|backlog|wishlist|follow[- ]?ups?|not done|open questions?|roadmap|plans?)\b")
            .ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(heading))
}

pub fn marker_weight(text: &str) -> f64 {
    let s = strong().map_or(0, |r| r.find_iter(text).count()) as f64;
    let m = medium().map_or(0, |r| r.find_iter(text).count()) as f64;
    (s * 2.0 + m * 0.75).min(4.0)
}

pub fn redact(text: &str) -> String {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    let patterns = R.get_or_init(|| {
        [
            r"sk-[A-Za-z0-9_\-]{16,}",
            r"(?:ghp|gho|ghu|ghs|github_pat)_[A-Za-z0-9_]{20,}",
            r"xox[abprs]-[A-Za-z0-9\-]{10,}",
            r"AKIA[0-9A-Z]{16}",
            r"AIza[0-9A-Za-z_\-]{30,}",
            r"(?i)bearer\s+[A-Za-z0-9._\-]{16,}",
            r"(?i)(?:password|passwd|secret|token|api[_-]?key)\s*[:=]\s*\S+",
            r"[A-Za-z0-9+/=_\-]{40,}",
            r"[\w.+-]+@[\w-]+\.[\w.-]+",
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    });
    let mut out = text.to_string();
    for re in patterns {
        out = re.replace_all(&out, "[redacted]").into_owned();
    }
    out
}

/// The words of a text, for comparing ideas. Links are left out (a shared playlist
/// or site is not a shared idea), unless the text is nothing but links.
fn words(text: &str) -> HashSet<String> {
    static URL: OnceLock<Option<Regex>> = OnceLock::new();
    let split = |t: &str| -> HashSet<String> {
        t.split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() > 2)
            .map(str::to_lowercase)
            .collect()
    };
    let bare = URL
        .get_or_init(|| Regex::new(r"(?i)\b(?:https?|ftp|file)://\S+").ok())
        .as_ref()
        .map(|re| re.replace_all(text, " "));
    match bare {
        Some(b) if b.len() != text.len() => {
            let set = split(&b);
            if set.is_empty() { split(text) } else { set }
        }
        _ => split(text),
    }
}

fn similar(a: &HashSet<String>, b: &HashSet<String>) -> bool {
    overlap(a, b, 0.55, 0.8)
}

/// Shared words over all words reach `whole`, or over the smaller set reach `part`
/// (when that set has six words or more).
fn overlap(a: &HashSet<String>, b: &HashSet<String>, whole: f64, part: f64) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let inter = a.intersection(b).count() as f64;
    let small = a.len().min(b.len()) as f64;
    let union = a.union(b).count() as f64;
    inter / union >= whole || (small >= 6.0 && inter / small >= part)
}

/// Whether two items name the same idea. Keys are short (a title or one line), so
/// one different word is most of what tells two of them apart: they must share
/// 80% of their words, or the shorter one must sit whole inside the longer.
/// A key under three words (a one-word note title) says too little alone, so the
/// texts must match as well.
/// Items without a key (a session prompt, an issue) compare their whole texts.
fn same_idea(a: &Words, b: &Words) -> bool {
    if !(a.keyed && b.keyed) {
        return similar(&a.key, &b.key);
    }
    overlap(&a.key, &b.key, 0.8, 1.0)
        && (a.key.len().min(b.key.len()) >= 3 || similar(&a.text, &b.text))
}

/// The words an item is compared by: its key (or its text, when it has none).
struct Words {
    key: HashSet<String>,
    text: HashSet<String>,
    keyed: bool,
}

fn recency(when: DateTime<Local>) -> f64 {
    let age = util::age_days(when);
    (0.5f64).powf(age / 14.0).max(0.15)
}

/// An item's score before merging: its weight, faded by age.
pub fn base_score(item: &Item) -> f64 {
    item.weight * recency(item.when)
}

pub fn rank(items: Vec<Item>, limit: usize, done: &[String]) -> Vec<Candidate> {
    let done_sets: Vec<(String, HashSet<String>)> = done
        .iter()
        .map(|d| (d.trim().to_lowercase(), words(d)))
        .filter(|(raw, set)| !raw.is_empty() && !set.is_empty())
        .collect();
    let already_done = |text: &str, set: &HashSet<String>| -> bool {
        let lower = text.to_lowercase();
        done_sets.iter().any(|(raw, dset)| {
            similar(set, dset) || (raw.len() >= 12 && lower.contains(raw.as_str()))
        })
    };
    // Each group keeps the key and text words of its first item.
    let mut groups: Vec<(Words, Candidate)> = Vec::new();
    for item in items {
        let text = redact(&item.text);
        if text.trim().len() < 12 {
            continue;
        }
        let set = words(&text);
        let key = item.key.as_deref().map(|k| words(&redact(k)));
        let me = match key {
            Some(key) if !key.is_empty() => Words {
                key,
                text: set,
                keyed: true,
            },
            _ => Words {
                key: set.clone(),
                text: set,
                keyed: false,
            },
        };
        if already_done(&text, &me.key) {
            continue;
        }
        let base = base_score(&item);
        if let Some((_, c)) = groups.iter_mut().find(|(w, _)| same_idea(w, &me)) {
            c.mentions += 1;
            c.score += base * 0.6 + 0.75;
            if !c.sources.contains(&item.source) {
                c.sources.push(item.source);
            }
            if c.locations.len() < 4 && !c.locations.contains(&item.location) {
                c.locations.push(item.location);
            }
            if item.when > c.when {
                c.when = item.when;
            }
            if c.repo.is_none() {
                c.repo = item.repo;
            }
            continue;
        }
        groups.push((
            me,
            Candidate {
                id: 0,
                text,
                sources: vec![item.source],
                locations: vec![item.location],
                repo: item.repo,
                ended_with: item.ended_with.map(|t| redact(&t)),
                mentions: 1,
                last_seen: String::new(),
                score: base,
                when: item.when,
            },
        ));
    }
    let mut out: Vec<Candidate> = groups.into_iter().map(|(_, c)| c).collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(limit);
    for (i, c) in out.iter_mut().enumerate() {
        c.id = i + 1;
        c.last_seen = c.when.format("%Y-%m-%d").to_string();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn item(text: &str, source: &str, weight: f64, days_ago: i64) -> Item {
        Item {
            source: source.into(),
            location: format!("{source}.md"),
            text: text.into(),
            when: Local::now() - Duration::days(days_ago),
            repo: None,
            weight,
            ended_with: None,
            key: None,
        }
    }

    #[test]
    fn markers() {
        assert!(marker_weight("Idea: a menu bar app for tokens") >= 2.0);
        assert!(marker_weight("we should build a grok adapter later") >= 4.0);
        assert_eq!(marker_weight("fix the failing build"), 0.0);
    }

    #[test]
    fn idea_prefixes_and_headings() {
        assert!(starts_like_idea("Idea: a menu bar app"));
        assert!(starts_like_idea("- **TODO:** add grok"));
        assert!(starts_like_idea("Next steps - ship it"));
        assert!(!starts_like_idea("Traces are examined later with the CLI:"));
        assert!(idea_heading("Next steps"));
        assert!(!idea_heading("Breaking Changes"));
    }

    #[test]
    fn redacts_secrets() {
        let t =
            redact("use sk-abcdefghijklmnopqrstuv and mail me at a.b@example.com, token=xyz123");
        assert!(!t.contains("sk-abc"));
        assert!(!t.contains("example.com"));
        assert!(!t.contains("xyz123"));
    }

    #[test]
    fn every_redaction_pattern_hides_its_secret() {
        for secret in [
            "sk-abcdefghijklmnopqrstuv",
            "ghp_abcdefghijklmnopqrstuvwxyz",
            "xoxb-1234567890abc",
            "AKIAABCDEFGHIJKLMNOP",
            "AIzaabcdefghijklmnopqrstuvwxyz0123456",
            "Bearer abcdefghijklmnopqrstuv",
            "password: hunter2hunter2",
            "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlq",
            "a.b@example.com",
        ] {
            let out = redact(&format!("x {secret} y"));
            assert!(!out.contains(secret), "{secret} survived: {out}");
        }
    }

    #[test]
    fn merges_repeats_and_prefers_recent() {
        let items = vec![
            item(
                "build a grok adapter for the overnight runner",
                "claude session",
                2.0,
                1,
            ),
            item(
                "Idea: grok adapter for the overnight runner",
                "markdown",
                2.0,
                3,
            ),
            item(
                "old idea about a pottery website someday",
                "markdown",
                2.0,
                90,
            ),
            item(
                "research usage limits of every coding agent",
                "codex session",
                2.0,
                2,
            ),
        ];
        let ranked = rank(items, 10, &[]);
        assert_eq!(ranked.len(), 3);
        assert!(ranked[0].text.contains("grok"));
        assert_eq!(ranked[0].mentions, 2);
        assert_eq!(ranked[0].sources, ["claude session", "markdown"]);
        assert!(ranked[2].text.contains("pottery"));
        assert_eq!(ranked[0].id, 1);
    }

    fn keyed(text: &str, key: &str) -> Item {
        Item {
            key: Some(key.into()),
            ..item(text, "org", 2.0, 1)
        }
    }

    #[test]
    fn shared_heading_and_boilerplate_do_not_merge_ideas() {
        let body = "Want to try. Bookmarked from the weekly reading list, assess later.";
        let items = vec![
            keyed(
                &format!("(under \"Editor plugins\") buffer grouping config {body}"),
                "buffer grouping config",
            ),
            keyed(
                &format!("(under \"Editor plugins\") popup window manager plugin {body}"),
                "popup window manager plugin",
            ),
            // The same task in two files is still one idea.
            keyed(
                "(under \"Inbox\") TODO: Write the release notes for the plugin API",
                "Write the release notes for the plugin API",
            ),
            keyed(
                "(under \"Projects\") NEXT: Write the release notes for the plugin API",
                "Write the release notes for the plugin API",
            ),
            // A one-word title needs a matching body too.
            keyed("Meeting notes about the storage migration plan", "Notes"),
            keyed(
                "Notes Grocery list and weekend errands for the house",
                "Notes",
            ),
        ];
        let ranked = rank(items, 10, &[]);
        assert_eq!(ranked.len(), 5, "{ranked:#?}");
        let notes = ranked
            .iter()
            .find(|c| c.text.contains("release notes"))
            .unwrap();
        assert_eq!(notes.mentions, 2);
    }

    #[test]
    fn templated_titles_stay_apart() {
        let items = vec![
            keyed(
                "TODO: weekly-review: pull bookmarks into prep",
                "weekly-review: pull bookmarks into prep",
            ),
            keyed(
                "TODO: weekly-review: pull podcasts into prep",
                "weekly-review: pull podcasts into prep",
            ),
            keyed(
                "TODO: If the worker is idle, don't start any jobs for it",
                "If the worker is idle, don't start any jobs for it",
            ),
            keyed(
                "TODO: If the worker is idle, don't create any jobs for it",
                "If the worker is idle, don't create any jobs for it",
            ),
        ];
        assert_eq!(rank(items, 10, &[]).len(), 4);
    }

    #[test]
    fn a_shared_link_does_not_make_ideas_the_same() {
        let url = "https://video.example.com/watch?v=abc123&list=talks2024&index=11";
        let items = vec![
            item(&format!("Acceptable upgrades: {url}"), "org", 3.0, 1),
            item(&format!("Production issues: {url}"), "org", 3.0, 1),
            item(url, "org", 3.0, 1),
            item(url, "markdown", 3.0, 1),
        ];
        let ranked = rank(items, 10, &[]);
        assert_eq!(ranked.len(), 3, "{ranked:#?}");
    }

    #[test]
    fn drops_already_finished_ideas() {
        let items = vec![
            item(
                "Idea: build a menu bar moon that shows tokens left",
                "markdown",
                2.0,
                1,
            ),
            item(
                "research usage limits of every coding agent",
                "codex session",
                2.0,
                2,
            ),
        ];
        let done = vec!["menu bar moon that shows tokens left".to_string()];
        let ranked = rank(items, 10, &done);
        assert_eq!(ranked.len(), 1);
        assert!(ranked[0].text.contains("usage limits"));
    }
}
