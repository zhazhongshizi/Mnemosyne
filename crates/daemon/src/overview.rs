use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Extension, State},
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use mnemosyne_protocol::{
    CredentialBackendKind, ErrorCode,
    daily_reader::{
        DAILY_READER_VERSION, DailyReaderRequest, DailyReaderResponse,
        MAX_DAILY_READER_REQUEST_BYTES, MAX_DAILY_READER_RESPONSE_BYTES,
    },
    identity::{CredentialId, PrincipalId, ProjectId, WorkspaceId},
    overview::{
        MAX_OVERVIEW_REQUEST_BYTES, MAX_OVERVIEW_RESPONSE_BYTES, OVERVIEW_VERSION, OverviewRequest,
        OverviewResponse,
    },
};
use mnemosyne_storage::{ReaderTarget, StorageError};

use crate::{
    AuthenticatedGeneration, SharedDaemonState, json_error_response, management_busy,
    stale_management_request,
};

fn is_supported_overview_backend(backend: CredentialBackendKind) -> bool {
    matches!(
        backend,
        CredentialBackendKind::ProtectedSecretFile | CredentialBackendKind::OsKeyring
    )
}

/// Detects a well-formed, duplicate-key-free JSON request object targeting an unsupported
/// future `version > max_supported` without echoing any input content.
pub(crate) fn has_unsupported_future_version_above(text: &str, max_supported: u64) -> bool {
    use serde::de::{Deserialize, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};
    use std::collections::BTreeSet;

    struct UniqueAny;
    impl<'de> Deserialize<'de> for UniqueAny {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct AnyVisitor;
            impl<'de> Visitor<'de> for AnyVisitor {
                type Value = UniqueAny;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON value")
                }
                fn visit_bool<E>(self, _: bool) -> Result<UniqueAny, E> {
                    Ok(UniqueAny)
                }
                fn visit_i64<E>(self, _: i64) -> Result<UniqueAny, E> {
                    Ok(UniqueAny)
                }
                fn visit_u64<E>(self, _: u64) -> Result<UniqueAny, E> {
                    Ok(UniqueAny)
                }
                fn visit_f64<E>(self, _: f64) -> Result<UniqueAny, E> {
                    Ok(UniqueAny)
                }
                fn visit_str<E>(self, _: &str) -> Result<UniqueAny, E> {
                    Ok(UniqueAny)
                }
                fn visit_unit<E>(self) -> Result<UniqueAny, E> {
                    Ok(UniqueAny)
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<UniqueAny, A::Error> {
                    while seq.next_element::<UniqueAny>()?.is_some() {}
                    Ok(UniqueAny)
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<UniqueAny, A::Error> {
                    let mut seen = BTreeSet::new();
                    while let Some((k, _)) = map.next_entry::<String, UniqueAny>()? {
                        if !seen.insert(k) {
                            return Err(A::Error::custom("duplicate key"));
                        }
                    }
                    Ok(UniqueAny)
                }
            }
            deserializer.deserialize_any(AnyVisitor)
        }
    }

    struct UniqueKeyProbe(Option<u64>);

    impl<'de> Deserialize<'de> for UniqueKeyProbe {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct ObjVisitor;
            impl<'de> Visitor<'de> for ObjVisitor {
                type Value = UniqueKeyProbe;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON object")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut seen = BTreeSet::new();
                    let mut version = None;
                    while let Some(key) = map.next_key::<String>()? {
                        if !seen.insert(key.clone()) {
                            return Err(A::Error::custom("duplicate key"));
                        }
                        if key == "version" {
                            version = Some(map.next_value::<u64>()?);
                        } else {
                            let _ = map.next_value::<UniqueAny>()?;
                        }
                    }
                    Ok(UniqueKeyProbe(version))
                }
            }
            deserializer.deserialize_map(ObjVisitor)
        }
    }

    serde_json::from_str::<UniqueKeyProbe>(text)
        .ok()
        .and_then(|probe| probe.0)
        .is_some_and(|v| v > max_supported)
}

fn has_unsupported_future_version(text: &str) -> bool {
    has_unsupported_future_version_above(text, OVERVIEW_VERSION)
}

pub(crate) async fn handle_overview(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_OVERVIEW_REQUEST_BYTES {
        return json_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::InvalidArgument,
            "invalid or oversized request body",
        );
    }
    // Reject positional arrays before decoding fields or negotiating the version.
    let Some(text) = std::str::from_utf8(&body)
        .ok()
        .filter(|text| text.trim_start().starts_with('{'))
    else {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidArgument,
            "invalid overview request",
        );
    };
    let req = match serde_json::from_str::<OverviewRequest>(text) {
        Ok(req) if req.version == OVERVIEW_VERSION => req,
        Ok(req) if req.version > OVERVIEW_VERSION => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::Unsupported,
                "unsupported overview request version",
            );
        }
        Ok(_) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidArgument,
                "invalid overview request",
            );
        }
        Err(_) if has_unsupported_future_version(text) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::Unsupported,
                "unsupported overview request version",
            );
        }
        Err(_) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidArgument,
                "invalid overview request",
            );
        }
    };

    let Ok(_operation) = state.management.clone().try_lock_owned() else {
        return management_busy();
    };

    let Some(backend) = state.management_backend(generation) else {
        return stale_management_request();
    };
    if !is_supported_overview_backend(backend) {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::Unsupported,
            "overview requires a daemon-managed file or os-keyring backend",
        );
    }
    if req.expected_instance != state.instance_id || req.expected_generation.get() != generation.0 {
        return json_error_response(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "daemon instance or credential generation changed",
        );
    }

    let facts = match state
        .storage_handle
        .overview_facts(
            req.request_id,
            ProjectId(req.project_id),
            WorkspaceId(req.workspace_id),
            PrincipalId(req.principal_id),
            req.workspace_proof,
        )
        .await
    {
        Ok(facts) => facts,
        Err(StorageError::Backpressure { .. }) => {
            return json_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                ErrorCode::RateLimited,
                "storage queue is full",
            );
        }
        Err(StorageError::QueueTimeout { .. } | StorageError::ExecutionTimeout { .. }) => {
            return json_error_response(
                StatusCode::REQUEST_TIMEOUT,
                ErrorCode::Unavailable,
                "overview storage read timed out",
            );
        }
        Err(_) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "overview storage read failed",
            );
        }
    };

    let Some(post_backend) = state.management_backend(generation) else {
        return stale_management_request();
    };
    if post_backend != backend
        || req.expected_instance != state.instance_id
        || req.expected_generation.get() != generation.0
    {
        return json_error_response(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "daemon instance or credential generation changed",
        );
    }

    let response = OverviewResponse {
        version: OVERVIEW_VERSION,
        request_id: req.request_id,
        instance_id: state.instance_id,
        credential_generation: generation.0,
        facts,
    };
    if response
        .validate(req.request_id, state.instance_id, generation.0)
        .is_err()
    {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "overview response failed validation",
        );
    }
    let Ok(bytes) = serde_json::to_vec(&response) else {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "overview response serialization failed",
        );
    };
    if bytes.len() > MAX_OVERVIEW_RESPONSE_BYTES {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "overview response exceeded size limit",
        );
    }

    (StatusCode::OK, [(CONTENT_TYPE, "application/json")], bytes).into_response()
}

pub(crate) async fn handle_daily_reader(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_DAILY_READER_REQUEST_BYTES {
        return json_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::InvalidArgument,
            "invalid or oversized request body",
        );
    }
    let Some(text) = std::str::from_utf8(&body)
        .ok()
        .filter(|text| text.trim_start().starts_with('{'))
    else {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidArgument,
            "invalid daily reader request",
        );
    };
    let req = match serde_json::from_str::<DailyReaderRequest>(text) {
        Ok(req) if req.version == DAILY_READER_VERSION => req,
        Ok(req) if req.version > DAILY_READER_VERSION => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::Unsupported,
                "unsupported daily reader request version",
            );
        }
        Ok(_) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidArgument,
                "invalid daily reader request",
            );
        }
        Err(_) if has_unsupported_future_version_above(text, DAILY_READER_VERSION) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::Unsupported,
                "unsupported daily reader request version",
            );
        }
        Err(_) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidArgument,
                "invalid daily reader request",
            );
        }
    };

    let Ok(_operation) = state.management.clone().try_lock_owned() else {
        return management_busy();
    };
    let Some(backend) = state.management_backend(generation) else {
        return stale_management_request();
    };
    if !is_supported_overview_backend(backend) {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::Unsupported,
            "daily reader requires a daemon-managed file or os-keyring backend",
        );
    }
    if req.expected_instance != state.instance_id || req.expected_generation.get() != generation.0 {
        return json_error_response(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "daemon instance or credential generation changed",
        );
    }

    let target = ReaderTarget {
        project_id: ProjectId(req.project_id),
        workspace_id: WorkspaceId(req.workspace_id),
        principal_id: PrincipalId(req.principal_id),
        credential_id: CredentialId(req.credential_id),
        delivery_binding: req.delivery_binding,
    };
    let facts = match state
        .storage_handle
        .daily_reader_facts(req.request_id, target, req.workspace_proof)
        .await
    {
        Ok(facts) => facts,
        Err(StorageError::Backpressure { .. }) => {
            return json_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                ErrorCode::RateLimited,
                "storage queue is full",
            );
        }
        Err(StorageError::QueueTimeout { .. } | StorageError::ExecutionTimeout { .. }) => {
            return json_error_response(
                StatusCode::REQUEST_TIMEOUT,
                ErrorCode::Unavailable,
                "daily reader storage read timed out",
            );
        }
        Err(_) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "daily reader storage read failed",
            );
        }
    };

    let Some(post_backend) = state.management_backend(generation) else {
        return stale_management_request();
    };
    if post_backend != backend
        || req.expected_instance != state.instance_id
        || req.expected_generation.get() != generation.0
    {
        return json_error_response(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "daemon instance or credential generation changed",
        );
    }

    let response = DailyReaderResponse {
        version: DAILY_READER_VERSION,
        request_id: req.request_id,
        instance_id: state.instance_id,
        credential_generation: generation.0,
        facts,
    };
    if response
        .validate(req.request_id, state.instance_id, generation.0)
        .is_err()
    {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "daily reader response failed validation",
        );
    }
    let Ok(bytes) = serde_json::to_vec(&response) else {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "daily reader response serialization failed",
        );
    };
    if bytes.len() > MAX_DAILY_READER_RESPONSE_BYTES {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "daily reader response exceeded size limit",
        );
    }
    (StatusCode::OK, [(CONTENT_TYPE, "application/json")], bytes).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DaemonConfig, RunningDaemon, change_credential, handle_shutdown};
    use mnemosyne_platform::{CredentialPolicy, ensure_private_dir};
    use uuid::Uuid;

    #[tokio::test]
    async fn in_flight_overview_excludes_rotation_and_discards_snapshot_on_shutdown() {
        let root = std::env::temp_dir().join(format!("overview-race-{}", Uuid::new_v4()));
        ensure_private_dir(&root).unwrap();
        let daemon = RunningDaemon::start(DaemonConfig {
            data_dir: Some(root.join("data")),
            runtime_dir: Some(root.join("runtime")),
            credential_policy: CredentialPolicy::ProtectedFileOnly,
            ..Default::default()
        })
        .await
        .unwrap();
        {
            let state = daemon.state.clone();
            let generation = AuthenticatedGeneration(daemon.endpoint().credential_generation);
            let request = OverviewRequest {
                version: OVERVIEW_VERSION,
                request_id: Uuid::new_v4(),
                expected_instance: state.instance_id,
                expected_generation: generation.0.try_into().unwrap(),
                project_id: Uuid::new_v4(),
                workspace_id: Uuid::new_v4(),
                principal_id: Uuid::new_v4(),
                workspace_proof: "a".repeat(64),
            };
            let body = Bytes::from(serde_json::to_vec(&request).unwrap());
            let query =
                || handle_overview(State(state.clone()), Extension(generation), body.clone());
            assert_eq!(query().await.status(), StatusCode::OK);

            // Park the real SQLite worker before polling the handler through admission.
            let (entered, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let storage = state.storage_handle.clone();
            let blocker = tokio::spawn(async move {
                storage
                    .read(move |_| {
                        entered.send(()).unwrap();
                        wait.recv_timeout(std::time::Duration::from_secs(5))
                            .unwrap();
                        Ok(())
                    })
                    .await
            });
            ready.await.unwrap();
            let mut pending = std::pin::pin!(query());
            tokio::select! {
                biased;
                _ = &mut pending => panic!("overview returned before storage was released"),
                () = std::future::ready(()) => {}
            }
            assert_eq!(
                change_credential(state.clone(), generation, false)
                    .await
                    .status(),
                StatusCode::CONFLICT
            );
            assert_eq!(
                handle_shutdown(State(state.clone()), Extension(generation))
                    .await
                    .status(),
                StatusCode::CONFLICT
            );
            assert_eq!(query().await.status(), StatusCode::CONFLICT);
            // External shutdown can bypass the management lock. Post-read revalidation must fail.
            daemon.cancellation_token().cancel();
            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            assert_eq!(pending.await.status(), StatusCode::FORBIDDEN);
        }
        daemon.shutdown().await.unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
