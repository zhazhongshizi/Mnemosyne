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
    sync::{Mutex, Semaphore, mpsc},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use crate::{
    control::BridgeError,
    http_client::{
        LoopbackHttpResponse, LoopbackRequest, UpstreamCallError, send_gated_loopback_http_once,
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
    pub idle_timeout: Option<Duration>,
    pub max_runtime: Option<Duration>,
    pub exit_on_auth_failure: bool,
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
            idle_timeout: None,
            max_runtime: None,
            exit_on_auth_failure: false,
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

fn inspect_frame(line: &[u8]) -> Result<ParsedFrame, i64> {
    let parsed: Value = serde_json::from_slice(line).map_err(|_| -32700)?;
    let Some(obj) = parsed.as_object() else {
        return Err(-32600);
    };
    let id = obj.get("id").cloned().filter(|v| !v.is_null());
    let method = obj.get("method").and_then(Value::as_str).map(str::to_owned);

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || method.as_ref().is_none_or(String::is_empty)
    {
        return Err(-32600);
    }

    let cancel_target_id = if method.as_deref() == Some("notifications/cancelled") {
        obj.get("params")
            .and_then(Value::as_object)
            .and_then(|p| p.get("requestId"))
            .and_then(id_key)
    } else {
        None
    };

    let compact = serde_json::to_string(&parsed).map_err(|_| -32600)?;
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

/// A single dispatch boundary covers new calls, both handshake steps and
/// retries, even while the input driver has not yet polled its timer.
pub(crate) struct DispatchGate {
    deadline: Option<Instant>,
    closed: std::sync::Mutex<bool>,
    auth_failure: mpsc::Sender<Option<String>>,
    discovery: Arc<Semaphore>,
}

impl DispatchGate {
    pub(crate) fn dispatch<T>(&self, send: impl FnOnce() -> T) -> Option<T> {
        let closed = self.closed.lock().ok()?;
        if *closed || due(self.deadline) {
            return None;
        }
        Some(send())
    }

    fn close(&self) {
        if let Ok(mut closed) = self.closed.lock() {
            *closed = true;
        }
    }
}

struct CloseOnDrop(Arc<DispatchGate>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn due(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|at| Instant::now() >= at)
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

enum Stop {
    Eof,
    Idle,
    Deadline,
    Authentication,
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
    let start = Instant::now();
    let deadline = config.max_runtime.map(|duration| start + duration);
    let (auth_failure, mut auth_rx) = mpsc::channel(1);
    let gate = Arc::new(DispatchGate {
        deadline,
        closed: std::sync::Mutex::new(false),
        auth_failure,
        // Cancellation cannot interrupt a native keyring call. Limit actual
        // reads, not just async tasks waiting for those reads.
        discovery: Arc::new(Semaphore::new(1)),
    });
    let close = CloseOnDrop(gate.clone());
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
            // Once the driver has stopped, drain queued frames without
            // waiting for acknowledgements from its now-closed receiver.
            if let Some(key) = owner
                && let Err(mpsc::error::TrySendError::Full(_)) = written_tx.try_send(key)
            {
                return Err(BridgeError::InvalidResponse(
                    "stdout acknowledgement queue full".into(),
                ));
            }
        }
        Ok(())
    };

    let process = async move {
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

        let mut idle = config.idle_timeout.map(|duration| start + duration);
        loop {
            if due(deadline) {
                return Ok(Stop::Deadline);
            }
            // Jobs include notifications and credential/handshake waits.
            // ID ownership lasts through flush; local errors drain but never
            // extend the idle deadline.
            if jobs.is_empty() && owners.is_empty() {
                if let Some(interval) = config.idle_timeout {
                    idle.get_or_insert_with(|| Instant::now() + interval);
                }
                if due(idle) {
                    return Ok(Stop::Idle);
                }
            }
            let frame = tokio::select! {
                biased;
                () = wait_until(deadline) => continue,
                Some(reply) = auth_rx.recv() => {
                    if let Some(line) = reply {
                        queue_output(line, None)?;
                    }
                    return Ok(Stop::Authentication);
                }
                () = wait_until(idle) => continue,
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
                    Ok(StdinEvent::Eof) => return Ok(Stop::Eof),
                    Err(err) => return Err(BridgeError::InvalidResponse(format!("stdin read failed: {err}"))),
                }
            };
            if frame.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let frame = match inspect_frame(&frame) {
                Ok(frame) => frame,
                Err(code) => {
                    queue_output(
                        format_jsonrpc_error(
                            Value::Null,
                            code,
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

            if due(deadline) || due(idle) {
                continue;
            }
            idle = None;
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
            let gate = gate.clone();
            let cfg = config.clone();
            let credentials = credentials.clone();
            let cache = cache.clone();
            jobs.spawn(async move {
                let response = tokio::select! {
                    biased;
                    () = cancel.cancelled() => None,
                    reply = forward_jsonrpc_frame(&cfg, &credentials, &cache, frame, &gate) => reply,
                };
                (key, response)
            });
        }
    };

    // Dropping the driver closes its sender and aborts the job set. Only
    // already queued replies can drain, under ONE budget regardless of depth.
    tokio::pin!(output);
    let stop = tokio::select! {
        result = &mut output => return result,
        result = process => result?,
    };
    close.0.close();
    if matches!(stop, Stop::Eof) {
        return Ok(());
    }
    let drain = tokio::time::timeout(OUTPUT_TIMEOUT, output).await;
    match stop {
        Stop::Authentication => Err(BridgeError::OutcomeUnknown(
            "UNAUTHENTICATED: bridge closed; reconcile unresolved requests read-only".into(),
        )),
        Stop::Deadline => Err(BridgeError::OutcomeUnknown(
            "bridge runtime deadline; reconcile unresolved requests read-only".into(),
        )),
        Stop::Idle | Stop::Eof => drain
            .map_err(|_| BridgeError::OutcomeUnknown("bridge output drain timed out".into()))?,
    }
}

async fn write_protocol_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> io::Result<()> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

async fn refresh_discovery_and_token(
    config: &StdioBridgeConfig,
    credentials: &CredentialManager,
    cache: &mut UpstreamSessionCache,
    gate: &DispatchGate,
) -> Result<(EndpointMetadata, Arc<SecretToken>), PlatformError> {
    let config = config.clone();
    let credentials = credentials.clone();
    let unavailable = || PlatformError::Io {
        context: "credential discovery".into(),
        detail: "discovery worker unavailable".into(),
    };
    let permit = gate
        .discovery
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| unavailable())?;
    let (endpoint, token) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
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
        Ok((endpoint, Arc::new(token)))
    })
    .await
    .map_err(|_| unavailable())??;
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

enum HandshakeError {
    Rejected(LoopbackHttpResponse),
    Unavailable,
}

async fn ensure_transport_handshake_if_restarted(
    gate: &DispatchGate,
    config: &StdioBridgeConfig,
    endpoint: &EndpointMetadata,
    token: &SecretToken,
    cache: &mut UpstreamSessionCache,
) -> Result<(), HandshakeError> {
    if cache.negotiated_mcp_version.is_some() {
        return Ok(());
    }
    let Some((init_frame, init_id)) = &cache.cached_initialize_frame else {
        return Ok(());
    };
    let response = send_upstream(
        gate,
        config,
        endpoint,
        token,
        None,
        Bytes::copy_from_slice(init_frame.as_bytes()),
    )
    .await
    .map_err(|_| HandshakeError::Unavailable)?;
    if response.status == 401 {
        return Err(HandshakeError::Rejected(response));
    }
    let response_body: Value =
        serde_json::from_slice(&response.body).map_err(|_| HandshakeError::Unavailable)?;
    let version = negotiated_version(&response_body, init_id)
        .filter(|_| response.status == 200)
        .ok_or(HandshakeError::Unavailable)?;
    let notification =
        Bytes::from_static(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    let response = send_upstream(gate, config, endpoint, token, Some(&version), notification)
        .await
        .map_err(|_| HandshakeError::Unavailable)?;
    if response.status == 401 {
        return Err(HandshakeError::Rejected(response));
    }
    if response.status != 202 && response.status != 200 {
        return Err(HandshakeError::Unavailable);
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

async fn send_upstream(
    gate: &DispatchGate,
    config: &StdioBridgeConfig,
    endpoint: &EndpointMetadata,
    token: &SecretToken,
    version: Option<&str>,
    body: Bytes,
) -> Result<LoopbackHttpResponse, UpstreamCallError> {
    send_gated_loopback_http_once(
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
        Some(gate),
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
    gate: &DispatchGate,
) -> Option<String> {
    let mut preconnect_attempt = 0_usize;
    // This single per-frame retry budget spans handshake, notification and
    // application dispatch. Two different instances are not a stable verdict.
    let mut first_rejection = None;
    let is_initialize = frame.method.as_deref() == Some("initialize");
    let error = |code, message: &str| {
        frame
            .id
            .as_ref()
            .map(|id| format_jsonrpc_error(id.clone(), code, message))
    };

    loop {
        let mut session = cache.lock().await;
        let link = match session.endpoint.clone().zip(session.token.clone()) {
            Some(pair) => Ok(pair),
            None => refresh_discovery_and_token(config, credentials, &mut session, gate).await,
        };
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
            let outcome = send_upstream(gate, config, &endpoint, &token, None, body).await;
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
            match ensure_transport_handshake_if_restarted(
                gate,
                config,
                &endpoint,
                &token,
                &mut session,
            )
            .await
            {
                Ok(()) => {
                    let version = session.negotiated_mcp_version.clone();
                    drop(session);
                    send_upstream(gate, config, &endpoint, &token, version.as_deref(), body).await
                }
                Err(HandshakeError::Rejected(response)) => {
                    drop(session);
                    Ok(response)
                }
                Err(HandshakeError::Unavailable) => {
                    session.token = None;
                    return error(-32002, "UNAVAILABLE: re-handshake failed");
                }
            }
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
            Ok(response) if response.authentication_rejected && first_rejection.is_none() => {
                invalidate_link(cache, &token).await;
                first_rejection = Some(endpoint.instance_id);
            }
            Ok(response) if response.authentication_rejected => {
                let reply = error(-32002, "UNAUTHENTICATED: daemon rejected the credential");
                if config.exit_on_auth_failure && first_rejection == Some(endpoint.instance_id) {
                    let session = cache.lock().await;
                    if session
                        .token
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &token))
                    {
                        // Serialize with snapshot replacement and close dispatch
                        // before waking the driver, not on a later task join.
                        gate.close();
                        let _ = gate.auth_failure.try_send(reply);
                        return None;
                    }
                }
                return reply;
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
                    401 => "UNAUTHENTICATED: result unknown; request not auto-replayed",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_gate_refuses_late_or_closed_handoffs() {
        let (auth_failure, _rx) = mpsc::channel(1);
        let mut gate = DispatchGate {
            deadline: Some(Instant::now()),
            auth_failure,
            closed: std::sync::Mutex::new(false),
            discovery: Arc::new(Semaphore::new(1)),
        };
        assert!(gate.dispatch(|| panic!("late")).is_none());
        gate.deadline = None;
        assert_eq!(gate.dispatch(|| 7), Some(7));
        gate.close();
        assert!(gate.dispatch(|| panic!("closed")).is_none());
    }
}
