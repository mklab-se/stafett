//! The two models Stafett uses, both through Ailloy: a decision model that
//! routes intents to memories (Microsoft Decision-1.1 by default) and a
//! language model that curates them (GPT-6.2 Sol by default). Either may be
//! missing: routing then falls back to keyword matching, curation to plain
//! appending, and the next curator run tidies up.

use std::sync::Arc;

use ailloy::config::Config;

/// The router's preferred node in an Ailloy config.
pub const ROUTER_NODE: &str = "microsoft-foundry/Decision-1.1";
/// The curator's preferred node in an Ailloy config.
pub const CURATOR_NODE: &str = "microsoft-foundry/gpt-6.2-sol";

#[derive(Clone, Default)]
pub struct Ai {
    /// Answers eval (yes/no) questions.
    pub router: Option<Arc<ailloy::Client>>,
    /// Answers chat; asked for JSON plans.
    pub curator: Option<Arc<ailloy::Client>>,
    /// Which nodes they are, for logs and `describe`.
    names: [Option<String>; 2],
}

impl std::fmt::Debug for Ai {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ai")
            .field("router", &self.router.as_ref().map(|c| c.node_ids()))
            .field("curator", &self.curator.as_ref().map(|c| c.node_ids()))
            .finish()
    }
}

impl Ai {
    /// No AI: keyword routing and plain appending.
    pub fn none() -> Self {
        Self::default()
    }

    /// The router and curator from an Ailloy config: the named nodes when
    /// given and present, else [`ROUTER_NODE`] / [`CURATOR_NODE`] when
    /// present, else the config's `eval` and `chat` defaults (with their
    /// fallbacks).
    pub fn from_config(config: &Config, router: Option<&str>, curator: Option<&str>) -> Self {
        let (router, router_name) = pick(config, router.unwrap_or(ROUTER_NODE), "eval");
        let (curator, curator_name) = pick(config, curator.unwrap_or(CURATOR_NODE), "chat");
        Self {
            router,
            curator,
            names: [router_name, curator_name],
        }
    }

    /// [`Ai::from_config`] over the user's own Ailloy config
    /// (`~/.config/ailloy/config.yaml`), when there is one.
    pub fn local(router: Option<&str>, curator: Option<&str>) -> Self {
        match Config::load() {
            Ok(config) => Self::from_config(&config, router, curator),
            Err(e) => {
                tracing::debug!(error = %e, "no Ailloy config: running without AI");
                Self::none()
            }
        }
    }

    pub fn describe(&self) -> String {
        let name = |c: &Option<Arc<ailloy::Client>>, n: &Option<String>, none: &str| match c {
            None => none.to_string(),
            Some(c) => n.clone().unwrap_or_else(|| c.node_ids().join(" then ")),
        };
        format!(
            "router: {}; curator: {}",
            name(&self.router, &self.names[0], "none (keyword fallback)"),
            name(&self.curator, &self.names[1], "none (plain appending)")
        )
    }
}

fn pick(config: &Config, node: &str, cap: &str) -> (Option<Arc<ailloy::Client>>, Option<String>) {
    if let Some((_, n)) = config.get_node(node) {
        match ailloy::Client::from_node(n) {
            Ok(c) => return (Some(Arc::new(c)), Some(node.to_string())),
            Err(e) => tracing::warn!(node, error = %e, "AI node could not be set up"),
        }
    }
    match ailloy::Client::for_capability_in(config, cap) {
        Ok(c) => (Some(Arc::new(c)), Some(format!("the {cap} default"))),
        Err(e) => {
            tracing::debug!(cap, error = %e, "no AI for this capability");
            (None, None)
        }
    }
}
