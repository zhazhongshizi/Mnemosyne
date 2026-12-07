use std::{collections::HashMap, io, sync::Arc, time::Duration};

use bytes::Bytes;
use http::Method;
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, PlatformError, ResolvedPaths, SecretToken,
    read_endpoint_checked,
};
use mnemosyne_protocol::{EndpointMetadata, identity::CredentialId};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{Mutex, mpsc},
};
use tokio_util::sync::CancellationToken;

use crate::{
    control::BridgeError,
    http_client::{
        LoopbackHttpResponse, LoopbackRequest, UpstreamCallError, send_bound_loopback_http_once,
    },
};

/// Configuration for the stateless `mnemosyne mcp` `stdio` thin bridge (ADR-002 §2, Phase 1B §5).
#[derive(Debug, Clone)]
pub struct StdioBridgeConfig {
    pub paths: ResolvedPaths,
    credential_policy: CredentialPolicy,
    agent_credential: Option<CredentialId>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_frame_bytes: usize,
    pub max_reconnect_attempts: usize,
    pub base_backoff: Duration,
}

impl StdioBridgeConfig {
    fn new(
        paths: ResolvedPaths,
        credential_policy: CredentialPolicy,
        agent_credential: Option<CredentialId>,
    ) -> Self {
        Self {
            paths,
            credential_policy,
            agent_credential,
            connect_timeout: Duration::from_millis(500),
            request_timeout: Duration::from_secs(10),
            max_frame_bytes: 32 * 1024,
            max_reconnect_attempts: 5,
            base_backoff: Duration::from_millis(40),
        }
    }

    pub fn admin_probe(paths: ResolvedPaths, policy: CredentialPolicy) -> Self {
        Self::new(paths, policy, None)
    }

    pub fn agent(paths: ResolvedPaths, policy: CredentialPolicy, id: CredentialId) -> Self {
        Self::new(paths, policy, Some(id))
    }
}

#[derive(Debug)]
struct ParsedFrame {
    raw_json: String,
    id: Option<Value>,
    method: Option<String>,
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
    token: Option<Arc<SecretToken>>,
    negotiated_mcp_version: Option<String>,
    cached_initialize_frame: Option<(String, Value)>,
}

impl UpstreamSessionCache {
    fn new() -> Self {
        Self {
            endpoint: None,
            token: None,
            negotiated_mcp_version: None,
            cached_initialize_frame: None,
        }
    }
}

const MAX_PENDING_REQUESTS: usize = 16;
const MAX_OUTPUT_FRAMES: usize = 16;
const OUTPUT_TIMEOUT: Duration = Duration::from_secs(2);

enum StdinEvent {
    Line(Vec<u8>),
    Oversized,
    Eof,
}

struct FrameReader<R> {
    reader: BufReader<R>,
    frame: Vec<u8>,
    discarding: bool,
    limit: usize,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    // fill_buf is cancellation safe. Committed bytes remain in frame even if the
    // event loop polls another branch before the next chunk is available.
    async fn next(&mut self) -> io::Result<StdinEvent> {
        loop {
            let chunk = self.reader.fill_buf().await?;
            if chunk.is_empty() {
                return Ok(StdinEvent::Eof);
            }
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let consumed = newline.map_or(chunk.len(), |i| i + 1);
            let exceeded = !self.discarding && consumed > self.limit - self.frame.len();
            if exceeded {
                self.frame.clear();
                self.discarding = true;
            }
            if !self.discarding {
                self.frame.extend_from_slice(&chunk[..consumed]);
            }
            self.reader.consume(consumed);
            if newline.is_some() {
                if !self.discarding {
                    return Ok(StdinEvent::Line(std::mem::take(&mut self.frame)));
                }
                self.discarding = false;
            }
            if exceeded {
                return Ok(StdinEvent::Oversized);
            }
            tokio::task::yield_now().await;
        }
    }
}

struct OutputFrame {
    line: String,
    owner: Option<String>,
}

/// Runs `mnemosyne mcp` over standard process `stdin` and `stdout`.
pub async fn run_stdio_bridge(config: StdioBridgeConfig) -> Result<(), BridgeError> {
    run_stdio_bridge_io(tokio::io::stdin(), tokio::io::stdout(), config).await
}

/// Runs the stateless MCP bridge over async streams. EOF cancels in-flight work.
/// A saturated output queue or stalled writer ends the bridge and releases its requests.
pub async fn run_stdio_bridge_io<R, W>(
    reader: R,
    mut writer: W,
    config: StdioBridgeConfig,
) -> Result<(), BridgeError>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let (out_tx, mut out_rx) = mpsc::channel::<OutputFrame>(MAX_OUTPUT_FRAMES);
    let (written_tx, mut written_rx) = mpsc::channel(MAX_OUTPUT_FRAMES + 1);
    let output = async {
        while let Some(OutputFrame { line, owner }) = out_rx.recv().await {
            match tokio::time::timeout(OUTPUT_TIMEOUT, write_protocol_line(&mut writer, &line))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) if err.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                Ok(Err(err)) => {
                    return Err(BridgeError::InvalidResponse(format!(
                        "stdout write failed: {err}"
                    )));
                }
                Err(_) => {
                    return Err(BridgeError::InvalidResponse(
                        "stdout write timed out".to_owned(),
                    ));
                }
            }
            if let Some(key) = owner {
                written_tx.try_send(key).map_err(|_| {
                    BridgeError::InvalidResponse("stdout acknowledgement queue closed".to_owned())
                })?;
            }
        }
        Ok(())
    };

    let process = async {
        let credentials = match config.agent_credential {
            Some(id) => CredentialManager::for_agent(&config.paths, config.credential_policy, id),
            None => CredentialManager::new(&config.paths, config.credential_policy),
        };
        let cache = Arc::new(Mutex::new(UpstreamSessionCache::new()));
        let mut frames = FrameReader {
            reader: BufReader::new(reader),
            frame: Vec::new(),
            discarding: false,
            limit: config.max_frame_bytes,
        };
        let mut owners = HashMap::<String, (CancellationToken, bool)>::new();
        let mut jobs = tokio::task::JoinSet::new();

        let queue_output = |line, owner| {
            out_tx.try_send(OutputFrame { line, owner }).map_err(|_| {
                BridgeError::InvalidResponse("stdout response queue is full or closed".to_owned())
            })
        };

        loop {
            let frame = tokio::select! {
                biased;
                Some(key) = written_rx.recv() => {
                    owners.remove(&key);
                    continue;
                }
                Some(job) = jobs.join_next(), if !jobs.is_empty() => {
                    let (key, reply): (Option<String>, Option<String>) =
                        job.map_err(|_| BridgeError::InvalidResponse("bridge request task failed".to_owned()))?;
                    if let Some(reply) = reply {
                        queue_output(reply, key)?;
                    } else if let Some(key) = key {
                        owners.remove(&key);
                    }
                    continue;
                }
                event = frames.next() => match event {
                    Ok(StdinEvent::Line(frame)) => frame,
                    Ok(StdinEvent::Oversized) => {
                        queue_output(format_jsonrpc_error(Value::Null, -32600,
                            "INVALID_ARGUMENT: JSON-RPC frame exceeds maximum allowed byte length"), None)?;
                        continue;
                    }
                    Ok(StdinEvent::Eof) => return Ok(()),
                    Err(err) => return Err(BridgeError::InvalidResponse(format!("stdin read failed: {err}"))),
                }
            };
            if frame.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let frame = std::str::from_utf8(&frame)
                .map_err(|_| None)
                .and_then(inspect_frame);
            let frame = match frame {
                Ok(frame) => frame,
                Err(id) => {
                    queue_output(
                        format_jsonrpc_error(
                            id.unwrap_or(Value::Null),
                            -32700,
                            "INVALID_ARGUMENT: malformed JSON-RPC frame",
                        ),
                        None,
                    )?;
                    continue;
                }
            };
            if frame.method.as_deref() == Some("notifications/cancelled") {
                if let Some(target) = frame.cancel_target_id
                    && let Some((cancel, false)) = owners.get(&target)
                {
                    cancel.cancel();
                }
                continue;
            }
            let key = frame.id.as_ref().and_then(id_key);
            if frame.id.is_some() && key.is_none() {
                queue_output(
                    format_jsonrpc_error(
                        Value::Null,
                        -32600,
                        "INVALID_ARGUMENT: invalid request ID",
                    ),
                    None,
                )?;
                continue;
            }
            if key.as_ref().is_some_and(|key| owners.contains_key(key)) {
                queue_output(
                    format_jsonrpc_error(
                        Value::Null,
                        -32600,
                        "INVALID_ARGUMENT: request ID is already in use",
                    ),
                    None,
                )?;
                continue;
            }
            if jobs.len() >= MAX_PENDING_REQUESTS || owners.len() >= MAX_PENDING_REQUESTS {
                if let Some(id) = frame.id {
                    queue_output(
                        format_jsonrpc_error(
                            id,
                            -32004,
                            "RATE_LIMITED: bridge request limit reached",
                        ),
                        None,
                    )?;
                }
                continue;
            }

            let cancel = CancellationToken::new();
            if let Some(key) = &key {
                owners.insert(
                    key.clone(),
                    (
                        cancel.clone(),
                        frame.method.as_deref() == Some("initialize"),
                    ),
                );
            }
            let cfg = config.clone();
            let credentials = credentials.clone();
            let cache = cache.clone();
            jobs.spawn(async move {
                let response = tokio::select! {
                    biased;
                    () = cancel.cancelled() => None,
                    reply = forward_jsonrpc_frame(&cfg, &credentials, &cache, frame) => reply,
                };
                (key, response)
            });
        }
    };

    tokio::select! {
        result = output => result,
        result = process => result,
    }
}

async fn write_protocol_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> io::Result<()> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

fn refresh_discovery_and_token(
    config: &StdioBridgeConfig,
    credentials: &CredentialManager,
    cache: &mut UpstreamSessionCache,
) -> Result<(EndpointMetadata, Arc<SecretToken>), PlatformError> {
    let endpoint = read_endpoint_checked(&config.paths)?;
    if endpoint.credential_revoked && config.agent_credential.is_none() {
        return Err(PlatformError::CredentialNotFound(
            "daemon credential is revoked".to_owned(),
        ));
    }
    let token = match config.agent_credential {
        Some(id) => credentials.load_agent(id)?,
        None => credentials.load(Some(endpoint.credential_backend))?.0,
    };
    let token = Arc::new(token);
    if cache
        .endpoint
        .as_ref()
        .is_some_and(|prev| prev.instance_id != endpoint.instance_id)
    {
        cache.negotiated_mcp_version = None;
    }
    cache.endpoint = Some(endpoint.clone());
    cache.token = Some(token.clone());
    Ok((endpoint, token))
}

async fn ensure_transport_handshake_if_restarted(
    config: &StdioBridgeConfig,
    endpoint: &EndpointMetadata,
    token: &SecretToken,
    cache: &mut UpstreamSessionCache,
) -> Result<(), String> {
    if cache.negotiated_mcp_version.is_some() {
        return Ok(());
    }
    let Some((init_frame, init_id)) = &cache.cached_initialize_frame else {
        return Ok(());
    };
    let response = send_upstream(
        config,
        endpoint,
        token,
        None,
        Bytes::copy_from_slice(init_frame.as_bytes()),
    )
    .await
    .map_err(upstream_detail)?;
    let response_body: Value = serde_json::from_slice(&response.body)
        .map_err(|_| "invalid initialize response from restarted daemon".to_owned())?;
    let version = negotiated_version(&response_body, init_id)
        .filter(|_| response.status == 200)
        .ok_or_else(|| "restarted daemon did not negotiate an MCP version".to_owned())?;
    let notification =
        Bytes::from_static(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    let response = send_upstream(config, endpoint, token, Some(&version), notification)
        .await
        .map_err(upstream_detail)?;
    if response.status != 202 && response.status != 200 {
        return Err(format!(
            "re-handshake initialized notification returned HTTP {}",
            response.status
        ));
    }
    cache.negotiated_mcp_version = Some(version);
    Ok(())
}

fn negotiated_version(response: &Value, id: &Value) -> Option<String> {
    if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || response.get("id") != Some(id)
        || response.get("error").is_some()
    {
        return None;
    }
    response
        .get("result")?
        .get("protocolVersion")?
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_graphic()))
        .map(str::to_owned)
}

fn upstream_detail(err: UpstreamCallError) -> String {
    match err {
        UpstreamCallError::PreConnect(detail) | UpstreamCallError::PostSend(detail) => detail,
    }
}

async fn send_upstream(
    config: &StdioBridgeConfig,
    endpoint: &EndpointMetadata,
    token: &SecretToken,
    version: Option<&str>,
    body: Bytes,
) -> Result<LoopbackHttpResponse, UpstreamCallError> {
    send_bound_loopback_http_once(
        LoopbackRequest {
            addr: endpoint.http_addr,
            method: Method::POST,
            path: &endpoint.mcp_path,
            token,
            mcp_protocol_version: version,
            body: Some(body),
            connect_timeout: config.connect_timeout,
            request_timeout: config.request_timeout,
        },
        Some(endpoint.instance_id),
    )
    .await
}

/// Invalidate only the snapshot that produced the failure.
async fn invalidate_link(cache: &Mutex<UpstreamSessionCache>, token: &Arc<SecretToken>) {
    let mut session = cache.lock().await;
    if session
        .token
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, token))
    {
        session.token = None;
    }
}

async fn forward_jsonrpc_frame(
    config: &StdioBridgeConfig,
    credentials: &CredentialManager,
    cache: &Mutex<UpstreamSessionCache>,
    frame: ParsedFrame,
) -> Option<String> {
    let mut preconnect_attempt = 0_usize;
    let mut reloaded_auth = false;
    let is_initialize = frame.method.as_deref() == Some("initialize");
    let error = |code, message: &str| {
        frame
            .id
            .as_ref()
            .map(|id| format_jsonrpc_error(id.clone(), code, message))
    };

    loop {
        let mut session = cache.lock().await;
        let link = session
            .endpoint
            .clone()
            .zip(session.token.clone())
            .map_or_else(
                || refresh_discovery_and_token(config, credentials, &mut session),
                Ok,
            );
        let (endpoint, token) = match link {
            Ok(pair) => pair,
            Err(PlatformError::Protocol(err)) => {
                return error(-32003, &format!("{}: {err}", err.code().as_str()));
            }
            Err(PlatformError::PermissionTooBroad { .. } | PlatformError::SymlinkRejected(_)) => {
                return error(-32001, "FORBIDDEN: insecure discovery or credential path");
            }
            Err(
                PlatformError::CredentialNotFound(_) | PlatformError::InvalidCredentialFormat(_),
            ) => {
                return error(-32001, "UNAUTHENTICATED: daemon credential unavailable");
            }
            Err(_) if preconnect_attempt < config.max_reconnect_attempts => {
                drop(session);
                reconnect_delay(config, preconnect_attempt).await;
                preconnect_attempt += 1;
                continue;
            }
            Err(_) => return error(-32002, "UNAVAILABLE: daemon discovery failed"),
        };

        let body = Bytes::copy_from_slice(frame.raw_json.as_bytes());
        let outcome = if is_initialize {
            let outcome = send_upstream(config, &endpoint, &token, None, body).await;
            if let Ok(response) = &outcome
                && response.status == 200
                && let Some(id) = &frame.id
            {
                let version = serde_json::from_slice(&response.body)
                    .ok()
                    .and_then(|body| negotiated_version(&body, id));
                if let Some(version) = version {
                    session.negotiated_mcp_version = Some(version);
                    session.cached_initialize_frame = Some((frame.raw_json.clone(), id.clone()));
                }
            }
            drop(session);
            outcome
        } else {
            if let Err(detail) =
                ensure_transport_handshake_if_restarted(config, &endpoint, &token, &mut session)
                    .await
            {
                // No application frame has been sent; a subsequent request can
                // discover again. Keep the last valid initialize request.
                session.token = None;
                return error(
                    -32002,
                    &format!("UNAVAILABLE: re-handshake failed: {detail}"),
                );
            }
            let version = session.negotiated_mcp_version.clone();
            drop(session);
            send_upstream(config, &endpoint, &token, version.as_deref(), body).await
        };

        match outcome {
            Err(UpstreamCallError::PreConnect(_))
                if preconnect_attempt < config.max_reconnect_attempts =>
            {
                invalidate_link(cache, &token).await;
                reconnect_delay(config, preconnect_attempt).await;
                preconnect_attempt += 1;
            }
            Err(UpstreamCallError::PreConnect(_)) => {
                return error(-32002, "UNAVAILABLE: could not connect to daemon");
            }
            Err(UpstreamCallError::PostSend(_)) => {
                invalidate_link(cache, &token).await;
                return error(
                    -32002,
                    "UNAVAILABLE: upstream interrupted or timed out; result unknown; request not auto-replayed",
                );
            }
            Ok(response) if response.authentication_rejected && !reloaded_auth => {
                invalidate_link(cache, &token).await;
                reloaded_auth = true;
            }
            Ok(response) if response.status == 202 => return None,
            Ok(response) if response.status == 200 => {
                let id = frame.id.as_ref()?;
                let parsed: Value = match serde_json::from_slice(&response.body) {
                    Ok(parsed) => parsed,
                    Err(_) => {
                        return error(-32603, "INTERNAL: invalid JSON from daemon; result unknown");
                    }
                };
                if parsed.get("id") != Some(id)
                    || parsed.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                {
                    return error(
                        -32603,
                        "INTERNAL: unexpected upstream response ID; result unknown",
                    );
                }
                if is_initialize
                    && parsed.get("error").is_none()
                    && negotiated_version(&parsed, id).is_none()
                {
                    return error(
                        -32603,
                        "INTERNAL: upstream initialize did not negotiate a valid MCP version",
                    );
                }
                return serde_json::to_string(&parsed).ok();
            }
            Ok(response) => {
                let label = match response.status {
                    401 => "UNAUTHENTICATED",
                    403 => "FORBIDDEN",
                    408 => "UNAVAILABLE: result unknown",
                    413 => "INVALID_ARGUMENT",
                    429 => "RATE_LIMITED",
                    409 => {
                        invalidate_link(cache, &token).await;
                        "CONFLICT"
                    }
                    _ => "INTERNAL: result unknown",
                };
                return error(
                    -32002,
                    &format!("{label}: upstream daemon returned HTTP {}", response.status),
                );
            }
        }
    }
}

async fn reconnect_delay(config: &StdioBridgeConfig, attempt: usize) {
    let delay = config.base_backoff.saturating_mul(1_u32 << attempt.min(4));
    tokio::time::sleep(delay).await;
}
