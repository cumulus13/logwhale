use anyhow::{anyhow, Context, Result};
use clap::Parser as _;
use clap_version_flag::colorful_version;
use logwhale::app::{search_regex, App};
use logwhale::cli::{self, Cli};
use logwhale::config::{Config, FormatCfg, SAMPLE};
use logwhale::filter::Filter;
use logwhale::model::{Entry, Level};
use logwhale::notify::{self, Notifier};
use logwhale::parser::{Parser, PrefixMode};
use logwhale::render::{ansi, text_of, Theme, View};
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
        if !self.filter.matches(e) || self.min.is_some_and(|m| e.level.is_none_or(|l| l < m)) {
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

    let piped = !std::io::stdin().is_terminal();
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
    let tui = !cli.plain && !cli.json && std::io::stdout().is_terminal();
    let follow = argv.as_deref().map_or(cli.input.is_none(), cli::is_follow);
    let prefix = match &argv {
        None => PrefixMode::Auto,
        Some(a) if cli::is_compose(a) && !a.iter().any(|x| x == "--no-log-prefix") => {
            PrefixMode::Compose
        }
        Some(_) => PrefixMode::None,
    };
    let mut parser = Parser::new(prefix, &formats)?;
    let theme = Theme::new(&config.highlight)?;
    let view = View {
        emoji: config.general.emoji && !cli.no_emoji,
        time: true,
        service: true,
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
    let grace = if cli.notify_history {
        0
    } else {
        config.general.notify_grace_secs
    };
    let grace = Duration::from_secs(grace);
    if !notify_on && config.notify.iter().any(|n| n.enabled) {
        eprintln!("logwhale: notifications are off without -f (use --notify-history)");
    }

    let mut source = match (&argv, &cli.input) {
        (Some(a), _) => Source::command(a, tui)?,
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
        loop {
            match source.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Event::Line(line)) => {
                    let e = parser.parse(&line);
                    if started.elapsed() >= grace {
                        notifier.on_entry(&e);
                    }
                    match printer.print(&e, &mut out) {
                        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => return Ok(0),
                        other => other?,
                    }
                }
                Ok(Event::Closed) => source.stream_closed(),
                Err(_) => {
                    if source.finished() {
                        break;
                    }
                }
            }
        }
        notifier.shutdown(Duration::from_secs(15));
        if let Some(e) = notifier.last_error() {
            eprintln!("logwhale: notification error: {e}");
        }
        source.exit_code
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
