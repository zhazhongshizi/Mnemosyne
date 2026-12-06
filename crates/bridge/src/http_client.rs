use std::{net::SocketAddr, time::Duration};

use bytes::Bytes;
use http::{
    Method, Request,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use mnemosyne_platform::SecretToken;
use tokio::net::TcpStream;

const MAX_RESPONSE_BODY_BYTES: usize = 256 * 1024;

/// Low-level loopback HTTP response returned by the local Daemon.
#[derive(Debug)]
pub struct LoopbackHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Distinguishes failures occurring BEFORE any request byte was transmitted (`PreConnect`)
/// from failures occurring AFTER TCP connection establishment (`PostSend`), preventing
/// automatic replay of potentially mutating requests (Phase 1B §5).
#[derive(Debug)]
pub enum UpstreamCallError {
    PreConnect(String),
    PostSend(String),
}

/// Parameters for a single direct HTTP/1.1 call to the local Daemon.
pub struct LoopbackRequest<'a> {
    pub addr: SocketAddr,
    pub method: Method,
    pub path: &'a str,
    pub token: &'a SecretToken,
    pub mcp_protocol_version: Option<&'a str>,
    pub body: Option<Bytes>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

/// Executes a single direct HTTP/1.1 request to `spec.addr` (never consulting `HTTP_PROXY` environment variables).
pub async fn send_loopback_http_once(
    spec: LoopbackRequest<'_>,
) -> Result<LoopbackHttpResponse, UpstreamCallError> {
    let LoopbackRequest {
        addr,
        method,
        path,
        token,
        mcp_protocol_version,
        body,
        connect_timeout,
        request_timeout,
    } = spec;
    let stream = match tokio::time::timeout(connect_timeout, TcpStream::connect(addr)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(UpstreamCallError::PreConnect(e.to_string())),
        Err(_) => {
            return Err(UpstreamCallError::PreConnect(format!(
                "TCP connect to {addr} timed out after {} ms",
                connect_timeout.as_millis()
            )));
        }
    };
    let _ = stream.set_nodelay(true);

    let (mut sender, conn) =
        match tokio::time::timeout(connect_timeout, http1::handshake(TokioIo::new(stream))).await {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => return Err(UpstreamCallError::PreConnect(e.to_string())),
            Err(_) => {
                return Err(UpstreamCallError::PreConnect(
                    "HTTP/1.1 client handshake timed out".to_owned(),
                ));
            }
        };

    let conn_task = tokio::spawn(async move {
        let _ = conn.await;
    });

    let payload = body.unwrap_or_default();
    let has_body = !payload.is_empty();
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, addr.to_string())
        .header(AUTHORIZATION, token.to_bearer_header_value())
        .header(ACCEPT, "application/json, text/event-stream");

    if has_body {
        builder = builder.header(CONTENT_TYPE, "application/json");
    }
    if let Some(ver) = mcp_protocol_version {
        builder = builder.header("MCP-Protocol-Version", ver);
    }

    let req = builder
        .body(Full::new(payload))
        .map_err(|e| UpstreamCallError::PreConnect(format!("build HTTP request failed: {e}")))?;

    // Once `send_request` begins, bytes may have reached the Daemon; any error or timeout from
    // here onward MUST be classified as `PostSend` so mutating calls are never auto-replayed.
    let res = match tokio::time::timeout(request_timeout, async {
        let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let limited = Limited::new(resp.into_body(), MAX_RESPONSE_BODY_BYTES);
        let collected = limited
            .collect()
            .await
            .map_err(|e| format!("read response body failed: {e}"))?;
        Ok::<LoopbackHttpResponse, String>(LoopbackHttpResponse {
            status,
            body: collected.to_bytes().to_vec(),
        })
    })
    .await
    {
        Ok(Ok(ok)) => Ok(ok),
        Ok(Err(detail)) => Err(UpstreamCallError::PostSend(detail)),
        Err(_) => Err(UpstreamCallError::PostSend(format!(
            "upstream response timed out after {} ms",
            request_timeout.as_millis()
        ))),
    };

    conn_task.abort();
    res
}
