//! Secret storage: the token-signing key and one record per signed-in user.
//!
//! Secret *names* are the only thing the rest of the server knows about, so
//! the same code runs against Key Vault in production and the file backend
//! in development.

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;

mod file;
mod keyvault;

pub use file::FileSecrets;
pub use keyvault::KeyVaultSecrets;
pub use keyvault::credential as azure_credential;

pub const SIGNING_KEY_SECRET: &str = "jwt-signing-key";

/// A minimal secret store. Values are opaque strings; the caller decides
/// on the encoding.
#[async_trait]
pub trait SecretStore: Send + Sync {
    /// Fetch the current value of a secret, `None` if it does not exist.
    async fn get(&self, name: &str) -> Result<Option<String>>;
    /// Create or overwrite a secret.
    async fn set(&self, name: &str, value: &str) -> Result<()>;
}

pub type SharedSecrets = Arc<dyn SecretStore>;
