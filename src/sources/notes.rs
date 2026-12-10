use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;
use walkdir::WalkDir;

use super::{Item, lines_with_ideas};
use crate::config::Config;
use crate::util;

const DEFAULT_DIRS: &[&str] = &[
    "~/notes",
    "~/Notes",
    "~/Documents/notes",
    "~/Documents/Notes",
    "~/Obsidian",
    "~/Documents/Obsidian",
    "~/Library/Mobile Documents/iCloud~md~obsidian/Documents",
    "~/Documents/logseq",
    "~/logseq",
    "~/Library/Application Support/Claude/side-session-notes",
];

const REPO_NOTE_FILES: &[&str] = &[
    "TODO.md",
    "IDEAS.md",
    "ROADMAP.md",
    "BACKLOG.md",
    "NOTES.md",
    "PLAN.md",
];

fn note_dirs(cfg: &Config) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = cfg
        .sources
        .markdown
        .iter()
        .map(|d| util::expand(d))
        .collect();
    if cfg.sources.markdown.is_empty() {
        dirs.extend(DEFAULT_DIRS.iter().map(|d| util::expand(d)));
        if let Some(config_dir) = dirs::config_dir() {
            dirs.extend(obsidian_vault_dirs(
                &config_dir.join("obsidian/obsidian.json"),
            ));
        }
        if let Ok(projects) = std::fs::read_dir(util::home().join(".claude/projects")) {
            for p in projects.flatten() {
                dirs.push(p.path().join("memory"));
            }
        }
    }
    dirs.retain(|d| d.is_dir());
    dirs.sort();
    dirs.dedup();
    dirs
}

fn obsidian_vault_dirs(registry: &Path) -> Vec<PathBuf> {
    if !registry.is_file() {
        return Vec::new();
    }
    let Some(config) = util::read_text(registry, 2 * 1024 * 1024)
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return Vec::new();
    };
    let Some(vaults) = config.get("vaults").and_then(Value::as_object) else {
        return Vec::new();
    };
    vaults
        .values()
        .filter_map(|vault| vault.get("path").and_then(Value::as_str))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect()
}

pub fn markdown(cfg: &Config, repos: &[PathBuf]) -> (Vec<Item>, usize) {
    let max_age = (cfg.days() * 8).max(60);
    let mut files: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for dir in note_dirs(cfg) {
        for entry in WalkDir::new(&dir)
            .max_depth(6)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                let project = e.depth() > 0
                    && e.file_type().is_dir()
                    && [
                        "package.json",
                        "Cargo.toml",
                        "pyproject.toml",
                        "go.mod",
                        ".git",
                    ]
                    .iter()
                    .any(|m| e.path().join(m).exists());
                !(name.starts_with('.') && e.depth() > 0) && name != "node_modules" && !project
            })
            .flatten()
        {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "md")
                && !cfg.excluded(p)
                && util::modified_within(p, max_age)
            {
                files.push((p.to_path_buf(), None));
            }
        }
    }
    for repo in repos {
        for name in REPO_NOTE_FILES {
            let p = repo.join(name);
            if p.is_file() && util::modified_within(&p, max_age) {
                files.push((p, Some(repo.clone())));
            }
        }
    }
    files.sort();
    files.dedup_by(|a, b| a.0 == b.0);
    let mut items = Vec::new();
    for (path, repo) in &files {
        let Some(body) = util::read_text(path, 2 * 1024 * 1024) else {
            continue;
        };
        let when = util::mtime(path).unwrap_or_else(Local::now);
        items.extend(lines_with_ideas(
            &body,
            "markdown",
            &util::tilde(path),
            when,
            repo.clone(),
        ));
        if repo.is_none() && util::age_days(when) <= f64::from(cfg.days()) {
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
            items.extend(markdown_note(
                &body,
                name.as_deref().unwrap_or(""),
                &util::tilde(path),
                when,
            ));
        }
    }
    (items, files.len())
}

/// A recently edited note as one snippet: its title and first lines of prose.
pub fn markdown_note(
    body: &str,
    name: &str,
    location: &str,
    when: DateTime<Local>,
) -> Option<Item> {
    let mut lines = body.lines().peekable();
    if lines.peek().is_some_and(|l| l.trim() == "---") {
        lines.next();
        for l in lines.by_ref() {
            if l.trim() == "---" {
                break;
            }
        }
    }
    let mut title = None;
    let mut text = String::new();
    let mut fence = false;
    for raw in lines {
        let line = raw.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if fence || line.is_empty() || line.starts_with("<!--") {
            continue;
        }
        // Lines that are ideas on their own are not repeated in the note.
        if ["- [", "* ["].iter().any(|p| line.starts_with(p))
            || crate::ideas::starts_like_idea(line)
        {
            continue;
        }
        if let Some(h) = line.strip_prefix("# ") {
            title.get_or_insert_with(|| h.trim().to_string());
            continue;
        }
        if text.len() >= 500 {
            break;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(line.trim_start_matches('#').trim());
    }
    if text.len() < 60 {
        return None;
    }
    let snippet = util::cut(&format!("{} {text}", title.as_deref().unwrap_or(name)), 500);
    Some(Item {
        source: "markdown".into(),
        location: format!("{location}:1"),
        weight: 0.75 + 0.5 * crate::ideas::marker_weight(&snippet),
        text: snippet,
        when,
        repo: None,
        ended_with: None,
    })
}

pub fn bear() -> Option<(Vec<Item>, usize)> {
    let db = util::home().join(
        "Library/Group Containers/9K33E3U3T4.net.shinyfrog.bear/Application Data/database.sqlite",
    );
    if !db.is_file() || util::which("sqlite3").is_none() {
        return None;
    }
    let out = util::run_capture(
        Command::new("sqlite3").args([
            "-readonly",
            "-json",
            &db.to_string_lossy(),
            "select ZTITLE as t, ZTEXT as b, ZMODIFICATIONDATE as m from ZSFNOTE where ZTRASHED = 0 and ZARCHIVED = 0 order by ZMODIFICATIONDATE desc limit 300",
        ]),
        Duration::from_secs(20),
    )?;
    let rows: Vec<Value> = serde_json::from_str(&out.stdout).ok()?;
    let mut items = Vec::new();
    for row in &rows {
        let title = row.get("t").and_then(Value::as_str).unwrap_or("untitled");
        let body = row.get("b").and_then(Value::as_str).unwrap_or("");
        let when = row
            .get("m")
            .and_then(Value::as_f64)
            .and_then(|s| Local.timestamp_opt(s as i64 + 978_307_200, 0).single())
            .unwrap_or_else(Local::now);
        items.extend(lines_with_ideas(
            body,
            "Bear",
            &format!("Bear: {title}"),
            when,
            None,
        ));
    }
    Some((items, rows.len()))
}

pub fn apple_notes() -> Option<(Vec<Item>, usize)> {
    if !cfg!(target_os = "macos") || util::which("osascript").is_none() {
        return None;
    }
    let script = r#"const app = Application("Notes");
const cutoff = new Date(Date.now() - 120 * 86400000);
const out = [];
for (const n of app.notes()) {
  if (out.length >= 150) break;
  const m = n.modificationDate();
  if (m < cutoff) continue;
  out.push({ t: n.name(), b: n.plaintext().slice(0, 6000), m: m.toISOString() });
}
JSON.stringify(out);"#;
    let out = util::run_capture(
        Command::new("osascript").args(["-l", "JavaScript", "-e", script]),
        Duration::from_secs(90),
    )?;
    if !out.ok {
        return None;
    }
    let rows: Vec<Value> = serde_json::from_str(out.stdout.trim()).ok()?;
    let mut items = Vec::new();
    for row in &rows {
        let title = row.get("t").and_then(Value::as_str).unwrap_or("untitled");
        let body = row.get("b").and_then(Value::as_str).unwrap_or("");
        let when = row
            .get("m")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Local))
            .unwrap_or_else(Local::now);
        items.extend(lines_with_ideas(
            body,
            "Apple Notes",
            &format!("Apple Notes: {title}"),
            when,
            None,
        ));
    }
    Some((items, rows.len()))
}
