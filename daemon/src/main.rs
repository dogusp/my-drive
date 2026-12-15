//! `my-drived`: the entry point. It takes the process protections first, reads the command
//! line, starts logging and the Tokio runtime, and runs the service (see the library).

use std::{
    io::{self, Write as _},
    process::ExitCode,
};

use my_drived::{
    VERSION,
    cli::{self, Command},
    exit::Status,
    hardening,
    service::{self, Stop},
};
use tracing::{error, info};

fn main() -> ExitCode {
    // First, before any thread or secret exists (ARCHITECTURE §12).
    let hardened = hardening::disable_core_dumps();

    match cli::parse(std::env::args_os().skip(1)) {
        Ok(Command::Run) => {}
        Ok(Command::Help) => return print(&cli::help()),
        Ok(Command::Version) => return print(&format!("my-drived {VERSION}\n")),
        Err(problem) => {
            // Nothing useful is left to do if standard error is closed.
            let _ = writeln!(
                io::stderr().lock(),
                "my-drived: {problem}\nTry `my-drived --help` for more information."
            );
            return Status::Usage.into();
        }
    }

    if let Err(problem) = my_drive_log::init(my_drive_log::Options::default()) {
        // Only possible if something set a logger before `main`; the daemon runs on without
        // its own, and says so where it still can.
        let _ = writeln!(io::stderr().lock(), "my-drived: {problem}");
    }
    if let Err(problem) = hardened {
        error!(
            error = %problem,
            "cannot turn core dumps off (prctl PR_SET_DUMPABLE); not running, as a crash could \
             leave secrets in a core dump"
        );
        return Status::Failure.into();
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("my-drived")
        .build()
    {
        Ok(runtime) => runtime,
        Err(problem) => {
            error!(error = %problem, "cannot start the async runtime");
            return Status::Failure.into();
        }
    };

    match runtime.block_on(service::run()) {
        Ok(Stop::Terminate | Stop::Interrupt | Stop::BusClosed) => {
            info!("stopped");
            Status::Success.into()
        }
        Err(problem) => {
            error!(error = %my_drive_log::chain(&problem), "cannot run");
            problem.exit_status().into()
        }
    }
}

/// Writes `text` to standard output; a closed or full output is a failure.
fn print(text: &str) -> ExitCode {
    match io::stdout().lock().write_all(text.as_bytes()) {
        Ok(()) => Status::Success.into(),
        Err(_) => Status::Failure.into(),
    }
}
