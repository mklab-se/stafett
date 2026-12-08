//! AI feature management, backed by the shared [Ailloy](https://crates.io/crates/ailloy) config.
//!
//! - `stafett ai`          show status
//! - `stafett ai test`     test the AI connection
//! - `stafett ai enable`   enable AI for stafett
//! - `stafett ai disable`  disable AI for stafett
//! - `stafett ai config`   interactive AI node configuration
//!
//! Ailloy stores a shared, global config (`~/.config/ailloy/config.yaml`) so
//! every MKLab tool reuses the same providers and API keys. To actually call a
//! model from your own commands, use `ailloy::Client` (see the ailloy docs).

use anyhow::Result;

use ailloy::config::Config;
use ailloy::config_tui;

use crate::cli::AiCommands;

/// What Stafett uses: `eval` routes intents to memories (a decision model),
/// `chat` curates them.
const CAPABILITIES: &[&str] = &["eval", "chat"];

pub async fn run(cmd: Option<AiCommands>) -> Result<()> {
    match cmd {
        None | Some(AiCommands::Status) => config_tui::print_ai_status("stafett", CAPABILITIES),
        Some(AiCommands::Test { message }) => config_tui::run_test_chat("stafett", message).await,
        Some(AiCommands::Enable) => config_tui::enable_ai("stafett"),
        Some(AiCommands::Disable) => config_tui::disable_ai("stafett"),
        Some(AiCommands::Config) => {
            let mut config = Config::load_global()?;
            config_tui::run_interactive_config(&mut config, CAPABILITIES).await?;
            Ok(())
        }
    }
}

/// Whether AI features are active (configured via ailloy + enabled for this tool).
pub fn is_ai_active() -> bool {
    config_tui::is_ai_active("stafett")
}
