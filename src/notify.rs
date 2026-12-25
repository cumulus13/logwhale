//! Filtered, rate-limited notifications delivered on worker threads.
use crate::config::NotifyCfg;
use crate::filter::Filter;
use crate::model::{Entry, Level};
use crate::parser::expand;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KINDS: [&str; 9] = [
    "gntp", "ntfy", "telegram", "webhook", "discord", "slack", "gotify", "command", "bell",
];

#[derive(Debug, Clone)]
pub struct Message {
    pub title: String,
    pub body: String,
    pub service: String,
    pub level: String,
    pub raw: String,
    pub fields: Vec<(String, String)>,
}

#[derive(Default)]
pub struct Stats {
    pub sent: AtomicU64,
    pub failed: AtomicU64,
    pub dropped: AtomicU64,
    pub last_error: Mutex<Option<String>>,
}

/// Cooldown, threshold and rate limit state for one target.
pub struct Gate {
    cooldown: Duration,
    window: Duration,
    threshold: usize,
    per_minute: usize,
    hits: VecDeque<Instant>,
    sent: VecDeque<Instant>,
    seen: HashMap<String, Instant>,
}

impl Gate {
    pub fn new(c: &NotifyCfg) -> Self {
        Self {
            cooldown: Duration::from_secs(c.cooldown_secs),
            window: Duration::from_secs(c.window_secs),
            threshold: c.threshold.max(1),
            per_minute: c.max_per_minute,
            hits: VecDeque::new(),
            sent: VecDeque::new(),
            seen: HashMap::new(),
        }
    }

    pub fn allow(&mut self, fingerprint: &str, now: Instant) -> bool {
        if self.threshold > 1 {
            self.hits.push_back(now);
            while self
                .hits
                .front()
                .is_some_and(|t| now.duration_since(*t) > self.window)
            {
                self.hits.pop_front();
            }
            if self.hits.len() < self.threshold {
                return false;
            }
        }
        while self
            .sent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            self.sent.pop_front();
        }
        if self.sent.len() >= self.per_minute {
            return false;
        }
        if self
            .seen
            .get(fingerprint)
            .is_some_and(|t| now.duration_since(*t) < self.cooldown)
        {
            return false;
        }
        if self.seen.len() > 2048 {
            let cooldown = self.cooldown;
            self.seen.retain(|_, t| now.duration_since(*t) < cooldown);
        }
        self.seen.insert(fingerprint.to_string(), now);
        self.sent.push_back(now);
        self.hits.clear();
        true
    }
}

fn fingerprint(e: &Entry) -> String {
    let msg: String = e
        .message
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .take(200)
        .collect();
    format!("{}:{msg}", e.service)
}

struct Target {
    cfg: NotifyCfg,
    filter: Filter,
    gate: Gate,
    tx: SyncSender<Message>,
}

pub struct Notifier {
    targets: Vec<Target>,
    pub stats: Arc<Stats>,
    done: Receiver<()>,
}

fn validate(c: &NotifyCfg) -> Result<()> {
    if !KINDS.contains(&c.kind.as_str()) {
        bail!(
            "unknown type '{}' (expected one of {})",
            c.kind,
            KINDS.join(", ")
        );
    }
    let missing = match c.kind.as_str() {
        "ntfy" | "webhook" | "discord" | "slack" | "gotify" if c.url.is_empty() => "url",
        "gotify" if c.token.is_empty() => "token",
        "telegram" if c.token.is_empty() || c.chat_id.is_empty() => "token/chat_id",
        "command" if c.command.is_empty() => "command",
        _ => return Ok(()),
    };
    bail!("missing {missing}")
}

impl Notifier {
    pub fn new(configs: &[NotifyCfg]) -> Result<Self> {
        let stats = Arc::new(Stats::default());
        let (done_tx, done) = mpsc::channel();
        let mut targets = Vec::new();
        for cfg in configs.iter().filter(|c| c.enabled) {
            let label = if cfg.name.is_empty() {
                cfg.kind.clone()
            } else {
                cfg.name.clone()
            };
            validate(cfg).with_context(|| format!("notify '{label}'"))?;
            let filter =
                Filter::parse(&cfg.when).with_context(|| format!("notify '{label}': when"))?;
            let (tx, rx) = mpsc::sync_channel::<Message>(64);
            let (worker_cfg, worker_stats, worker_done) =
                (cfg.clone(), stats.clone(), done_tx.clone());
            std::thread::spawn(move || {
                let mut sender = Sender::new(worker_cfg);
                for msg in rx {
                    match sender.send(&msg) {
                        Ok(()) => {
                            worker_stats.sent.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            worker_stats.failed.fetch_add(1, Ordering::Relaxed);
                            let text = sender.redact(&format!("{label}: {e:#}"));
                            if let Ok(mut last) = worker_stats.last_error.lock() {
                                *last = Some(text);
                            }
                        }
                    }
                }
                drop(worker_done);
            });
            targets.push(Target {
                cfg: cfg.clone(),
                filter,
                gate: Gate::new(cfg),
                tx,
            });
        }
        Ok(Self {
            targets,
            stats,
            done,
        })
    }

    pub fn len(&self) -> usize {
        self.targets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    pub fn on_entry(&mut self, e: &Entry) {
        for t in &mut self.targets {
            // Stack trace lines belong to the alert already raised.
            if e.continuation
                || !t.filter.matches(e)
                || !t.gate.allow(&fingerprint(e), Instant::now())
            {
                continue;
            }
            let emoji = e.level.map_or("📋", Level::emoji);
            let render = |tpl: &str| {
                expand(&tpl.replace("{emoji}", emoji), e)
                    .chars()
                    .take(1000)
                    .collect()
            };
            let msg = Message {
                title: render(&t.cfg.title),
                body: render(&t.cfg.message),
                service: e.service.clone(),
                level: e.level.map_or("", Level::name).to_string(),
                raw: e.raw.chars().take(4000).collect(),
                fields: e.fields.clone(),
            };
            if t.tx.try_send(msg).is_err() {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn last_error(&self) -> Option<String> {
        self.stats.last_error.lock().ok().and_then(|g| g.clone())
    }

    /// Flush queued messages, waiting at most `timeout`.
    pub fn shutdown(&mut self, timeout: Duration) {
        self.targets.clear();
        // Returns once every worker has dropped its sender, or on timeout.
        let _ = self.done.recv_timeout(timeout);
    }
}

struct Sender {
    cfg: NotifyCfg,
    agent: ureq::Agent,
    gntp: Option<gntp::GntpClient>,
}

impl Sender {
    fn new(cfg: NotifyCfg) -> Self {
        // Use `ring`: the default provider needs extra C tooling on several release targets.
        // Deprecated upstream for lacking post-quantum key exchange; kept deliberately.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        #[allow(unused_mut)]
        let mut config =
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10)));
        #[cfg(not(target_os = "android"))]
        {
            let tls = ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build();
            config = config.tls_config(tls);
        }
        let agent = config.build().into();
        Self {
            cfg,
            agent,
            gntp: None,
        }
    }

    /// Never show tokens or secret URLs in error messages.
    fn redact(&self, s: &str) -> String {
        let mut out = s.to_string();
        for secret in [&self.cfg.token, &self.cfg.url] {
            if !secret.is_empty() {
                out = out.replace(secret.as_str(), "***");
            }
        }
        out
    }

    fn post(&self, url: &str, body: Value) -> Result<()> {
        let mut req = self
            .agent
            .post(url)
            .header("Content-Type", "application/json");
        for (k, v) in &self.cfg.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if self.cfg.kind == "gotify" {
            req = req.header("X-Gotify-Key", self.cfg.token.as_str());
        }
        req.send(body.to_string().as_str())?;
        Ok(())
    }

    fn send(&mut self, m: &Message) -> Result<()> {
        let c = &self.cfg;
        let text = format!("{}\n{}", m.title, m.body);
        match c.kind.as_str() {
            "gntp" => self.send_gntp(m),
            "ntfy" => {
                let (server, topic) = c
                    .url
                    .trim_end_matches('/')
                    .rsplit_once('/')
                    .context("ntfy url needs a topic")?;
                let priority = (i16::from(c.priority) + 3).clamp(1, 5);
                self.post(server, json!({"topic": topic, "title": m.title, "message": m.body, "priority": priority}))
            }
            "telegram" => {
                let url = format!("https://api.telegram.org/bot{}/sendMessage", c.token);
                self.post(&url, json!({"chat_id": c.chat_id, "text": text}))
            }
            "webhook" => {
                let fields: serde_json::Map<_, _> = m
                    .fields
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect();
                self.post(
                    &c.url,
                    json!({"title": m.title, "message": m.body, "service": m.service,
                    "level": m.level, "raw": m.raw, "fields": fields}),
                )
            }
            "discord" => {
                let content: String = text.chars().take(1900).collect();
                // Log text must not be able to ping @everyone.
                self.post(
                    &c.url,
                    json!({"content": content, "allowed_mentions": {"parse": []}}),
                )
            }
            "slack" => {
                let safe = text
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                self.post(&c.url, json!({"text": safe}))
            }
            "gotify" => {
                let url = format!("{}/message", c.url.trim_end_matches('/'));
                self.post(&url, json!({"title": m.title, "message": m.body, "priority": i16::from(c.priority) + 5}))
            }
            "command" => {
                let status = std::process::Command::new(&c.command[0])
                    .args(&c.command[1..])
                    .env("LOGWHALE_TITLE", &m.title)
                    .env("LOGWHALE_MESSAGE", &m.body)
                    .env("LOGWHALE_SERVICE", &m.service)
                    .env("LOGWHALE_LEVEL", &m.level)
                    .env("LOGWHALE_RAW", &m.raw)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()?;
                if !status.success() {
                    bail!("command exited with {status}");
                }
                Ok(())
            }
            "bell" => {
                eprint!("\x07");
                Ok(())
            }
            other => Err(anyhow!("unknown type {other}")),
        }
    }

    fn send_gntp(&mut self, m: &Message) -> Result<()> {
        // Header values must stay on one line or they would break the protocol.
        let one_line = |s: &str| s.replace(['\r', '\n'], " ");
        if self.gntp.is_none() {
            let mut client = gntp::GntpClient::new("logwhale")
                .with_host(&self.cfg.host)
                .with_port(self.cfg.port);
            client
                .register(vec![
                    gntp::NotificationType::new("log").with_display_name("Log alert")
                ])
                .map_err(|e| anyhow!("register: {e}"))?;
            self.gntp = Some(client);
        }
        let client = self.gntp.as_ref().context("gntp client")?;
        let options = gntp::NotifyOptions::new().with_priority(self.cfg.priority.clamp(-2, 2));
        if let Err(e) =
            client.notify_with_options("log", &one_line(&m.title), &one_line(&m.body), options)
        {
            self.gntp = None; // Re-register next time (the Growl server may have restarted).
            bail!("notify: {e}");
        }
        Ok(())
    }
}

/// Build a target from a `--notify` spec such as `ntfy:https://ntfy.sh/topic`.
pub fn from_spec(spec: &str, when: Option<&str>) -> Result<NotifyCfg> {
    let (kind, rest) = spec.split_once(':').unwrap_or((spec, ""));
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let mut c = NotifyCfg {
        kind: kind.to_string(),
        name: kind.to_string(),
        ..NotifyCfg::default()
    };
    match kind {
        "gntp" if !rest.is_empty() => match rest.rsplit_once(':') {
            Some((h, p)) => {
                c.host = h.to_string();
                c.port = p.parse().context("gntp port")?;
            }
            None => c.host = rest.to_string(),
        },
        "telegram" => {
            c.token = env("TELEGRAM_BOT_TOKEN");
            c.chat_id = env("TELEGRAM_CHAT_ID");
        }
        "command" => c.command = rest.split_whitespace().map(String::from).collect(),
        "gotify" => {
            c.url = rest.to_string();
            c.token = env("GOTIFY_TOKEN");
        }
        _ => c.url = rest.to_string(),
    }
    if let Some(w) = when {
        c.when = w.to_string();
    }
    validate(&c).with_context(|| format!("--notify {kind}"))?;
    Ok(c)
}

/// Send one test message through every configured target.
pub fn test(configs: &[NotifyCfg]) -> Result<usize> {
    let mut failures = 0;
    for c in configs.iter().filter(|c| c.enabled) {
        validate(c).with_context(|| format!("notify '{}'", c.name))?;
        let mut sender = Sender::new(c.clone());
        let msg = Message {
            title: "🐳 logwhale test".into(),
            body: "Notifications work".into(),
            service: "test".into(),
            level: "info".into(),
            raw: "test".into(),
            fields: Vec::new(),
        };
        match sender.send(&msg) {
            Ok(()) => println!("✅ {} ({})", c.name, c.kind),
            Err(e) => {
                failures += 1;
                println!(
                    "❌ {} ({}): {}",
                    c.name,
                    c.kind,
                    sender.redact(&format!("{e:#}"))
                );
            }
        }
    }
    Ok(failures)
}
