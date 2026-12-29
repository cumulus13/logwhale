use logwhale::app::App;
use logwhale::cli::{build_command, is_follow, split_args};
use logwhale::config::{Config, NotifyCfg, SAMPLE};
use logwhale::filter::Filter;
use logwhale::model::Level;
use logwhale::notify::{Gate, Notifier};
use logwhale::parser::{sanitize, Parser, PrefixMode};
use logwhale::render::{Theme, View};
use std::time::{Duration, Instant};

fn args(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

fn parser() -> Parser {
    Parser::new(PrefixMode::Compose, &[]).unwrap()
}

#[test]
fn builds_commands() {
    let dc = ["docker", "compose"];
    for (input, want) in [
        ("", "docker compose logs"),
        ("-f web", "docker compose logs -f web"),
        ("logs -f", "docker compose logs -f"),
        ("-f prod.yml logs -f", "docker compose -f prod.yml logs -f"),
        ("-p x logs --tail 5", "docker compose -p x logs --tail 5"),
        ("docker-compose logs -f", "docker-compose logs -f"),
        ("kubectl logs pod/a", "kubectl logs pod/a"),
    ] {
        assert_eq!(build_command(&args(input), &dc), args(want), "{input}");
    }
    let (own, rest) = split_args(&args("--level warn --plain -f --tail 3"));
    assert_eq!(own, args("--level warn --plain"));
    assert_eq!(rest, args("-f --tail 3"));
    assert!(is_follow(&args("docker compose logs -tf")));
    assert!(!is_follow(&args("docker compose -f x.yml logs")));
}

#[test]
fn parses_common_formats() {
    let mut p = parser();
    let e = p.parse("web-1  | 10.0.0.1 - - [24/Dec/2026:10:00:00 +0000] \"GET /x HTTP/1.1\" 503 12 \"-\" \"curl\"");
    assert_eq!(
        (e.service.as_str(), e.format.as_str(), e.level),
        ("web", "access", Some(Level::Error))
    );
    let e = p.parse("api-2  | 2026-12-24T10:00:00.1Z {\"level\":30,\"msg\":\"hi\",\"user\":\"a\"}");
    assert_eq!(
        (e.message.as_str(), e.level, e.field("user")),
        ("hi", Some(Level::Info), Some("a"))
    );
    assert!(e.time.starts_with("2026-12-24"));
    for (line, format, level) in [
        (
            "db-1 | 2026-12-24 10:00:00.000 UTC [7] ERROR:  relation missing",
            "postgres",
            Level::Error,
        ),
        (
            "r-1 | 1:M 24 Dec 2026 10:00:00.000 # oops",
            "redis",
            Level::Warn,
        ),
        (
            "a-1 | time=x level=warn msg=\"slow query\" ms=900",
            "logfmt",
            Level::Warn,
        ),
        (
            "n-1 | 2026/12/24 10:00:00 [emerg] 1#1: bind failed",
            "nginx-error",
            Level::Fatal,
        ),
        (
            "j-1 | 2026-12-24 10:00:00,123 - app - ERROR - boom",
            "plain",
            Level::Error,
        ),
    ] {
        let e = p.parse(line);
        assert_eq!(e.level, Some(level), "{line}");
        if format != "plain" {
            assert_eq!(e.format, format, "{line}");
        }
    }
}

#[test]
fn stack_traces_inherit_level() {
    let mut p = parser();
    p.parse("a-1 | ERROR request failed");
    let e = p.parse("a-1 |     at Foo.bar(Foo.java:1)");
    assert!(e.continuation);
    assert_eq!(e.level, Some(Level::Error));
}

#[test]
fn custom_patterns_from_sample_config() {
    let c = Config::parse(SAMPLE).unwrap();
    let mut p = Parser::new(PrefixMode::Compose, &c.format).unwrap();
    let e = p.parse("api-1 | 2026-12-24 10:00:00 | WARN | auth | token expired");
    assert_eq!(
        (e.format.as_str(), e.message.as_str(), e.level),
        ("myapp", "[auth] token expired", Some(Level::Warn))
    );
    let e = p.parse("web-1 | REQ GET /a 500 1200ms");
    assert!(Filter::parse("ms>1000 and status>=500")
        .unwrap()
        .matches(&e));
    Notifier::new(&c.notify).unwrap();
}

#[test]
fn filters() {
    let e = parser().parse("api-1 | ERROR connection timeout to db");
    for (expr, want) in [
        ("level>=warn", true),
        ("level<warn", false),
        ("service=ap*", true),
        ("service!=api", false),
        ("msg~'time ?out' and not msg~health", true),
        ("(service=db or timeout) && level=error", true),
        ("nosuchfield=1", false),
        ("", true),
    ] {
        assert_eq!(Filter::parse(expr).unwrap().matches(&e), want, "{expr}");
    }
    for bad in ["(a", "level>=", "= x", "msg~'['", "a )"] {
        assert!(Filter::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn hostile_input_is_neutralized() {
    let s = sanitize("\x1b[31mred\x1b[0m \x1b]52;c;ZXZpbA==\x07ok\x07\u{202e}\n");
    assert_eq!(s, "red ok");
}

#[test]
fn gate_applies_threshold_and_cooldown() {
    let cfg = NotifyCfg {
        threshold: 3,
        window_secs: 10,
        cooldown_secs: 60,
        ..NotifyCfg::default()
    };
    let mut g = Gate::new(&cfg);
    let t = Instant::now();
    assert!(!g.allow("a", t));
    assert!(!g.allow("a", t));
    assert!(g.allow("a", t));
    for _ in 0..3 {
        assert!(!g.allow("a", t + Duration::from_secs(1)));
    }
}

#[test]
fn app_search_filter_and_capacity() {
    let view = View {
        emoji: true,
        time: true,
        service: true,
    };
    let mut app = App::new(Theme::new(&[]).unwrap(), view, 100, false, true);
    let mut p = parser();
    for i in 0..250 {
        let level = if i % 10 == 0 { "ERROR" } else { "INFO" };
        app.push(p.parse(&format!("a-1 | {level} item {i}")));
    }
    assert_eq!(
        (app.entries.len(), app.view.len(), app.cursor),
        (100, 100, 99)
    );
    app.start_search("item 200", false);
    assert!(app.current().unwrap().raw.ends_with("item 200"));
    assert!(!app.follow);
    app.set_level(Some(Level::Error));
    assert_eq!(app.view.len(), 10);
    assert_eq!(app.text_range(0, 1).lines().count(), 2);
}

#[test]
fn keeps_compose_globals_before_logs() {
    let dc = ["docker", "compose"];
    for (input, want) in [
        ("-p shop -f", "docker compose -p shop logs -f"),
        (
            "--profile x --tail 3",
            "docker compose --profile x logs --tail 3",
        ),
        ("-f a.yaml -f", "docker compose -f a.yaml logs -f"),
        ("-p logs logs -f", "docker compose -p logs logs -f"),
    ] {
        assert_eq!(build_command(&args(input), &dc), args(want), "{input}");
    }
}

#[test]
fn plans_reconnecting_follow() {
    use logwhale::follow::{plan, Targets};
    let p = plan(&args("docker compose -f a.yml logs -ftn 5 web")).unwrap();
    assert!(p.logs.follow && p.logs.timestamps);
    assert_eq!(
        (p.logs.tail.as_deref(), p.logs.targets.clone()),
        (Some("5"), args("web"))
    );
    assert_eq!(p.targets, Targets::Compose(args("docker compose -f a.yml")));
    let p = plan(&args("sudo docker-compose logs --follow --tail=1")).unwrap();
    assert_eq!(p.engine, args("sudo docker"));
    let p = plan(&args("docker --context prod logs -f api")).unwrap();
    assert_eq!(
        (p.engine, p.targets),
        (args("docker --context prod"), Targets::Named)
    );
    assert!(plan(&args("kubectl logs -f pod")).is_none());
    assert!(plan(&args("docker compose up")).is_none());
    assert!(plan(&args("docker compose logs -f --until 1m"))
        .unwrap()
        .logs
        .unsupported
        .is_some());
}

#[test]
fn compares_engine_timestamps() {
    use logwhale::follow::stamp;
    assert_eq!(stamp("1970-01-01T00:00:01.5Z"), Some(1_500_000_000));
    assert_eq!(
        stamp("2026-12-25T07:00:00+07:00"),
        stamp("2026-12-25T00:00:00Z")
    );
    assert!(stamp("2026-03-01T00:00:00Z") > stamp("2026-02-28T23:59:59.999999999Z"));
    assert_eq!(stamp("Error response from daemon"), None);
}

#[test]
fn level_aliases_and_wildcards() {
    let e = parser().parse("api-1 | WARN connection to db timed out");
    for expr in [
        "level=warning",
        "LEVEL>=Warn",
        "connection*out",
        "level!=err",
    ] {
        assert!(Filter::parse(expr).unwrap().matches(&e), "{expr}");
    }
}

#[test]
fn application_timestamps_are_not_eaten() {
    let c = Config::parse("[[format]]\nname=\"t\"\npattern=\"{time:ts} [{level}] {msg}\"").unwrap();
    let mut p = Parser::new(PrefixMode::Compose, &c.format).unwrap();
    let e = p.parse("a-1 | 2026-12-24T10:00:00Z [INFO] ready");
    assert_eq!((e.format.as_str(), e.message.as_str()), ("t", "ready"));
    // With `-t`, the engine stamp in front is still removed.
    let e = p.parse("a-1 | 2026-12-24T10:00:01Z 2026-12-24T10:00:00Z [INFO] ready");
    assert_eq!((e.format.as_str(), e.message.as_str()), ("t", "ready"));
}

#[test]
fn container_events_are_never_filtered_out() {
    let view = View {
        emoji: true,
        time: true,
        service: true,
    };
    let mut app = App::new(Theme::new(&[]).unwrap(), view, 100, false, true);
    let mut p = parser();
    app.set_filter("msg~nothing-matches").unwrap();
    app.push(p.marker("web-1", "web", Level::Notice, "container restarted"));
    assert_eq!(app.view.len(), 1);
}

#[test]
fn finds_names_outside_a_project_directory() {
    use logwhale::follow::plan;
    use logwhale::resolve::{resolve, Resolution, Row};
    let row = |n: &str, p: &str, s: &str| Row {
        name: n.into(),
        project: p.into(),
        service: s.into(),
    };
    let rows = [
        row("tabbridge-api-1", "tabbridge", "api"),
        row("shop-db-1", "shop", "db"),
        row("blog-db-1", "blog", "db"),
        row("lonely", "", ""),
    ];
    let run = |cmd: &str| {
        let argv = args(cmd);
        resolve(&plan(&argv).unwrap(), &argv, &rows)
    };
    let used = |cmd: &str| match run(cmd) {
        Resolution::Use(command, _) => command.join(" "),
        other => panic!("{cmd}: {other:?}"),
    };
    assert_eq!(
        used("docker compose logs -f tabbridge"),
        "docker compose -p tabbridge logs -f"
    );
    assert_eq!(
        used("docker compose logs -f TabBridge"),
        "docker compose -p tabbridge logs -f"
    );
    assert_eq!(
        used("docker compose logs --tail 5 api"),
        "docker compose -p tabbridge logs --tail 5 api"
    );
    assert_eq!(
        used("docker compose logs -f -n 2 lonely"),
        "docker logs --follow --tail 2 lonely"
    );
    assert!(
        matches!(run("docker compose logs -f db"), Resolution::Ambiguous(m) if m.contains("-p shop"))
    );
    assert!(matches!(
        run("docker compose logs -f"),
        Resolution::Ambiguous(_)
    ));
    assert!(
        matches!(run("docker compose logs -f bridge"), Resolution::Missing(m) if m.contains("tabbridge"))
    );
}
