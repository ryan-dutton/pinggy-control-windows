//! pinggy-control — Windows system tray control for Pinggy SSH tunnels.
//!
//! Subcommands:
//!
//! * (no args) → tray mode. Long-running; owns the ssh child processes.
//! * `prefs` → preferences editor. Spawned detached by the tray.
//! * `output <profile-id>` → log tail viewer. Spawned detached by the tray.
//!
//! See ARCHITECTURE.md for the shape of the ports from the Linux extension.

// On Windows, suppress the console window that would otherwise appear when
// double-clicking the exe. This is the standard Rust idiom for a GUI app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Result;
use clap::{Parser, Subcommand};

mod icons;
mod output;
mod paths;
mod prefs;
mod process_manager;
mod profile;
mod tray;

#[derive(Parser)]
#[command(
    name = "pinggy-control",
    about = "System-tray control for Pinggy SSH tunnels",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open the preferences window (normally spawned by the tray).
    Prefs,
    /// Open the log viewer for a profile.
    Output {
        /// The profile id (UUID) as stored in profiles.json.
        profile_id: String,
    },
    /// Print resolved paths and exit — for troubleshooting.
    Paths,
}

fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();
    match cli.command {
        None => tray::run(),
        Some(Command::Prefs) => prefs::run(),
        Some(Command::Output { profile_id }) => output::run(profile_id),
        Some(Command::Paths) => {
            println!("config dir    : {}", paths::config_dir()?.display());
            println!("profiles.json : {}", paths::profiles_path()?.display());
            println!("logs dir      : {}", paths::logs_dir()?.display());
            Ok(())
        }
    }
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}
