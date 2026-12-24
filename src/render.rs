//! Turn entries into styled segments, shared by the TUI and plain output.
use crate::config::HighlightCfg;
use crate::model::{Entry, Level};
use anyhow::{anyhow, Result};
use ratatui::style::{Color, Modifier, Style};
use regex::Regex;
use std::str::FromStr;
use std::sync::LazyLock;
use unicode_width::UnicodeWidthChar;

pub type Segment = (String, Style);

#[derive(Debug, Clone, Copy)]
pub struct View {
    pub emoji: bool,
    pub time: bool,
    pub service: bool,
}

pub struct Theme {
    rules: Vec<(Regex, Style)>,
}

const SERVICE_COLORS: [Color; 10] = [
    Color::Cyan,
    Color::Magenta,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::LightCyan,
    Color::LightMagenta,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightBlue,
];

pub fn service_color(name: &str) -> Color {
    let h = name.bytes().fold(2166136261u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(16777619)
    });
    SERVICE_COLORS[h as usize % SERVICE_COLORS.len()]
}

pub fn level_style(level: Option<Level>) -> Style {
    let s = Style::default();
    match level {
        Some(Level::Trace) => s.fg(Color::DarkGray),
        Some(Level::Debug) => s.fg(Color::Blue),
        Some(Level::Info) => s.fg(Color::Green),
        Some(Level::Notice) => s.fg(Color::Cyan),
        Some(Level::Warn) => s.fg(Color::Yellow),
        Some(Level::Error) => s.fg(Color::Red),
        Some(Level::Fatal) => s
            .fg(Color::White)
            .bg(Color::Red)
            .add_modifier(Modifier::BOLD),
        None => s.fg(Color::Gray),
    }
}

static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?P<str>"[^"]{0,200}")|(?P<url>https?://[^\s"']+)|(?P<key>\b[A-Za-z_][\w.]*=)"#,
        r"|(?P<ip>\b(?:\d{1,3}\.){3}\d{1,3}(?::\d+)?\b)|(?P<method>\b(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b)",
        r"|→ (?P<status>\d{3})\b|(?P<num>\b\d+(?:\.\d+)?(?:ms|s|MB|KB|GB|%)?\b)"
    ))
    .expect("static regex")
});

/// Apply `style` to the byte range of the concatenated segment text.
fn paint(segments: Vec<Segment>, start: usize, end: usize, style: Style) -> Vec<Segment> {
    let mut out = Vec::with_capacity(segments.len() + 2);
    let mut pos = 0;
    for (text, base) in segments {
        let len = text.len();
        let a = start.saturating_sub(pos).min(len);
        let b = end.saturating_sub(pos).min(len);
        if a < b {
            if a > 0 {
                out.push((text[..a].to_string(), base));
            }
            out.push((text[a..b].to_string(), base.patch(style)));
            if b < len {
                out.push((text[b..].to_string(), base));
            }
        } else {
            out.push((text, base));
        }
        pos += len;
    }
    out
}

pub fn text_of(segments: &[Segment]) -> String {
    segments.iter().map(|(t, _)| t.as_str()).collect()
}

impl Theme {
    pub fn new(highlights: &[HighlightCfg]) -> Result<Self> {
        let rules = highlights
            .iter()
            .map(|h| {
                let color = Color::from_str(&h.color)
                    .map_err(|_| anyhow!("unknown color '{}'", h.color))?;
                Ok((
                    Regex::new(&h.pattern)?,
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ))
            })
            .collect::<Result<_>>()?;
        Ok(Self { rules })
    }

    pub fn segments(&self, e: &Entry, v: View, search: Option<&Regex>) -> Vec<Segment> {
        let plain = Style::default();
        let dim = plain.fg(Color::DarkGray);
        let mut out: Vec<Segment> = Vec::new();
        let marker = if v.emoji {
            e.level.map_or("⚪", Level::emoji)
        } else {
            e.level.map_or("---", Level::tag)
        };
        out.push((format!("{marker} "), level_style(e.level)));
        if v.service && !e.container.is_empty() {
            let style = plain
                .fg(service_color(&e.service))
                .add_modifier(Modifier::BOLD);
            out.push((format!("{:<14} ", e.container), style));
            out.push(("│ ".into(), dim));
        }
        if v.time && !e.time.is_empty() {
            out.push((format!("{} ", e.time), dim));
        }
        let base = match e.level {
            Some(Level::Error | Level::Fatal) => plain.fg(Color::LightRed),
            Some(Level::Warn) => plain.fg(Color::LightYellow),
            Some(Level::Trace | Level::Debug) => plain.fg(Color::Gray),
            _ => plain,
        };
        let offset: usize = out.iter().map(|(t, _)| t.len()).sum();
        out.push((e.message.clone(), base));

        for c in TOKENS.captures_iter(&e.message) {
            let (name, m) = ["str", "url", "key", "ip", "method", "status", "num"]
                .iter()
                .find_map(|n| c.name(n).map(|m| (*n, m)))
                .expect("one group matches");
            let style = match name {
                "str" => plain.fg(Color::Green),
                "url" => plain.fg(Color::Blue).add_modifier(Modifier::UNDERLINED),
                "key" => plain.fg(Color::Cyan),
                "ip" => plain.fg(Color::Magenta),
                "method" => plain.add_modifier(Modifier::BOLD),
                "status" => match m.as_str().as_bytes()[0] {
                    b'5' => plain.fg(Color::Red),
                    b'4' => plain.fg(Color::Yellow),
                    b'3' => plain.fg(Color::Cyan),
                    _ => plain.fg(Color::Green),
                },
                _ => plain.fg(Color::LightBlue),
            };
            out = paint(out, offset + m.start(), offset + m.end(), style);
        }
        let marks = self.rules.iter().map(|(r, s)| (r, *s));
        let found = search.map(|r| (r, Style::default().fg(Color::Black).bg(Color::Yellow)));
        for (regex, style) in marks.chain(found) {
            let text = text_of(&out);
            for m in regex.find_iter(&text).filter(|m| !m.is_empty()) {
                out = paint(out, m.start(), m.end(), style);
            }
        }
        out
    }
}

/// Split segments into display rows, applying wrap or horizontal scroll.
pub fn layout(segments: &[Segment], width: usize, wrap: bool, hscroll: usize) -> Vec<Vec<Segment>> {
    let width = width.max(2);
    let mut rows: Vec<Vec<Segment>> = vec![Vec::new()];
    let (mut used, mut skipped) = (0, 0);
    'outer: for (text, style) in segments {
        let mut chunk = String::new();
        for c in text.chars() {
            let w = c.width().unwrap_or(0);
            if !wrap && skipped < hscroll {
                skipped += w;
                continue;
            }
            if used + w > width {
                if !wrap {
                    rows.last_mut()
                        .expect("row")
                        .push((std::mem::take(&mut chunk), *style));
                    break 'outer;
                }
                rows.last_mut()
                    .expect("row")
                    .push((std::mem::take(&mut chunk), *style));
                if rows.len() >= 200 {
                    break 'outer;
                }
                rows.push(Vec::new());
                used = 0;
            }
            chunk.push(c);
            used += w;
        }
        if !chunk.is_empty() {
            rows.last_mut().expect("row").push((chunk, *style));
        }
    }
    rows
}

pub fn ansi(segments: &[Segment]) -> String {
    let code = |c: Color, bg: bool| -> Option<String> {
        let base = if bg { 40 } else { 30 };
        let n = match c {
            Color::Black => 0,
            Color::Red => 1,
            Color::Green => 2,
            Color::Yellow => 3,
            Color::Blue => 4,
            Color::Magenta => 5,
            Color::Cyan => 6,
            Color::Gray => 7,
            Color::DarkGray => 60,
            Color::LightRed => 61,
            Color::LightGreen => 62,
            Color::LightYellow => 63,
            Color::LightBlue => 64,
            Color::LightMagenta => 65,
            Color::LightCyan => 66,
            Color::White => 67,
            Color::Rgb(r, g, b) => return Some(format!("{};2;{r};{g};{b}", base + 8)),
            Color::Indexed(i) => return Some(format!("{};5;{i}", base + 8)),
            Color::Reset => return None,
        };
        Some((base + n).to_string())
    };
    let mut out = String::new();
    for (text, s) in segments {
        let mut codes = Vec::new();
        if s.add_modifier.contains(Modifier::BOLD) {
            codes.push("1".to_string());
        }
        if s.add_modifier.contains(Modifier::UNDERLINED) {
            codes.push("4".to_string());
        }
        codes.extend(s.fg.and_then(|c| code(c, false)));
        codes.extend(s.bg.and_then(|c| code(c, true)));
        if codes.is_empty() {
            out.push_str(text);
        } else {
            out.push_str(&format!("\x1b[{}m{text}\x1b[0m", codes.join(";")));
        }
    }
    out
}
