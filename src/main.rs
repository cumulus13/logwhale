use anyhow::{anyhow, Context, Result};
use clap::Parser as _;
use clap_version_flag::colorful_version;
use logwhale::app::{search_regex, App};
use logwhale::cli::{self, Cli};
use logwhale::config::{Config, FormatCfg, SAMPLE};
use logwhale::filter::Filter;
use logwhale::follow;
use logwhale::model::{Entry, Level};
use logwhale::notify::{self, Notifier};
use logwhale::parser::{Parser, PrefixMode};
use logwhale::render::{ansi, text_of, Theme, View};
use logwhale::resolve::{self, Resolution};
use logwhale::source::{Event, Source};
use logwhale::ui;
use std::io::{IsTerminal, Write};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

fn compose_launcher() -> &'static [&'static str] {
    let plugin = Command::new("docker")
        .args(["compose", "version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if plugin {
        &["docker", "compose"]
    } else {
        &["docker-compose"]
    }
}

/// A terminal, `/dev/null` (cron, systemd) and the like are not input.
fn stdin_has_data() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata("/dev/stdin")
            .map(|m| m.file_type())
            .map_or(!std::io::stdin().is_terminal(), |t| {
                t.is_fifo() || t.is_file() || t.is_socket()
            })
    }
    #[cfg(not(unix))]
    {
        !std::io::stdin().is_terminal()
    }
}

/// Outside a project directory, find what the user named. With `-f`, wait for it
/// to exist. Returns the command to run and whether we had to wait.
fn locate(argv: Vec<String>) -> Result<(Vec<String>, bool)> {
    let Some(plan) = follow::plan(&argv) else {
        return Ok((argv, false));
    };
    let Some(cause) = resolve::needed(&plan) else {
        return Ok((argv, false));
    };
    let outside = cause.to_ascii_lowercase().contains("no configuration file");
    let mut shown = String::new();
    loop {
        let problem = match resolve::containers(&plan.engine) {
            Ok(rows) => match resolve::resolve(&plan, &argv, &rows) {
                Resolution::Use(command, note) => {
                    eprintln!("logwhale: {note}");
                    return Ok((command, !shown.is_empty()));
                }
                Resolution::Ambiguous(message) => return Err(anyhow!(message)),
                Resolution::Missing(message) => message,
            },
            Err(e) if follow::is_daemon_down(&e) => format!("docker unreachable: {e}"),
            Err(e) => return Err(anyhow!(e)),
        };
        // Inside a project a wrong service name is simply a mistake.
        if !(plan.logs.follow && outside) {
            let reason = if outside {
                "no compose file in this directory or its parents"
            } else {
                cause.as_str()
            };
            return Err(anyhow!("{reason}\n{problem}"));
        }
        if problem != shown {
            eprintln!("logwhale: {problem}\nlogwhale: waiting for it (Ctrl-C to stop)...");
            shown = problem;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn to_json(e: &Entry) -> serde_json::Value {
    let fields: serde_json::Map<_, _> = e
        .fields
        .iter()
        .map(|(k, v)| (k.clone(), v.clone().into()))
        .collect();
    serde_json::json!({
        "line": e.seq, "service": e.service, "container": e.container, "time": e.time,
        "level": e.level.map(Level::name), "format": e.format, "message": e.message, "fields": fields,
    })
}

struct Plain<'a> {
    theme: Theme,
    view: View,
    color: bool,
    json: bool,
    filter: &'a Filter,
    min: Option<Level>,
    search: Option<regex::Regex>,
}

impl Plain<'_> {
    fn print(&self, e: &Entry, out: &mut impl Write) -> std::io::Result<()> {
        let event = e.format == "event";
        if !event
            && (!self.filter.matches(e) || self.min.is_some_and(|m| e.level.is_none_or(|l| l < m)))
        {
            return Ok(());
        }
        if self.json {
            return writeln!(out, "{}", to_json(e));
        }
        let segments = self.theme.segments(e, self.view, self.search.as_ref());
        if self.color {
            writeln!(out, "{}", ansi(&segments))
        } else {
            writeln!(out, "{}", text_of(&segments))
        }
    }
}

fn run() -> Result<u8> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (own, rest) = cli::split_args(&args);
    let cli = Cli::parse_from(std::iter::once("logwhale".to_string()).chain(own));
    if cli.sample_config {
        print!("{SAMPLE}");
        return Ok(0);
    }

    let (mut config, warning) = Config::load(cli.config.as_deref(), cli.trust_local)?;
    if let Some(w) = &warning {
        eprintln!("logwhale: warning: {w}");
    }
    // Command-line patterns take priority over configured formats.
    let ad_hoc = |name: &str, pattern: Option<&String>, regex: Option<&String>| FormatCfg {
        name: name.into(),
        pattern: pattern.cloned(),
        regex: regex.cloned(),
        service: None,
        template: None,
        level: None,
    };
    let mut formats: Vec<FormatCfg> = cli
        .pattern
        .iter()
        .map(|p| ad_hoc("cli-pattern", Some(p), None))
        .collect();
    formats.extend(cli.regex.iter().map(|r| ad_hoc("cli-regex", None, Some(r))));
    formats.append(&mut config.format);

    for spec in &cli.notify {
        config
            .notify
            .push(notify::from_spec(spec, cli.notify_when.as_deref())?);
    }
    if cli.test_notify {
        for n in &mut config.notify {
            if n.name.is_empty() {
                n.name = n.kind.clone();
            }
        }
        if !config.notify.iter().any(|n| n.enabled) {
            return Err(anyhow!(
                "no enabled notify target (use --notify or the config file)"
            ));
        }
        return Ok(u8::from(notify::test(&config.notify)? > 0));
    }
    if let Some(line) = &cli.test_line {
        let e = Parser::new(PrefixMode::Auto, &formats)?.parse(line);
        println!("{}", serde_json::to_string_pretty(&to_json(&e))?);
        return Ok(0);
    }

    let piped = stdin_has_data();
    let argv = if cli.input.is_some() || (rest.is_empty() && piped) {
        None
    } else {
        // Only probe for compose when we need to build the command ourselves.
        let launcher = if cli::build_command(&rest, &["?"])[0] == "?" {
            compose_launcher()
        } else {
            &[]
        };
        Some(cli::build_command(&rest, launcher))
    };
    let (argv, waited) = match argv {
        Some(a) => {
            let (a, waited) = locate(a)?;
            (Some(a), waited)
        }
        None => (None, false),
    };
    let tui = !cli.plain && !cli.json && std::io::stdout().is_terminal();
    let follow = argv.as_deref().map_or(cli.input.is_none(), cli::is_follow);
    // Docker and Podman are followed by logwhale itself.
    let found = argv.as_deref().and_then(follow::plan);
    let logs_args = found.as_ref().map(|p| p.logs.clone());
    let mut plan = found.filter(|p| p.logs.follow && !cli.no_reconnect);
    if let Some(flag) = plan.as_ref().and_then(|p| p.logs.unsupported.as_ref()) {
        eprintln!("logwhale: warning: '{flag}' is not supported by the reconnecting follower; restarts may be missed");
        plan = None;
    }
    let prefix = match &argv {
        None => PrefixMode::Auto,
        Some(a) if cli::is_compose(a) && !a.iter().any(|x| x == "--no-log-prefix") => {
            PrefixMode::Compose
        }
        Some(_) => PrefixMode::None,
    };
    let mut parser = Parser::new(prefix, &formats)?;
    let theme = Theme::new(&config.highlight)?;
    // The follower always knows the time; show it only on request (`t` toggles).
    let view = View {
        emoji: config.general.emoji && !cli.no_emoji,
        time: plan.as_ref().is_none_or(|p| p.logs.timestamps),
        service: !logs_args.is_some_and(|a| a.no_prefix),
    };
    let min = cli
        .level
        .as_deref()
        .map(|l| Level::parse(l).ok_or_else(|| anyhow!("unknown level '{l}'")))
        .transpose()?;
    let filter_text = cli.filter.as_deref().unwrap_or("");
    let filter = Filter::parse(filter_text).context("--filter")?;

    // History must not raise alerts unless asked for.
    let notify_on = cli.notify_history || follow;
    let mut notifier = Notifier::new(if notify_on { &config.notify } else { &[] })?;
    // After waiting for a container, its first lines are news, not history.
    let grace = if cli.notify_history || waited {
        0
    } else {
        config.general.notify_grace_secs
    };
    let grace = Duration::from_secs(grace);
    if !notify_on && config.notify.iter().any(|n| n.enabled) {
        eprintln!("logwhale: notifications are off without -f (use --notify-history)");
    }

    let mut source = match (&argv, &cli.input) {
        (Some(a), _) => match plan {
            Some(p) => Source::follow(p)?,
            None if cli.reconnect => Source::repeat(a.clone())?,
            None => Source::command(a, tui)?,
        },
        (None, Some(path)) => Source::file(path)?,
        (None, None) => Source::stdin(),
    };

    let code = if tui {
        let buffer = cli.buffer.unwrap_or(config.general.buffer);
        let mut app = App::new(theme, view, buffer, config.general.wrap, follow);
        app.set_filter(filter_text)?;
        app.set_level(min);
        if let Some(q) = &cli.search {
            app.query = q.clone();
            app.search = search_regex(q);
        }
        let code = ui::run(&mut app, &mut source, &mut parser, &mut notifier, grace)?;
        drop(source);
        notifier.shutdown(Duration::from_secs(3));
        code
    } else {
        let color = !cli.mono
            && std::env::var_os("NO_COLOR").is_none()
            && !argv
                .as_ref()
                .is_some_and(|a| a.iter().any(|x| x == "--no-color"))
            && std::io::stdout().is_terminal();
        let printer = Plain {
            theme,
            view,
            color,
            json: cli.json,
            filter: &filter,
            min,
            search: cli.search.as_deref().and_then(search_regex),
        };
        let started = Instant::now();
        let mut out = std::io::stdout().lock();
        // Stop cleanly on Ctrl-C or kill so that no `docker logs` is left behind.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(unix)]
        for signal in [
            signal_hook::consts::SIGHUP,
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
        ] {
            signal_hook::flag::register(signal, stop.clone())?;
        }
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            match source.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Event::Closed) => source.stream_closed(),
                Ok(Event::Status(s)) => eprintln!("logwhale: {s}"),
                Ok(event) => {
                    let Some((e, backlog)) = parser.ingest(event) else {
                        continue;
                    };
                    let history =
                        backlog.map_or(started.elapsed() < grace, |b| b && !grace.is_zero());
                    if !history {
                        notifier.on_entry(&e);
                    }
                    match printer.print(&e, &mut out) {
                        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => return Ok(0),
                        other => other?,
                    }
                }
                Err(_) => {
                    if source.finished() {
                        break;
                    }
                }
            }
        }
        let code = source.exit_code;
        drop(source);
        notifier.shutdown(Duration::from_secs(15));
        if let Some(e) = notifier.last_error() {
            eprintln!("logwhale: notification error: {e}");
        }
        code
    };
    Ok(code.map_or(0, |c| u8::try_from(c).unwrap_or(1)))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && (args[1] == "-V" || args[1] == "--version") {
        let version = colorful_version!();
        version.print_and_exit()
    }
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("logwhale: {e:#}");
            ExitCode::from(2)
        }
    }
}
