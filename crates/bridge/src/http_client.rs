use std::{net::SocketAddr, time::Duration};

use crate::stdio_bridge::DispatchGate;
use bytes::Bytes;
use http::{
    HeaderValue, Method, Request,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use mnemosyne_platform::SecretToken;
use mnemosyne_protocol::DAEMON_INSTANCE_HEADER;
use tokio::net::TcpStream;
use uuid::Uuid;

const MAX_RESPONSE_BODY_BYTES: usize = 256 * 1024;

/// Low-level loopback HTTP response returned by the local Daemon.
#[derive(Debug)]
pub struct LoopbackHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub authentication_rejected: bool,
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
    send_bound_loopback_http_once(spec, None).await
}

struct ConnectionTask(tokio::task::JoinHandle<()>);

impl Drop for ConnectionTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) async fn send_bound_loopback_http_once(
    spec: LoopbackRequest<'_>,
    instance: Option<Uuid>,
) -> Result<LoopbackHttpResponse, UpstreamCallError> {
    send_gated_loopback_http_once(spec, instance, None).await
}

pub(crate) async fn send_gated_loopback_http_once(
    spec: LoopbackRequest<'_>,
    instance: Option<Uuid>,
    gate: Option<&DispatchGate>,
) -> Result<LoopbackHttpResponse, UpstreamCallError> {
    send_checked_loopback_http_once(spec, instance, gate, || true).await
}

pub(crate) async fn send_checked_loopback_http_once(
    spec: LoopbackRequest<'_>,
    instance: Option<Uuid>,
    gate: Option<&DispatchGate>,
    before_send: impl FnOnce() -> bool,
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

    let _connection = ConnectionTask(tokio::spawn(async move {
        let _ = conn.await;
    }));

    let payload = body.unwrap_or_default();
    let has_body = !payload.is_empty();
    let mut authorization = token
        .with_bearer_header(HeaderValue::from_bytes)
        .map_err(|_| UpstreamCallError::PreConnect("invalid bearer header".to_owned()))?;
    authorization.set_sensitive(true);
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, addr.to_string())
        .header(AUTHORIZATION, authorization)
        .header(ACCEPT, "application/json, text/event-stream");

    if has_body {
        builder = builder.header(CONTENT_TYPE, "application/json");
    }
    if let Some(ver) = mcp_protocol_version {
        builder = builder.header("MCP-Protocol-Version", ver);
    }
    let instance_value = instance.map(|id| id.to_string());
    if let Some(id) = &instance_value {
        builder = builder.header(DAEMON_INSTANCE_HEADER, id);
    }

    let req = builder
        .body(Full::new(payload))
        .map_err(|e| UpstreamCallError::PreConnect(format!("build HTTP request failed: {e}")))?;

    // Connect and handshake both yielded. Recheck before handing any bytes to hyper.
    if !before_send() {
        return Err(UpstreamCallError::PreConnect("dispatch refused".to_owned()));
    }

    // Once `send_request` begins, bytes may have reached the Daemon; any error or timeout from
    // here onward MUST be classified as `PostSend` so mutating calls are never auto-replayed.
    match tokio::time::timeout(request_timeout, async {
        // The lock only spans synchronous dispatch, never awaiting the peer.
        let sent = match gate {
            Some(gate) => gate
                .dispatch(|| sender.send_request(req))
                .ok_or("bridge closed")?,
            None => sender.send_request(req),
        };
        let resp = sent.await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let authentication_rejected = status == 401
            && instance_value.as_deref().is_some_and(|id| {
                let mut markers = resp.headers().get_all(DAEMON_INSTANCE_HEADER).iter();
                markers
                    .next()
                    .is_some_and(|header| header.as_bytes() == id.as_bytes())
                    && markers.next().is_none()
            });
        let limited = Limited::new(resp.into_body(), MAX_RESPONSE_BODY_BYTES);
        let collected = limited
            .collect()
            .await
            .map_err(|e| format!("read response body failed: {e}"))?;
        Ok::<LoopbackHttpResponse, String>(LoopbackHttpResponse {
            status,
            body: collected.to_bytes().to_vec(),
            authentication_rejected,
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
    }
}
