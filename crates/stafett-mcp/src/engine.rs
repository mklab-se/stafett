//! Each signed-in user's engine: their own memory store (a folder named by
//! a hash of their sign-in, in Blob storage or on disk) plus the server's
//! AI and document converter. [`HttpSource`] hands the MCP handler the
//! engine of whoever the bearer token says is calling; no tool input can
//! name a user.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rmcp::RoleServer;
use rmcp::service::RequestContext;
use stafett_core::{DirStore, MemoryStore};
use stafett_engine::mcp::EngineSource;
use stafett_engine::{Ai, Converter, Engine};
use url::Url;

use crate::blob::{BlobStore, StorageToken};
use crate::oauth::bearer::AuthenticatedUser;
use crate::users::{user_hash, user_hash_long};

/// Where every user's store is made.
#[derive(Clone)]
pub enum Stores {
    Blob {
        container: Url,
        tokens: Arc<dyn StorageToken>,
        http: reqwest::Client,
    },
    Dir(std::path::PathBuf),
}

impl Stores {
    /// `signin`'s own store.
    fn for_user(&self, signin: &str) -> Result<Arc<dyn MemoryStore>, String> {
        let folder = user_hash_long(signin);
        Ok(match self {
            Stores::Blob {
                container,
                tokens,
                http,
            } => Arc::new(
                BlobStore::new(http.clone(), container.clone(), &folder, tokens.clone())
                    .map_err(|e| e.to_string())?,
            ),
            Stores::Dir(root) => Arc::new(DirStore::new(root.join(folder))),
        })
    }
}

/// Every user's engine, built on first use and kept.
pub struct Engines {
    stores: Stores,
    ai: Ai,
    converter: Option<Arc<dyn Converter>>,
    cache: Mutex<HashMap<String, Arc<Engine>>>,
}

impl Engines {
    pub fn new(stores: Stores, ai: Ai, converter: Option<Arc<dyn Converter>>) -> Self {
        Self {
            stores,
            ai,
            converter,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// `signin`'s engine (lower-cased address, as the bearer check gives it).
    pub fn user(&self, signin: &str) -> Result<Arc<Engine>, String> {
        let key = signin.to_ascii_lowercase();
        let mut cache = self.cache.lock().expect("engines lock");
        if let Some(engine) = cache.get(&key) {
            return Ok(engine.clone());
        }
        let mut engine = Engine::new(self.stores.for_user(&key)?, self.ai.clone());
        if let Some(converter) = &self.converter {
            engine = engine.with_converter(converter.clone());
        }
        let engine = Arc::new(engine);
        cache.insert(key, engine.clone());
        Ok(engine)
    }
}

/// The caller, from the [`AuthenticatedUser`] the bearer middleware put on
/// the HTTP request that carried this MCP call.
fn caller(ctx: &RequestContext<RoleServer>) -> Option<&AuthenticatedUser> {
    ctx.extensions
        .get::<http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<AuthenticatedUser>())
}

/// The MCP side: who is calling, from the bearer token the HTTP layer
/// verified.
pub struct HttpSource {
    pub state: crate::state::SharedState,
}

#[async_trait]
impl EngineSource for HttpSource {
    async fn engine(&self, ctx: &RequestContext<RoleServer>) -> Result<Arc<Engine>, String> {
        let user = caller(ctx).ok_or_else(|| "request is not authenticated".to_string())?;
        self.state.engines.user(&user.email).map_err(|e| {
            tracing::error!(user = %user_hash(&user.email), error = %e, "building the user's engine");
            "could not open your memories; try again shortly".to_string()
        })
    }

    fn log_call(&self, tool: &str, ctx: &RequestContext<RoleServer>, ms: u64, outcome: &str) {
        let user = caller(ctx)
            .map(|u| user_hash(&u.email))
            .unwrap_or_else(|| "-".to_string());
        tracing::info!(tool = %tool, user = %user, duration_ms = ms, outcome, "tool_call");
    }
}

#[cfg(test)]
mod tests {
    use stafett_core::Cond;

    use super::*;
    use crate::test_support::{TestServer, request_context};

    #[tokio::test]
    async fn two_users_engines_see_different_stores() {
        let t = TestServer::new().await;
        let source = HttpSource {
            state: t.state.clone(),
        };
        let jane = source
            .engine(&request_context("jane@example.com"))
            .await
            .unwrap();
        let anna = source
            .engine(&request_context("anna@example.com"))
            .await
            .unwrap();
        jane.store
            .put("car.md", b"jane's car", Cond::Any)
            .await
            .unwrap();
        assert!(anna.store.get("car.md").await.unwrap().is_none());
        assert!(anna.store.list("").await.unwrap().is_empty());
        anna.store
            .put("car.md", b"anna's car", Cond::Any)
            .await
            .unwrap();
        assert_eq!(
            jane.store.get("car.md").await.unwrap().unwrap().bytes,
            b"jane's car"
        );
        // The same user gets the same engine, whatever the address's case.
        let again = source
            .engine(&request_context("Jane@Example.com"))
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&jane, &again));
        // Folders are hashes: no address on disk.
        let root = t.memory_dir();
        let names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&user_hash_long("jane@example.com")));
        assert!(names.iter().all(|n| !n.contains('@')));
        assert!(jane.converter.is_some(), "every engine converts documents");
    }

    #[tokio::test]
    async fn an_unauthenticated_context_reaches_no_engine() {
        let t = TestServer::new().await;
        let source = HttpSource {
            state: t.state.clone(),
        };
        let mut ctx = request_context("jane@example.com");
        ctx.extensions = Default::default();
        assert!(source.engine(&ctx).await.is_err());
    }
}
