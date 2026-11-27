//! What the user commands ask you and tell you (Stage 5, B12). [`Console`] is the real one; tests script their own.

use anyhow::{Result, bail};
use ops::secrets::Secret;
use std::io::{self, BufRead, IsTerminal, Write};

/// A person at a console.
pub trait Terminal {
    /// Shows `prompt` and reads one line, shown as you type it, such as the username. Without its line ending.
    fn visible(&mut self, prompt: &str) -> io::Result<String>;
    /// Shows `prompt` and reads one line that is never shown: a password or a PIN.
    fn hidden(&mut self, prompt: &str) -> io::Result<Secret>;
    /// A line for you: why a value was refused, or what was done. Never a password or a PIN.
    fn say(&mut self, text: &str);
}

/// The console tradingctl runs in. Hidden lines are read by rpassword from the console itself (`CONIN$` on Windows,
/// `/dev/tty` elsewhere) with echo turned off, and the console is put back as it was afterwards, even after Ctrl+C.
pub struct Console(());

impl Console {
    /// Refuses unless tradingctl's input is a console, so a password or PIN can never come from a file or a pipe,
    /// where it could be kept.
    pub fn open() -> Result<Console> {
        if !io::stdin().is_terminal() {
            bail!(
                "the user commands need a console window: they ask for the password and the PIN there, and never \
                 read them from a file or a pipe"
            );
        }
        Ok(Console(()))
    }
}

impl Terminal for Console {
    fn visible(&mut self, prompt: &str) -> io::Result<String> {
        {
            let mut out = io::stdout().lock();
            out.write_all(prompt.as_bytes())?;
            out.flush()?;
        }
        let mut line = String::new();
        if io::stdin().lock().read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the input ended",
            ));
        }
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }

    fn hidden(&mut self, prompt: &str) -> io::Result<Secret> {
        rpassword::prompt_password(prompt).map(Secret::new)
    }

    fn say(&mut self, text: &str) {
        println!("{text}");
    }
}
