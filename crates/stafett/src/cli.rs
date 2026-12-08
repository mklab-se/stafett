//! CLI argument definitions using clap.

use anyhow::Result;
use clap::Parser;

/// Shared memory for all your AI harnesses.
#[derive(Parser)]
#[command(name = "stafett")]
#[command(author, version, about)]
#[command(long_about = "Shared memory for all your AI harnesses.\n\n\
    Stafett (Swedish for relay race) lets Claude, ChatGPT, Gemini, Copilot and \
    other AI harnesses hand context to each other: one shared, self-organizing \
    memory that any of them can store to and recall from. This early release \
    reserves the name; the memory service is coming.")]
#[command(propagate_version = true)]
pub struct Cli {
    /// Increase output verbosity (-v for debug, -vv for trace)
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    /// Suppress non-essential output
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Disable colored output
    #[arg(long, global = true)]
    pub no_color: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(clap::Subcommand)]
pub enum Commands {
    /// Manage AI features (shows status when run without a subcommand)
    Ai {
        #[command(subcommand)]
        command: Option<AiCommands>,
    },

    /// Generate shell completions
    Completion {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: Shell,
    },

    /// Show version information
    Version,
}

#[derive(clap::Subcommand)]
pub enum AiCommands {
    /// Test AI integration by sending a message
    Test {
        /// Message to send (default: "Say hello in one sentence.")
        message: Option<String>,
    },
    /// Enable AI features for stafett
    Enable,
    /// Disable AI features for stafett
    Disable,
    /// Interactively configure AI provider and model settings
    Config,
    /// Show AI status (same as running `stafett ai` without a subcommand)
    Status,
}

/// Shells supported by `stafett completion`.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    Powershell,
}

impl Cli {
    /// Dispatch to the selected subcommand.
    pub async fn run(self) -> Result<()> {
        match self.command {
            Some(Commands::Ai { command }) => crate::commands::ai::run(command).await,
            Some(Commands::Completion { shell }) => {
                crate::commands::completion::generate_completions(shell);
                Ok(())
            }
            Some(Commands::Version) => {
                crate::banner::print_banner_with_version();
                Ok(())
            }
            // No subcommand: show who we are until the memory commands land.
            None => {
                crate::banner::print_banner_with_version();
                println!(
                    " The shared memory service is coming soon. Run `stafett --help` for what works today."
                );
                Ok(())
            }
        }
    }
}
