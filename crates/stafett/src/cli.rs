//! CLI argument definitions using clap.

use anyhow::Result;
use clap::Parser;
use serde_json::json;

use crate::commands::memory;

/// Shared memory for all your AI harnesses.
#[derive(Parser)]
#[command(name = "stafett")]
#[command(author, version, about)]
#[command(long_about = "Shared memory for all your AI harnesses.\n\n\
    Stafett (Swedish for relay race) lets Claude, ChatGPT, Gemini, Copilot and \
    other AI harnesses hand work and memories to each other: one shared, \
    self-organizing memory that any of them can store to and recall from. \
    Harnesses connect to the hosted MCP server; this CLI runs the same \
    operations on a local memory folder and serves it over stdio MCP.")]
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
    /// Start of a conversation: due reminders, recent hand-offs and fitting memories
    Checkin {
        /// What the user is doing, in a few words
        intent: Option<String>,
        #[command(flatten)]
        who: Who,
    },

    /// Read the memories that fit an intent, or the named ones
    Recall {
        /// What the user is doing, in a few words
        intent: Option<String>,
        /// Memory names to read
        #[arg(short, long = "name")]
        names: Vec<String>,
        /// Also return linked full documents
        #[arg(long)]
        details: bool,
        /// Include change logs
        #[arg(long)]
        log: bool,
        #[command(flatten)]
        who: Who,
    },

    /// Share something with the other harnesses
    Remember {
        /// What to remember
        content: Option<String>,
        /// What the user asked, in a few words
        #[arg(short, long, default_value = "")]
        intent: String,
        /// lasting, fading or reminder
        #[arg(short, long)]
        kind: Option<String>,
        /// Existing memories this belongs to
        #[arg(short, long)]
        about: Vec<String>,
        /// Date for a reminder (YYYY-MM-DD)
        #[arg(long)]
        due: Option<String>,
        /// yearly, monthly or weekly
        #[arg(long)]
        repeat: Option<String>,
        /// Keep this file verbatim as a detail memory (converted with markitdown if needed)
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        /// Title for --file
        #[arg(long)]
        title: Option<String>,
        #[command(flatten)]
        who: Who,
    },

    /// Archive memories, or remove described information
    Forget {
        /// Memory names to archive
        names: Vec<String>,
        /// Information to remove, described in words (needs the curator)
        #[arg(long)]
        what: Option<String>,
        #[command(flatten)]
        who: Who,
    },

    /// Who did what, newest first
    Log {
        /// Only these memories
        names: Vec<String>,
        /// Only changes on or after this date (YYYY-MM-DD)
        #[arg(long)]
        since: Option<String>,
        /// At most this many lines
        #[arg(long)]
        limit: Option<usize>,
    },

    /// Every memory by name, kind and description
    List,

    /// Have the curator restructure all memories
    Reorganize {
        #[command(flatten)]
        who: Who,
    },

    /// Run any operation with JSON arguments (what an MCP client sends)
    Op {
        /// checkin, recall, remember, forget, log, list or reorganize
        name: String,
        /// The arguments as a JSON object
        #[arg(long, default_value = "{}")]
        json: String,
    },

    /// The MCP server over the local memory folder
    Mcp {
        #[command(subcommand)]
        command: McpCommands,
    },

    /// Print the SKILL.md that tells a harness how to use Stafett
    Skill,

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

/// Who is calling, for the change log.
#[derive(clap::Args, Clone)]
pub struct Who {
    /// The harness name recorded in the change log
    #[arg(long, default_value = crate::commands::memory::HARNESS)]
    pub harness: String,
}

#[derive(clap::Subcommand)]
pub enum McpCommands {
    /// Serve the operations over stdio (for a local MCP client)
    Serve,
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
            Some(Commands::Checkin { intent, who }) => {
                memory::run(
                    "checkin",
                    json!({ "intent": intent.unwrap_or_default(), "harness": who.harness }),
                )
                .await
            }
            Some(Commands::Recall {
                intent,
                names,
                details,
                log,
                who,
            }) => {
                memory::run(
                    "recall",
                    json!({ "intent": intent.unwrap_or_default(), "harness": who.harness,
                            "names": names, "details": details, "log": log }),
                )
                .await
            }
            Some(Commands::Remember {
                content,
                intent,
                kind,
                about,
                due,
                repeat,
                file,
                title,
                who,
            }) => {
                let mut args = json!({
                    "intent": intent, "harness": who.harness,
                    "content": content.unwrap_or_default(), "about": about,
                });
                for (k, v) in [("kind", kind), ("due", due), ("repeat", repeat)] {
                    if let Some(v) = v {
                        args[k] = json!(v);
                    }
                }
                if let Some(path) = file {
                    args["document"] = memory::document_from_file(&path, title)?;
                }
                memory::run("remember", args).await
            }
            Some(Commands::Forget { names, what, who }) => memory::run(
                "forget",
                json!({ "intent": "forget", "harness": who.harness, "names": names, "what": what }),
            )
            .await,
            Some(Commands::Log {
                names,
                since,
                limit,
            }) => {
                memory::run(
                    "log",
                    json!({ "intent": "log", "harness": memory::HARNESS, "names": names,
                            "since": since, "limit": limit }),
                )
                .await
            }
            Some(Commands::List) => memory::run("list", json!({})).await,
            Some(Commands::Reorganize { who }) => {
                memory::run(
                    "reorganize",
                    json!({ "intent": "reorganize", "harness": who.harness }),
                )
                .await
            }
            Some(Commands::Op { name, json }) => {
                memory::run(&name, memory::json_args(&json)?).await
            }
            Some(Commands::Mcp {
                command: McpCommands::Serve,
            }) => memory::serve_stdio().await,
            Some(Commands::Skill) => {
                print!("{}", stafett_engine::playbook::skill());
                Ok(())
            }
            Some(Commands::Ai { command }) => crate::commands::ai::run(command).await,
            Some(Commands::Completion { shell }) => {
                crate::commands::completion::generate_completions(shell);
                Ok(())
            }
            Some(Commands::Version) => {
                crate::banner::print_banner_with_version();
                Ok(())
            }
            // No subcommand: who we are and where the memories are.
            None => {
                crate::banner::print_banner_with_version();
                let dir = stafett_core::config::Config::load()
                    .ok()
                    .and_then(|c| c.memory_dir)
                    .or_else(stafett_core::paths::memory_dir);
                if let Some(dir) = dir {
                    println!(" Local memories: {}", dir.display());
                }
                println!(" Run `stafett --help` for the commands, `stafett skill` for harnesses.");
                Ok(())
            }
        }
    }
}
