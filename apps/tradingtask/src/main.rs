//! tradingtask: the backup copy and clean-up that the scheduled tasks run (Doc 11, 11.9; Doc 14, 14.5). It runs the
//! same commands as `tradingctl backup copy` and `tradingctl backup prune`, from `backupfiles`. Built for the Windows
//! "windows" subsystem, it runs detached from any console, so a run every 5 minutes never flashes a window on your
//! screen; its results go to `--log` and the status file. `--version` names its build, which the release script
//! checks (Doc 14, 14.8). The attribute is ignored off Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

const USAGE: &str = "\
Usage:
  tradingtask copy <from> <to> [--settle-seconds N] [--status FILE] [--log FILE]
  tradingtask prune <dir> --keep-days N [--monthly-firsts M] [--dry-run] [--log FILE]
  tradingtask --version";

/// What `--version` prints: the release script sets TRADING_COMMIT (Doc 14, 14.8).
fn version_line() -> String {
    format!(
        "tradingtask {} (commit {}, features: none)",
        env!("CARGO_PKG_VERSION"),
        option_env!("TRADING_COMMIT").unwrap_or("dev")
    )
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && args[0] == "--version" {
        println!("{}", version_line());
        return ExitCode::SUCCESS;
    }
    backupfiles::cli::exit_code(&args, USAGE)
}
