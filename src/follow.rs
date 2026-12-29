//! Self-managed following.
//!
//! `docker compose logs -f` returns when no container is active and does not
//! reliably re-attach after a restart; `docker logs -f` ends when its container
//! stops. So we poll the container list and keep one `docker logs -f -t` stream
//! per container, resuming from the last timestamp seen.

use crate::model::Level;
use crate::source::Event;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(1);
const FORMAT: &str = concat!(
    "{{.Id}}|{{.Name}}|{{.State.Running}}|{{.State.ExitCode}}|{{.State.StartedAt}}|",
    r#"{{index .Config.Labels "com.docker.compose.project"}}|"#,
    r#"{{index .Config.Labels "com.docker.compose.service"}}|"#,
    r#"{{index .Config.Labels "com.docker.compose.container-number"}}|"#,
    r#"{{index .Config.Labels "com.docker.compose.oneoff"}}"#
);

/// Nanoseconds since the Unix epoch of an RFC 3339 timestamp.
pub fn stamp(s: &str) -> Option<i128> {
    let b = s.as_bytes();
    if b.len() < 20 || !s.is_ascii() || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let n = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, sec) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let mut rest = &s[19..];
    let mut nanos = 0i64;
    if let Some(frac) = rest.strip_prefix('.') {
        let len = frac.bytes().take_while(u8::is_ascii_digit).count();
        nanos = format!("{:0<9}", &frac[..len.min(9)]).parse().ok()?;
        rest = &frac[len..];
    }
    let offset = match rest.as_bytes() {
        [b'Z'] => 0,
        [sign @ (b'+' | b'-'), ..] if rest.len() == 6 => {
            let v = rest[1..3].parse::<i64>().ok()? * 3600 + rest[4..6].parse::<i64>().ok()? * 60;
            if *sign == b'+' {
                v
            } else {
                -v
            }
        }
        _ => return None,
    };
    // Days from civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec - offset;
    Some(i128::from(secs) * 1_000_000_000 + i128::from(nanos))
}

/// Options found after the `logs` word.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct LogsArgs {
    pub follow: bool,
    pub timestamps: bool,
    pub no_prefix: bool,
    pub no_color: bool,
    pub tail: Option<String>,
    pub since: Option<String>,
    pub index: Option<String>,
    pub targets: Vec<String>,
    /// An option that the follower cannot reproduce.
    pub unsupported: Option<String>,
}

pub fn parse_logs_args(args: &[String]) -> LogsArgs {
    let mut a = LogsArgs::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--" {
            a.targets.extend(it.by_ref().cloned());
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v.to_string())));
            let on = inline.as_deref() != Some("false");
            let mut value = || inline.clone().or_else(|| it.next().cloned());
            match name {
                "follow" => a.follow = on,
                "timestamps" => a.timestamps = on,
                "no-log-prefix" => a.no_prefix = on,
                "no-color" => a.no_color = on,
                "tail" => a.tail = value(),
                "since" => a.since = value(),
                "index" => a.index = value(),
                _ => a.unsupported = Some(arg.clone()),
            }
        } else if arg.len() > 1 && arg.starts_with('-') {
            for (i, c) in arg.char_indices().skip(1) {
                match c {
                    'f' => a.follow = true,
                    't' => a.timestamps = true,
                    'n' => {
                        let attached = arg[i + 1..].trim_start_matches('=');
                        a.tail = if attached.is_empty() {
                            it.next().cloned()
                        } else {
                            Some(attached.to_string())
                        };
                        break;
                    }
                    _ => {
                        a.unsupported = Some(arg.clone());
                        break;
                    }
                }
            }
        } else {
            a.targets.push(arg.clone());
        }
    }
    a
}

#[derive(Debug, Clone, PartialEq)]
pub enum Targets {
    /// Command prefix up to (not including) `logs`, e.g. `docker compose -p x`.
    Compose(Vec<String>),
    /// Containers named on a `docker logs` command line.
    Named,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Command that runs the engine, e.g. `sudo docker --context prod`.
    pub engine: Vec<String>,
    pub targets: Targets,
    pub logs: LogsArgs,
}

fn stem(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// Position of the next subcommand word, skipping options and their values.
fn subcommand(argv: &[String], from: usize, valued: &[&str]) -> Option<usize> {
    let mut i = from;
    while i < argv.len() {
        if !argv[i].starts_with('-') {
            return Some(i);
        }
        i += if valued.contains(&argv[i].as_str()) {
            2
        } else {
            1
        };
    }
    None
}

const ENGINE_VALUED: [&str; 8] = [
    "-H",
    "--host",
    "-c",
    "--context",
    "--config",
    "-l",
    "--log-level",
    "--url",
];
pub const COMPOSE_VALUED: [&str; 11] = [
    "-f",
    "--file",
    "-p",
    "--project-name",
    "--profile",
    "--env-file",
    "--project-directory",
    "--ansi",
    "--parallel",
    "--progress",
    "-H",
];

/// Describe how to follow a `logs` command. `None` if it is not docker/podman.
pub fn plan(argv: &[String]) -> Option<Plan> {
    let start = usize::from(argv.first().is_some_and(|a| stem(a) == "sudo"));
    let program = stem(argv.get(start)?);
    let (engine, compose_at) = match program {
        "docker-compose" => {
            let mut e = argv[..start].to_vec();
            e.push("docker".into());
            (e, start)
        }
        "docker" | "podman" => {
            let sub = subcommand(argv, start + 1, &ENGINE_VALUED)?;
            let engine = argv[..sub].to_vec();
            match argv[sub].as_str() {
                "compose" => (engine, sub),
                word => {
                    let at = match word {
                        "logs" => sub,
                        "container" if argv.get(sub + 1).is_some_and(|a| a == "logs") => sub + 1,
                        _ => return None,
                    };
                    let logs = parse_logs_args(&argv[at + 1..]);
                    return (!logs.targets.is_empty()).then_some(Plan {
                        engine,
                        targets: Targets::Named,
                        logs,
                    });
                }
            }
        }
        _ => return None,
    };
    let logs_at = subcommand(argv, compose_at + 1, &COMPOSE_VALUED)?;
    if argv[logs_at] != "logs" || argv.iter().any(|a| a == "--dry-run") {
        return None;
    }
    Some(Plan {
        engine,
        targets: Targets::Compose(argv[..logs_at].to_vec()),
        logs: parse_logs_args(&argv[logs_at + 1..]),
    })
}

pub(crate) fn capture(argv: &[String], extra: &[&str]) -> Result<String, String> {
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .args(extra)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run '{}': {e}", argv[0]))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    // `inspect` fails when one of several containers vanished, but still prints the rest.
    if out.status.success() || !stdout.trim().is_empty() {
        Ok(stdout)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[derive(Debug, Clone)]
struct Info {
    id: String,
    name: String,
    service: String,
    number: String,
    running: bool,
    exit_code: String,
    started_at: String,
}

fn parse_info(line: &str) -> Option<Info> {
    let f: Vec<&str> = line
        .trim()
        .split('|')
        .map(|v| if v == "<no value>" { "" } else { v })
        .collect();
    let [id, name, running, exit_code, started_at, project, service, number, oneoff] = f[..] else {
        return None;
    };
    if oneoff == "True" {
        return None;
    }
    let name = name.trim_start_matches('/');
    let short = name
        .strip_prefix(project)
        .filter(|_| !project.is_empty())
        .and_then(|r| r.strip_prefix(['-', '_']))
        .unwrap_or(name);
    Some(Info {
        id: id.into(),
        name: short.into(),
        service: if service.is_empty() {
            name.into()
        } else {
            service.into()
        },
        number: number.into(),
        running: running == "true",
        exit_code: exit_code.into(),
        started_at: started_at.into(),
    })
}

impl Plan {
    /// Current containers. An empty list is a normal state, not an error.
    fn list(&self) -> Result<Vec<Info>, String> {
        let ids: Vec<String> = match &self.targets {
            Targets::Compose(prefix) => {
                let mut extra = vec!["ps", "-a", "-q"];
                extra.extend(self.logs.targets.iter().map(String::as_str));
                capture(prefix, &extra)?
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_hexdigit()))
                    .map(String::from)
                    .collect()
            }
            Targets::Named => self.logs.targets.clone(),
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut extra = vec!["inspect", "--type", "container", "--format", FORMAT];
        extra.extend(ids.iter().map(String::as_str));
        match capture(&self.engine, &extra) {
            Ok(out) => Ok(out
                .lines()
                .filter_map(parse_info)
                .filter(|i| self.logs.index.as_ref().is_none_or(|n| *n == i.number))
                .collect()),
            // Removed between listing and inspecting, or not (re)created yet.
            Err(e) if e.to_ascii_lowercase().contains("no such") => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    fn daemon_time(&self) -> Option<String> {
        let out = capture(&self.engine, &["info", "--format", "{{.SystemTime}}"]).ok()?;
        Some(out.trim().to_string()).filter(|t| stamp(t).is_some())
    }

    /// Fail fast on mistakes (no compose file, unknown service); a daemon that is
    /// merely down is waited for instead.
    pub fn preflight(&self) -> Result<(), String> {
        let check = match &self.targets {
            Targets::Compose(_) => self.list().map(drop),
            Targets::Named => {
                let mut extra = vec!["inspect", "--type", "container", "--format", "{{.Id}}"];
                extra.extend(self.logs.targets.iter().map(String::as_str));
                capture(&self.engine, &extra).map(drop)
            }
        };
        match check {
            Err(e) if !is_daemon_down(&e) => Err(e),
            _ => Ok(()),
        }
    }
}

pub fn is_daemon_down(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    !e.contains("permission denied")
        && [
            "cannot connect",
            "is the docker daemon running",
            "connection refused",
            "failed to connect",
            "unexpected eof",
        ]
        .iter()
        .any(|p| e.contains(p))
}

/// Newest timestamp seen on stdout and on stderr.
type Cursor = [Option<(i128, String)>; 2];

struct Stream {
    child: Child,
    readers: Arc<AtomicUsize>,
    lines: Arc<AtomicUsize>,
    cursor: Arc<Mutex<Cursor>>,
    since_floor: String,
}

impl Stream {
    fn done(&mut self) -> bool {
        self.readers.load(Ordering::SeqCst) == 0 && !matches!(self.child.try_wait(), Ok(None))
    }

    /// `--since` value that loses nothing on either output.
    fn resume_point(&self) -> (Cursor, String) {
        let cursor = self.cursor.lock().map(|c| c.clone()).unwrap_or_default();
        let since = cursor
            .iter()
            .flatten()
            .min()
            .map_or_else(|| self.since_floor.clone(), |c| c.1.clone());
        (cursor, since)
    }
}

struct Tracked {
    info: Info,
    stream: Stream,
    /// An exit still has to be announced once the stream is drained.
    alive: bool,
    failures: u32,
    retry_at: Instant,
}

/// State shared with [`Handle`] so that dropping it can stop every child.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    children: Mutex<HashMap<String, Tracked>>,
}

pub struct Handle(Arc<Shared>);

impl Drop for Handle {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::SeqCst);
        if let Ok(mut all) = self.0.children.lock() {
            for t in all.values_mut() {
                let _ = t.stream.child.kill();
                let _ = t.stream.child.wait();
            }
        }
    }
}

struct Attach<'a> {
    tail: Option<&'a str>,
    since: Option<&'a str>,
    /// Lines at or before these were already delivered.
    seen: Cursor,
    floor: String,
    backlog_until: Option<i128>,
}

/// Start `docker logs -f -t` for one container.
fn attach(plan: &Plan, tx: &SyncSender<Event>, info: &Info, a: Attach) -> std::io::Result<Stream> {
    let mut cmd = Command::new(&plan.engine[0]);
    cmd.args(&plan.engine[1..])
        .args(["logs", "--follow", "--timestamps"]);
    if let Some(t) = a.tail {
        cmd.args(["--tail", t]);
    }
    if let Some(s) = a.since {
        cmd.args(["--since", s]);
    }
    let mut child = cmd
        .arg(&info.id)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let readers = Arc::new(AtomicUsize::new(2));
    let lines = Arc::new(AtomicUsize::new(0));
    let cursor = Arc::new(Mutex::new(a.seen.clone()));
    let outputs: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|s| Box::new(s) as _),
        child.stderr.take().map(|s| Box::new(s) as _),
    ];
    for (side, output) in outputs.into_iter().enumerate() {
        let Some(output) = output else { continue };
        let (tx, cursor, readers, lines) =
            (tx.clone(), cursor.clone(), readers.clone(), lines.clone());
        let skip = a.seen[side].as_ref().map(|c| c.0);
        let backlog_until = a.backlog_until;
        let (container, service) = (info.name.clone(), info.service.clone());
        std::thread::spawn(move || {
            let mut reader = BufReader::new(output);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match (&mut reader).take(256 * 1024).read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end_matches(['\n', '\r']);
                let (time, text) = line.split_once(' ').unwrap_or((line, ""));
                let event = if let Some(at) = stamp(time) {
                    if skip.is_some_and(|s| at <= s) {
                        continue;
                    }
                    if let Ok(mut c) = cursor.lock() {
                        if c[side].as_ref().is_none_or(|old| at > old.0) {
                            c[side] = Some((at, time.to_string()));
                        }
                    }
                    lines.fetch_add(1, Ordering::SeqCst);
                    Event::Record {
                        container: container.clone(),
                        service: service.clone(),
                        time: time.to_string(),
                        text: text.to_string(),
                        backlog: backlog_until.is_some_and(|b| at <= b),
                    }
                } else {
                    // Not log output: a message from the engine itself.
                    Event::Marker {
                        container: container.clone(),
                        service: service.clone(),
                        level: Level::Warn,
                        text: line.to_string(),
                        backlog: false,
                    }
                };
                if tx.send(event).is_err() {
                    break;
                }
            }
            readers.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(Stream {
        child,
        readers,
        lines,
        cursor,
        since_floor: a.floor,
    })
}

fn marker(info: &Info, level: Level, text: String) -> Event {
    Event::Marker {
        container: info.name.clone(),
        service: info.service.clone(),
        level,
        text,
        backlog: false,
    }
}

fn supervise(plan: &Plan, tx: &SyncSender<Event>, shared: &Shared) {
    let mut first = true;
    let mut attach_time: Option<String> = None;
    let mut state = String::new();
    while !shared.stop.load(Ordering::SeqCst) {
        if attach_time.is_none() {
            attach_time = plan.daemon_time();
        }
        // Run engine commands without holding the lock.
        let listed = plan.list();
        let mut events = Vec::new();
        let next_state = match (&listed, &attach_time) {
            (Err(e), _) => format!(
                "⚠ docker unreachable, retrying: {}",
                e.lines().next().unwrap_or("")
            ),
            (_, None) => "⚠ waiting for the docker daemon".into(),
            (Ok(list), Some(_)) if list.is_empty() => "⏳ waiting for containers".into(),
            (Ok(list), Some(_)) => format!("🔗 {} container(s)", list.len()),
        };
        if let (Ok(list), Some(now)) = (listed, attach_time.clone()) {
            let Ok(mut all) = shared.children.lock() else {
                return;
            };
            if shared.stop.load(Ordering::SeqCst) {
                return;
            }
            for info in &list {
                let Some(t) = all.get_mut(&info.id) else {
                    // New container. Only those present at startup honor --tail/--since.
                    let mut a = Attach {
                        tail: None,
                        since: None,
                        seen: Cursor::default(),
                        floor: now.clone(),
                        backlog_until: None,
                    };
                    if first {
                        a.tail = plan.logs.tail.as_deref();
                        a.since = plan.logs.since.as_deref();
                        a.backlog_until = stamp(&now);
                    } else {
                        events.push(marker(
                            info,
                            Level::Notice,
                            "▶ container detected, attaching".into(),
                        ));
                    }
                    match attach(plan, tx, info, a) {
                        Ok(stream) => {
                            let alive = info.running || !first;
                            let tracked = Tracked {
                                info: info.clone(),
                                stream,
                                alive,
                                failures: 0,
                                retry_at: Instant::now(),
                            };
                            all.insert(info.id.clone(), tracked);
                        }
                        Err(e) => {
                            events.push(marker(info, Level::Warn, format!("cannot attach: {e}")))
                        }
                    }
                    continue;
                };
                if !t.stream.done() {
                    continue;
                }
                let restarted = info.started_at != t.info.started_at;
                if restarted {
                    events.push(marker(info, Level::Notice, "⟳ container restarted".into()));
                    t.failures = 0;
                } else if !info.running {
                    if t.alive {
                        let level = if info.exit_code == "0" {
                            Level::Notice
                        } else {
                            Level::Error
                        };
                        events.push(marker(
                            info,
                            level,
                            format!("■ exited with code {}", info.exit_code),
                        ));
                        t.alive = false;
                    }
                    continue;
                } else if Instant::now() < t.retry_at {
                    continue; // Running but the stream broke: back off.
                } else {
                    t.failures = if t.stream.lines.load(Ordering::SeqCst) > 0 {
                        0
                    } else {
                        t.failures + 1
                    };
                }
                t.retry_at = Instant::now() + Duration::from_secs(1 << t.failures.min(5));
                let (seen, since) = t.stream.resume_point();
                let a = Attach {
                    tail: None,
                    since: Some(&since),
                    seen,
                    floor: since.clone(),
                    backlog_until: None,
                };
                match attach(plan, tx, info, a) {
                    Ok(stream) => {
                        t.stream = stream;
                        t.info = info.clone();
                        t.alive = true;
                    }
                    Err(e) => events.push(marker(info, Level::Warn, format!("cannot attach: {e}"))),
                }
            }
            all.retain(|id, t| {
                let keep = list.iter().any(|i| &i.id == id) || !t.stream.done();
                if !keep {
                    events.push(marker(&t.info, Level::Notice, "✖ container removed".into()));
                }
                keep
            });
            first = false;
        }
        if next_state != state {
            state = next_state;
            events.push(Event::Status(state.clone()));
        }
        // Sent after unlocking: the channel may block.
        for event in events {
            if tx.send(event).is_err() {
                return;
            }
        }
        std::thread::sleep(POLL);
    }
}

pub fn start(plan: Plan, tx: SyncSender<Event>) -> Handle {
    let shared = Arc::new(Shared::default());
    let handle = Handle(shared.clone());
    std::thread::spawn(move || supervise(&plan, &tx, &shared));
    handle
}
