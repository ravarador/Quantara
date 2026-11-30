//! The tradingctl program: see the library for the commands.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = tradingctl::files_command(&args) {
        return code;
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("tradingctl: can't start: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(tradingctl::run(args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tradingctl: {e:#}");
            ExitCode::FAILURE
        }
    }
}
