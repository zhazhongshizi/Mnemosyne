//! Strictly-bound single-shot administrator reissue transport (`POST /control/v1/daily-reissue`).
//!
//! Operates only on a verified file-backed `OverviewControl` with live publication pin.
//! Zero rediscovery, zero silent retries, zero fallback to legacy or environment credentials.

use std::{num::NonZeroU64, sync::Arc};

use bytes::Bytes;
use http::Method;
use mnemosyne_platform::{CredentialManager, CredentialPolicy};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, CredentialBackendKind,
    daily_reader::{
        DAILY_REISSUE_VERSION, DailyReissuePhase, DailyReissueRequest, DailyReissueResponse,
        MAX_DAILY_REISSUE_REQUEST_BYTES,
    },
    overview::{OverviewBackend, OverviewFatalReason},
};
use tokio::time::Instant;
use uuid::Uuid;

use super::overview::{
    MAX_CONNECT_TIMEOUT, OverviewControl, OverviewTarget, map_error_status, map_upstream_error,
    remaining_budget, verify_target_unchanged,
};
use crate::http_client::{LoopbackRequest, send_checked_loopback_http_once};

/// Parameters for a single `POST /control/v1/daily-reissue` call.
pub struct BoundReissueParams {
    pub phase: DailyReissuePhase,
    pub request_id: Uuid,
    pub operation_id: Uuid,
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub principal_id: Uuid,
    pub old_credential_id: Uuid,
    pub new_credential_id: Option<Uuid>,
    pub workspace_proof: String,
    pub delivery_binding: String,
    pub requested_ttl_seconds: Option<u32>,
    pub confirm: bool,
}

/// Strictly-bound reissue transport derived from a verified file-backed `OverviewControl`.
pub struct BoundReissue {
    inner: Arc<OverviewTarget>,
}

impl BoundReissue {
    pub fn from_overview(control: &OverviewControl) -> Result<Self, OverviewFatalReason> {
        let inner = control.share_target();
        if inner.backend != OverviewBackend::File
            || inner.policy != CredentialPolicy::ProtectedFileOnly
            || inner.original.credential_backend != CredentialBackendKind::ProtectedSecretFile
            || inner.original.control_protocol_version != CONTROL_PROTOCOL_VERSION
        {
            return Err(OverviewFatalReason::Unsupported);
        }
        if inner.original.credential_revoked || inner.original.credential_generation == 0 {
            return Err(OverviewFatalReason::CredentialUnavailable);
        }
        Ok(Self { inner })
    }

    pub async fn call(
        &self,
        params: BoundReissueParams,
        deadline: Instant,
    ) -> Result<DailyReissueResponse, OverviewFatalReason> {
        let _ = remaining_budget(deadline)?;
        let expected_generation = NonZeroU64::new(self.inner.original.credential_generation)
            .ok_or(OverviewFatalReason::UnsafeTarget)?;
        let req = DailyReissueRequest {
            version: DAILY_REISSUE_VERSION,
            phase: params.phase,
            request_id: params.request_id,
            operation_id: params.operation_id,
            expected_instance: self.inner.original.instance_id,
            expected_generation,
            project_id: params.project_id,
            workspace_id: params.workspace_id,
            principal_id: params.principal_id,
            old_credential_id: params.old_credential_id,
            new_credential_id: params.new_credential_id,
            workspace_proof: params.workspace_proof,
            delivery_binding: params.delivery_binding,
            requested_ttl_seconds: params.requested_ttl_seconds,
            confirm: params.confirm,
        };
        let req_bytes =
            serde_json::to_vec(&req).map_err(|_| OverviewFatalReason::InvalidResponse)?;
        if req_bytes.len() > MAX_DAILY_REISSUE_REQUEST_BYTES {
            return Err(OverviewFatalReason::InvalidResponse);
        }

        let load_target = Arc::clone(&self.inner);
        let load_handle = tokio::task::spawn_blocking(move || {
            verify_target_unchanged(&load_target)?;
            let expected_kind = CredentialBackendKind::ProtectedSecretFile;
            let (token, actual_kind) =
                CredentialManager::new(&load_target.paths, CredentialPolicy::ProtectedFileOnly)
                    .load(Some(expected_kind))
                    .map_err(|_| OverviewFatalReason::CredentialUnavailable)?;
            if actual_kind != expected_kind {
                return Err(OverviewFatalReason::CredentialUnavailable);
            }
            verify_target_unchanged(&load_target)?;
            Ok(token)
        });
        let token = match tokio::time::timeout_at(deadline, load_handle).await {
            Ok(Ok(Ok(token))) => token,
            Ok(Ok(Err(reason))) => return Err(reason),
            Ok(Err(_)) => return Err(OverviewFatalReason::RuntimeUnavailable),
            Err(_) => return Err(OverviewFatalReason::Timeout),
        };

        verify_target_unchanged(&self.inner)?;
        let rem = remaining_budget(deadline)?;
        let path = format!("{}/daily-reissue", self.inner.original.control_path);
        let inner = Arc::clone(&self.inner);
        let call = send_checked_loopback_http_once(
            LoopbackRequest {
                addr: self.inner.original.http_addr,
                method: Method::POST,
                path: &path,
                token: &token,
                mcp_protocol_version: None,
                body: Some(Bytes::from(req_bytes)),
                connect_timeout: rem.min(MAX_CONNECT_TIMEOUT),
                request_timeout: rem,
            },
            Some(self.inner.original.instance_id),
            None,
            move || inner.publication_current(deadline),
        );
        let resp = match tokio::time::timeout_at(deadline, call).await {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => return Err(map_upstream_error(err, deadline)),
            Err(_) => return Err(OverviewFatalReason::Timeout),
        };
        verify_target_unchanged(&self.inner)?;
        if resp.status != 200 {
            return Err(map_error_status(&resp, true));
        }
        let decoded = DailyReissueResponse::decode_and_validate(
            &resp.body,
            params.request_id,
            params.operation_id,
            self.inner.original.instance_id,
            self.inner.original.credential_generation,
            params.phase,
        )
        .map_err(|_| OverviewFatalReason::InvalidResponse)?;
        verify_target_unchanged(&self.inner)?;
        Ok(decoded)
    }
}
