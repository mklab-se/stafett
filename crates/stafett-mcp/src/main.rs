//! `stafett-mcp`: the hosted MCP server for Stafett, shared memory for AI
//! harnesses.
//!
//! One binary: an OAuth 2.1 authorization server that delegates sign-in to
//! Microsoft (`oauth`, `microsoft`), a bearer-guarded streamable-HTTP MCP
//! endpoint at `/mcp` serving each signed-in user their own memories
//! (`engine`, over Azure Blob storage in `blob`), and a secret store for the
//! signing key and user records (`secrets`). See `deploy/azure/` for
//! hosting.

mod app;
mod blob;
mod config;
mod engine;
mod logging;
mod markitdown;
mod microsoft;
mod oauth;
mod secrets;
mod state;
#[cfg(test)]
mod test_support;
mod users;

use std::sync::Arc;

use anyhow::{Context, Result};
use tokio_util::sync::CancellationToken;

use crate::config::{Config, MemoryBackend, SecretsBackend};
use crate::engine::{Engines, Stores};
use crate::oauth::jwt::Signer;
use crate::secrets::{FileSecrets, KeyVaultSecrets, SIGNING_KEY_SECRET, SharedSecrets};
use crate::state::{AppState, SharedState};

/// `STAFETT_MCP_MARKITDOWN`, default `markitdown` (looked up on `PATH`).
/// Read outside [`Config`] so `--convert-check` needs no other
/// configuration.
fn markitdown_from_env() -> std::path::PathBuf {
    std::env::var_os("STAFETT_MCP_MARKITDOWN")
        .filter(|v| !v.is_empty())
        .map_or_else(|| "markitdown".into(), std::path::PathBuf::from)
}

#[tokio::main]
async fn main() -> Result<()> {
    // Diagnostic: `stafett-mcp --convert-check <path>` converts a local file
    // through the production markitdown path and exits; no server config.
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--convert-check") {
        let code = match args.next() {
            Some(path) => {
                let bin = markitdown_from_env();
                match markitdown::convert_check(&bin, std::path::Path::new(&path)).await {
                    Ok(chars) => {
                        println!("converted {chars} chars");
                        0
                    }
                    Err(e) => {
                        println!("conversion failed: {e}");
                        1
                    }
                }
            }
            None => {
                eprintln!("usage: stafett-mcp --convert-check <path>");
                1
            }
        };
        std::process::exit(code);
    }

    // Picked before `Config::from_env` (which may itself fail) so a startup
    // error still logs in the chosen format.
    logging::init(config::log_format_from_env()?);

    forbid_core_dumps_and_ptrace();

    // Conversions a killed process never cleaned up; see `markitdown`.
    let swept = markitdown::sweep_stale_temp_files(std::time::Duration::from_secs(60 * 60));
    if swept > 0 {
        tracing::info!(count = swept, "removed stale conversion temp files");
    }

    let config = Config::from_env()?;
    tracing::info!(
        public_url = %config.public_url,
        allowed = config.allowed_emails.len(),
        log_format = ?config.log_format,
        "starting stafett-mcp {}",
        env!("CARGO_PKG_VERSION")
    );

    let secrets: SharedSecrets = match &config.secrets {
        SecretsBackend::KeyVault { vault_url } => {
            tracing::info!(vault = %vault_url, "secrets: Azure Key Vault");
            Arc::new(KeyVaultSecrets::new(vault_url)?)
        }
        SecretsBackend::File { dir } => {
            tracing::warn!(dir = %dir.display(), "secrets: plaintext files (development only)");
            Arc::new(FileSecrets::new(dir)?)
        }
    };

    let stores = match &config.memory {
        MemoryBackend::Blob(container) => {
            tracing::info!(container = %container, "memories: Azure Blob storage");
            Stores::Blob {
                container: container.clone(),
                tokens: Arc::new(blob::AzureToken(secrets::azure_credential()?)),
                http: reqwest::Client::builder()
                    .user_agent(format!("stafett-mcp/{}", env!("CARGO_PKG_VERSION")))
                    .timeout(std::time::Duration::from_secs(30))
                    .build()
                    .context("building the storage HTTP client")?,
            }
        }
        MemoryBackend::Dir(dir) => {
            tracing::warn!(dir = %dir.display(), "memories: local folder (development)");
            Stores::Dir(dir.clone())
        }
    };

    let ai = match &config.ai {
        Some(cfg) => stafett_engine::Ai::from_config(
            cfg,
            config.router_node.as_deref(),
            config.curator_node.as_deref(),
        ),
        None => stafett_engine::Ai::none(),
    };
    tracing::info!(ai = %ai.describe(), "AI");

    let markitdown = markitdown_from_env();
    let engines = Engines::new(
        stores,
        ai,
        Some(Arc::new(markitdown::Markitdown::new(markitdown))),
    );

    let signer = Signer::new(
        &load_or_create_signing_key(&secrets).await?,
        config.base_url(),
        config.resource_url(),
    )?;
    let microsoft = {
        let ms =
            microsoft::Microsoft::new(config.microsoft_client_id.clone(), microsoft::LOGIN_BASE);
        match &config.microsoft_tenant {
            Some(tenant) => ms.with_tenant(tenant.clone()),
            None => ms,
        }
    };

    let state: SharedState = Arc::new(AppState::new(config, signer, microsoft, secrets, engines));

    let cancel = CancellationToken::new();
    let app = app::build_router(state.clone(), cancel.child_token());

    let addr = format!("0.0.0.0:{}", state.config.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    tracing::info!(%addr, "listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            cancel.cancel();
        })
        .await?;
    Ok(())
}

/// markitdown runs as our uid, so without this a child exploited by a
/// hostile document could read `/proc/<our pid>/environ` (the managed
/// identity endpoint and secret on Container Apps) or ptrace us. Marking the
/// process non-dumpable makes those files root-only. The child's own
/// environment is scrubbed separately (see `markitdown`).
#[cfg(target_os = "linux")]
fn forbid_core_dumps_and_ptrace() {
    // SAFETY: PR_SET_DUMPABLE takes plain integer arguments and touches no
    // memory of ours.
    let rc = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    if rc == 0 {
        tracing::info!("process marked non-dumpable");
    } else {
        tracing::info!("could not mark process non-dumpable");
    }
}

#[cfg(not(target_os = "linux"))]
fn forbid_core_dumps_and_ptrace() {}

async fn load_or_create_signing_key(secrets: &SharedSecrets) -> Result<Vec<u8>> {
    if let Some(stored) = secrets.get(SIGNING_KEY_SECRET).await? {
        return Signer::decode_key(&stored);
    }
    tracing::info!("no signing key found; generating one");
    let fresh = Signer::generate_key();
    secrets.set(SIGNING_KEY_SECRET, &fresh).await?;
    Signer::decode_key(&fresh)
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {},
            _ = term.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = ctrl_c.await;
    }
    tracing::info!("shutting down");
}
