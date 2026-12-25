//! Terminal UI: drawing, keys and mouse.
use crate::app::{App, Popup, Prompt};
use crate::model::Level;
use crate::notify::Notifier;
use crate::parser::Parser;
use crate::render::{layout, level_style, service_color};
use crate::source::{Event, Source};
use anyhow::Result;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use std::time::{Duration, Instant};

const HELP: &str = "\
MOVE      j/k ↑↓ line · PgUp/PgDn b/Space page · Ctrl-u/d half · g/G top/end
          ←→ h/l scroll sideways · :N line · :p N page · w wrap
FOLLOW    f or F toggle (scrolling up pauses)
SEARCH    /regex forward · ?regex back · n/N next/previous (smart-case)
FILTER    & expression · 1-7 min level (trace..fatal) · 0 all levels
          s services (space toggle, o only, a all)
          e.g.  level>=warn and not msg~health    status>=500 or service=db*
JUMP      e/E next/prev error · m bookmark · ' next bookmark
COPY      y line · v select then y · Y all filtered · c raw/message
          :copy 10-20 · :copy all · :write file · :write! file
          mouse: click selects, drag selects range, wheel scrolls
VIEW      Enter details · t time · o service · z emoji · :clear
QUIT      q · Ctrl-C                               (Esc closes popups)";

#[derive(Default)]
struct Screen {
    body: Rect,
    /// View index shown on each body row.
    rows: Vec<usize>,
}

fn keep_cursor_visible(app: &mut App, width: usize, height: usize) {
    if app.cursor < app.top || app.view.is_empty() {
        app.top = app.cursor;
        return;
    }
    // Walk up from the cursor until the screen is full.
    let (mut used, mut first) = (0, app.cursor);
    for i in (0..=app.cursor).rev() {
        let h = if app.wrap {
            app.entry(app.view[i]).map_or(1, |e| {
                layout(&app.theme.segments(e, app.opts, None), width, true, 0).len()
            })
        } else {
            1
        };
        if used + h > height && i != app.cursor {
            break;
        }
        used += h;
        first = i;
        if i <= app.top {
            break;
        }
    }
    app.top = app.top.max(first);
    if app.follow {
        app.top = first;
        // Fill the screen when following.
        for i in (0..first).rev() {
            if app.wrap || used >= height {
                break;
            }
            used += 1;
            app.top = i;
        }
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

fn draw(f: &mut Frame, app: &mut App, screen: &mut Screen, info: &str) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(f.area());
    screen.body = body;
    screen.rows.clear();
    let height = usize::from(body.height);
    let width = usize::from(body.width.saturating_sub(1));
    app.page = height.max(1);
    keep_cursor_visible(app, width, height);

    let (from, to) = app.selection();
    let mut lines = Vec::with_capacity(height);
    let mut i = app.top;
    while lines.len() < height && i < app.view.len() {
        let Some(e) = app.entry(app.view[i]) else {
            break;
        };
        let selected = i == app.cursor || (app.anchor.is_some() && (from..=to).contains(&i));
        let gutter = if i == app.cursor {
            "▌"
        } else if app.marks.contains(&e.seq) {
            "★"
        } else {
            " "
        };
        let segments = app.theme.segments(e, app.opts, app.search.as_ref());
        for row in layout(&segments, width, app.wrap, app.hscroll) {
            if lines.len() >= height {
                break;
            }
            let mut spans = vec![Span::styled(gutter, Style::default().fg(Color::Yellow))];
            spans.extend(row.into_iter().map(|(t, s)| Span::styled(t, s)));
            let mut line = Line::from(spans);
            if selected {
                line = line.style(Style::default().bg(Color::Indexed(237)));
            }
            lines.push(line);
            screen.rows.push(i);
        }
        i += 1;
    }
    if lines.is_empty() {
        lines.push(Line::from(
            "  waiting for log lines… (& filter, 0 levels, s services)",
        ));
    }
    f.render_widget(Paragraph::new(lines), body);

    let page = app.cursor / app.page + 1;
    let pages = app.view.len().div_ceil(app.page).max(1);
    let line_no = if app.view.is_empty() {
        0
    } else {
        app.cursor + 1
    };
    let mut head = vec![
        Span::styled(
            " 🐳 logwhale ",
            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED),
        ),
        Span::raw(format!(
            " {line_no}/{} (of {}) · page {page}/{pages} ",
            app.view.len(),
            app.entries.len()
        )),
        Span::styled(
            format!("✖ {} ", app.errors),
            level_style(Some(Level::Error)),
        ),
        Span::styled(
            format!("▲ {} ", app.warnings),
            level_style(Some(Level::Warn)),
        ),
        Span::raw(if app.follow {
            "· FOLLOW "
        } else {
            "· paused "
        }),
    ];
    if let Some(l) = app.min_level {
        head.push(Span::styled(
            format!("· ≥{} ", l.name()),
            level_style(Some(l)),
        ));
    }
    if !app.filter_text.is_empty() {
        head.push(Span::raw(format!("· &{} ", app.filter_text)));
    }
    if !app.link.is_empty() {
        head.insert(
            1,
            Span::styled(format!(" {} ·", app.link), Style::default().fg(Color::Cyan)),
        );
    }
    head.push(Span::styled(
        format!("· {info}"),
        Style::default().fg(Color::DarkGray),
    ));
    f.render_widget(Paragraph::new(Line::from(head)), header);

    if let Some((kind, text)) = &app.input {
        let prefix = match kind {
            Prompt::Search => "/",
            Prompt::SearchBack => "?",
            Prompt::Filter => "&",
            Prompt::Command => ":",
        };
        let line = format!("{prefix}{text}");
        let x = u16::try_from(Line::from(line.as_str()).width()).unwrap_or(u16::MAX);
        f.render_widget(Paragraph::new(line), footer);
        f.set_cursor_position((footer.x + x.min(footer.width.saturating_sub(1)), footer.y));
    } else {
        f.render_widget(
            Paragraph::new(app.status.as_str()).style(Style::default().fg(Color::Cyan)),
            footer,
        );
    }

    match app.popup {
        Popup::None => {}
        Popup::Help => popup(
            f,
            " Help ",
            HELP.lines().map(Line::from).collect(),
            80,
            16,
            0,
        ),
        Popup::Services(at) => {
            let lines: Vec<Line> = app
                .services
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let mark = if app.hidden.contains(s) { "[ ]" } else { "[x]" };
                    let mut style = Style::default().fg(service_color(s));
                    if i == at {
                        style = style.add_modifier(Modifier::REVERSED);
                    }
                    Line::styled(format!("{mark} {s}"), style)
                })
                .collect();
            let h = u16::try_from(lines.len())
                .unwrap_or(u16::MAX)
                .saturating_add(2);
            let visible = usize::from(h.min(f.area().height).saturating_sub(2));
            let scroll = u16::try_from((at + 1).saturating_sub(visible)).unwrap_or(0);
            popup(f, " Services ", lines, 44, h, scroll);
        }
        Popup::Detail(scroll) => {
            if let Some(e) = app.current() {
                let key = Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD);
                let row = |k: &str, v: &str| {
                    Line::from(vec![
                        Span::styled(format!("{k:>10}  "), key),
                        Span::raw(v.to_string()),
                    ])
                };
                let mut lines = vec![
                    row("service", &e.service),
                    row("container", &e.container),
                    row("time", &e.time),
                    row("level", e.level.map_or("-", Level::name)),
                    row("format", &e.format),
                    row("message", &e.message),
                    Line::from(""),
                ];
                lines.extend(e.fields.iter().map(|(k, v)| row(k, v)));
                lines.push(Line::from(""));
                lines.push(row("raw", &e.raw));
                let area = f.area();
                popup(
                    f,
                    " Detail (y copy, ↑↓ scroll) ",
                    lines,
                    area.width.saturating_sub(6),
                    area.height.saturating_sub(4),
                    scroll,
                );
            }
        }
    }
}

fn popup(f: &mut Frame, title: &str, lines: Vec<Line>, w: u16, h: u16, scroll: u16) {
    let area = centered(f.area(), w, h);
    f.render_widget(Clear, area);
    let block = Block::default().borders(Borders::ALL).title(title);
    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        area,
    );
}

fn popup_key(app: &mut App, key: KeyEvent) {
    match app.popup {
        Popup::Help | Popup::None => app.popup = Popup::None,
        Popup::Detail(s) => match key.code {
            KeyCode::Down | KeyCode::Char('j') => app.popup = Popup::Detail(s.saturating_add(1)),
            KeyCode::Up | KeyCode::Char('k') => app.popup = Popup::Detail(s.saturating_sub(1)),
            KeyCode::Char('y') => app.copy_selection(),
            _ => app.popup = Popup::None,
        },
        Popup::Services(at) => {
            let names: Vec<String> = app.services.iter().cloned().collect();
            let max = names.len().saturating_sub(1);
            match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    app.popup = Popup::Services((at + 1).min(max))
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    app.popup = Popup::Services(at.saturating_sub(1))
                }
                KeyCode::Char(' ') => {
                    if let Some(n) = names.get(at) {
                        if !app.hidden.remove(n) {
                            app.hidden.insert(n.clone());
                        }
                        app.refilter();
                    }
                }
                KeyCode::Char('o') => {
                    app.hidden = names
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != at)
                        .map(|(_, n)| n.clone())
                        .collect();
                    app.refilter();
                }
                KeyCode::Char('a') => {
                    app.hidden.clear();
                    app.refilter();
                }
                _ => app.popup = Popup::None,
            }
        }
    }
}

pub fn handle_key(app: &mut App, key: KeyEvent) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && key.code == KeyCode::Char('c') {
        app.quit = true;
        return;
    }
    if let Some((_, text)) = &mut app.input {
        match key.code {
            KeyCode::Enter => app.submit(),
            KeyCode::Esc => app.input = None,
            KeyCode::Backspace => {
                if text.pop().is_none() {
                    app.input = None;
                }
            }
            KeyCode::Char('u') if ctrl => text.clear(),
            KeyCode::Char(c) => text.push(c),
            _ => {}
        }
        return;
    }
    if app.popup != Popup::None {
        popup_key(app, key);
        return;
    }
    let page = isize::try_from(app.page).unwrap_or(20);
    match key.code {
        KeyCode::Char('d') if ctrl => app.move_by(page / 2),
        KeyCode::Char('u') if ctrl => app.move_by(-page / 2),
        KeyCode::Char('q') => app.quit = true,
        KeyCode::Char('j') | KeyCode::Down => app.move_by(1),
        KeyCode::Char('k') | KeyCode::Up => app.move_by(-1),
        KeyCode::Char(' ') | KeyCode::PageDown => app.move_by(page),
        KeyCode::Char('b') | KeyCode::PageUp => app.move_by(-page),
        KeyCode::Char('g') | KeyCode::Home => {
            app.follow = false;
            app.move_to(0);
        }
        KeyCode::Char('G') | KeyCode::End => {
            app.follow = app.live;
            app.move_to(usize::MAX);
        }
        KeyCode::Char('h') | KeyCode::Left => app.hscroll = app.hscroll.saturating_sub(8),
        KeyCode::Char('l') | KeyCode::Right => app.hscroll = (app.hscroll + 8).min(64 * 1024),
        KeyCode::Char('w') => app.wrap = !app.wrap,
        KeyCode::Char('f' | 'F') => app.toggle_follow(),
        KeyCode::Char('/') => app.input = Some((Prompt::Search, String::new())),
        KeyCode::Char('?') => app.input = Some((Prompt::SearchBack, String::new())),
        KeyCode::Char('&') => app.input = Some((Prompt::Filter, app.filter_text.clone())),
        KeyCode::Char(':') => app.input = Some((Prompt::Command, String::new())),
        KeyCode::Char('n') => app.next_match(false),
        KeyCode::Char('N') => app.next_match(true),
        KeyCode::Char('e') => app.next_error(false),
        KeyCode::Char('E') => app.next_error(true),
        KeyCode::Char('m') => app.toggle_mark(),
        KeyCode::Char('\'') => app.next_mark(),
        KeyCode::Char('0') => app.set_level(None),
        KeyCode::Char(c @ '1'..='7') => {
            let levels = [
                Level::Trace,
                Level::Debug,
                Level::Info,
                Level::Notice,
                Level::Warn,
                Level::Error,
                Level::Fatal,
            ];
            app.set_level(Some(levels[c as usize - '1' as usize]));
        }
        KeyCode::Char('s') => app.popup = Popup::Services(0),
        KeyCode::Char('H') | KeyCode::F(1) => app.popup = Popup::Help,
        KeyCode::Enter => {
            // New lines must not swap the entry being inspected.
            app.follow = false;
            app.popup = Popup::Detail(0);
        }
        KeyCode::Char('v') => {
            app.anchor = match app.anchor {
                Some(_) => None,
                None => app.view.get(app.cursor).copied(),
            };
            app.follow = false;
        }
        KeyCode::Char('y') => app.copy_selection(),
        KeyCode::Char('Y') => app.copy_all(),
        KeyCode::Char('c') => {
            app.copy_raw = !app.copy_raw;
            app.status = format!(
                "copy mode: {}",
                if app.copy_raw {
                    "raw line"
                } else {
                    "message only"
                }
            );
        }
        KeyCode::Char('t') => app.opts.time = !app.opts.time,
        KeyCode::Char('o') => app.opts.service = !app.opts.service,
        KeyCode::Char('z') => app.opts.emoji = !app.opts.emoji,
        KeyCode::Esc => {
            app.anchor = None;
            app.search = None;
            app.status.clear();
        }
        _ => {}
    }
}

fn handle_mouse(app: &mut App, screen: &Screen, kind: MouseEventKind, row: u16) {
    if app.popup != Popup::None {
        return;
    }
    let index = row
        .checked_sub(screen.body.y)
        .and_then(|r| screen.rows.get(usize::from(r)).copied());
    match kind {
        MouseEventKind::ScrollUp => app.move_by(-3),
        MouseEventKind::ScrollDown => app.move_by(3),
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(i) = index {
                app.anchor = None;
                app.move_to(i);
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if let Some(i) = index {
                if app.anchor.is_none() {
                    app.anchor = app.view.get(app.cursor).copied();
                    app.follow = false;
                }
                app.move_to(i);
            }
        }
        _ => {}
    }
}

/// Run the interactive viewer. Returns the command's exit code, if it finished.
pub fn run(
    app: &mut App,
    source: &mut Source,
    parser: &mut Parser,
    notifier: &mut Notifier,
    grace: Duration,
) -> Result<Option<i32>> {
    let mut terminal = ratatui::try_init()?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste
        );
        hook(info);
    }));
    let result = event_loop(&mut terminal, app, source, parser, notifier, grace);
    let _ = execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    );
    ratatui::restore();
    result.map(|()| source.exit_code)
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    source: &mut Source,
    parser: &mut Parser,
    notifier: &mut Notifier,
    grace: Duration,
) -> Result<()> {
    execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    let started = Instant::now();
    let mut screen = Screen::default();
    let mut ended = false;
    let mut dirty = true;
    // Closing the terminal or `kill` must still run cleanup, so the child is not orphaned.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(unix)]
    for signal in [
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    while !app.quit && !stop.load(std::sync::atomic::Ordering::Relaxed) {
        // Bounded batch so a flood of logs cannot starve the keyboard.
        for _ in 0..2000 {
            match source.rx.try_recv() {
                Ok(Event::Closed) => source.stream_closed(),
                Ok(Event::Status(s)) => {
                    app.link = s;
                    dirty = true;
                }
                Ok(event) => {
                    if let Some((e, backlog)) = parser.ingest(event) {
                        // Sources that cannot date their lines get a startup grace period.
                        let history =
                            backlog.map_or(started.elapsed() < grace, |b| b && !grace.is_zero());
                        if !history {
                            notifier.on_entry(&e);
                        }
                        app.push(e);
                        dirty = true;
                    }
                }
                Err(_) => break,
            }
        }
        if !ended && source.finished() {
            ended = true;
            app.live = false;
            app.status = match source.exit_code {
                Some(0) | None => "end of logs · H: help · q: quit".into(),
                Some(c) => format!("command exited with code {c} · q: quit"),
            };
            dirty = true;
        }
        if dirty {
            let info = if notifier.is_empty() {
                String::new()
            } else {
                use std::sync::atomic::Ordering::Relaxed;
                let s = &notifier.stats;
                let error = notifier.last_error().unwrap_or_default();
                format!(
                    "🔔 {} sent {} failed {} dropped {error}",
                    s.sent.load(Relaxed),
                    s.failed.load(Relaxed),
                    s.dropped.load(Relaxed)
                )
            };
            terminal.draw(|f| draw(f, app, &mut screen, &info))?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(50)).unwrap_or(false) {
            loop {
                match event::read()? {
                    Input::Key(k) if k.kind != KeyEventKind::Release => handle_key(app, k),
                    Input::Mouse(m) => handle_mouse(app, &screen, m.kind, m.row),
                    Input::Paste(text) => {
                        if let Some((_, input)) = &mut app.input {
                            input.extend(text.chars().filter(|c| !c.is_control()));
                        }
                    }
                    _ => {}
                }
                if app.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
            dirty = true;
        }
    }
    Ok(())
}
