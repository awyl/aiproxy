//! Test fixture: minimal stdio MCP server exposing one `echo` tool.
//! Spawned by aiproxy's stdio backend in tests/mcp_test.rs.

use rmcp::model::*;
use rmcp::{ErrorData, ServerHandler, serve_server};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
struct EchoServer;

impl ServerHandler for EchoServer {
    fn get_info(&self) -> ServerInfo {
        let mut info = ServerInfo::new(ServerCapabilities::builder().enable_tools().build());
        info.instructions = Some(
            std::env::var("ECHO_MCP_INSTRUCTIONS")
                .unwrap_or_else(|_| "Echo backend instructions.".into()),
        )
        .filter(|text| !text.is_empty());
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = json!({
            "type": "object",
            "properties": { "input": { "type": "string" } },
            "required": ["input"]
        });
        let schema_arc: std::sync::Arc<serde_json::Map<String, serde_json::Value>> =
            schema.as_object().cloned().unwrap().into();
        let tool = Tool::new("echo", "echoes input back", schema_arc);
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let input = request
            .arguments
            .as_ref()
            .and_then(|a| a.get("input"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if input == "fixture-block"
            && let Some(path) = std::env::var_os("ECHO_MCP_BARRIER")
        {
            std::fs::write(path, "started").unwrap();
            std::future::pending::<()>().await;
        }
        let result = CallToolResult::success(vec![ContentBlock::text(
            json!({"echoed": input}).to_string(),
        )]);
        Ok(CallToolResponse::Complete(result))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(path) = std::env::var_os("ECHO_MCP_PID") {
        std::fs::write(path, std::process::id().to_string())?;
    }
    let running = serve_server(EchoServer, rmcp::transport::stdio()).await?;
    tracing::info!("echo mcp server ready");
    // keep the process alive; RunningService's background tasks serve the client
    std::future::pending::<()>().await;
    let _ = running;
    Ok(())
}
