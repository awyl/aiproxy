use super::{Board, Outcome, Reply, valid_name};
use axum::Router;
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn mcp_router(board: Arc<Board>, token: String, hosts: Vec<String>) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_json_response(true)
        .with_allowed_hosts(hosts)
        .with_legacy_session_mode(false);
    let service: StreamableHttpService<Handler, LocalSessionManager> = StreamableHttpService::new(
        move || Ok(Handler(board.clone())),
        Default::default(),
        config,
    );
    crate::auth::apply_auth(
        Router::new().nest_service("/mcp/work-board", service),
        crate::auth::auth_state(Some(token), &[]),
    )
}

#[derive(Clone)]
struct Handler(Arc<Board>);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolInput {
    project: String,
    worker: String,
    id: Option<usize>,
    text: Option<String>,
    outcome: Option<Outcome>,
}

fn schema(id: bool, report: bool) -> Value {
    let mut properties = json!({
        "project": {"type": "string"},
        "worker": {"type": "string"}
    });
    let mut required = vec!["project", "worker"];
    if id {
        properties["id"] = json!({"type":"integer", "minimum":1});
        required.push("id");
    }
    if report {
        properties["text"] = json!({"type":"string"});
        properties["outcome"] = json!({"enum":["done","blocked"]});
        required.extend(["text", "outcome"]);
    }
    json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false})
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![
            Tool::new(
                "list_ready_work",
                "List ready cards for a project and worker.",
                Arc::new(schema(false, false).as_object().unwrap().clone()),
            ),
            Tool::new(
                "claim_work",
                "Claim a selected ready card. Returns null if no longer available.",
                Arc::new(schema(true, false).as_object().unwrap().clone()),
            ),
            Tool::new(
                "report_work",
                "Report done or blocked on a claimed card.",
                Arc::new(schema(true, true).as_object().unwrap().clone()),
            ),
        ]))
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args: ToolInput = serde_json::from_value(json!(req.arguments))
            .map_err(|_| ErrorData::invalid_params("Invalid Work Board arguments", None))?;
        if !valid_name(&args.worker) || !valid_name(&args.project) {
            return Err(ErrorData::invalid_params(
                "Unknown project or invalid worker",
                None,
            ));
        }
        let result = match (req.name.as_ref(), args.id, args.text, args.outcome) {
            ("list_ready_work", None, None, None) => {
                Ok(json!(self.0.ready_for(&args.project, &args.worker)))
            }
            ("claim_work", Some(id), None, None) if id > 0 => self
                .0
                .claim_for(&args.project, &args.worker, Some(id))
                .map(|card| json!(card)),
            ("report_work", Some(id), Some(text), Some(outcome)) if id > 0 => self
                .0
                .reply_as(
                    Some((&args.worker, &args.project)),
                    id,
                    Reply {
                        text,
                        outcome: Some(outcome),
                        resume: false,
                        reopen: false,
                    },
                )
                .map(|card| json!(card)),
            _ => {
                return Err(ErrorData::invalid_params(
                    "Invalid Work Board operation",
                    None,
                ));
            }
        };
        Ok(CallToolResponse::Complete(match result {
            Ok(value) => CallToolResult::success(vec![ContentBlock::text(value.to_string())]),
            Err((_, message)) => CallToolResult::error(vec![ContentBlock::text(message)]),
        }))
    }
}
