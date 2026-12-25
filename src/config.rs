//! TOML configuration.
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub format: Vec<FormatCfg>,
    pub highlight: Vec<HighlightCfg>,
    pub notify: Vec<NotifyCfg>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    pub buffer: usize,
    pub emoji: bool,
    pub wrap: bool,
    /// Lines received in the first N seconds are history and do not notify.
    pub notify_grace_secs: u64,
}

impl Default for General {
    fn default() -> Self {
        Self {
            buffer: 100_000,
            emoji: true,
            wrap: false,
            notify_grace_secs: 2,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormatCfg {
    pub name: String,
    pub service: Option<String>,
    pub pattern: Option<String>,
    pub regex: Option<String>,
    pub template: Option<String>,
    pub level: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HighlightCfg {
    pub pattern: String,
    pub color: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotifyCfg {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub enabled: bool,
    pub when: String,
    pub title: String,
    pub message: String,
    pub cooldown_secs: u64,
    pub max_per_minute: usize,
    pub threshold: usize,
    pub window_secs: u64,
    pub url: String,
    pub host: String,
    pub port: u16,
    pub token: String,
    pub chat_id: String,
    pub priority: i8,
    pub command: Vec<String>,
    pub headers: BTreeMap<String, String>,
}

impl Default for NotifyCfg {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: String::new(),
            enabled: true,
            when: "level>=error".into(),
            title: "{emoji} {service}: {level}".into(),
            message: "{msg}".into(),
            cooldown_secs: 30,
            max_per_minute: 20,
            threshold: 1,
            window_secs: 60,
            url: String::new(),
            host: "localhost".into(),
            port: 23053,
            token: String::new(),
            chat_id: String::new(),
            priority: 0,
            command: Vec::new(),
            headers: BTreeMap::new(),
        }
    }
}

/// Expand `${NAME}` from the environment (used for secrets).
pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start + 2..].find('}') else {
            break;
        };
        out.push_str(&rest[..start]);
        out.push_str(&std::env::var(&rest[start + 2..start + 2 + len]).unwrap_or_default());
        rest = &rest[start + 3 + len..];
    }
    out.push_str(rest);
    out
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let mut c: Config = toml::from_str(text)?;
        for n in &mut c.notify {
            for s in [&mut n.url, &mut n.host, &mut n.token, &mut n.chat_id] {
                *s = expand_env(s);
            }
            for v in n.headers.values_mut() {
                *v = expand_env(v);
            }
        }
        Ok(c)
    }

    pub fn user_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("logwhale").join("config.toml"))
    }

    /// Load the configuration. A `./logwhale.toml` found automatically belongs to
    /// whoever wrote the repository, so its `[[notify]]` entries (which can run
    /// commands and send environment secrets) are dropped unless `trust_local`.
    /// Returns the config and a warning to show, if any.
    pub fn load(explicit: Option<&Path>, trust_local: bool) -> Result<(Self, Option<String>)> {
        let read = |p: &Path| -> Result<Self> {
            let text = std::fs::read_to_string(p)
                .with_context(|| format!("cannot read {}", p.display()))?;
            Self::parse(&text).with_context(|| format!("invalid config {}", p.display()))
        };
        if let Some(p) = explicit {
            return Ok((read(p)?, None));
        }
        let mut base = match Self::user_path().filter(|p| p.is_file()) {
            Some(p) => read(&p)?,
            None => Self::default(),
        };
        let local = Path::new("logwhale.toml");
        let mut warning = None;
        if local.is_file() {
            let mut c = read(local)?;
            if trust_local {
                base.notify.append(&mut c.notify);
            } else if !c.notify.is_empty() {
                warning =
                    Some("ignored [[notify]] in ./logwhale.toml (use --trust-local)".to_string());
            }
            // A project [general] table overrides the user's.
            let text = std::fs::read_to_string(local)?;
            if toml::from_str::<toml::Table>(&text).is_ok_and(|t| t.contains_key("general")) {
                base.general = c.general.clone();
            }
            // Project formats take priority over user formats.
            c.format.append(&mut base.format);
            base.format = c.format;
            base.highlight.append(&mut c.highlight);
        }
        Ok((base, warning))
    }
}

pub const SAMPLE: &str = include_str!("../config.example.toml");
