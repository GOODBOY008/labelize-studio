use anyhow::{ensure, Result};
use clap::{Parser, Subcommand};
use labelize_printer_core::{
    engine::protocol::{Envelope, Response, PROTOCOL},
    paths::atomic_write,
};
use labelize_studio_engine::{execute, identity, read_bounded};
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
            let result = execute(request.operation);
            let response_value = match result {
                Ok(value) => Response {
                    engine: identity(),
                    result: Some(value),
                    error: None,
                },
                Err(error) => Response {
                    engine: identity(),
                    result: None,
                    error: Some(format!("{error:#}")),
                },
            };
            atomic_write(&response, &serde_json::to_vec(&response_value)?)
        }
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
