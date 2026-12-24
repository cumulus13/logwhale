//! Clipboard: Termux, native, then OSC 52 (works over SSH).
use anyhow::{bail, Result};
use base64::Engine;
use std::io::Write;
use std::process::{Command, Stdio};

const OSC52_LIMIT: usize = 100_000;

#[derive(Default)]
pub struct Clipboard {
    // Kept alive because X11 clipboard contents are served by the owner.
    #[cfg(not(target_os = "android"))]
    native: Option<arboard::Clipboard>,
}

fn termux(text: &str) -> bool {
    let Ok(mut child) = Command::new("termux-clipboard-set")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let wrote = child
        .stdin
        .take()
        .is_some_and(|mut s| s.write_all(text.as_bytes()).is_ok());
    child.wait().is_ok_and(|s| s.success()) && wrote
}

impl Clipboard {
    /// Copy and return the method used.
    pub fn copy(&mut self, text: &str) -> Result<&'static str> {
        if std::env::var_os("TERMUX_VERSION").is_some() && termux(text) {
            return Ok("termux");
        }
        #[cfg(not(target_os = "android"))]
        if std::env::var_os("SSH_TTY").is_none() {
            if self.native.is_none() {
                self.native = arboard::Clipboard::new().ok();
            }
            if self
                .native
                .as_mut()
                .is_some_and(|c| c.set_text(text).is_ok())
            {
                return Ok("clipboard");
            }
        }
        if text.len() > OSC52_LIMIT {
            bail!("too large for terminal clipboard; use :write <file>");
        }
        let data = base64::engine::general_purpose::STANDARD.encode(text);
        let mut out = std::io::stdout();
        write!(out, "\x1b]52;c;{data}\x07")?;
        out.flush()?;
        Ok("OSC52")
    }
}
