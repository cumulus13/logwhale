//! Line sanitizing, compose prefix handling and format detection.
use crate::config::FormatCfg;
use crate::filter::glob_regex;
use crate::model::{Entry, Level};
use crate::source::Event;
use anyhow::{anyhow, Context, Result};
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::LazyLock;

const MAX_LINE: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixMode {
    Auto,
    Compose,
    None,
}

/// Remove ANSI escape sequences and control characters. Log content is untrusted,
/// so nothing that could drive the terminal may survive.
pub fn sanitize(s: &str) -> String {
    let s = s.trim_end_matches(['\r', '\n']);
    // Progress bars rewrite the line with '\r': keep the final state.
    let s = s.rsplit('\r').next().unwrap_or(s);
    let mut out = String::with_capacity(s.len().min(MAX_LINE));
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if out.len() >= MAX_LINE {
            out.push('…');
            break;
        }
        match c {
            '\x1b' => match it.next() {
                Some('[') => {
                    for c in it.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = it.next() {
                        if c == '\x07' || (c == '\x1b' && it.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            // Bidirectional overrides can visually reorder text.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c => out.push(c),
        }
    }
    out
}

macro_rules! re {
    ($name:ident, $p:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($p).expect("static regex"));
    };
}
re!(PREFIX, r"^([A-Za-z0-9][\w.-]*)\s+\| ?(.*)$");
re!(REPLICA, r"^(.+?)[-_]\d+$");
re!(
    DOCKER_TS,
    r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:?\d\d))\s?(.*)$"
);
re!(
    ACCESS,
    r#"^(?P<ip>[\da-fA-F.:]+) (?P<ident>\S+) (?P<user>\S+) \[(?P<time>[^\]]+)\] "(?P<method>[A-Z]+) (?P<path>\S+)(?: (?P<proto>[^"]*))?" (?P<status>\d{3}) (?P<bytes>\d+|-)(?: "(?P<referer>[^"]*)" "(?P<agent>[^"]*)")?"#
);
re!(
    NGINX_ERR,
    r"^(?P<time>\d{4}/\d\d/\d\d \d\d:\d\d:\d\d) \[(?P<level>\w+)\] (?P<pid>\d+)#\d+: (?P<msg>.*)$"
);
re!(
    POSTGRES,
    r"^(?P<time>\d{4}-\d\d-\d\d \d\d:\d\d:\d\d(?:\.\d+)? \w+) \[(?P<pid>\d+)\](?: \S+@\S+)? (?P<level>LOG|ERROR|WARNING|FATAL|PANIC|NOTICE|INFO|DETAIL|HINT|STATEMENT|DEBUG\d?):\s+(?P<msg>.*)$"
);
re!(
    REDIS,
    r"^(?P<pid>\d+):(?P<role>[XCSM]) (?P<time>\d\d \w{3} \d{4} \d\d:\d\d:\d\d\.\d+) (?P<mark>[.\-*#]) (?P<msg>.*)$"
);
re!(
    MYSQL,
    r"^(?P<time>\d{4}-\d\d-\d\dT[\d:.]+Z?) (?P<thread>\d+) \[(?P<level>\w+)\] (?P<msg>.*)$"
);
re!(
    SYSLOG,
    r"^(?:<(?P<pri>\d{1,3})>)?(?P<time>[A-Z][a-z]{2} [ \d]\d \d\d:\d\d:\d\d) (?P<host>\S+) (?P<proc>[\w./-]+)(?:\[(?P<pid>\d+)\])?: (?P<msg>.*)$"
);
re!(
    PY_DEFAULT,
    r"^(?P<level>DEBUG|INFO|WARNING|ERROR|CRITICAL):(?P<logger>[\w.]*):(?P<msg>.*)$"
);
re!(
    APP,
    r"^(?P<time>\d{4}-\d\d-\d\d[ T]\d\d:\d\d:\d\d(?:[.,]\d+)?(?:Z|[+-]\d\d:?\d\d)?)\s+(?:-\s+)?(?:\[[^\]]*\]\s+)?\[?(?P<level>TRACE|DEBUG|INFO|NOTICE|WARN|WARNING|ERROR|FATAL|CRITICAL)\]?\s*(?:-\s+)?(?P<msg>.*)$"
);
re!(LOGFMT, r#"([A-Za-z_][\w.\-]*)=("(?:\\.|[^"\\])*"|[^\s"]*)"#);
re!(
    KEYWORD,
    r"\b(TRACE|DEBUG|INFO|NOTICE|WARN|WARNING|ERROR|FATAL|CRITICAL|PANIC)\b|(?i:\[(trace|debug|info|notice|warn|warning|error|fatal|crit)\])|(?i:^\s*(error|warn|warning|fatal|panic|debug|info):)"
);
re!(
    CONTINUATION,
    r"^(\s+\S|at |Caused by|Traceback |\.\.\. \d+|During handling|The above exception|goroutine \d+)"
);
re!(EXCEPTION, r"^[\w.]*(Error|Exception)\b:");

struct CustomFormat {
    name: String,
    service: Option<Regex>,
    regex: Regex,
    template: Option<String>,
    level: Option<Level>,
}

/// Turn `"{time:ts} [{level}] {module}: {msg}"` into an anchored regex.
pub fn pattern_to_regex(pattern: &str) -> Result<String> {
    let token = Regex::new(r"\{([A-Za-z_]\w*)(?::(\w+))?\}")?;
    let literal = |s: &str| {
        let spaces = Regex::new(r"\s+").expect("static regex");
        spaces
            .split(s)
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join(r"\s+")
    };
    let mut out = String::from("^");
    let mut last = 0;
    for c in token.captures_iter(pattern) {
        let whole = c.get(0).expect("match");
        out.push_str(&literal(&pattern[last..whole.start()]));
        let name = &c[1];
        let kind = c.get(2).map(|m| m.as_str()).unwrap_or(match name {
            "level" => "level",
            "msg" | "message" => "rest",
            _ => "any",
        });
        let body = match kind {
            "word" => r"\S+",
            "int" => r"-?\d+",
            "num" => r"-?\d+(?:\.\d+)?",
            "ts" => r"\d{4}[-/]\d\d[-/]\d\d[ T]\d\d:\d\d:\d\d(?:[.,]\d+)?(?:Z|[+-]\d\d:?\d\d)?",
            "level" => r"[A-Za-z]+",
            "ip" => r"[\da-fA-F.:]+",
            "rest" => r".*",
            "any" => r".*?",
            other => return Err(anyhow!("unknown placeholder type '{other}' in pattern")),
        };
        out.push_str(&format!("(?P<{name}>{body})"));
        last = whole.end();
    }
    out.push_str(&literal(&pattern[last..]));
    out.push('$');
    Ok(out)
}

pub struct Parser {
    prefix: PrefixMode,
    custom: Vec<CustomFormat>,
    last_level: HashMap<String, Level>,
    seq: u64,
}

impl Parser {
    pub fn new(prefix: PrefixMode, formats: &[FormatCfg]) -> Result<Self> {
        let custom = formats
            .iter()
            .map(|f| {
                let source = match (&f.regex, &f.pattern) {
                    (Some(r), None) => r.clone(),
                    (None, Some(p)) => pattern_to_regex(p)?,
                    _ => {
                        return Err(anyhow!(
                            "format '{}': set exactly one of regex/pattern",
                            f.name
                        ))
                    }
                };
                Ok(CustomFormat {
                    name: f.name.clone(),
                    service: f.service.as_deref().map(glob_regex).transpose()?,
                    regex: Regex::new(&source).with_context(|| format!("format '{}'", f.name))?,
                    template: f.template.clone(),
                    level: f.level.as_deref().and_then(Level::parse),
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            prefix,
            custom,
            last_level: HashMap::new(),
            seq: 0,
        })
    }

    /// Turn a source event into an entry. The flag says whether it is history
    /// (`None` when the source cannot tell).
    pub fn ingest(&mut self, event: Event) -> Option<(Entry, Option<bool>)> {
        match event {
            Event::Line(line) => Some((self.parse(&line), None)),
            Event::Record {
                container,
                service,
                time,
                text,
                backlog,
            } => Some((
                self.record(&container, &service, &time, &text),
                Some(backlog),
            )),
            Event::Marker {
                container,
                service,
                level,
                text,
                backlog,
            } => Some((
                self.marker(&container, &service, level, &text),
                Some(backlog),
            )),
            Event::Status(_) | Event::Closed => None,
        }
    }

    /// A line whose container and engine timestamp are known.
    pub fn record(&mut self, container: &str, service: &str, time: &str, text: &str) -> Entry {
        self.seq += 1;
        let body = sanitize(text);
        let container = sanitize(container);
        let mut e = Entry {
            seq: self.seq,
            raw: format!("{container}  | {body}"),
            container,
            service: sanitize(service),
            time: sanitize(time),
            ..Entry::default()
        };
        self.body(&mut e, &body, false);
        e
    }

    pub fn marker(&mut self, container: &str, service: &str, level: Level, text: &str) -> Entry {
        self.seq += 1;
        let text = sanitize(text);
        // A new run must not inherit the level of an old stack trace.
        self.last_level.remove(container);
        Entry {
            seq: self.seq,
            raw: format!("{container}  | {text}"),
            container: container.into(),
            service: service.into(),
            level: Some(level),
            message: text,
            format: "event".into(),
            ..Entry::default()
        }
    }

    pub fn parse(&mut self, line: &str) -> Entry {
        self.seq += 1;
        let raw = sanitize(line);
        let mut e = Entry {
            seq: self.seq,
            raw: raw.clone(),
            ..Entry::default()
        };
        let mut body: &str = &raw;
        if self.prefix != PrefixMode::None {
            if let Some(c) = PREFIX.captures(&raw) {
                let name = c.get(1).expect("group").as_str();
                // In auto mode require a replica-like name to avoid eating "a | b" text.
                if self.prefix == PrefixMode::Compose || REPLICA.is_match(name) {
                    e.container = name.to_string();
                    e.service = REPLICA
                        .captures(name)
                        .map_or(name, |r| r.get(1).expect("group").as_str())
                        .to_string();
                    body = c.get(2).expect("group").as_str();
                }
            }
        }
        self.body(&mut e, body, true);
        e
    }

    /// Detect the format. A leading RFC 3339 stamp may belong to the application,
    /// so it is only split off when the line as a whole is not recognized.
    fn body(&mut self, e: &mut Entry, body: &str, may_strip_time: bool) {
        e.message = body.to_string();
        e.format = "plain".into();
        if !self.apply_custom(e, body) {
            apply_builtin(e, body);
        }
        let mut body = body;
        if may_strip_time && e.format == "plain" {
            if let Some(c) = DOCKER_TS.captures(body) {
                e.time = c[1].to_string();
                body = c.get(2).expect("group").as_str();
                e.message = body.to_string();
                e.level = None;
                if !self.apply_custom(e, body) {
                    apply_builtin(e, body);
                }
            }
        }
        self.inherit_level(e, body);
    }

    fn inherit_level(&mut self, e: &mut Entry, body: &str) {
        let key = e.container.clone();
        if e.format == "plain" && (CONTINUATION.is_match(body) || EXCEPTION.is_match(body)) {
            if let Some(&prev) = self.last_level.get(&key) {
                if prev >= Level::Warn || CONTINUATION.is_match(body) {
                    e.level = Some(prev);
                    e.continuation = true;
                }
            }
            if !e.continuation && EXCEPTION.is_match(body) {
                e.level = Some(Level::Error);
            }
        }
        if let Some(l) = e.level {
            self.last_level.insert(key, l);
        } else if !e.continuation {
            self.last_level.remove(&key);
        }
    }

    fn apply_custom(&self, e: &mut Entry, body: &str) -> bool {
        for f in &self.custom {
            if f.service
                .as_ref()
                .is_some_and(|s| !s.is_match(&e.service) && !s.is_match(&e.container))
            {
                continue;
            }
            let Some(c) = f.regex.captures(body) else {
                continue;
            };
            for name in f.regex.capture_names().flatten() {
                let Some(m) = c.name(name) else { continue };
                put(e, name, m.as_str());
            }
            e.format = f.name.clone();
            if e.level.is_none() {
                e.level = f.level.or_else(|| status_level(e));
            }
            if let Some(t) = &f.template {
                e.message = expand(t, e);
            }
            return true;
        }
        false
    }
}

/// Replace `{field}` with the entry's value.
pub fn expand(template: &str, e: &Entry) -> String {
    re!(VAR, r"\{([A-Za-z_][\w.]*)\}");
    VAR.replace_all(template, |c: &regex::Captures| {
        e.field(&c[1]).unwrap_or("").to_string()
    })
    .into_owned()
}

fn put(e: &mut Entry, name: &str, value: &str) {
    match name {
        "time" => e.time = value.to_string(),
        "level" => {
            e.level = Level::parse(value);
            if e.level.is_none() {
                e.fields.push((name.into(), value.into()));
            }
        }
        "msg" | "message" => e.message = value.to_string(),
        _ => e.fields.push((name.into(), value.into())),
    }
}

fn status_level(e: &Entry) -> Option<Level> {
    let code: u16 = e.field("status")?.parse().ok()?;
    Some(match code {
        500.. => Level::Error,
        400..=499 => Level::Warn,
        _ => Level::Info,
    })
}

fn apply_builtin(e: &mut Entry, body: &str) {
    if body.starts_with('{') && apply_json(e, body) {
        return;
    }
    let table: [(&str, &Regex); 8] = [
        ("access", &ACCESS),
        ("nginx-error", &NGINX_ERR),
        ("postgres", &POSTGRES),
        ("redis", &REDIS),
        ("mysql", &MYSQL),
        ("syslog", &SYSLOG),
        ("python", &PY_DEFAULT),
        ("app", &APP),
    ];
    for (name, regex) in table {
        let Some(c) = regex.captures(body) else {
            continue;
        };
        for group in regex.capture_names().flatten() {
            if let Some(m) = c.name(group) {
                put(e, group, m.as_str());
            }
        }
        e.format = name.into();
        match name {
            "access" => {
                e.level = status_level(e);
                let f = |k| e.field(k).unwrap_or("-").to_string();
                e.message = format!(
                    "{} {} → {} ({} B) {}",
                    f("method"),
                    f("path"),
                    f("status"),
                    f("bytes"),
                    f("ip")
                );
            }
            "redis" => {
                e.level = Some(match e.field("mark") {
                    Some("#") => Level::Warn,
                    Some(".") => Level::Debug,
                    _ => Level::Info,
                });
            }
            "syslog" => {
                // PRI severity is the low three bits.
                e.level = e
                    .field("pri")
                    .and_then(|p| p.parse::<u16>().ok())
                    .map(|p| match p % 8 {
                        0..=2 => Level::Fatal,
                        3 => Level::Error,
                        4 => Level::Warn,
                        5 => Level::Notice,
                        6 => Level::Info,
                        _ => Level::Debug,
                    });
                if e.level.is_none() {
                    e.level = keyword_level(&e.message);
                }
            }
            _ => {}
        }
        return;
    }
    let pairs: Vec<(String, String)> = LOGFMT
        .captures_iter(body)
        .map(|c| {
            (
                c[1].to_string(),
                c[2].trim_matches('"').replace("\\\"", "\""),
            )
        })
        .collect();
    let known = pairs
        .iter()
        .any(|(k, _)| matches!(k.as_str(), "level" | "lvl" | "msg"));
    if pairs.len() >= 2 && known {
        e.format = "logfmt".into();
        for (k, v) in pairs {
            match k.as_str() {
                "level" | "lvl" => e.level = Level::parse(&v),
                "msg" | "message" => e.message = v,
                "time" | "ts" => e.time = v,
                _ => e.fields.push((k, v)),
            }
        }
        return;
    }
    e.level = keyword_level(body);
}

fn keyword_level(body: &str) -> Option<Level> {
    let head: String = body.chars().take(160).collect();
    let c = KEYWORD.captures(&head)?;
    c.iter()
        .skip(1)
        .flatten()
        .next()
        .and_then(|m| Level::parse(m.as_str()))
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => sanitize(s),
        other => other.to_string(),
    }
}

fn apply_json(e: &mut Entry, body: &str) -> bool {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    e.format = "json".into();
    for (k, v) in &map {
        let key = sanitize(k);
        match k.as_str() {
            "level" | "lvl" | "severity" | "log.level" | "s" => {
                // Bunyan/pino use numbers, MongoDB uses single letters.
                e.level = Level::parse(&scalar(v));
                if e.level.is_none() {
                    e.fields.push((key, scalar(v)));
                }
            }
            "msg" | "message" | "event" => e.message = scalar(v),
            "time" | "ts" | "timestamp" | "@timestamp" => e.time = scalar(v),
            "t" if v.get("$date").is_some() => e.time = scalar(&v["$date"]),
            _ => e.fields.push((key, scalar(v))),
        }
    }
    if e.level.is_none() {
        e.level = status_level(e);
    }
    if e.message == body && !e.fields.is_empty() {
        e.message = e
            .fields
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
    }
    true
}
