# Changelog ([Indonesia](CHANGELOG.id.md))

## 0.1.8
### Fixed
- `no configuration file provided: not found` when run outside the project directory:
  project, service and container names are now resolved through the engine.
- CI could not execute the end-to-end script.

## 0.1.7
### Fixed
- Logs were missing when containers were not running yet, and were lost after a restart.
- Compose options such as `-p` without the word `logs` built an invalid command.
- `-ft`-style flags, `level=warning` and uppercase field names were not understood.
- Application timestamps broke custom patterns; `</dev/null` was read instead of running compose.
- `[general]` in `./logwhale.toml` was ignored; `G` did not resume following.
- Wrong minimum Rust version (now 1.89); private CA certificates were rejected.
- Plain mode could leave child processes behind when killed.

### Added
- Reconnecting follower, container event lines, `--no-reconnect`, `--reconnect`,
  real-Docker end-to-end test in CI. TLS now uses `ring`.

## 0.1.0
- First release: TUI and plain/JSON output, smart and custom parsing, filter language,
  search, pagination, copy, follow, notifications, CI and release workflows.
