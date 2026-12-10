//! Org-mode files: open TODO entries (with the file's own `#+TODO:` keywords),
//! checkboxes and idea lines, and recent plain notes as whole snippets.
//! Also reads `.blackboard/todo.org` task lists in your repositories.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate, TimeZone};
use regex::Regex;
use std::sync::OnceLock;
use walkdir::WalkDir;

use super::Item;
use crate::config::Config;
use crate::ideas;
use crate::util;

/// Keywords that mark reference material rather than an action.
const NOTE_KEYWORDS: &[&str] = &["REF", "REFERENCE", "NOTE", "NOTES"];

/// What to take from a file.
#[derive(Debug, Clone, Copy)]
pub struct Mode {
    /// Open keyword entries become ideas.
    pub tasks: bool,
    /// Plain headings (and REF entries) with body text become note snippets.
    pub notes: bool,
    /// Only these open keywords count (empty: every open keyword).
    pub only_keywords: &'static [&'static str],
}

pub const FULL: Mode = Mode {
    tasks: true,
    notes: true,
    only_keywords: &[],
};

pub const BLACKBOARD: Mode = Mode {
    tasks: true,
    notes: false,
    only_keywords: &["TODO"],
};

#[derive(Debug)]
struct Keywords {
    open: Vec<String>,
    done: Vec<String>,
}

fn keywords(body: &str) -> Keywords {
    let mut open = Vec::new();
    let mut done = Vec::new();
    for line in body.lines().take_while(|l| !l.starts_with('*')) {
        let lower = line.to_ascii_lowercase();
        let Some(rest) = ["#+todo:", "#+seq_todo:", "#+typ_todo:"]
            .iter()
            .find_map(|p| lower.starts_with(p).then(|| &line[p.len()..]))
        else {
            continue;
        };
        let mut after_bar = false;
        let words: Vec<String> = rest
            .split_whitespace()
            .map(|w| w.split('(').next().unwrap_or(w).to_string())
            .collect();
        let has_bar = words.iter().any(|w| w == "|");
        for (i, w) in words.iter().enumerate() {
            if w == "|" {
                after_bar = true;
            } else if w.is_empty() {
            } else if after_bar || (!has_bar && i + 1 == words.len()) {
                done.push(w.clone());
            } else {
                open.push(w.clone());
            }
        }
    }
    if open.is_empty() && done.is_empty() {
        open.push("TODO".into());
        done.push("DONE".into());
    }
    Keywords { open, done }
}

struct Heading<'a> {
    level: usize,
    keyword: Option<&'a str>,
    title: String,
    tags: Vec<String>,
}

fn heading<'a>(line: &'a str, kw: &Keywords) -> Option<Heading<'a>> {
    let level = line.bytes().take_while(|&b| b == b'*').count();
    if level == 0 || line.as_bytes().get(level) != Some(&b' ') {
        return None;
    }
    let mut rest = line[level..].trim();
    let mut keyword = None;
    let (first, after) = rest.split_once(' ').unwrap_or((rest, ""));
    if kw.open.iter().chain(kw.done.iter()).any(|k| k == first) {
        keyword = Some(first);
        rest = after.trim();
    }
    let mut title = rest.to_string();
    let mut tags = Vec::new();
    if let Some(idx) = title.rfind(char::is_whitespace) {
        let tail = title[idx..].trim();
        if tail.len() > 2 && tail.starts_with(':') && tail.ends_with(':') {
            tags = tail
                .trim_matches(':')
                .split(':')
                .filter(|t| !t.is_empty())
                .map(String::from)
                .collect();
            title.truncate(idx);
        }
    } else if title.len() > 2 && title.starts_with(':') && title.ends_with(':') {
        tags = title
            .trim_matches(':')
            .split(':')
            .map(String::from)
            .collect();
        title.clear();
    }
    let title = title
        .trim_start_matches("[#A] ")
        .trim_start_matches("[#B] ")
        .trim_start_matches("[#C] ")
        .trim()
        .to_string();
    Some(Heading {
        level,
        keyword,
        title,
        tags,
    })
}

fn date_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[\[<](\d{4})-(\d{2})-(\d{2})").expect("date regex"))
}

fn link_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\[\[([^\]]+)\](?:\[([^\]]+)\])?\]").expect("link regex"))
}

/// Org links read as their description, or their target when there is none.
fn plain(text: &str) -> String {
    link_re()
        .replace_all(text, |c: &regex::Captures| {
            c.get(2).or(c.get(1)).map_or("", |m| m.as_str()).to_string()
        })
        .into_owned()
}

fn latest_date(lines: &[&str]) -> Option<DateTime<Local>> {
    let mut best: Option<NaiveDate> = None;
    for line in lines {
        for c in date_re().captures_iter(line) {
            let d =
                NaiveDate::from_ymd_opt(c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?);
            if let Some(d) = d {
                // Ignore future dates (scheduled/deadline): they do not say when it was written.
                if d <= Local::now().date_naive() && best.is_none_or(|b| d > b) {
                    best = Some(d);
                }
            }
        }
    }
    best.and_then(|d| {
        Local
            .from_local_datetime(&d.and_hms_opt(12, 0, 0)?)
            .single()
    })
}

/// Body text worth showing: no drawers, blocks, keywords lines, planning lines or bare timestamps.
fn prose<'a>(body: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut in_drawer = false;
    let mut in_block = false;
    for raw in body {
        let line = raw.trim();
        let lower = line.to_ascii_lowercase();
        if in_block {
            if lower.starts_with("#+end") {
                in_block = false;
            }
            continue;
        }
        if lower.starts_with("#+begin") {
            in_block = true;
            continue;
        }
        if in_drawer {
            if line.eq_ignore_ascii_case(":end:") {
                in_drawer = false;
            }
            continue;
        }
        if line.len() > 2 && line.starts_with(':') && line.ends_with(':') && !line.contains(' ') {
            in_drawer = true;
            continue;
        }
        if line.is_empty()
            || line.starts_with("#+")
            || line.starts_with("# ")
            || ["- [", "+ ["].iter().any(|p| line.starts_with(p))
            || ideas::starts_like_idea(line)
            || ["SCHEDULED:", "DEADLINE:", "CLOSED:"]
                .iter()
                .any(|p| line.starts_with(p))
            || date_re()
                .find(line)
                .is_some_and(|m| m.start() == 0 && line.len() <= 24)
        {
            continue;
        }
        out.push(line);
    }
    out
}

fn snippet(parts: &[String], body: &[&str], max: usize) -> String {
    let mut text = parts.join(" ");
    for line in body {
        if text.len() >= max {
            break;
        }
        text.push(' ');
        text.push_str(&plain(line));
    }
    util::cut(&text, max)
}

fn context(path: &[String]) -> String {
    if path.is_empty() {
        String::new()
    } else {
        format!("(under \"{}\") ", path.join(" / "))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn parse(
    body: &str,
    source: &str,
    location: &str,
    file_when: DateTime<Local>,
    repo: Option<PathBuf>,
    mode: Mode,
    note_days: u32,
) -> Vec<Item> {
    let kw = keywords(body);
    let lines: Vec<&str> = body.lines().collect();
    let mut out = Vec::new();

    // Split into entries: (start line, heading or None for the preamble, body lines).
    let mut starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| heading(l, &kw).is_some())
        .map(|(i, _)| i)
        .collect();
    let preamble_end = starts.first().copied().unwrap_or(lines.len());
    starts.push(lines.len());

    let push = |out: &mut Vec<Item>, line_no: usize, text: String, when, weight: f64| {
        out.push(Item {
            source: source.to_string(),
            location: format!("{location}:{}", line_no + 1),
            text,
            when,
            repo: repo.clone(),
            weight,
            ended_with: None,
        });
    };

    let note_ok = |when: DateTime<Local>| util::age_days(when) <= f64::from(note_days);

    // File-level note: #+title plus the text before the first heading.
    if mode.notes {
        let pre = &lines[..preamble_end];
        let title = pre.iter().find_map(|l| {
            let lower = l.to_ascii_lowercase();
            lower
                .starts_with("#+title:")
                .then(|| l["#+title:".len()..].trim().to_string())
        });
        let text = prose(pre);
        let chars: usize = text.iter().map(|l| l.len()).sum();
        let when = latest_date(pre)
            .unwrap_or(file_when)
            .max(file_when.min(Local::now()));
        if chars >= 60 && note_ok(file_when) {
            let head = title.unwrap_or_default();
            let snip = snippet(&[head], &text, 500);
            let weight = 0.75 + 0.5 * ideas::marker_weight(&snip);
            push(&mut out, 0, snip, when, weight);
        }
        checkbox_lines(&lines[..preamble_end], 0, &[], file_when, |n, t, w, wt| {
            push(&mut out, n, t, w, wt)
        });
    }

    // Ancestors: (level, title, closed-or-archived).
    let mut stack: Vec<(usize, String, bool)> = Vec::new();
    for pair in starts.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let Some(h) = heading(lines[start], &kw) else {
            continue;
        };
        while stack.last().is_some_and(|(lvl, _, _)| *lvl >= h.level) {
            stack.pop();
        }
        let done = h.keyword.is_some_and(|k| kw.done.iter().any(|d| d == k));
        let archived = h.tags.iter().any(|t| t == "ARCHIVE");
        let dead = done || archived || stack.iter().any(|(_, _, d)| *d);
        let path: Vec<String> = stack.iter().map(|(_, t, _)| t.clone()).collect();
        stack.push((h.level, h.title.clone(), dead));
        if dead || h.title.len() < 4 {
            continue;
        }

        let body = &lines[start + 1..end];
        let when = latest_date(body).unwrap_or(file_when);
        let text = prose(body);
        let tags = if h.tags.is_empty() {
            String::new()
        } else {
            format!(" :{}:", h.tags.join(":"))
        };

        match h.keyword {
            Some(k) if !NOTE_KEYWORDS.contains(&k) => {
                if mode.tasks && (mode.only_keywords.is_empty() || mode.only_keywords.contains(&k))
                {
                    let weight = match k {
                        "WAIT" | "WAITING" => 2.0,
                        // Blackboard items are already written as tasks for an agent.
                        _ if source == "blackboard" => 3.5,
                        _ => 3.0,
                    };
                    let head = format!("{}{k}: {}{tags}", context(&path), h.title);
                    push(&mut out, start, snippet(&[head], &text, 500), when, weight);
                }
            }
            _ => {
                let chars: usize = text.iter().map(|l| l.len()).sum();
                if mode.notes && chars >= 40 && note_ok(when) {
                    let head = format!("{}{}{tags}", context(&path), h.title);
                    let snip = snippet(&[head], &text, 500);
                    let weight = 0.75 + 0.5 * ideas::marker_weight(&snip);
                    push(&mut out, start, snip, when, weight);
                }
            }
        }
        if mode.notes {
            let mut full = path.clone();
            full.push(h.title.clone());
            checkbox_lines(body, start + 1, &full, when, |n, t, w, wt| {
                push(&mut out, n, t, w, wt)
            });
        }
    }
    out
}

/// Unchecked boxes and `Idea:` / `TODO:` lines inside an entry's body.
fn checkbox_lines(
    body: &[&str],
    offset: usize,
    path: &[String],
    when: DateTime<Local>,
    mut push: impl FnMut(usize, String, DateTime<Local>, f64),
) {
    let mut in_block = false;
    for (i, raw) in body.iter().enumerate() {
        let line = raw.trim();
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("#+begin") {
            in_block = true;
        } else if lower.starts_with("#+end") {
            in_block = false;
            continue;
        }
        if in_block {
            continue;
        }
        let unchecked = ["- [ ]", "+ [ ]", "* [ ]"]
            .iter()
            .find_map(|p| line.strip_prefix(p))
            .map(str::trim);
        let (text, weight) = match unchecked {
            Some(rest) if rest.len() >= 8 => (rest, 3.0),
            Some(_) => continue,
            None if ideas::starts_like_idea(line) => (line, 2.5),
            None => continue,
        };
        push(
            offset + i,
            util::cut(&format!("{}{}", context(path), plain(text)), 500),
            when,
            weight,
        );
    }
}

fn org_dirs(cfg: &Config) -> Vec<PathBuf> {
    let list = if cfg.sources.org.is_empty() {
        let mut v: Vec<String> = cfg.sources.markdown.clone();
        if v.is_empty() {
            v = ["~/org", "~/Org", "~/Documents/org", "~/notes", "~/Notes"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        }
        v
    } else {
        cfg.sources.org.clone()
    };
    let mut dirs: Vec<PathBuf> = list.iter().map(|d| util::expand(d)).collect();
    dirs.retain(|d| d.exists());
    dirs.sort();
    dirs.dedup();
    dirs
}

fn is_archive(p: &Path) -> bool {
    p.file_stem()
        .is_some_and(|s| s.to_string_lossy().to_lowercase().contains("archive"))
}

/// Every `.org` file under the org folders (a folder may also be a single file).
pub fn org(cfg: &Config) -> (Vec<Item>, usize) {
    let max_age = (cfg.days() * 8).max(60);
    let mut files = Vec::new();
    for dir in org_dirs(cfg) {
        if dir.is_file() {
            files.push(dir);
            continue;
        }
        for entry in WalkDir::new(&dir)
            .max_depth(8)
            .follow_links(true)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                !(name.starts_with('.') && e.depth() > 0)
                    && name != "node_modules"
                    && name != "target"
            })
            .flatten()
        {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "org")
                && !is_archive(p)
                && !cfg.excluded(p)
                && util::modified_within(p, max_age)
            {
                files.push(p.to_path_buf());
            }
        }
    }
    files.sort();
    files.dedup();
    let mut items = Vec::new();
    for path in &files {
        let Some(body) = util::read_text(path, 4 * 1024 * 1024) else {
            continue;
        };
        let when = util::mtime(path).unwrap_or_else(Local::now);
        items.extend(parse(
            &body,
            "org",
            &util::tilde(path),
            when,
            None,
            FULL,
            cfg.days(),
        ));
    }
    (items, files.len())
}

/// Open `TODO` entries in `.blackboard/todo.org` of each repository and note folder.
pub fn blackboard(cfg: &Config, repos: &[PathBuf]) -> (Vec<Item>, usize) {
    let mut roots: Vec<PathBuf> = repos.to_vec();
    roots.extend(org_dirs(cfg));
    roots.extend(cfg.sources.markdown.iter().map(|d| util::expand(d)));
    roots.sort();
    roots.dedup();
    let mut items = Vec::new();
    let mut n = 0;
    for root in roots {
        let path = root.join(".blackboard/todo.org");
        let Some(body) = util::read_text(&path, 4 * 1024 * 1024) else {
            continue;
        };
        n += 1;
        let repo = super::git_root(&root);
        let when = util::mtime(&path).unwrap_or_else(Local::now);
        items.extend(parse(
            &body,
            "blackboard",
            &util::tilde(&path),
            when,
            repo,
            BLACKBOARD,
            cfg.days(),
        ));
    }
    (items, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GTD: &str = "#+TODO: INBOX(i) NEXT(n) WAIT(w) LATER(l) SOMEDAY(s) REF(r) ACTIVE(a) | DONE(d) ARCH(x) TRASH(t) CANCELLED(c)
* Inbox
:PROPERTIES:
:CATEGORY: container
:END:
** INBOX Review the plugin API draft and add comments
:PROPERTIES:
:ID: 1
:END:
Asked for a review
[2026-12-09 Wed]
** DONE Ship the old thing that is finished
* Someday
** SOMEDAY Build a menu bar app for agent budgets :@computer:
** DONE Finished project
*** NEXT child of a done project is skipped
* Reference
** REF Notes on the sync service and how clients read state
Sync service publishes versions; clients poll every minute and cache locally.
";

    #[test]
    fn custom_keywords_and_states() {
        let kw = keywords(GTD);
        assert!(kw.open.contains(&"SOMEDAY".to_string()));
        assert!(kw.done.contains(&"TRASH".to_string()));
        let items = parse(GTD, "org", "gtd.org", Local::now(), None, FULL, 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("INBOX: Review the plugin API"))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("SOMEDAY: Build a menu bar app"))
        );
        assert!(texts.iter().any(|t| t.contains(":@computer:")));
        assert!(!texts.iter().any(|t| t.contains("old thing")));
        assert!(!texts.iter().any(|t| t.contains("child of a done")));
        assert!(!texts.iter().any(|t| t.starts_with("Inbox")));
        let reference = items
            .iter()
            .find(|i| i.text.contains("Sync service"))
            .unwrap();
        assert!(reference.weight < 3.0);
        let inbox = items.iter().find(|i| i.text.contains("INBOX")).unwrap();
        assert_eq!(inbox.when.date_naive().to_string(), "2026-12-09");
        assert_eq!(inbox.location, "gtd.org:6");
    }

    #[test]
    fn default_keywords_notes_and_checkboxes() {
        let body = "#+title: Weekly notes
Some prose before the first heading that is long enough to count as a note.
* Thoughts on the deploy pipeline
We keep hitting flaky canaries; maybe we should build a retry dashboard.
- [ ] write the canary retry script
- [X] already done box that is long
#+begin_src sh
- [ ] not a box in code
#+end_src
* TODO Upgrade the cluster to the new kernel
* DONE Old thing
* Short
";
        let items = parse(body, "org", "w.org", Local::now(), None, FULL, 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert!(texts[0].starts_with("Weekly notes Some prose"));
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with("Thoughts on the deploy pipeline We keep"))
        );
        assert!(texts.iter().any(|t| t.contains("canary retry script")));
        assert!(
            texts
                .iter()
                .any(|t| t == &"TODO: Upgrade the cluster to the new kernel")
        );
        assert!(!texts.iter().any(|t| t.contains("not a box")));
        assert!(!texts.iter().any(|t| t.contains("already done")));
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn old_notes_are_dropped_but_tasks_kept() {
        let body = "* An old note with enough prose to count as a note\n[2020-01-01 Wed]\nLots of words in this old note body that is long.\n* TODO old task that still matters\n[2020-01-01 Wed]\n";
        let items = parse(body, "org", "o.org", Local::now(), None, FULL, 21);
        assert_eq!(items.len(), 1);
        assert!(items[0].text.contains("TODO: old task"));
    }

    #[test]
    fn blackboard_takes_only_todo() {
        let body = "#+TODO: TODO(t) INPROGRESS(i!) SOMEDAY(s!) | DONE(d!)
* TODO Try a reverse proxy in front of the API
:PROPERTIES:
:ID: x
:END:
* INPROGRESS being worked by another agent
* SOMEDAY leave this alone please
* DONE finished work item here
* A plain heading with a long enough body
Body text that would be a note in a normal org file, long enough.
";
        let items = parse(
            body,
            "blackboard",
            "todo.org",
            Local::now(),
            None,
            BLACKBOARD,
            21,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].text,
            "TODO: Try a reverse proxy in front of the API"
        );
    }
}
