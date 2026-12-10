use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::Local;

use super::Item;
use crate::config::Config;
use crate::ideas;
use crate::util;

const DEFAULT_ROOTS: &[&str] = &[
    "~/Desktop",
    "~/code",
    "~/Code",
    "~/dev",
    "~/Developer",
    "~/projects",
    "~/Projects",
    "~/src",
    "~/work",
    "~/repos",
    "~/git",
];

pub fn discover(cfg: &Config) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = if cfg.sources.repos.is_empty() {
        DEFAULT_ROOTS.iter().map(|r| util::expand(r)).collect()
    } else {
        cfg.sources.repos.iter().map(|r| util::expand(r)).collect()
    };
    let mut out = Vec::new();
    for root in roots {
        if root.join(".git").exists() {
            out.push(root.clone());
        }
        let Ok(level1) = std::fs::read_dir(&root) else {
            continue;
        };
        for a in level1.flatten() {
            let a = a.path();
            if !a.is_dir()
                || a.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            if a.join(".git").exists() {
                out.push(a);
                continue;
            }
            let Ok(level2) = std::fs::read_dir(&a) else {
                continue;
            };
            for b in level2.flatten() {
                let b = b.path();
                if b.is_dir() && b.join(".git").exists() {
                    out.push(b);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out.truncate(300);
    out
}

fn active(repo: &Path, days: u32) -> bool {
    let git = repo.join(".git");
    ["index", "HEAD", "FETCH_HEAD"]
        .iter()
        .any(|f| util::modified_within(&git.join(f), days))
}

fn mine(repo: &Path, days: u32) -> bool {
    let email = util::run_capture(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["config", "user.email"]),
        Duration::from_secs(5),
    )
    .map(|o| o.stdout.trim().to_string())
    .unwrap_or_default();
    if email.is_empty() {
        return false;
    }
    util::run_capture(
        Command::new("git").arg("-C").arg(repo).args([
            "log",
            "-1",
            "--format=%h",
            &format!("--since={days}.days"),
            &format!("--author={email}"),
        ]),
        Duration::from_secs(10),
    )
    .is_some_and(|o| o.ok && !o.stdout.trim().is_empty())
}

pub fn todos(repos: &[PathBuf], days: u32) -> Vec<Item> {
    let mut items = Vec::new();
    for repo in repos.iter().filter(|r| active(r, days) && mine(r, days)) {
        let Some(out) = util::run_capture(
            Command::new("git").arg("-C").arg(repo).args([
                "grep",
                "-n",
                "-I",
                "-E",
                "--max-count=3",
                "(TODO|FIXME)[:(]",
            ]),
            Duration::from_secs(15),
        ) else {
            continue;
        };
        let when = util::mtime(&repo.join(".git/index")).unwrap_or_else(Local::now);
        for line in out.stdout.lines().take(15) {
            let mut parts = line.splitn(3, ':');
            let (Some(file), Some(num), Some(text)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if file.contains("node_modules")
                || file.contains("vendor/")
                || file.ends_with(".min.js")
            {
                continue;
            }
            let text = text.trim();
            let words = text
                .trim_start_matches(['/', '#', '*', '-', ' ', '<', '!'])
                .split_whitespace()
                .count();
            if words < 5 {
                continue;
            }
            items.push(Item {
                source: "TODO comment".into(),
                location: format!("{}:{num}", util::tilde(&repo.join(file))),
                text: util::cut(text, 300),
                when,
                repo: Some(repo.clone()),
                weight: 0.8,
                ended_with: None,
                key: None,
            });
        }
    }
    items
}

pub fn aider(repos: &[PathBuf], days: u32) -> (Vec<Item>, usize) {
    let mut items = Vec::new();
    let mut found = 0;
    for repo in repos {
        let path = repo.join(".aider.chat.history.md");
        if !path.is_file() || !util::modified_within(&path, days) {
            continue;
        }
        found += 1;
        let body = util::read_tail(&path, 512 * 1024);
        let when = util::mtime(&path).unwrap_or_else(Local::now);
        for line in body.lines() {
            let Some(text) = line.strip_prefix("#### ") else {
                continue;
            };
            let weight = ideas::marker_weight(text);
            if weight >= 1.5 {
                items.push(Item {
                    source: "aider session".into(),
                    location: util::tilde(&path),
                    text: util::cut(text, 500),
                    when,
                    repo: Some(repo.clone()),
                    weight,
                    ended_with: None,
                    key: None,
                });
            }
        }
    }
    (items, found)
}
