use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde_json::Value;
use walkdir::WalkDir;

use super::{Item, git_root};
use crate::agents::Agent;
use crate::ideas;
use crate::util;

#[derive(Debug, Default)]
pub struct Session {
    pub scripted: bool,
    pub users: Vec<String>,
    pub last_assistant: Option<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(PartialEq)]
enum Role {
    User,
    Assistant,
}

pub fn read_agent(agent: &Agent, days: u32, skip_under: &Path) -> (Vec<Item>, usize) {
    let mut items = Vec::new();
    let mut files = 0;
    for dir in &agent.sessions {
        let root = util::expand(&dir.dir);
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(&root).max_depth(7).into_iter().flatten() {
            let path = entry.path();
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| dir.exts.iter().any(|x| x == e));
            if !ext_ok || !entry.file_type().is_file() {
                continue;
            }
            let shown = path.to_string_lossy();
            if shown.contains("/subagents/") {
                continue;
            }
            if let Some(needle) = &dir.contains
                && !shown.contains(needle.as_str())
            {
                continue;
            }
            if !util::modified_within(path, days) {
                continue;
            }
            let Some(session) = read_file(path) else {
                continue;
            };
            if session
                .cwd
                .as_deref()
                .is_some_and(|c| c.starts_with(skip_under))
            {
                continue;
            }
            files += 1;
            let when = util::mtime(path).unwrap_or_else(Local::now);
            items.extend(session_items(&agent.name, path, when, session));
        }
    }
    (items, files)
}

fn session_items(agent: &str, path: &Path, when: DateTime<Local>, s: Session) -> Vec<Item> {
    let repo = s.cwd.as_deref().and_then(git_root);
    let source = format!("{agent} session");
    let location = util::tilde(path);
    let mut out = Vec::new();
    let mut first = true;
    for text in s.users {
        let weight = ideas::marker_weight(&text);
        if first {
            out.push(Item {
                source: source.clone(),
                location: location.clone(),
                text: util::cut(&text, 600),
                when,
                repo: repo.clone(),
                weight: weight.max(1.0),
                ended_with: s.last_assistant.as_deref().map(|t| util::cut(t, 240)),
                key: None,
            });
            first = false;
        } else if weight >= 2.0 && text.chars().count() >= 40 {
            out.push(Item {
                source: source.clone(),
                location: location.clone(),
                text: util::cut(&text, 600),
                when,
                repo: repo.clone(),
                weight,
                ended_with: None,
                key: None,
            });
        }
    }
    out
}

pub fn read_file(path: &Path) -> Option<Session> {
    let mut session = Session::default();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext == "json" {
        let text = util::read_text(path, 30 * 1024 * 1024)?;
        let value: Value = serde_json::from_str(&text).ok()?;
        absorb(&value, &mut session, 0);
    } else if ext == "zst" {
        let text = util::read_text(path, 100 * 1024 * 1024)?;
        for line in text.lines() {
            absorb_line(line, &mut session);
        }
    } else {
        let file = std::fs::File::open(path).ok()?;
        for line in BufReader::new(file).split(b'\n').map_while(Result::ok) {
            if line.len() > 2 * 1024 * 1024 {
                continue;
            }
            absorb_line(&String::from_utf8_lossy(&line), &mut session);
        }
    }
    (!session.users.is_empty() && !session.scripted).then_some(session)
}

fn absorb_line(line: &str, session: &mut Session) {
    let interesting = line.contains("\"user\"")
        || line.contains("\"assistant\"")
        || line.contains("\"gemini\"")
        || line.contains("\"model\"")
        || line.contains("\"USER_INPUT\"")
        || line.contains("\"PLANNER_RESPONSE\"")
        || (session.cwd.is_none() && line.contains("\"cwd\""));
    if !interesting || line.contains("\"isSidechain\":true") {
        return;
    }
    if line.contains("\"entrypoint\":\"sdk") {
        session.scripted = true;
        return;
    }
    if let Ok(value) = serde_json::from_str::<Value>(line) {
        if session.cwd.is_none()
            && let Some(cwd) = find_str(&value, "cwd", 0)
        {
            session.cwd = Some(PathBuf::from(cwd));
        }
        absorb(&value, session, 0);
    }
}

fn find_str<'a>(value: &'a Value, key: &str, depth: usize) -> Option<&'a str> {
    if depth > 3 {
        return None;
    }
    match value {
        Value::Object(map) => map
            .get(key)
            .and_then(Value::as_str)
            .or_else(|| map.values().find_map(|v| find_str(v, key, depth + 1))),
        _ => None,
    }
}

fn role_of(map: &serde_json::Map<String, Value>) -> Option<Role> {
    for key in ["role", "type", "author", "speaker"] {
        if let Some(r) = map.get(key).and_then(Value::as_str) {
            match r {
                "user" | "human" | "USER_INPUT" => return Some(Role::User),
                "assistant" | "gemini" | "model" | "ai" | "bot" | "PLANNER_RESPONSE" => {
                    return Some(Role::Assistant);
                }
                _ => {}
            }
        }
    }
    None
}

fn absorb(value: &Value, session: &mut Session, depth: usize) {
    if depth > 8 {
        return;
    }
    match value {
        Value::Object(map) => {
            if let Some(role) = role_of(map) {
                if let Some(Value::Object(inner)) = map.get("message")
                    && role_of(inner).is_some()
                {
                    absorb(&map["message"], session, depth + 1);
                    return;
                }
                let raw_text = text_of(map);
                let is_agy_user = map.get("type").and_then(Value::as_str) == Some("USER_INPUT");
                let text = if is_agy_user {
                    unwrap_user_request(&raw_text)
                } else {
                    raw_text.as_str()
                };
                if role == Role::User
                    && (text.contains("[SCHEDULED TASK")
                        || text.contains("Rules for this unattended run (the user is asleep")
                        || text.contains(
                            "You are choosing work for an unattended overnight run of coding agents.",
                        ))
                {
                    session.scripted = true;
                }
                let clean = clean_text(text);
                if !clean.is_empty() {
                    match role {
                        Role::User => {
                            if session.users.len() < 200 && session.users.last() != Some(&clean) {
                                session.users.push(clean);
                            }
                        }
                        Role::Assistant => session.last_assistant = Some(clean),
                    }
                }
                return;
            }
            for v in map.values() {
                absorb(v, session, depth + 1);
            }
        }
        Value::Array(items) => {
            for v in items {
                absorb(v, session, depth + 1);
            }
        }
        _ => {}
    }
}

fn text_of(map: &serde_json::Map<String, Value>) -> String {
    for key in ["content", "text", "message", "parts"] {
        match map.get(key) {
            Some(Value::String(s)) => return s.clone(),
            Some(Value::Array(parts)) => {
                let texts: Vec<&str> = parts
                    .iter()
                    .filter(|p| {
                        let kind = p.get("type").and_then(Value::as_str).unwrap_or("text");
                        matches!(kind, "text" | "input_text" | "output_text")
                    })
                    .filter_map(|p| p.get("text").and_then(Value::as_str).or_else(|| p.as_str()))
                    .collect();
                if !texts.is_empty() {
                    return texts.join("\n");
                }
            }
            _ => {}
        }
    }
    String::new()
}

const RELAYED: &str = "The user sent a new message while you were working:";
const RELAYED_END: &str = "This is how Claude Code surfaces messages";

fn unwrap_user_request(text: &str) -> &str {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    if let Some(start) = text.find(OPEN)
        && let Some(end) = text[start + OPEN.len()..].find(CLOSE)
    {
        return &text[start + OPEN.len()..start + OPEN.len() + end];
    }
    text
}

pub fn clean_text(text: &str) -> String {
    let mut stripped = strip_tagged_blocks(text);
    if let Some(i) = stripped.find(RELAYED) {
        stripped = stripped[i + RELAYED.len()..].to_string();
        if let Some(end) = stripped.find(RELAYED_END) {
            stripped.truncate(end);
        }
    }
    let trimmed = stripped.trim();
    let noise = [
        "[Request interrupted",
        "[SCHEDULED TASK",
        "Caveat: The messages below",
        "This session is being continued",
        "Base directory for this skill",
        "The summarized conversation",
        "Your response above was cut off",
        "Tool loaded",
    ];
    if trimmed.chars().count() < 16 || noise.iter().any(|n| trimmed.starts_with(n)) {
        return String::new();
    }
    trimmed.chars().take(3000).collect()
}

pub fn strip_tagged_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let name: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let tail = &after[name.len()..];
        if !name.is_empty() && tail.starts_with("/>") {
            rest = &tail[2..];
            continue;
        }
        let opens = !name.is_empty() && tail.starts_with(['>', ' ', '\n']);
        if !opens {
            out.push('<');
            rest = after;
            continue;
        }
        let close = format!("</{name}>");
        match after.find(&close) {
            Some(end) => rest = &after[end + close.len()..],
            None => match after.find('>') {
                Some(end) => rest = &after[end + 1..],
                None => {
                    rest = "";
                }
            },
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_reminders_but_keeps_comparisons() {
        let t = "<system-reminder>\nnoise\n</system-reminder>build a thing where a < b";
        assert_eq!(strip_tagged_blocks(t), "build a thing where a < b");
        assert_eq!(
            strip_tagged_blocks("<command-name>/clear</command-name>"),
            ""
        );
    }

    fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn reads_claude_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"type":"user","cwd":"/tmp/x","message":{"role":"user","content":"<system-reminder>skip</system-reminder>I want to build a token tracker someday"}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Sure, here is a plan for the tracker."}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ignored tool output here"}]}}"#,
            r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"sidechain prompt that is long"}}"#,
        ]
        .join("\n");
        let scripted = format!(
            "{body}\n{}",
            r#"{"type":"user","entrypoint":"sdk-cli","message":{"role":"user","content":"x"}}"#
        );
        assert!(read_file(&write(dir.path(), "b.jsonl", &scripted)).is_none());
        let s = read_file(&write(dir.path(), "a.jsonl", &body)).unwrap();
        assert_eq!(s.users, ["I want to build a token tracker someday"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Sure, here is a plan for the tracker.")
        );
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/tmp/x")));

        let tagged = r#"{"type":"user","message":{"role":"user","content":"Fix handling of <USER_REQUEST>test</USER_REQUEST> in the XML parser."}}"#;
        let s = read_file(&write(dir.path(), "tagged.jsonl", tagged)).unwrap();
        assert_eq!(s.users, ["Fix handling of  in the XML parser."]);
    }

    #[test]
    fn reads_codex_rollout() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"type":"session_meta","payload":{"cwd":"/tmp/y","id":"1"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"research how other agents report usage limits"}]}}"#,
        ]
        .join("\n");
        let s = read_file(&write(dir.path(), "r.jsonl", &body)).unwrap();
        assert_eq!(s.users, ["research how other agents report usage limits"]);
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/tmp/y")));
    }

    #[test]
    fn reads_gemini_chat_json() {
        let dir = tempfile::tempdir().unwrap();
        let body = r#"{"sessionId":"s","messages":[{"type":"user","content":"make a small landing page for my app"},{"type":"gemini","content":"Done, created index.html."}]}"#;
        let s = read_file(&write(dir.path(), "c.json", body)).unwrap();
        assert_eq!(s.users, ["make a small landing page for my app"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Done, created index.html.")
        );
    }

    #[test]
    fn reads_agy_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nbuild a menu bar monitor for leftover quota\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n2026-12-09\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nignored\n</USER_SETTINGS_CHANGE>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command"}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","content":"should be ignored tool output"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Drafted the menu bar monitor plan."}"#,
        ]
        .join("\n");
        let s = read_file(&write(dir.path(), "transcript.jsonl", &body)).unwrap();
        assert_eq!(s.users, ["build a menu bar monitor for leftover quota"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Drafted the menu bar monitor plan.")
        );

        let scripted = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nRead TASK.md.\nRules for this unattended run (the user is asleep and will read your work in the morning):\n</USER_REQUEST>"}"#;
        assert!(read_file(&write(dir.path(), "scripted.jsonl", scripted)).is_none());
    }
}
