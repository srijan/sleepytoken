use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::util;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub wake: Option<String>,
    pub out: Option<String>,
    pub days: Option<u32>,
    pub max_tasks: Option<usize>,
    pub first_pick: Option<usize>,
    pub picker: Option<String>,
    pub run_minutes: Option<u64>,
    pub retry_minutes: Option<u64>,
    pub save_at_percent: Option<f64>,
    pub notify_url: Option<String>,
    pub sources: Sources,
    pub agents: BTreeMap<String, AgentOverride>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sources {
    pub only: Option<Vec<String>>,
    pub skip: Vec<String>,
    pub markdown: Vec<String>,
    pub org: Vec<String>,
    /// Path substrings to leave out of markdown and org notes (default: templates).
    pub exclude: Option<Vec<String>>,
    pub repos: Vec<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentOverride {
    pub enabled: Option<bool>,
    pub command: Option<Vec<String>>,
    pub limit_patterns: Option<Vec<String>>,
    pub sessions: Option<Vec<String>>,
    pub reserve_percent: Option<f64>,
}

impl Config {
    pub fn load(explicit: Option<&Path>) -> Result<Config> {
        let path = match explicit {
            Some(p) => p.to_path_buf(),
            None => util::state_dir().join("config.toml"),
        };
        if !path.exists() {
            if explicit.is_some() {
                anyhow::bail!("no config at {}", path.display());
            }
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn out_dir(&self) -> PathBuf {
        util::expand(self.out.as_deref().unwrap_or("~/sleepytoken"))
    }

    pub fn days(&self) -> u32 {
        self.days.unwrap_or(21)
    }

    /// Whether a note file is left out by `sources.exclude`.
    pub fn excluded(&self, path: &Path) -> bool {
        let p = path.to_string_lossy();
        match &self.sources.exclude {
            Some(list) => list.iter().any(|x| !x.is_empty() && p.contains(x.as_str())),
            None => p.contains("/templates/"),
        }
    }

    pub fn source_on(&self, name: &str) -> bool {
        if self.sources.skip.iter().any(|s| s == name) {
            return false;
        }
        match &self.sources.only {
            Some(only) => only.iter().any(|s| s == name),
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_config() {
        let cfg: Config = toml::from_str(
            r#"
wake = "07:30"
max_tasks = 4
notify_url = "https://ntfy.sh/my-sleepytoken"
[sources]
only = ["markdown"]
markdown = ["~/notes"]
[agents.claude]
enabled = false
[agents.mine]
command = ["my-agent", "--prompt", "{prompt}"]
limit_patterns = ["out of juice"]
reserve_percent = 20
"#,
        )
        .unwrap();
        assert_eq!(cfg.wake.as_deref(), Some("07:30"));
        assert_eq!(
            cfg.notify_url.as_deref(),
            Some("https://ntfy.sh/my-sleepytoken")
        );
        assert!(cfg.source_on("markdown"));
        assert!(!cfg.source_on("claude"));
        assert_eq!(cfg.agents["claude"].enabled, Some(false));
        assert_eq!(cfg.agents["mine"].command.as_ref().unwrap()[0], "my-agent");
        assert_eq!(cfg.agents["mine"].reserve_percent, Some(20.0));
    }
}
