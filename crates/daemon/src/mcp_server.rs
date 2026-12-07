use std::sync::Arc;

use axum::http::{StatusCode, request::Parts};
use mnemosyne_protocol::identity::{ProjectId, Scope};
use mnemosyne_storage::identity::ProjectAccess;
use rmcp::{
    ErrorData, ServerHandler,
    handler::server::wrapper::Parameters,
    model::{ErrorCode, ServerCapabilities, ServerConfig},
    service::{RequestContext, RoleServer},
    tool, tool_handler, tool_router,
};
use serde_json::json;

use crate::{SharedDaemonState, identity::McpAuth};

#[derive(serde::Deserialize, rmcp::schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct ProjectArgs {
    project_id: String,
}

fn auth(ctx: &RequestContext<RoleServer>) -> Result<&McpAuth, ErrorData> {
    ctx.extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<McpAuth>())
        .ok_or_else(|| ErrorData::internal_error("missing request authentication context", None))
}

/// MCP server handler mounted at `/mcp` for Phase 1B.
///
/// Exposes `daemon_health` (<= 64 chars total under plugin prefixing per ADR-005),
/// returning the running Daemon's `instance_id`, control protocol version, and live
/// dedicated-worker SQLite health without leaking filesystem paths or credentials.
#[derive(Clone)]
pub struct DaemonMcpHandler {
    pub(crate) state: Arc<SharedDaemonState>,
}

#[tool_router]
impl DaemonMcpHandler {
    #[tool(
        description = "Return the running Mnemosyne daemon instance UUID, protocol version, and SQLite storage health (Phase 1B)."
    )]
    async fn daemon_health(&self, ctx: RequestContext<RoleServer>) -> Result<String, ErrorData> {
        if auth(&ctx)?.agent.is_some() {
            return Ok(json!({
                "instance_id": self.state.instance_id,
                "control_protocol_version": mnemosyne_protocol::CONTROL_PROTOCOL_VERSION,
            })
            .to_string());
        }
        let status =
            self.state.collect_status().await.map_err(|_| {
                ErrorData::internal_error("failed to read daemon storage health", None)
            })?;
        serde_json::to_string(&status)
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))
    }

    #[tool(description = "Read basic information for an explicitly authorized project.")]
    async fn project_context(
        &self,
        Parameters(args): Parameters<ProjectArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<String, ErrorData> {
        self.project_access(args, &ctx, Scope::Read).await
    }

    #[tool(description = "Check project write scope without changing project or memory data.")]
    async fn project_check_write(
        &self,
        Parameters(args): Parameters<ProjectArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<String, ErrorData> {
        self.project_access(args, &ctx, Scope::Write).await
    }
}

impl DaemonMcpHandler {
    async fn project_access(
        &self,
        args: ProjectArgs,
        ctx: &RequestContext<RoleServer>,
        scope: Scope,
    ) -> Result<String, ErrorData> {
        let auth = auth(ctx)?;
        let result = if let Some(agent) = auth.agent {
            let id = uuid::Uuid::parse_str(&args.project_id)
                .map_err(|_| ErrorData::invalid_params("expected a project_id UUID", None))?;
            self.state
                .storage_handle
                .authorized_project(agent, ProjectId(id), scope)
                .await
                .map_err(|_| ErrorData::internal_error("project authorization unavailable", None))?
        } else {
            ProjectAccess::Forbidden
        };
        match result {
            ProjectAccess::Granted(project) => Ok(json!(project).to_string()),
            ProjectAccess::Forbidden => {
                auth.reject(StatusCode::FORBIDDEN);
                Err(ErrorData::new(
                    ErrorCode(-32001),
                    "FORBIDDEN: project scope denied",
                    None,
                ))
            }
            ProjectAccess::Unauthenticated => {
                auth.reject(StatusCode::UNAUTHORIZED);
                Err(ErrorData::new(
                    ErrorCode(-32002),
                    "UNAUTHENTICATED: credential no longer active",
                    None,
                ))
            }
        }
    }
}

#[tool_handler]
impl ServerHandler for DaemonMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}
