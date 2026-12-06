use std::{env, io, net::Ipv4Addr, sync::Arc, time::Duration};

use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
};
use rmcp::{
    ServerHandler,
    model::{ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::Semaphore};
use uuid::Uuid;

#[derive(Clone)]
struct Probe {
    instance: Uuid,
}

#[tool_router]
impl Probe {
    #[tool(description = "Return the UUID of this running Phase 0 probe instance (v1).")]
    fn probe_health(&self) -> String {
        self.instance.to_string()
    }
}

#[tool_handler]
impl ServerHandler for Probe {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

struct Access {
    authorization: String,
    requests: Semaphore,
}

async fn guard(
    State(access): State<Arc<Access>>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let mut values = request.headers().get_all(AUTHORIZATION).iter();
    let supplied = values.next().ok_or(StatusCode::UNAUTHORIZED)?.as_bytes();
    if values.next().is_some() || !bool::from(access.authorization.as_bytes().ct_eq(supplied)) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let _permit = access
        .requests
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    // Opt-in receipt for client acceptance. The marker carries no authority.
    let receipt = request
        .headers()
        .get("x-mnemosyne-probe-receipt")
        .is_some_and(|h| h == "1");
    let response = tokio::time::timeout(Duration::from_secs(5), next.run(request))
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?;
    if receipt && response.status() == StatusCode::OK {
        eprintln!("probe: authenticated request succeeded");
    }
    Ok(response)
}

fn authorization(token: Option<String>) -> io::Result<String> {
    token
        .filter(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|t| format!("Bearer {t}"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "set MNEMOSYNE_PROBE_TOKEN to 32 random bytes encoded as 64 hex digits",
            )
        })
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let authorization = authorization(env::var("MNEMOSYNE_PROBE_TOKEN").ok())?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(16 * 1024)
        .with_allowed_hosts([address.to_string()])
        .enforce_origin_validation();
    let shutdown = config.cancellation_token.clone();
    let instance = Uuid::new_v4();
    let service: StreamableHttpService<Probe, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(Probe { instance }), Default::default(), config);
    let access = Arc::new(Access {
        authorization,
        requests: Semaphore::new(16),
    });
    let app = Router::new()
        .route_service("/mcp", service)
        .route_layer(middleware::from_fn_with_state(access, guard));
    println!("http://{address}/mcp");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            shutdown.cancel();
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_hex_encoded_256_bit_token() {
        for token in [
            None,
            Some(String::new()),
            Some("a".repeat(63)),
            Some("z".repeat(64)),
        ] {
            assert!(authorization(token).is_err());
        }
        assert!(authorization(Some("A1".repeat(32))).is_ok());
    }
}
