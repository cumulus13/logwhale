//! Command line: logwhale options first, then any "... logs ..." command.
use crate::follow::{Targets, COMPOSE_VALUED};
use clap::{ArgAction, CommandFactory, Parser};
use clap_color_help::default_styles;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "logwhale",
    version,
    about = "Colorful TUI/CLI for docker compose logs and any logs command",
    override_usage = "logwhale [LOGWHALE OPTIONS] [COMMAND ... | logs OPTIONS | SERVICE...]",
    after_help = "Examples:\n  logwhale -f --tail 200 api db\n  logwhale -p shop logs -f -t\n  logwhale docker compose -f prod.yml logs --since 1h\n  logwhale --level warn kubectl logs -f deploy/api\n  docker logs web 2>&1 | logwhale\n\nlogwhale options must come BEFORE the command; everything after is passed through.",
    styles = default_styles()
)]
pub struct Cli {
    /// Config file (default: user config + ./logwhale.toml)
    #[arg(long, value_name = "FILE", env = "LOGWHALE_CONFIG")]
    pub config: Option<PathBuf>,
    /// Allow [[notify]] entries from ./logwhale.toml
    #[arg(long)]
    pub trust_local: bool,
    /// Read from a file instead of running a command
    #[arg(long, value_name = "FILE")]
    pub input: Option<PathBuf>,
    /// Custom pattern, e.g. '{time:ts} [{level}] {msg}' (repeatable)
    #[arg(long, value_name = "PATTERN", action = ArgAction::Append)]
    pub pattern: Vec<String>,
    /// Custom regex with named groups (repeatable)
    #[arg(long, value_name = "REGEX", action = ArgAction::Append)]
    pub regex: Vec<String>,
    /// Filter expression, e.g. 'service=api* and status>=500'
    #[arg(long, value_name = "EXPR")]
    pub filter: Option<String>,
    /// Minimum level: trace|debug|info|notice|warn|error|fatal
    #[arg(long, value_name = "LEVEL")]
    pub level: Option<String>,
    /// Initial search (regex, smart-case)
    #[arg(long, value_name = "REGEX")]
    pub search: Option<String>,
    /// Stream to stdout instead of the TUI (automatic when piped)
    #[arg(long)]
    pub plain: bool,
    /// One JSON object per line
    #[arg(long)]
    pub json: bool,
    /// No ANSI colors in plain output (NO_COLOR is honored too)
    #[arg(long)]
    pub mono: bool,
    /// Text level tags instead of emoji
    #[arg(long)]
    pub no_emoji: bool,
    /// Lines kept in memory
    #[arg(long, value_name = "N")]
    pub buffer: Option<usize>,
    /// Notify target: gntp[:host[:port]], ntfy:URL, webhook:URL, discord:URL, slack:URL, gotify:URL, telegram, command:PROG, bell
    #[arg(long, value_name = "SPEC", action = ArgAction::Append)]
    pub notify: Vec<String>,
    /// Filter for --notify targets (default: level>=error)
    #[arg(long, value_name = "EXPR")]
    pub notify_when: Option<String>,
    /// Also notify for backlog lines and finished (non -f) logs
    #[arg(long)]
    pub notify_history: bool,
    /// Use the engine's own `logs -f` instead of the reconnecting follower
    #[arg(long)]
    pub no_reconnect: bool,
    /// Restart other commands (kubectl, ssh, ...) when they end; lines may repeat
    #[arg(long)]
    pub reconnect: bool,
    /// Send a test notification to every target and exit
    #[arg(long)]
    pub test_notify: bool,
    /// Parse one line, show the result and exit
    #[arg(long, value_name = "LINE")]
    pub test_line: Option<String>,
    /// Print a sample configuration and exit
    #[arg(long)]
    pub sample_config: bool,
}

/// Split argv (without program name) into logwhale's own options and the command.
pub fn split_args(args: &[String]) -> (Vec<String>, Vec<String>) {
    let cmd = Cli::command();
    let mut own = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            i += 1;
            break;
        }
        if matches!(a.as_str(), "-h" | "--help" | "-V" | "--version") {
            own.push(a.clone());
            i += 1;
            continue;
        }
        let Some(name) = a.strip_prefix("--") else {
            break;
        };
        let (name, inline) = name
            .split_once('=')
            .map_or((name, false), |(n, _)| (n, true));
        let Some(arg) = cmd.get_arguments().find(|x| x.get_long() == Some(name)) else {
            break;
        };
        own.push(a.clone());
        i += 1;
        let takes_value = matches!(arg.get_action(), ArgAction::Set | ArgAction::Append);
        if takes_value && !inline && i < args.len() {
            own.push(args[i].clone());
            i += 1;
        }
    }
    (own, args[i..].to_vec())
}

const PROGRAMS: [&str; 10] = [
    "docker",
    "docker-compose",
    "podman",
    "podman-compose",
    "nerdctl",
    "kubectl",
    "journalctl",
    "sudo",
    "ssh",
    "oc",
];

fn stem(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// Turn the user's words into the argv to execute, given the compose launcher.
pub fn build_command(rest: &[String], compose: &[&str]) -> Vec<String> {
    if rest.first().is_some_and(|f| PROGRAMS.contains(&stem(f))) {
        return rest.to_vec();
    }
    // Leading compose options stay before `logs`. `-f` is --file only when a
    // YAML file follows; otherwise it means --follow.
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i].as_str();
        let name = word.split('=').next().unwrap_or(word);
        let valued = COMPOSE_VALUED.contains(&name);
        if !valued && !["--dry-run", "--compatibility"].contains(&name) {
            break;
        }
        let yaml = rest
            .get(i + 1)
            .is_some_and(|v| v.ends_with(".yml") || v.ends_with(".yaml"));
        if word == "-f" && !yaml {
            break;
        }
        i += if valued && !word.contains('=') { 2 } else { 1 };
    }
    let i = i.min(rest.len());
    let mut out: Vec<String> = compose.iter().map(|s| s.to_string()).collect();
    out.extend_from_slice(&rest[..i]);
    if rest.get(i).is_none_or(|w| w != "logs") {
        out.push("logs".into());
    }
    out.extend_from_slice(&rest[i..]);
    out
}

pub fn is_compose(argv: &[String]) -> bool {
    crate::follow::plan(argv).is_some_and(|p| matches!(p.targets, Targets::Compose(_)))
        || argv
            .iter()
            .take(2)
            .any(|a| matches!(stem(a), "podman-compose" | "nerdctl"))
}

/// True if the `logs` part asks to follow (`-f` before `logs` means `--file`).
pub fn is_follow(argv: &[String]) -> bool {
    argv.iter()
        .rposition(|a| a == "logs")
        .is_some_and(|i| crate::follow::parse_logs_args(&argv[i + 1..]).follow)
}
