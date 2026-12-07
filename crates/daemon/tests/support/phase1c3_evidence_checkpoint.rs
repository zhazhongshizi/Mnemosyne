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
