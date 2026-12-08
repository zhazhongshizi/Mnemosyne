use mnemosyne_protocol::identity::{EvidenceVerification, ReviewMemoryEvidence};

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_checkpoint_and_evidence_use_existing_authenticated_roles() {
    let tmp = TempDirGuard::new("manual-handoff-evidence-http");
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(tmp.0.join("data")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    let admin = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let project = admin
        .identity(&Admin::CreateProject {
            name: "synthetic handoff".to_owned(),
        })
        .await
        .unwrap();
    let project_id: ProjectId = serde_json::from_value(project["project_id"].clone()).unwrap();
    let (principal, _, _, token) = identity_agent(&admin, &daemon, 600).await;
    admin
        .identity(&Admin::SetGrant {
            principal_id: principal,
            project_id,
            scope: Some(Scope::Write),
        })
        .await
        .unwrap();
    let (status, response) = call_identity_mcp(
        &daemon,
        &token,
        "memory_write",
        json!({"project_id":project_id, "idempotency_key":"check-source", "kind":"working",
            "content":{"title":"Fixture source", "body":"not automatically copied"}}),
    )
    .await;
    assert_eq!(status, 200);
    let granted = tool_value(&response);
    let target = serde_json::from_value(granted["memory_id"].clone()).unwrap();
    let revision = serde_json::from_value(granted["revision"].clone()).unwrap();
    let proof = Admin::ReviewMemoryEvidence {
        review: ReviewMemoryEvidence {
            project_id,
            memory_id: target,
            expected_revision: revision,
            expected_review_event: None,
            review_id: Uuid::new_v4(),
            verification_status: EvidenceVerification::Verified,
            evidence_ref: "opaque:admin-synthetic-proof-never-opened".to_owned(),
            write_generation: 0,
            confirm: true,
        },
    };
    assert_eq!(
        identity_http(&daemon, &token, "/control/v1/identity", json!(proof))
            .await
            .status,
        403
    );
    let reviewed = admin.identity(&proof).await.unwrap();
    assert_eq!(reviewed["verification_status"], "verified");
    let (status, record) = call_identity_mcp(
        &daemon,
        &token,
        "memory_get",
        json!({"project_id":project_id,"memory_id":target}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(tool_value(&record)["source"]["source_kind"], "agent_report");
    assert_eq!(
        tool_value(&record)["source"]["verification_status"],
        "verified"
    );

    let (status, handoff) = call_identity_mcp(&daemon, &token, "session_checkpoint",
        json!({"project_id":project_id,"idempotency_key":"explicit-handoff", "write_generation":0,
            "title":"Fixture handoff","completed":["prepared one result"],"remaining":["confirm result"],
            "references":[{"memory_id":target, "revision":revision}]})).await;
    assert_eq!(status, 200);
    let handoff = tool_value(&handoff);
    let (status, project) = call_identity_mcp(
        &daemon,
        &token,
        "project_context",
        json!({"project_id":project_id}),
    )
    .await;
    assert_eq!(status, 200);
    let proof = tool_value(&project);
    assert_eq!(
        proof["latest_checkpoint"]["memory_id"],
        handoff["memory_id"]
    );
    assert_eq!(
        proof["latest_checkpoint"]["references"][0]["memory_id"],
        json!(target)
    );
    assert_eq!(proof["write_generation"], 0);
    assert!(!proof.to_string().contains("not automatically copied"));
    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opaque_synthetic_evidence_does_not_contact_its_listener() {
    use tokio::{net::TcpListener, time::timeout};

    // The listener is just a benign unreachable-content fixture for this
    // test. It is never an external service or a person; only explicit MCP
    // requests go to the daemon.
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let evidence_url = format!(
        "http://{}/synthetic-citation",
        listener.local_addr().unwrap()
    );
    let observer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        drop(stream);
    });
    let tmp = TempDirGuard::new("opaque-evidence-listener");
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(tmp.0.join("data")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    let admin = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let project = admin
        .identity(&Admin::CreateProject {
            name: "synthetic citations".to_owned(),
        })
        .await
        .unwrap();
    let project_id: ProjectId = serde_json::from_value(project["project_id"].clone()).unwrap();
    let (principal, _, _, token) = identity_agent(&admin, &daemon, 600).await;
    admin
        .identity(&Admin::SetGrant {
            principal_id: principal,
            project_id,
            scope: Some(Scope::Write),
        })
        .await
        .unwrap();

    let (status, response) = call_identity_mcp(
        &daemon,
        &token,
        "memory_write",
        json!({
            "project_id": project_id, "idempotency_key": "opaque-citation", "kind": "working",
            "content": {
                "title": "Synthetic citation",
                "body": "A reference retained for later deliberate review.",
                "evidence_ref": evidence_url
            }
        }),
    )
    .await;
    assert_eq!(status, 200);
    let authored = tool_value(&response);
    let memory_id = serde_json::from_value(authored["memory_id"].clone()).unwrap();
    let revision = serde_json::from_value(authored["revision"].clone()).unwrap();
    let (status, record) = call_identity_mcp(
        &daemon,
        &token,
        "memory_get",
        json!({"project_id":project_id,"memory_id":memory_id}),
    )
    .await;
    assert_eq!(status, 200);
    let value = tool_value(&record);
    assert_eq!(value["source"]["source_kind"], "agent_report");
    assert_eq!(value["source"]["verification_status"], "unverified");
    assert_eq!(value["content"]["evidence_ref"], evidence_url);

    admin
        .identity(&Admin::ReviewMemoryEvidence {
            review: ReviewMemoryEvidence {
                project_id,
                memory_id,
                expected_revision: revision,
                expected_review_event: None,
                review_id: Uuid::new_v4(),
                verification_status: EvidenceVerification::Verified,
                evidence_ref: evidence_url.clone(),
                write_generation: 0,
                confirm: true,
            },
        })
        .await
        .unwrap();
    let (status, search) = call_identity_mcp(
        &daemon,
        &token,
        "memory_search",
        json!({"project_id":project_id,"query":"citation","limit":1}),
    )
    .await;
    assert_eq!(status, 200);
    let results = tool_value(&search);
    let items = results["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["source"]["source_kind"], "agent_report");
    assert_eq!(items[0]["source"]["verification_status"], "verified");
    assert!(!results.to_string().contains(&evidence_url));
    daemon.shutdown().await.unwrap();

    // Keep the observer active through the whole server lifecycle. A future
    // outbound connection would resolve it, irrespective of response content.
    let mut observer = observer;
    assert!(
        timeout(Duration::from_millis(100), &mut observer)
            .await
            .is_err(),
        "the daemon must not dereference the synthetic evidence URL"
    );
    observer.abort();
    let _ = observer.await;
}
