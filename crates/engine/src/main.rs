use anyhow::{ensure, Result};
use clap::{Parser, Subcommand};
use labelize_printer_core::{
    engine::protocol::{Envelope, PROTOCOL},
    paths::atomic_write,
};
use labelize_studio_engine::{identity, read_bounded, respond};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    version,
    about = "Labelize Studio's independently updatable rendering engine"
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    Info {
        #[arg(long)]
        output: PathBuf,
    },
    Run {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        response: PathBuf,
    },
}
fn run() -> Result<()> {
    match Cli::parse().command {
        Action::Info { output } => atomic_write(&output, &serde_json::to_vec(&identity())?),
        Action::Run { request, response } => {
            // Remain bounded even if a host worker is forcibly terminated.
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(
                    labelize_printer_core::WORKER_TIMEOUT_SECONDS,
                ));
                std::process::exit(124);
            });
            let request: Envelope = serde_json::from_slice(&read_bounded(&request, 1024 * 1024)?)?;
            ensure!(request.protocol == PROTOCOL, "Incompatible engine protocol");
            ensure!(
                matches!(request.device_feedback, None | Some(1)),
                "Unsupported device feedback version"
            );
            let response_value = respond(request.operation, request.device_feedback == Some(1));
            let encoded = serde_json::to_vec(&response_value)?;
            ensure!(
                encoded.len() <= 4 * 1024 * 1024,
                "Engine reply exceeds size limit"
            );
            atomic_write(&response, &encoded)
        }
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
