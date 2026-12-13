use super::*;
use mnemosyne_platform::{
    endpoint::hold_publication, resolve_and_prepare_paths, write_endpoint_atomic,
    write_private_file_atomic,
};
use mnemosyne_protocol::{CONTROL_PROTOCOL_VERSION, ENDPOINT_SCHEMA_VERSION};
use std::{fs, path::PathBuf, sync::atomic::Ordering};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    target: TargetedControl,
    listener: TcpListener,
    publication: Option<fs::File>,
    lock: Option<DataDirLock>,
    _scratch: Scratch,
}

impl Fixture {
    async fn new() -> Self {
        let scratch =
            Scratch(std::env::temp_dir().join(format!("mnemosyne-target-{}", Uuid::new_v4())));
        mnemosyne_platform::ensure_private_dir(&scratch.0).unwrap();
        let root = fs::canonicalize(&scratch.0).unwrap();
        let p = resolve_and_prepare_paths(Some(&root.join("data")), Some(&root.join("runtime")))
            .unwrap();
        let id = Uuid::new_v4();
        let lock = DataDirLock::try_acquire(&p.lock_file, id).unwrap();
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let ep = EndpointMetadata {
            instance_id: id,
            data_dir_id: p.data_dir_id.clone(),
            schema_version: ENDPOINT_SCHEMA_VERSION,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.into(),
            pid: std::process::id(),
            http_addr: listener.local_addr().unwrap(),
            mcp_path: DEFAULT_MCP_PATH.into(),
            control_path: DEFAULT_CONTROL_PATH.into(),
            started_at_unix_ms: 1,
            credential_backend: CredentialBackendKind::ProtectedSecretFile,
            credential_generation: 1,
            credential_revoked: false,
        };
        CredentialManager::new(&p, CredentialPolicy::ProtectedFileOnly)
            .initialize_or_rotate(true)
            .unwrap();
        write_endpoint_atomic(&p, &ep).unwrap();
        let publication = hold_publication(&p, &ep).unwrap();
        Self {
            target: TargetedControl::new(p, id, ep).unwrap(),
            listener,
            publication: Some(publication),
            lock: Some(lock),
            _scratch: scratch,
        }
    }
    fn counts(&self, n: usize) {
        assert_eq!(self.target.loads.load(Ordering::Relaxed), n);
        assert_eq!(self.target.connects.load(Ordering::Relaxed), n);
    }
    async fn post(&self) -> TcpStream {
        let (mut sock, _) = self.listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n{}") {
            assert!(bytes.len() < 8192);
            bytes.push(sock.read_u8().await.unwrap());
        }
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.starts_with("POST /control/v1/shutdown HTTP/1.1\r\n"));
        let headers: Vec<_> = text
            .lines()
            .filter(|l| l.to_ascii_lowercase().starts_with("x-mnemosyne-instance:"))
            .collect();
        assert_eq!(headers.len(), 1);
        assert!(headers[0].ends_with(&self.target.original.instance_id.to_string()));
        sock
    }
}

#[tokio::test]
async fn stale_discovery_busy_lock_and_changed_backend_never_load_or_connect() {
    let mut f = Fixture::new().await;
    let p = f.target.client.paths();
    drop(f.publication.take());
    for _ in 0..2 {
        assert!(f.target.status().await.is_err());
        assert!(f.target.shutdown().await.is_err());
        f.counts(0);
        drop(f.lock.take());
        f.lock = Some(DataDirLock::try_acquire(&p.lock_file, Uuid::new_v4()).unwrap());
    }
    let mut foreign = f.target.original.clone();
    foreign.credential_backend = CredentialBackendKind::OsKeyring;
    write_endpoint_atomic(p, &foreign).unwrap();
    f.publication = Some(hold_publication(p, &foreign).unwrap());
    assert!(f.target.shutdown().await.is_err());
    f.counts(0);
}

#[tokio::test]
async fn replacement_or_ambiguous_layout_does_not_inherit_liveness() {
    let f = Fixture::new().await;
    let p = f.target.client.paths();
    let bytes = fs::read(&p.endpoint_file).unwrap();
    write_private_file_atomic(&p.endpoint_file, &bytes).unwrap();
    assert!(matches!(
        f.target.status().await,
        Err(BridgeError::UnverifiedTarget)
    ));
    let mut other = f.target.original.clone();
    other.data_dir_id = "0".repeat(64);
    write_private_file_atomic(&p.endpoint_file, &serde_json::to_vec(&other).unwrap()).unwrap();
    assert!(f.target.shutdown().await.is_err());
    assert_eq!(
        fs::read(&p.endpoint_file).unwrap(),
        serde_json::to_vec(&other).unwrap()
    );
    f.counts(0);
}

async fn reply(mut sock: TcpStream, status: u16, headers: &str, body: &str) {
    sock.write_all(format!("HTTP/1.1 {status} Test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
}

#[tokio::test]
async fn only_one_exact_pre_dispatch_rejection_can_retry_and_never_retarget() {
    for case in [
        "rotate",
        "changed",
        "address",
        "missing",
        "duplicate",
        "foreign",
        "twice",
        "forbidden",
        "conflict",
        "disconnect",
        "bad_ack",
    ] {
        let f = Fixture::new().await;
        let id = f.target.original.instance_id;
        let marker = format!("x-mnemosyne-instance: {id}\r\n");
        let server = async {
            let first = f.post().await;
            let mut next = f.target.original.clone();
            let p = f.target.client.paths();
            let _publication = if matches!(case, "changed" | "address" | "rotate") {
                match case {
                    "changed" => next.instance_id = Uuid::new_v4(),
                    "address" => {
                        next.http_addr
                            .set_port(if next.http_addr.port() == 1 { 2 } else { 1 })
                    }
                    _ => {
                        next.credential_generation += 1;
                        CredentialManager::new(p, CredentialPolicy::ProtectedFileOnly)
                            .initialize_or_rotate(true)
                            .unwrap();
                    }
                }
                write_private_file_atomic(&p.endpoint_file, &serde_json::to_vec(&next).unwrap())
                    .unwrap();
                Some(hold_publication(p, &next).unwrap())
            } else {
                None
            };
            match case {
                "disconnect" => drop(first),
                "bad_ack" => {
                    reply(
                        first,
                        200,
                        "",
                        &format!(
                            r#"{{"instance_id":"{}","status":"shutting_down"}}"#,
                            Uuid::new_v4()
                        ),
                    )
                    .await
                }
                "missing" => reply(first, 401, "", "").await,
                "duplicate" => reply(first, 401, &marker.repeat(2), "").await,
                "foreign" => {
                    reply(
                        first,
                        401,
                        &format!("x-mnemosyne-instance: {}\r\n", Uuid::new_v4()),
                        "",
                    )
                    .await
                }
                "forbidden" => reply(first, 403, &marker, "").await,
                "conflict" => reply(first, 409, &marker, "").await,
                _ => reply(first, 401, &marker, "").await,
            }
            if case == "rotate" {
                reply(
                    f.post().await,
                    200,
                    "",
                    &format!(r#"{{"instance_id":"{id}","status":"shutting_down"}}"#),
                )
                .await;
            } else if case == "twice" {
                reply(f.post().await, 401, &marker, "").await;
            }
            std::future::pending::<()>().await;
        };
        let result = timeout(Duration::from_secs(3), async {
            tokio::select! {res=f.target.shutdown()=>res,()=server=>unreachable!()}
        })
        .await
        .unwrap();
        assert_eq!(result.is_ok(), case == "rotate", "{case}");
        f.counts(if matches!(case, "rotate" | "twice") {
            2
        } else {
            1
        });
    }
}
