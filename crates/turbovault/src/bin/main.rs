//! TurboVault Server CLI entry point.

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    match turbovault::cli::run_from_env().await {
        Ok(()) => ExitCode::SUCCESS,
        // The message alone, as written, rather than the error's debug form.
        Err(error) => {
            eprintln!("turbovault: {error}");
            ExitCode::FAILURE
        }
    }
}
