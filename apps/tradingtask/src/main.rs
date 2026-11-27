//! tradingtask: the backup copy and clean-up that the scheduled tasks run (Doc 11, 11.9; Doc 14, 14.5). Those
//! commands come with the backups in Stage 5's B46, and so does the Windows-subsystem build that keeps the tasks
//! from flashing a console window. Until then it only names its build with `--version`, which the release script
//! checks (Doc 14, 14.8).

use std::process::ExitCode;

/// What `--version` prints: the release script sets TRADING_COMMIT (Doc 14, 14.8).
fn version_line() -> String {
    format!(
        "tradingtask {} (commit {}, features: none)",
        env!("CARGO_PKG_VERSION"),
        option_env!("TRADING_COMMIT").unwrap_or("dev")
    )
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--version" {
        println!("{}", version_line());
        return ExitCode::SUCCESS;
    }
    eprintln!(
        "Usage: tradingtask --version\nThe backup copy and clean-up commands come with the backups (Stage 5, B46)."
    );
    ExitCode::from(2)
}
