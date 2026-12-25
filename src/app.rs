//! Viewer state, independent of the terminal.
use crate::clipboard::Clipboard;
use crate::filter::Filter;
use crate::model::{Entry, Level};
use crate::render::{text_of, Theme, View};
use anyhow::{anyhow, bail, Result};
use regex::{Regex, RegexBuilder};
use std::collections::{BTreeSet, VecDeque};
use std::io::Write;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prompt {
    Search,
    SearchBack,
    Filter,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Popup {
    None,
    Help,
    Services(usize),
    Detail(u16),
}

/// Smart-case regex; invalid expressions are searched literally.
pub fn search_regex(q: &str) -> Option<Regex> {
    let build = |p: &str| {
        RegexBuilder::new(p)
            .case_insensitive(!q.chars().any(char::is_uppercase))
            .build()
            .ok()
    };
    build(q).or_else(|| build(&regex::escape(q)))
}

pub struct App {
    pub entries: VecDeque<Entry>,
    /// Sequence numbers of the entries passing all filters.
    pub view: VecDeque<u64>,
    pub capacity: usize,
    pub cursor: usize,
    pub top: usize,
    pub page: usize,
    pub hscroll: usize,
    pub wrap: bool,
    pub follow: bool,
    pub opts: View,
    pub theme: Theme,
    pub filter_text: String,
    filter: Filter,
    pub min_level: Option<Level>,
    pub services: BTreeSet<String>,
    pub hidden: BTreeSet<String>,
    pub search: Option<Regex>,
    pub query: String,
    search_back: bool,
    pub input: Option<(Prompt, String)>,
    pub anchor: Option<u64>,
    pub marks: BTreeSet<u64>,
    pub popup: Popup,
    pub status: String,
    pub copy_raw: bool,
    pub errors: u64,
    pub warnings: u64,
    pub quit: bool,
    /// Connection state of the source.
    pub link: String,
    /// Whether new lines can still arrive.
    pub live: bool,
    clipboard: Clipboard,
}

impl App {
    pub fn new(theme: Theme, opts: View, capacity: usize, wrap: bool, follow: bool) -> Self {
        Self {
            entries: VecDeque::new(),
            view: VecDeque::new(),
            capacity: capacity.max(100),
            cursor: 0,
            top: 0,
            page: 20,
            hscroll: 0,
            wrap,
            follow,
            opts,
            theme,
            filter_text: String::new(),
            filter: Filter::All,
            min_level: None,
            services: BTreeSet::new(),
            hidden: BTreeSet::new(),
            search: None,
            query: String::new(),
            search_back: false,
            input: None,
            anchor: None,
            marks: BTreeSet::new(),
            popup: Popup::None,
            status: "H: help".into(),
            copy_raw: true,
            errors: 0,
            warnings: 0,
            quit: false,
            link: String::new(),
            live: follow,
            clipboard: Clipboard::default(),
        }
    }

    pub fn entry(&self, seq: u64) -> Option<&Entry> {
        let first = self.entries.front()?.seq;
        self.entries
            .get(usize::try_from(seq.checked_sub(first)?).ok()?)
    }

    pub fn current(&self) -> Option<&Entry> {
        self.entry(*self.view.get(self.cursor)?)
    }

    fn visible(&self, e: &Entry) -> bool {
        // Container events stay visible so that a restart is never a silent gap.
        !self.hidden.contains(&e.service)
            && (e.format == "event"
                || (self
                    .min_level
                    .is_none_or(|m| e.level.is_some_and(|l| l >= m))
                    && self.filter.matches(e)))
    }

    pub fn push(&mut self, e: Entry) {
        match e.level {
            _ if e.continuation => {}
            Some(Level::Error | Level::Fatal) => self.errors += 1,
            Some(Level::Warn) => self.warnings += 1,
            _ => {}
        }
        if !e.service.is_empty() {
            self.services.insert(e.service.clone());
        }
        if self.visible(&e) {
            self.view.push_back(e.seq);
        }
        self.entries.push_back(e);
        while self.entries.len() > self.capacity {
            let Some(old) = self.entries.pop_front() else {
                break;
            };
            self.marks.remove(&old.seq);
            if self.view.front() == Some(&old.seq) {
                self.view.pop_front();
                self.cursor = self.cursor.saturating_sub(1);
                self.top = self.top.saturating_sub(1);
            }
        }
        if self.follow {
            self.cursor = self.last();
        }
    }

    fn last(&self) -> usize {
        self.view.len().saturating_sub(1)
    }

    pub fn move_to(&mut self, index: usize) {
        self.cursor = index.min(self.last());
        // Leaving the bottom pauses following, like less +F.
        if self.cursor < self.last() {
            self.follow = false;
        }
    }

    pub fn move_by(&mut self, delta: isize) {
        self.move_to(self.cursor.saturating_add_signed(delta));
    }

    pub fn toggle_follow(&mut self) {
        self.follow = !self.follow;
        if self.follow {
            self.cursor = self.last();
        }
    }

    /// Recompute the view, keeping the cursor near the same line.
    pub fn refilter(&mut self) {
        let here = self.view.get(self.cursor).copied().unwrap_or(0);
        let view: VecDeque<u64> = self
            .entries
            .iter()
            .filter(|e| self.visible(e))
            .map(|e| e.seq)
            .collect();
        self.view = view;
        self.cursor = if self.follow {
            self.last()
        } else {
            self.view.partition_point(|&s| s < here).min(self.last())
        };
        self.top = self.cursor;
    }

    pub fn set_filter(&mut self, expr: &str) -> Result<()> {
        self.filter = Filter::parse(expr)?;
        self.filter_text = expr.trim().to_string();
        self.refilter();
        Ok(())
    }

    pub fn set_level(&mut self, level: Option<Level>) {
        self.min_level = level;
        self.refilter();
    }

    fn line_text(&self, e: &Entry) -> String {
        let v = View {
            emoji: false,
            ..self.opts
        };
        text_of(&self.theme.segments(e, v, None))
    }

    /// Jump to the next view index after (or before) the cursor matching `test`, wrapping around.
    fn jump(&mut self, backwards: bool, test: impl Fn(&Self, &Entry) -> bool) -> bool {
        let len = self.view.len();
        for step in 1..=len {
            let i = if backwards {
                (self.cursor + len - step) % len
            } else {
                (self.cursor + step) % len
            };
            if self.entry(self.view[i]).is_some_and(|e| test(self, e)) {
                self.follow = false;
                self.cursor = i;
                return true;
            }
        }
        false
    }

    pub fn start_search(&mut self, query: &str, backwards: bool) {
        self.search_back = backwards;
        if !query.is_empty() {
            self.query = query.to_string();
        }
        self.search = search_regex(&self.query).filter(|_| !self.query.is_empty());
        self.next_match(false);
    }

    pub fn next_match(&mut self, reverse: bool) {
        let Some(re) = self.search.clone() else {
            return;
        };
        let found = self.jump(self.search_back != reverse, |a, e| {
            re.is_match(&a.line_text(e))
        });
        self.status = if found {
            format!("/{}", self.query)
        } else {
            format!("pattern not found: {}", self.query)
        };
    }

    pub fn next_error(&mut self, reverse: bool) {
        if !self.jump(reverse, |_, e| {
            !e.continuation && e.level >= Some(Level::Error)
        }) {
            self.status = "no errors in view".into();
        }
    }

    pub fn next_mark(&mut self) {
        if !self.jump(false, |a, e| a.marks.contains(&e.seq)) {
            self.status = "no bookmarks (press m)".into();
        }
    }

    pub fn toggle_mark(&mut self) {
        if let Some(seq) = self.view.get(self.cursor).copied() {
            if !self.marks.remove(&seq) {
                self.marks.insert(seq);
            }
        }
    }

    /// View index range of the visual selection (or just the cursor).
    pub fn selection(&self) -> (usize, usize) {
        let other = self.anchor.map_or(self.cursor, |seq| {
            self.view.partition_point(|&s| s < seq).min(self.last())
        });
        (other.min(self.cursor), other.max(self.cursor))
    }

    /// Text of view lines `from..=to` (0-based).
    pub fn text_range(&self, from: usize, to: usize) -> String {
        self.view
            .iter()
            .skip(from)
            .take(to.saturating_sub(from) + 1)
            .filter_map(|&s| self.entry(s))
            .map(|e| {
                if self.copy_raw {
                    e.raw.as_str()
                } else {
                    e.message.as_str()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn copy_text(&mut self, text: &str) {
        if text.is_empty() {
            self.status = "nothing to copy".into();
            return;
        }
        let lines = text.lines().count();
        self.status = match self.clipboard.copy(text) {
            Ok(how) => format!("📋 copied {lines} line(s) via {how}"),
            Err(e) => format!("copy failed: {e}"),
        };
    }

    pub fn copy_selection(&mut self) {
        let (a, b) = self.selection();
        let text = self.text_range(a, b);
        self.anchor = None;
        self.copy_text(&text);
    }

    pub fn copy_all(&mut self) {
        let text = self.text_range(0, self.last());
        self.copy_text(&text);
    }

    fn write_file(&mut self, path: &str, overwrite: bool) -> Result<()> {
        if path.is_empty() {
            bail!("usage: :write <path>");
        }
        let mut open = std::fs::OpenOptions::new();
        open.write(true);
        if overwrite {
            open.create(true).truncate(true);
        } else {
            open.create_new(true);
        }
        let mut file = open
            .open(path)
            .map_err(|e| anyhow!("{path}: {e} (:write! overwrites)"))?;
        writeln!(file, "{}", self.text_range(0, self.last()))?;
        self.status = format!("💾 wrote {} lines to {path}", self.view.len());
        Ok(())
    }

    /// Run a `:` command.
    pub fn command(&mut self, line: &str) -> Result<()> {
        let line = line.trim();
        let (cmd, arg) = line
            .split_once(' ')
            .map_or((line, ""), |(c, a)| (c, a.trim()));
        let number = |s: &str| s.parse::<usize>().map_err(|_| anyhow!("not a number: {s}"));
        match cmd {
            "" => {}
            "q" | "quit" => self.quit = true,
            "help" => self.popup = Popup::Help,
            "p" | "page" => {
                let page = number(arg)?.max(1);
                self.move_to((page - 1).saturating_mul(self.page));
                self.top = self.cursor;
            }
            "copy" | "y" => match arg {
                "" => self.copy_selection(),
                "all" => self.copy_all(),
                range => {
                    let (a, b) = range.split_once('-').unwrap_or((range, range));
                    let (a, b) = (number(a)?.max(1), number(b)?);
                    if b < a {
                        bail!("invalid range");
                    }
                    let text = self.text_range(a - 1, b - 1);
                    self.copy_text(&text);
                }
            },
            "w" | "write" => self.write_file(arg, false)?,
            "w!" | "write!" => self.write_file(arg, true)?,
            "filter" | "f" => self.set_filter(arg)?,
            "clear" => {
                self.entries.clear();
                self.view.clear();
                self.marks.clear();
                (self.cursor, self.top, self.errors, self.warnings) = (0, 0, 0, 0);
            }
            n if n.chars().all(|c| c.is_ascii_digit()) => {
                self.move_to(number(n)?.saturating_sub(1))
            }
            other => bail!("unknown command: {other}"),
        }
        Ok(())
    }

    pub fn submit(&mut self) {
        let Some((kind, text)) = self.input.take() else {
            return;
        };
        let result = match kind {
            Prompt::Search | Prompt::SearchBack => {
                self.start_search(&text, kind == Prompt::SearchBack);
                Ok(())
            }
            Prompt::Filter => self.set_filter(&text),
            Prompt::Command => self.command(&text),
        };
        if let Err(e) = result {
            self.status = format!("⚠ {e}");
        }
    }
}
