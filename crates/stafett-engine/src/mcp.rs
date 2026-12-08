//! The MCP surface, shared by `stafett mcp serve` (stdio) and the hosted
//! server (streamable HTTP): the tools are the engine's operations, the
//! instructions are the playbook. An [`EngineSource`] says whose memories a
//! call reaches: the local folder, or the bearer identity the hosted server
//! verified. No tool takes a user from its input.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ResultType,
    ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::Value;

use crate::Engine;
use crate::ops;

/// Who is calling, as an engine over their own memories.
#[async_trait]
pub trait EngineSource: Send + Sync + 'static {
    /// The caller's engine, or a message for the harness.
    async fn engine(&self, ctx: &RequestContext<RoleServer>) -> Result<Arc<Engine>, String>;

    /// One line per call for the operator's logs (no arguments, no content).
    fn log_call(&self, _tool: &str, _ctx: &RequestContext<RoleServer>, _ms: u64, _outcome: &str) {}
}

/// The rmcp server handler.
pub struct StafettServer<S: EngineSource> {
    source: Arc<S>,
    tools: Arc<Vec<Tool>>,
}

impl<S: EngineSource> Clone for StafettServer<S> {
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            tools: self.tools.clone(),
        }
    }
}

impl<S: EngineSource> StafettServer<S> {
    pub fn new(source: S) -> Self {
        Self {
            source: Arc::new(source),
            tools: Arc::new(ops::all().iter().map(tool_of).collect()),
        }
    }
}

fn tool_of(op: &ops::OpDef) -> Tool {
    let mut schema: JsonObject = (op.schema)().as_object().cloned().unwrap_or_default();
    schema.remove("$schema");
    let mut tool = Tool::new(op.name, op.description, Arc::new(schema));
    tool.annotations = Some(
        ToolAnnotations::new()
            .read_only(op.read_only)
            .destructive(false),
    );
    tool
}

impl<S: EngineSource> ServerHandler for StafettServer<S> {
    fn get_info(&self) -> ServerConfig {
        let caps = ServerCapabilities::builder().enable_tools().build();
        ServerConfig::new(caps)
            .with_server_info({
                let mut info = Implementation::new("stafett", env!("CARGO_PKG_VERSION"));
                info.title = Some("Stafett".into());
                info.description = Some("Shared memory for all of the user's AI harnesses".into());
                info.website_url = Some("https://github.com/mklab-se/stafett".into());
                info
            })
            .with_protocol_version(ProtocolVersion::LATEST)
            .with_instructions(crate::playbook::instructions())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let start = Instant::now();
        let name = request.name.to_string();
        let args = request.arguments.map(Value::Object).unwrap_or(Value::Null);
        let result = match self.source.engine(&context).await {
            Ok(engine) => match engine.run(&name, args).await {
                Ok(text) => {
                    // After a change, the curator may tidy everything up in
                    // the background; the caller does not wait for it.
                    if matches!(name.as_str(), "remember" | "forget") {
                        tokio::spawn(ops::reorganize_if_due(engine.clone()));
                    }
                    CallToolResult::success(vec![ContentBlock::text(text)])
                }
                Err(e) => CallToolResult::error(vec![ContentBlock::text(format!("Error: {e}"))]),
            },
            Err(msg) => CallToolResult::error(vec![ContentBlock::text(msg)]),
        };
        let outcome = if result.is_error == Some(true) {
            "tool_error"
        } else {
            "ok"
        };
        self.source
            .log_call(&name, &context, start.elapsed().as_millis() as u64, outcome);
        Ok(result.into())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult {
            result_type: Some(ResultType::COMPLETE),
            tools: self.tools.as_ref().clone(),
            meta: None,
            next_cursor: None,
            ttl_ms: None,
            cache_scope: None,
        })
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.iter().find(|t| t.name == name).cloned()
    }
}
