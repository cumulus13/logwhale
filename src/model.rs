//! Core data types.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Notice,
    Warn,
    Error,
    Fatal,
}

impl Level {
    /// Accepts the common spellings, including syslog and MongoDB short codes.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "trace" | "trc" | "verbose" | "10" => Self::Trace,
            "debug" | "dbg" | "d" | "d1" | "d2" | "20" => Self::Debug,
            "info" | "inf" | "i" | "information" | "log" | "30" => Self::Info,
            "notice" => Self::Notice,
            "warn" | "warning" | "wrn" | "w" | "40" => Self::Warn,
            "error" | "err" | "e" | "severe" | "50" => Self::Error,
            "fatal" | "f" | "crit" | "critical" | "panic" | "alert" | "emerg" | "60" => Self::Fatal,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Notice => "notice",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Fatal => "fatal",
        }
    }

    pub fn emoji(self) -> &'static str {
        match self {
            Self::Trace => "🔬",
            Self::Debug => "🐛",
            Self::Info => "🟢",
            Self::Notice => "🔵",
            Self::Warn => "🟡",
            Self::Error => "🔴",
            Self::Fatal => "💀",
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::Trace => "TRC",
            Self::Debug => "DBG",
            Self::Info => "INF",
            Self::Notice => "NTC",
            Self::Warn => "WRN",
            Self::Error => "ERR",
            Self::Fatal => "FTL",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Entry {
    /// Monotonic line number, starting at 1.
    pub seq: u64,
    /// Sanitized original line (ANSI and control characters removed).
    pub raw: String,
    /// Container name from the compose prefix, e.g. `web-1`.
    pub container: String,
    /// Service name, e.g. `web`.
    pub service: String,
    pub time: String,
    pub level: Option<Level>,
    pub message: String,
    pub fields: Vec<(String, String)>,
    pub format: String,
    pub continuation: bool,
}

impl Entry {
    pub fn field(&self, key: &str) -> Option<&str> {
        match key.to_ascii_lowercase().as_str() {
            "service" | "svc" => Some(&self.service),
            "container" => Some(&self.container),
            "msg" | "message" => Some(&self.message),
            "raw" | "line" => Some(&self.raw),
            "time" | "ts" => Some(&self.time),
            "level" | "lvl" => self.level.map(Level::name),
            "format" => Some(&self.format),
            k => self
                .fields
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(k))
                .map(|(_, v)| v.as_str()),
        }
    }
}
