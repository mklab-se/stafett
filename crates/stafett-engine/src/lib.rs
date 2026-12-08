//! The operations behind `stafett`, once, for every frontend: the CLI, the
//! local stdio MCP server and the hosted MCP server.
//!
//! An [`Engine`] is one user's memories ([`stafett_core::MemoryStore`]) plus
//! the AI that serves them ([`Ai`]): a decision model that routes intents to
//! memories ([`router`]) and a language model that curates them
//! ([`curator`]). Operations live in [`ops`]; [`playbook`] holds what a
//! harness is told about using Stafett.

pub mod ai;
pub mod curator;
pub mod index;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod ops;
pub mod playbook;
pub mod reminders;
pub mod router;

use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::Value;
use stafett_core::MemoryStore;

pub use ai::Ai;
pub use ops::OpError;

/// Turns a document that is not text (PDF, Word, ...) into Markdown. The
/// CLI and the hosted server each bring one (markitdown); without one, such
/// documents must arrive as Markdown.
#[async_trait::async_trait]
pub trait Converter: Send + Sync {
    async fn to_markdown(&self, filename: &str, bytes: &[u8]) -> Result<String, String>;
}

/// The clock, replaceable in tests.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// One user's memories and the AI that serves them.
pub struct Engine {
    pub store: Arc<dyn MemoryStore>,
    pub ai: Ai,
    clock: Clock,
    pub converter: Option<Arc<dyn Converter>>,
    /// Serializes this engine's writes (other processes are handled by
    /// conditional writes).
    write: tokio::sync::Mutex<()>,
}

impl Engine {
    pub fn new(store: Arc<dyn MemoryStore>, ai: Ai) -> Self {
        Self {
            store,
            ai,
            clock: Arc::new(Utc::now),
            converter: None,
            write: tokio::sync::Mutex::new(()),
        }
    }

    /// The same engine with a fixed or scripted clock.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The same engine with a document converter.
    pub fn with_converter(mut self, converter: Arc<dyn Converter>) -> Self {
        self.converter = Some(converter);
        self
    }

    pub fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    /// Run an operation by name with JSON arguments; the answer is Markdown
    /// for the harness.
    pub async fn run(&self, op: &str, args: Value) -> Result<String, OpError> {
        ops::run(self, op, args).await
    }
}
