//! Line sources: child process, file or stdin.
use anyhow::{Context, Result};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};

pub enum Event {
    Line(String),
    /// One stream ended.
    Closed,
}

pub struct Source {
    pub rx: Receiver<Event>,
    child: Option<Child>,
    open: usize,
    group: bool,
    pub exit_code: Option<i32>,
}

/// Read lines lossily with a hard cap, so a stream without newlines cannot exhaust memory.
fn pump(reader: impl Read + Send + 'static, tx: SyncSender<Event>) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match (&mut reader).take(256 * 1024).read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx
                        .send(Event::Line(String::from_utf8_lossy(&buf).into_owned()))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
        let _ = tx.send(Event::Closed);
    });
}

impl Source {
    fn new(rx: Receiver<Event>, child: Option<Child>, open: usize, group: bool) -> Self {
        Self {
            rx,
            child,
            open,
            group,
            exit_code: None,
        }
    }

    /// `isolate` puts the child in its own process group (TUI mode), so that the
    /// whole tree, including compose plugins, can be stopped on exit.
    pub fn command(argv: &[String], isolate: bool) -> Result<Self> {
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        if isolate {
            std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("cannot run '{}'", argv[0]))?;
        let (tx, rx) = mpsc::sync_channel(8192);
        pump(child.stdout.take().context("stdout")?, tx.clone());
        pump(child.stderr.take().context("stderr")?, tx);
        Ok(Self::new(rx, Some(child), 2, isolate))
    }

    pub fn file(path: &Path) -> Result<Self> {
        let f =
            std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let (tx, rx) = mpsc::sync_channel(8192);
        pump(f, tx);
        Ok(Self::new(rx, None, 1, false))
    }

    pub fn stdin() -> Self {
        let (tx, rx) = mpsc::sync_channel(8192);
        pump(std::io::stdin(), tx);
        Self::new(rx, None, 1, false)
    }

    pub fn stream_closed(&mut self) {
        self.open = self.open.saturating_sub(1);
    }

    /// True once all streams ended; also reaps the child.
    pub fn finished(&mut self) -> bool {
        if self.open > 0 {
            return false;
        }
        if let Some(child) = &mut self.child {
            match child.try_wait() {
                Ok(Some(status)) => self.exit_code = Some(status.code().unwrap_or(1)),
                Ok(None) => return false,
                Err(_) => self.exit_code = Some(1),
            }
            self.child = None;
        }
        true
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            #[cfg(unix)]
            if self.group {
                let _ = Command::new("kill")
                    .args(["-TERM", "--", &format!("-{}", child.id())])
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = self.group;
    }
}
