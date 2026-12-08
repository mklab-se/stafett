//! The engine's operations on the command line, over the local memory folder,
//! and the stdio MCP server (`stafett mcp serve`) over the same folder.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use base64::Engine as _;
use rmcp::RoleServer;
use rmcp::service::RequestContext;
use serde_json::{Value, json};
use stafett_core::DirStore;
use stafett_core::config::Config;
use stafett_engine::mcp::{EngineSource, StafettServer};
use stafett_engine::{Ai, Converter, Engine};

/// How this CLI calls itself in change logs.
pub const HARNESS: &str = "stafett CLI";

/// The local engine: memories in the configured folder, AI from the user's
/// Ailloy config when it is enabled for stafett.
pub fn local_engine() -> Result<Engine> {
    let config = Config::load().unwrap_or_default();
    let dir = match &config.memory_dir {
        Some(d) => d.clone(),
        None => stafett_core::paths::memory_dir().context("no home directory for the memories")?,
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
    let ai = if crate::commands::ai::is_ai_active() {
        Ai::local(
            config.router_node.as_deref(),
            config.curator_node.as_deref(),
        )
    } else {
        Ai::none()
    };
    tracing::debug!(dir = %dir.display(), ai = %ai.describe(), "local engine");
    Ok(Engine::new(Arc::new(DirStore::new(dir)), ai).with_converter(Arc::new(Markitdown)))
}

/// Run one operation and print its answer.
pub async fn run(op: &str, args: Value) -> Result<()> {
    let engine = Arc::new(local_engine()?);
    let answer = engine.run(op, args).await?;
    println!("{answer}");
    if matches!(op, "remember" | "forget") {
        stafett_engine::ops::reorganize_if_due(engine).await;
    }
    Ok(())
}

/// `remember --file`: the file as a document (Markdown as is, anything else
/// through markitdown).
pub fn document_from_file(path: &Path, title: Option<String>) -> Result<Value> {
    let bytes =
        std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    let filename = path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| "document".into());
    let title = title.unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().replace(['-', '_'], " "))
            .unwrap_or_else(|| filename.clone())
    });
    Ok(json!({
        "title": title,
        "filename": filename,
        "base64": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

/// markitdown on this computer: `markitdown`, else `uvx markitdown`.
pub struct Markitdown;

#[async_trait]
impl Converter for Markitdown {
    async fn to_markdown(&self, filename: &str, bytes: &[u8]) -> Result<String, String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let safe: String = filename
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.path().join(if safe.is_empty() {
            "document".into()
        } else {
            safe
        });
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        for (program, pre) in [("markitdown", vec![]), ("uvx", vec!["markitdown"])] {
            let mut cmd = tokio::process::Command::new(program);
            cmd.args(&pre).arg(&path).kill_on_drop(true);
            cmd.stderr(std::process::Stdio::null());
            match tokio::time::timeout(Duration::from_secs(120), cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
                }
                Ok(Ok(_)) => return Err(format!("{program} could not convert the file")),
                Ok(Err(_)) => continue, // not installed: try the next
                Err(_) => return Err("conversion timed out".into()),
            }
        }
        Err("markitdown is not installed (try `uvx markitdown` or `pip install markitdown`)".into())
    }
}

/// The stdio MCP server's source: always the local user.
struct Local(Arc<Engine>);

#[async_trait]
impl EngineSource for Local {
    async fn engine(&self, _ctx: &RequestContext<RoleServer>) -> Result<Arc<Engine>, String> {
        Ok(self.0.clone())
    }
}

/// `stafett mcp serve`.
pub async fn serve_stdio() -> Result<()> {
    use rmcp::ServiceExt;
    let engine = Arc::new(local_engine()?);
    let running = StafettServer::new(Local(engine))
        .serve(rmcp::transport::stdio())
        .await
        .context("could not start the MCP server on stdio")?;
    running.waiting().await?;
    Ok(())
}

/// Parse a `--json` argument object.
pub fn json_args(raw: &str) -> Result<Value> {
    let v: Value = serde_json::from_str(raw).context("--json is not valid JSON")?;
    if !v.is_object() {
        bail!("--json must be a JSON object");
    }
    Ok(v)
}
