use std::sync::Arc;

use rmcp::{
    ErrorData, ServerHandler,
    model::{ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};

use crate::SharedDaemonState;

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
    async fn daemon_health(&self) -> Result<String, ErrorData> {
        let status =
            self.state.collect_status().await.map_err(|_| {
                ErrorData::internal_error("failed to read daemon storage health", None)
            })?;
        serde_json::to_string(&status)
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))
    }
}

#[tool_handler]
impl ServerHandler for DaemonMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}
