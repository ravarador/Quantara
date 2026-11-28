//! tradingd: the Windows service (Doc 11, 11.7). It takes no arguments as a service; `--version` prints the build.
//! Its settings come from `C:\ProgramData\Trading\tradingd.toml`, and its logs go where that file says.

use std::process::ExitCode;

/// Service-specific exit codes, which Windows' recovery counts as failures (`sc.exe failureflag tradingd 1`).
#[cfg_attr(not(windows), allow(dead_code))]
mod exit {
    pub const CONFIG: u32 = 1;
    pub const SCHEMA: u32 = 2;
    pub const LOGGING: u32 = 3;
    pub const RUNTIME: u32 = 4;
    pub const INSTALL: u32 = 5;
    pub const LISTEN: u32 = 6;
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--version"] => {
            println!("{}", tradingd::version_line());
            ExitCode::SUCCESS
        }
        [] => run_as_service(),
        _ => {
            eprintln!(
                "Usage: tradingd --version\nAs a Windows service, tradingd takes no arguments (Doc 11, 11.7)."
            );
            ExitCode::from(2)
        }
    }
}

#[cfg(not(windows))]
fn run_as_service() -> ExitCode {
    eprintln!("tradingd runs as a Windows service; on this system only --version works.");
    ExitCode::from(2)
}

#[cfg(windows)]
fn run_as_service() -> ExitCode {
    match service::start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // Usually: started from a prompt rather than by the service manager.
            eprintln!("tradingd: {e}. Start it with sc.exe start tradingd (Doc 11, 11.7).");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod service {
    use super::exit;
    use std::ffi::OsString;
    use std::time::Duration;
    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::{define_windows_service, service_dispatcher};

    const NAME: &str = "tradingd";

    pub fn start() -> windows_service::Result<()> {
        service_dispatcher::start(NAME, ffi_service_main)
    }

    define_windows_service!(ffi_service_main, service_main);

    fn status(state: ServiceState, exit_code: ServiceExitCode) -> ServiceStatus {
        ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code,
            checkpoint: 0,
            wait_hint: if state == ServiceState::StopPending {
                Duration::from_secs(10)
            } else {
                Duration::default()
            },
            process_id: None,
        }
    }

    fn service_main(_args: Vec<OsString>) {
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let handler = move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(true);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        };
        let Ok(handle) = service_control_handler::register(NAME, handler) else {
            return;
        };
        let code = body(stop_rx, &handle);
        let exit_code = if code == 0 {
            ServiceExitCode::Win32(0)
        } else {
            ServiceExitCode::ServiceSpecific(code)
        };
        let _ = handle.set_service_status(status(ServiceState::Stopped, exit_code));
    }

    /// Returns 0, or one of the service-specific exit codes.
    fn body(
        stop: tokio::sync::watch::Receiver<bool>,
        handle: &service_control_handler::ServiceStatusHandle,
    ) -> u32 {
        let config = match ops::config::load(std::path::Path::new(ops::config::DEFAULT_PATH)) {
            Ok(c) => c,
            Err(e) => {
                // No log folder is known yet: write next to the config, where an administrator looks first.
                let _ = std::fs::write(
                    r"C:\ProgramData\Trading\tradingd-config-error.txt",
                    format!("{e}\r\n"),
                );
                return exit::CONFIG;
            }
        };
        let Ok((subscriber, _guard)) = tradingd::file_logger(&config.paths.logs) else {
            return exit::LOGGING;
        };
        let _ = tracing::subscriber::set_global_default(subscriber);
        let wiring = match tradingd::production(&config) {
            Ok(w) => w,
            Err(e) => {
                tracing::error!(event = "SERVICE_FAILED", detail = %e, "can't wire the service");
                return exit::RUNTIME;
            }
        };
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                tracing::error!(event = "SERVICE_FAILED", detail = %e, "can't start the async runtime");
                return exit::RUNTIME;
            }
        };
        if handle
            .set_service_status(status(ServiceState::Running, ServiceExitCode::Win32(0)))
            .is_err()
        {
            return exit::RUNTIME;
        }
        let result = rt.block_on(tradingd::run(wiring, stop));
        let _ =
            handle.set_service_status(status(ServiceState::StopPending, ServiceExitCode::Win32(0)));
        match result {
            Ok(()) => 0,
            Err(tradingd::Refusal::Schema(_)) => exit::SCHEMA,
            Err(tradingd::Refusal::Install(_)) => exit::INSTALL,
            Err(tradingd::Refusal::Listen(_)) => exit::LISTEN,
        }
    }
}
