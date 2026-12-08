//! The CLI's configuration: `~/.config/stafett/config.yaml` on Linux and
//! macOS. Every field is optional.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Persisted configuration for the tool.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The Ailloy node that routes intents to memories (default
    /// `microsoft-foundry/Decision-1.1`, else the `eval` default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub router_node: Option<String>,
    /// The Ailloy node that curates memories (default
    /// `microsoft-foundry/gpt-6.2-sol`, else the `chat` default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curator_node: Option<String>,
    /// Where local memories live (default: the data directory, see
    /// [`crate::paths::memory_dir`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_dir: Option<PathBuf>,
}

impl Config {
    /// Return the path to the config file, creating no files.
    pub fn config_path() -> Result<PathBuf> {
        let dir = crate::paths::config_dir().ok_or(Error::NoConfigDir)?;
        Ok(dir.join("config.yaml"))
    }

    /// Load the config from disk. Returns [`Config::default`] if no file exists yet.
    pub fn load() -> Result<Self> {
        let path = Self::config_path()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let yaml = std::fs::read_to_string(&path)?;
        Ok(serde_norway::from_str(&yaml)?)
    }

    /// Save the config to disk, creating the parent directory if needed.
    pub fn save(&self) -> Result<()> {
        let path = Self::config_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let yaml = serde_norway::to_string(self)?;
        std::fs::write(&path, yaml)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_yaml() {
        let cfg = Config {
            router_node: Some("r".into()),
            curator_node: None,
            memory_dir: Some(PathBuf::from("/m")),
        };
        let yaml = serde_norway::to_string(&cfg).unwrap();
        assert_eq!(yaml, "router_node: r\nmemory_dir: /m\n");
        let parsed: Config = serde_norway::from_str(&yaml).unwrap();
        assert_eq!(parsed.router_node.as_deref(), Some("r"));
        assert_eq!(parsed.memory_dir, Some(PathBuf::from("/m")));
    }

    #[test]
    fn empty_yaml_uses_defaults() {
        let parsed: Config = serde_norway::from_str("{}").unwrap();
        assert!(parsed.router_node.is_none() && parsed.memory_dir.is_none());
        assert_eq!(serde_norway::to_string(&Config::default()).unwrap(), "{}\n");
    }
}
