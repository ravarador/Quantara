//! The command line, shared by two programs:
//!
//! - `tradingctl backup copy|prune`, a console program, for running by hand;
//! - `tradingtask copy|prune`, built for the Windows "windows" subsystem, so a scheduled run every 5 minutes never
//!   opens a console window. It has no console to print to, so `--log` and the status file are where its results go.
//!
//! `copy <from> <to> [--settle-seconds N] [--status FILE] [--log FILE]`
//! `prune <dir> --keep-days N [--monthly-firsts M] [--dry-run] [--log FILE]`
//!
//! Exit code 0 means everything worked, 1 that something failed (the scheduled task then shows a failed last run), 2 a
//! usage error.

use crate::{Policy, iso_utc, run_copy, run_prune, status_json};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

pub const USAGE: &str = "usage:\n  copy <from> <to> [--settle-seconds N] [--status FILE] [--log FILE]\n  \
                         prune <dir> --keep-days N [--monthly-firsts M] [--dry-run] [--log FILE]";

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

struct Args {
    positional: Vec<String>,
    options: Vec<(String, Option<String>)>,
}

fn parse_args(raw: &[String]) -> Result<Args, String> {
    let mut a = Args {
        positional: vec![],
        options: vec![],
    };
    let mut i = 0;
    while i < raw.len() {
        let x = &raw[i];
        if x == "--dry-run" {
            a.options.push((x.clone(), None));
        } else if x.starts_with("--") {
            let v = raw.get(i + 1).ok_or(format!("{x} needs a value"))?;
            a.options.push((x.clone(), Some(v.clone())));
            i += 1;
        } else {
            a.positional.push(x.clone());
        }
        i += 1;
    }
    Ok(a)
}

impl Args {
    fn value(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.as_deref())
    }
    fn number(&self, name: &str) -> Result<Option<u32>, String> {
        self.value(name)
            .map(|v| {
                v.parse::<u32>()
                    .map_err(|_| format!("{name} must be a whole number"))
            })
            .transpose()
    }
    fn flag(&self, name: &str) -> bool {
        self.options.iter().any(|(k, _)| k == name)
    }
    fn check_known(&self, known: &[&str]) -> Result<(), String> {
        match self
            .options
            .iter()
            .find(|(k, _)| !known.contains(&k.as_str()))
        {
            Some((k, _)) => Err(format!("unknown option {k}")),
            None => Ok(()),
        }
    }
}

/// What a run reports: lines for standard output, and errors for standard error. Both also go to `--log`.
#[derive(Default)]
struct Out {
    lines: Vec<String>,
    errors: Vec<String>,
}

fn copy(a: &Args, from: &str, to: &str, out: &mut Out) -> Result<(), String> {
    a.check_known(&["--settle-seconds", "--status", "--log"])?;
    let settle = i64::from(a.number("--settle-seconds")?.unwrap_or(120)) * 1000;
    let now = now_ms();
    let result = run_copy(&PathBuf::from(from), &PathBuf::from(to), now, settle);
    let copied = match &result {
        Ok(r) => {
            for (n, len) in &r.copied {
                out.lines.push(format!("copied {n} ({len} bytes)"));
            }
            out.errors.extend(r.errors.iter().cloned());
            r.copied.len()
        }
        Err(e) => {
            out.errors.push(format!("{to}: {e}"));
            0
        }
    };
    if let Some(path) = a.value("--status")
        && let Err(e) = std::fs::write(path, status_json(now_ms(), copied, &out.errors))
    {
        out.errors.push(format!("status file {path}: {e}"));
    }
    out.lines.push(format!(
        "{} copy finished: {copied} copied, {} errors",
        iso_utc(now),
        out.errors.len()
    ));
    Ok(())
}

fn prune(a: &Args, dir: &str, out: &mut Out) -> Result<(), String> {
    a.check_known(&["--keep-days", "--monthly-firsts", "--dry-run", "--log"])?;
    let p = Policy {
        keep_days: a.number("--keep-days")?.ok_or("--keep-days is required")?,
        monthly_firsts: a.number("--monthly-firsts")?.unwrap_or(0),
    };
    if p.keep_days == 0 {
        return Err("--keep-days must be at least 1".into());
    }
    let dry = a.flag("--dry-run");
    let now = now_ms();
    // A folder that can't be read, such as an unplugged drive, is a failed run, not a usage error.
    match run_prune(&PathBuf::from(dir), now, p, dry) {
        Ok(r) => {
            for n in &r.deleted {
                let verb = if dry { "would delete" } else { "deleted" };
                out.lines.push(format!("{verb} {n}"));
            }
            out.errors.extend(r.errors);
            out.lines.push(format!(
                "{} prune finished: {} deleted, {} errors",
                iso_utc(now),
                if dry { 0 } else { r.deleted.len() },
                out.errors.len()
            ));
        }
        Err(e) => out.errors.push(format!("{dir}: {e}")),
    }
    Ok(())
}

/// Runs one command. `Ok(true)` means it all worked, `Ok(false)` that something failed, and `Err` a usage error.
pub fn run(raw: &[String]) -> Result<bool, String> {
    let (cmd, rest) = raw.split_first().ok_or("no command")?;
    let a = parse_args(rest)?;
    let mut out = Out::default();
    match (cmd.as_str(), a.positional.as_slice()) {
        ("copy", [from, to]) => copy(&a, from, to, &mut out)?,
        ("prune", [dir]) => prune(&a, dir, &mut out)?,
        _ => return Err("unknown command or wrong number of arguments".into()),
    }
    if let Some(path) = a.value("--log") {
        let text: String = out
            .lines
            .iter()
            .map(|l| format!("{l}\n"))
            .chain(out.errors.iter().map(|e| format!("error {e}\n")))
            .collect();
        let appended = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| f.write_all(text.as_bytes()));
        if let Err(e) = appended {
            out.errors.push(format!("log file {path}: {e}"));
        }
    }
    for l in &out.lines {
        println!("{l}");
    }
    for e in &out.errors {
        eprintln!("error {e}");
    }
    Ok(out.errors.is_empty())
}

/// Runs one command and turns the result into the exit code, with `usage` after a usage error.
pub fn exit_code(raw: &[String], usage: &str) -> ExitCode {
    match run(raw) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("{e}\n{usage}");
            ExitCode::from(2)
        }
    }
}
