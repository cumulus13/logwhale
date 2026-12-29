# 🐳 logwhale

Colorful TUI/CLI for `docker compose logs` and any other `... logs ...` command.
[Bahasa Indonesia](README.id.md)

<p align="center">
  <a href="https://raw.githubusercontent.com/licface15/images/refs/heads/main/logwhale/demo.png" target="_blank">
    <img src="https://raw.githubusercontent.com/licface15/images/refs/heads/main/logwhale/demo.png" width="98%" alt="Demo">
  </a>
</p>

## Install
```sh
cargo install logwhale
```
Or download a binary from GitHub Releases. Requires Rust 1.89+ to build.

## Usage
logwhale options come **first**; everything after is passed to the command.
```sh
logwhale                          # docker compose logs
logwhale -f --tail 200 api db     # docker compose logs -f ...
logwhale -p shop logs -f -t
logwhale docker compose -f prod.yml logs --since 1h
logwhale docker logs -f my-container
logwhale --level warn kubectl logs -f deploy/api
logwhale --input app.log
docker compose logs | logwhale
logwhale --plain --filter 'status>=500' -f
logwhale --json logs > logs.ndjson
```

## Following across restarts
With `-f`, logwhale follows Docker/Podman containers itself instead of relying on
`logs -f`, which stops when no container is active and can miss restarts.

- Start it before the containers exist: it waits for them.
- After restart, stop/start, crash loops, `down`/`up` or a daemon restart it re-attaches,
  continuing from the last timestamp of the same container.
- `▶ ⟳ ■ ✖` lines mark detected, restarted, exited and removed containers. They ignore
  level/expression filters, and `level>=error` alerts fire on non-zero exits.
- It polls once per second, and `Ctrl-C` / `q` is the only way it ends.
- Not covered: logs of a container removed (`down`) before they were read are gone from the
  engine itself. With `--until` or other unsupported options it falls back to plain `logs -f`.
- `--no-reconnect` gives the engine's own behaviour. For `kubectl`, `ssh` and other commands,
  `--reconnect` restarts them when they end (lines may repeat).
- Services with `attach: false` are included.

## Running from any directory
`logwhale -f NAME` works outside the project folder. `NAME` may be a compose project,
a service or a container; logwhale looks it up on the engine (compose files are not needed).
With `-f` it waits if nothing matches yet. If several projects match, it prints the
`-p PROJECT` commands to choose from. `-p`, `-f FILE` and `COMPOSE_*` variables are always respected.

## Keys
| Key | Action |
|---|---|
| `j` `k`, `b` / `Space`, `Ctrl-u` `Ctrl-d`, `g` `G` | move, page, half page, top/end |
| `:N`, `:p N` | go to line / page |
| `h` `l`, `w` | scroll sideways, wrap |
| `f` | follow on/off |
| `/` `?` `n` `N` | search (regex, smart-case) |
| `&` | filter expression |
| `1`-`7`, `0` | minimum level, all levels |
| `s` | show/hide services |
| `e` `E`, `m` `'` | next/previous error, bookmarks |
| `y`, `v` then `y`, `Y` | copy line, selection, all filtered |
| `c` | copy raw line or message only |
| `:copy 10-20`, `:write f.log` | copy a range, save |
| `Enter`, `t` `o` `z` | details; toggle time, service, emoji |
| `H`, `q` | help, quit |

Clipboard: native, `termux-clipboard-set` (needs Termux:API), or OSC 52 (SSH).

## Filters
`level>=warn and (service=api* or msg~"time ?out") and not path=/health*`

`=` `!=` wildcard (`*`, `?`), `~` `!~` regex, `>` `>=` `<` `<=` numbers or levels,
`and` `or` `not` `( )`, bare words match text. Fields: `service container level msg raw time format`
plus every parsed field (`status method path ip ...`, JSON and logfmt keys).

## Parsing
JSON (pino, bunyan, zap, MongoDB, ...), logfmt, nginx/Apache access and error, PostgreSQL,
Redis, MySQL, syslog, Python, log4j-style, stack trace continuation.
Check a line with `logwhale --test-line '<line>'`.

Custom formats: `--pattern '{time:ts} [{level}] {module}: {msg}'`, `--regex`, or `[[format]]`
in the config (per service, with a display `template`).

## Configuration
`logwhale --sample-config > logwhale.toml`. User config: `<config dir>/logwhale/config.toml`.
`[[notify]]` in a `./logwhale.toml` is ignored unless you pass `--trust-local`, because it
can run commands and send environment variables. `--config FILE` is always trusted.

## Notifications
GNTP/Growl, ntfy, Telegram, webhook, Discord, Slack, Gotify, command, bell.
```sh
logwhale --notify gntp --notify-when 'level>=error' -f
logwhale --notify ntfy:https://ntfy.sh/mytopic -f
logwhale --config logwhale.toml --test-notify
```
Each target has a filter, cooldown for repeated messages, rate limit and optional
threshold (N matches in a time window). They are active only when following
(or with `--notify-history`).

## Known limits
- GNTP passwords are not supported (the `gntp` 0.1.16 crate does not implement them).
- The view keeps the last `buffer` lines; `Y` and `:write` cover those only.
- `logwhale` options must precede the command.

## 👤 Author
        
[Hadi Cahyadi](mailto:cumulus13@gmail.com)
    

[![Buy Me a Coffee](https://www.buymeacoffee.com/assets/img/custom_images/orange_img.png)](https://www.buymeacoffee.com/cumulus13)

[![Donate via Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/cumulus13)
 
[Support me on Patreon](https://www.patreon.com/cumulus13)
