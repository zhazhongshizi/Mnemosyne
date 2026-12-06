use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use http::Method;
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, PlatformError, ResolvedPaths, SecretToken,
    read_endpoint_checked,
};
use mnemosyne_protocol::EndpointMetadata;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    control::BridgeError,
    http_client::{LoopbackRequest, UpstreamCallError, send_loopback_http_once},
};

/// Configuration for the stateless `mnemosyne mcp` `stdio` thin bridge (ADR-002 §2, Phase 1B §5).
#[derive(Debug, Clone)]
pub struct StdioBridgeConfig {
    pub paths: ResolvedPaths,
    pub credential_policy: CredentialPolicy,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_frame_bytes: usize,
    pub max_reconnect_attempts: usize,
    pub base_backoff: Duration,
}

impl StdioBridgeConfig {
    pub fn new(paths: ResolvedPaths, credential_policy: CredentialPolicy) -> Self {
        Self {
            paths,
            credential_policy,
            connect_timeout: Duration::from_millis(500),
            request_timeout: Duration::from_secs(10),
            max_frame_bytes: 32 * 1024,
            max_reconnect_attempts: 5,
            base_backoff: Duration::from_millis(40),
        }
    }
}

#[derive(Debug)]
struct ParsedFrame {
    raw_json: String,
    id: Option<Value>,
    method: Option<String>,
    is_read_only_safe: bool,
    cancel_target_id: Option<String>,
}

fn id_key(val: &Value) -> Option<String> {
    match val {
        Value::Number(n) => Some(format!("n:{n}")),
        Value::String(s) => Some(format!("s:{s}")),
        _ => None,
    }
}

fn inspect_frame(line: &str) -> Result<ParsedFrame, Option<Value>> {
    let parsed: Value = serde_json::from_str(line).map_err(|_| None)?;
    let Some(obj) = parsed.as_object() else {
        return Err(None);
    };
    let id = obj.get("id").cloned().filter(|v| !v.is_null());
    let method = obj.get("method").and_then(Value::as_str).map(str::to_owned);

    let is_read_only_safe = matches!(
        method.as_deref(),
        Some("initialize" | "ping" | "tools/list")
    );

    let cancel_target_id = if method.as_deref() == Some("notifications/cancelled") {
        obj.get("params")
            .and_then(Value::as_object)
            .and_then(|p| p.get("requestId"))
            .and_then(id_key)
    } else {
        None
    };

    let compact = serde_json::to_string(&parsed).map_err(|_| id.clone())?;
    Ok(ParsedFrame {
        raw_json: compact,
        id,
        method,
        is_read_only_safe,
        cancel_target_id,
    })
}

fn format_jsonrpc_error(id: Value, code: i64, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
    .to_string()
}

/// Ephemeral transport-only link cache (holds NO business state and NO database handle).
struct UpstreamSessionCache {
    endpoint: Option<EndpointMetadata>,
    token: Option<SecretToken>,
    negotiated_mcp_version: Option<String>,
    cached_initialize_frame: Option<String>,
    handshaken_instance_id: Option<Uuid>,
}

impl UpstreamSessionCache {
    fn new() -> Self {
        Self {
            endpoint: None,
            token: None,
            negotiated_mcp_version: None,
            cached_initialize_frame: None,
            handshaken_instance_id: None,
        }
    }
}

enum StdinEvent {
    Line(String),
    Oversized,
    Eof,
}

/// Runs `mnemosyne mcp` over standard process `stdin` and `stdout`.
///
/// Never writes non-protocol text to `stdout`.
pub async fn run_stdio_bridge(config: StdioBridgeConfig) -> Result<(), BridgeError> {
    run_stdio_bridge_io(tokio::io::stdin(), tokio::io::stdout(), config).await
}

/// Runs the stateless MCP `stdio` thin bridge over arbitrary async streams `reader` and `writer`.
pub async fn run_stdio_bridge_io<R, W>(
    reader: R,
    mut writer: W,
    config: StdioBridgeConfig,
) -> Result<(), BridgeError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send,
{
    let credentials = CredentialManager::new(&config.paths, config.credential_policy);
    let cache = Arc::new(Mutex::new(UpstreamSessionCache::new()));
    let in_flight: Arc<Mutex<HashMap<String, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let eof_token = CancellationToken::new();
    let (in_tx, mut in_rx) = mpsc::channel::<StdinEvent>(32);
    let (out_tx, mut out_rx) = mpsc::channel::<String>(32);

    let max_frame_bytes = config.max_frame_bytes;
    let reader_eof = eof_token.clone();
    tokio::spawn(async move {
        let mut buf_reader = BufReader::new(reader);
        let mut buf = Vec::with_capacity(1024);
        loop {
            buf.clear();
            match buf_reader.read_until(b'\n', &mut buf).await {
                Ok(0) => {
                    reader_eof.cancel();
                    let _ = in_tx.send(StdinEvent::Eof).await;
                    break;
                }
                Ok(_) => {
                    if buf.len() > max_frame_bytes {
                        if in_tx.send(StdinEvent::Oversized).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    while matches!(buf.last(), Some(b'\n' | b'\r')) {
                        buf.pop();
                    }
                    if buf.iter().all(u8::is_ascii_whitespace) {
                        continue;
                    }
                    match String::from_utf8(buf.clone()) {
                        Ok(line) => {
                            if in_tx.send(StdinEvent::Line(line)).await.is_err() {
                                break;
                            }
                        }
                        Err(_) => {
                            if in_tx
                                .send(StdinEvent::Line(String::from("{invalid_utf8")))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
                Err(_) => {
                    reader_eof.cancel();
                    let _ = in_tx.send(StdinEvent::Eof).await;
                    break;
                }
            }
        }
    });

    let mut active_workers = 0_usize;
    let (done_tx, mut done_rx) = mpsc::channel::<()>(32);
    let mut stdin_closed = false;

    loop {
        tokio::select! {
            biased;
            Some(out_line) = out_rx.recv() => {
                if let Err(err) = write_protocol_line(&mut writer, &out_line).await {
                    if err.kind() == io::ErrorKind::BrokenPipe {
                        eof_token.cancel();
                        return Ok(());
                    }
                    return Err(BridgeError::InvalidResponse(format!("stdout write failed: {err}")));
                }
            }
            Some(()) = done_rx.recv() => {
                active_workers = active_workers.saturating_sub(1);
                if stdin_closed && active_workers == 0 && out_rx.is_empty() {
                    break;
                }
            }
            maybe_ev = in_rx.recv(), if !stdin_closed => {
                match maybe_ev {
                    None | Some(StdinEvent::Eof) => {
                        stdin_closed = true;
                        eof_token.cancel();
                        if active_workers == 0 {
                            break;
                        }
                    }
                    Some(StdinEvent::Oversized) => {
                        let err_line = format_jsonrpc_error(
                            Value::Null,
                            -32600,
                            "INVALID_ARGUMENT: JSON-RPC frame exceeds maximum allowed byte length",
                        );
                        let _ = out_tx.send(err_line).await;
                    }
                    Some(StdinEvent::Line(raw_line)) => {
                        let frame = match inspect_frame(&raw_line) {
                            Ok(f) => f,
                            Err(maybe_id) => {
                                let err_line = format_jsonrpc_error(
                                    maybe_id.unwrap_or(Value::Null),
                                    -32700,
                                    "INVALID_ARGUMENT: malformed JSON-RPC frame",
                                );
                                let _ = out_tx.send(err_line).await;
                                continue;
                            }
                        };

                        // Handle client-initiated cancellation notification immediately!
                        if let Some(ref target_key) = frame.cancel_target_id
                            && let Some(tok) = in_flight
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .remove(target_key)
                        {
                            tok.cancel();
                        }

                        let req_cancel = CancellationToken::new();
                        let tracked_key = frame.id.as_ref().and_then(id_key);
                        if let Some(ref k) = tracked_key {
                            in_flight
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .insert(k.clone(), req_cancel.clone());
                        }

                        active_workers += 1;
                        let cfg = config.clone();
                        let creds = credentials.clone();
                        let session_cache = Arc::clone(&cache);
                        let in_flight_map = Arc::clone(&in_flight);
                        let eof_watch = eof_token.clone();
                        let out_sender = out_tx.clone();
                        let done_sender = done_tx.clone();

                        tokio::spawn(async move {
                            tokio::select! {
                                biased;
                                () = eof_watch.cancelled() => {}
                                () = req_cancel.cancelled() => {
                                    // Per MCP 2025-11-25 cancellation spec: suppress response for cancelled requestId.
                                }
                                maybe_reply = forward_jsonrpc_frame(&cfg, &creds, &session_cache, frame) => {
                                    if let Some(reply_line) = maybe_reply
                                        && !req_cancel.is_cancelled()
                                        && !eof_watch.is_cancelled()
                                    {
                                        let _ = out_sender.send(reply_line).await;
                                    }
                                }
                            }
                            if let Some(k) = tracked_key {
                                in_flight_map
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .remove(&k);
                            }
                            let _ = done_sender.send(()).await;
                        });
                    }
                }
            }
        }
    }

    let _ = writer.flush().await;
    Ok(())
}

async fn write_protocol_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> io::Result<()> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

fn refresh_discovery_and_token(
    config: &StdioBridgeConfig,
    credentials: &CredentialManager,
    cache: &Arc<Mutex<UpstreamSessionCache>>,
) -> Result<(EndpointMetadata, SecretToken), PlatformError> {
    let endpoint = read_endpoint_checked(&config.paths.endpoint_file)?;
    let (token, _) = credentials.load(Some(endpoint.credential_backend))?;
    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
    if guard
        .endpoint
        .as_ref()
        .is_some_and(|prev| prev.instance_id != endpoint.instance_id)
    {
        guard.handshaken_instance_id = None;
    }
    guard.endpoint = Some(endpoint.clone());
    guard.token = Some(token.clone());
    Ok((endpoint, token))
}

async fn ensure_transport_handshake_if_restarted(
    config: &StdioBridgeConfig,
    endpoint: &EndpointMetadata,
    token: &SecretToken,
    cache: &Arc<Mutex<UpstreamSessionCache>>,
) -> Result<(), String> {
    let init_needed = {
        let guard = cache.lock().unwrap_or_else(|p| p.into_inner());
        if guard.handshaken_instance_id == Some(endpoint.instance_id) {
            None
        } else {
            guard.cached_initialize_frame.clone()
        }
    };

    let Some(init_frame) = init_needed else {
        return Ok(());
    };

    let init_resp = send_loopback_http_once(LoopbackRequest {
        addr: endpoint.http_addr,
        method: Method::POST,
        path: &endpoint.mcp_path,
        token,
        mcp_protocol_version: None,
        body: Some(Bytes::from(init_frame)),
        connect_timeout: config.connect_timeout,
        request_timeout: config.request_timeout,
    })
    .await
    .map_err(|e| match e {
        UpstreamCallError::PreConnect(d) | UpstreamCallError::PostSend(d) => d,
    })?;

    if init_resp.status != 200 {
        return Err(format!(
            "re-handshake initialize returned HTTP {}",
            init_resp.status
        ));
    }

    let negotiated_ver = serde_json::from_slice::<Value>(&init_resp.body)
        .ok()
        .and_then(|v| {
            v.get("result")
                .and_then(|r| r.get("protocolVersion"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "2025-11-25".to_owned());

    let initialized_notif =
        Bytes::from_static(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    let notif_resp = send_loopback_http_once(LoopbackRequest {
        addr: endpoint.http_addr,
        method: Method::POST,
        path: &endpoint.mcp_path,
        token,
        mcp_protocol_version: Some(&negotiated_ver),
        body: Some(initialized_notif),
        connect_timeout: config.connect_timeout,
        request_timeout: config.request_timeout,
    })
    .await
    .map_err(|e| match e {
        UpstreamCallError::PreConnect(d) | UpstreamCallError::PostSend(d) => d,
    })?;

    if notif_resp.status != 202 && notif_resp.status != 200 {
        return Err(format!(
            "re-handshake initialized notification returned HTTP {}",
            notif_resp.status
        ));
    }

    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
    guard.negotiated_mcp_version = Some(negotiated_ver);
    guard.handshaken_instance_id = Some(endpoint.instance_id);
    Ok(())
}

async fn forward_jsonrpc_frame(
    config: &StdioBridgeConfig,
    credentials: &CredentialManager,
    cache: &Arc<Mutex<UpstreamSessionCache>>,
    frame: ParsedFrame,
) -> Option<String> {
    let mut preconnect_attempt = 0_usize;
    let mut reloaded_auth_once = false;
    let mut force_refresh = false;

    loop {
        let cached_pair = if !force_refresh {
            let guard = cache.lock().unwrap_or_else(|p| p.into_inner());
            guard.endpoint.clone().zip(guard.token.clone())
        } else {
            None
        };

        let (endpoint, token) = match cached_pair {
            Some(pair) => pair,
            None => match refresh_discovery_and_token(config, credentials, cache) {
                Ok(pair) => pair,
                Err(PlatformError::Protocol(proto_err)) => {
                    // Fail fast on major version mismatch (ADR-002 §4.3) — never loop or downgrade!
                    return frame.id.map(|id| {
                        format_jsonrpc_error(
                            id,
                            -32003,
                            &format!("{}: {proto_err}", proto_err.code().as_str()),
                        )
                    });
                }
                Err(PlatformError::PermissionTooBroad { path, detail }) => {
                    return frame.id.map(|id| {
                        format_jsonrpc_error(
                            id,
                            -32001,
                            &format!(
                                "FORBIDDEN: refusing insecure runtime/credential path ({}): {detail}",
                                path.display()
                            ),
                        )
                    });
                }
                Err(PlatformError::CredentialNotFound(detail))
                | Err(PlatformError::InvalidCredentialFormat(detail)) => {
                    return frame.id.map(|id| {
                        format_jsonrpc_error(id, -32001, &format!("UNAUTHENTICATED: {detail}"))
                    });
                }
                Err(other_disc_err) => {
                    if preconnect_attempt >= config.max_reconnect_attempts {
                        return frame.id.map(|id| {
                            format_jsonrpc_error(
                                id,
                                -32002,
                                &format!("UNAVAILABLE: {other_disc_err}"),
                            )
                        });
                    }
                    let delay = config
                        .base_backoff
                        .saturating_mul(1_u32 << preconnect_attempt.min(4));
                    preconnect_attempt += 1;
                    force_refresh = true;
                    tokio::time::sleep(delay).await;
                    continue;
                }
            },
        };

        if frame.method.as_deref() != Some("initialize")
            && let Err(handshake_err) =
                ensure_transport_handshake_if_restarted(config, &endpoint, &token, cache).await
        {
            if preconnect_attempt >= config.max_reconnect_attempts {
                return frame.id.map(|id| {
                    format_jsonrpc_error(
                        id,
                        -32002,
                        &format!("UNAVAILABLE: daemon reconnect handshake failed: {handshake_err}"),
                    )
                });
            }
            let delay = config
                .base_backoff
                .saturating_mul(1_u32 << preconnect_attempt.min(4));
            preconnect_attempt += 1;
            force_refresh = true;
            tokio::time::sleep(delay).await;
            continue;
        }

        let mcp_ver = if frame.method.as_deref() == Some("initialize") {
            None
        } else {
            cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .negotiated_mcp_version
                .clone()
        };

        let call_outcome = send_loopback_http_once(LoopbackRequest {
            addr: endpoint.http_addr,
            method: Method::POST,
            path: &endpoint.mcp_path,
            token: &token,
            mcp_protocol_version: mcp_ver.as_deref(),
            body: Some(Bytes::from(frame.raw_json.clone())),
            connect_timeout: config.connect_timeout,
            request_timeout: config.request_timeout,
        })
        .await;

        match call_outcome {
            Err(UpstreamCallError::PreConnect(detail)) => {
                // Zero bytes of this frame were sent over TCP; bounded reconnect is safe.
                if preconnect_attempt >= config.max_reconnect_attempts {
                    return frame.id.map(|id| {
                        format_jsonrpc_error(
                            id,
                            -32002,
                            &format!(
                                "UNAVAILABLE: could not connect to daemon after {} attempts ({detail})",
                                preconnect_attempt + 1
                            ),
                        )
                    });
                }
                let delay = config
                    .base_backoff
                    .saturating_mul(1_u32 << preconnect_attempt.min(4));
                preconnect_attempt += 1;
                force_refresh = true;
                tokio::time::sleep(delay).await;
            }
            Err(UpstreamCallError::PostSend(detail)) => {
                // Request bytes WERE written to the socket!
                // Never auto-replay `tools/call` or any non-read-only frame (Phase 1B §5).
                if !frame.is_read_only_safe || preconnect_attempt >= config.max_reconnect_attempts {
                    return frame.id.map(|id| {
                        format_jsonrpc_error(
                            id,
                            -32002,
                            &format!(
                                "UNAVAILABLE: upstream connection lost or timed out during execution ({detail}); request not auto-replayed"
                            ),
                        )
                    });
                }
                let delay = config
                    .base_backoff
                    .saturating_mul(1_u32 << preconnect_attempt.min(4));
                preconnect_attempt += 1;
                force_refresh = true;
                tokio::time::sleep(delay).await;
            }
            Ok(resp) if resp.status == 401 => {
                // Auth middleware rejected BEFORE executing any handler; reload token at most ONCE (ADR-002 §4.4).
                if !reloaded_auth_once {
                    reloaded_auth_once = true;
                    force_refresh = true;
                    continue;
                }
                return frame.id.map(|id| {
                    format_jsonrpc_error(
                        id,
                        -32001,
                        "UNAUTHENTICATED: daemon rejected bearer credential after single reload",
                    )
                });
            }
            Ok(resp) if resp.status == 202 => {
                if frame.method.as_deref() == Some("notifications/initialized") {
                    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
                    guard.handshaken_instance_id = Some(endpoint.instance_id);
                }
                return None;
            }
            Ok(resp) if resp.status == 200 => {
                let parsed_body = match serde_json::from_slice::<Value>(&resp.body) {
                    Ok(v) => v,
                    Err(e) => {
                        return frame.id.map(|id| {
                            format_jsonrpc_error(
                                id,
                                -32603,
                                &format!("INTERNAL: invalid JSON from daemon: {e}"),
                            )
                        });
                    }
                };

                if frame.method.as_deref() == Some("initialize") {
                    let ver = parsed_body
                        .get("result")
                        .and_then(|r| r.get("protocolVersion"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
                    guard.cached_initialize_frame = Some(frame.raw_json);
                    if let Some(v) = ver {
                        guard.negotiated_mcp_version = Some(v);
                    }
                    guard.handshaken_instance_id = Some(endpoint.instance_id);
                }

                frame.id.as_ref()?;
                return serde_json::to_string(&parsed_body).ok();
            }
            Ok(resp) => {
                let code_label = match resp.status {
                    403 => "FORBIDDEN",
                    408 => "UNAVAILABLE",
                    413 => "INVALID_ARGUMENT",
                    429 => "RATE_LIMITED",
                    _ => "INTERNAL",
                };
                return frame.id.map(|id| {
                    format_jsonrpc_error(
                        id,
                        -32002,
                        &format!(
                            "{code_label}: upstream daemon returned HTTP {}",
                            resp.status
                        ),
                    )
                });
            }
        }
    }
}
