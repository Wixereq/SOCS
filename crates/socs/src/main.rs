use anyhow::Result;
use clap::{Parser, Subcommand};
use socs::ipc::{self, Command};

#[derive(Parser)]
#[command(version, about = "Simple Open Clipping Software")]
struct Cli {
    #[arg(long, hide = true)]
    engine: bool,
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Start recording using the saved settings
    Start,
    /// Stop recording and keep the current replay available
    Stop,
    /// Save the current replay as an MP4
    Save,
    /// Show recording, audio, hardware, and replay status
    Status,
    /// Shut down the recording engine
    Quit,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.engine { return ipc::serve(); }
    let action = cli.command.unwrap_or(Action::Status);
    let command = match action {
        Action::Start => { ipc::launch()?; Command::Start }
        Action::Stop => Command::Stop,
        Action::Save => Command::Save,
        Action::Status => Command::Status,
        Action::Quit => Command::Quit,
    };
    let result = ipc::request(command)?;
    if let Some(path) = result.as_str() {
        println!("{path}");
    } else if !result.is_null() {
        println!("{}", serde_json::to_string_pretty(&result)?);
    }
    Ok(())
}
