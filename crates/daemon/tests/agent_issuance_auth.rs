use std::time::Duration;

use bytes::Bytes;
use http::Method;
use mnemosyne_bridge::{ControlClient, LoopbackRequest, send_loopback_http_once};
use mnemosyne_daemon::{DaemonConfig, RunningDaemon};
use mnemosyne_platform::{CredentialManager, CredentialPolicy};
use mnemosyne_protocol::identity::AdminIdentityRequest as Admin;
use mnemosyne_storage::IsolatedTempDir;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_issuance_reconciliation_is_not_an_agent_capability() {
    let fixture = IsolatedTempDir::new("admin-issuance").unwrap();
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(fixture.path().join("data")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let principal = control.identity(&Admin::CreateAgent).await.unwrap();
    let principal_id = serde_json::from_value(principal["principal_id"].clone()).unwrap();
    let issued = control
        .identity(&Admin::IssueCredential {
            principal_id,
            ttl_seconds: 600,
        })
        .await
        .unwrap();
    let credential_id = serde_json::from_value(issued["credential_id"].clone()).unwrap();
    let ordinary = CredentialManager::for_agent(
        daemon.paths(),
        CredentialPolicy::ProtectedFileOnly,
        credential_id,
    )
    .load_agent(credential_id)
    .unwrap();
    for request in [
        Admin::AgentIssuanceStatus { credential_id },
        Admin::ListAgentIssuances {
            principal_id,
            after_credential_id: None,
        },
        Admin::CleanupAgentIssuance {
            credential_id,
            confirm: true,
        },
    ] {
        let response = send_loopback_http_once(LoopbackRequest {
            addr: daemon.endpoint().http_addr,
            method: Method::POST,
            path: "/control/v1/identity",
            token: &ordinary,
            mcp_protocol_version: None,
            body: Some(Bytes::from(serde_json::to_vec(&request).unwrap())),
            connect_timeout: Duration::from_secs(1),
            request_timeout: Duration::from_secs(2),
        })
        .await
        .unwrap();
        assert_eq!(response.status, 403);
    }
    control
        .identity(&Admin::RevokeCredential { credential_id })
        .await
        .unwrap();
    daemon.shutdown().await.unwrap();
}
