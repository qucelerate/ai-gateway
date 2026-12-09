//! Immutable, verified native ingress context. Never holds private body bytes.
use super::native_binding::{NativeBindingError, NativeBindingInput, encode_native_binding_frame};
use crate::domain::{accounting::QuotaScope, end_user::EndUserAdmissionConstraints};
use std::fmt;
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct NativeRequestBinding {
    input: NativeBindingInput,
    organization: Uuid,
    service: Uuid,
    api_key: Uuid,
    body_sha: [u8; 32],
    frame_sha: [u8; 32],
}
impl fmt::Debug for NativeRequestBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeRequestBinding")
            .finish_non_exhaustive()
    }
}
impl NativeRequestBinding {
    /// `input` must be built from the actual authenticated actor/configured issuer.
    pub(crate) fn verify(
        input: NativeBindingInput,
        body_sha: [u8; 32],
        expected_frame: [u8; 32],
    ) -> Result<Self, NativeBindingError> {
        let frame = encode_native_binding_frame(&input)?;
        if input.body_sha256
            != body_sha
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
            || frame.sha256() != expected_frame
        {
            return Err(NativeBindingError);
        }
        Ok(Self {
            organization: Uuid::parse_str(&input.organization_id)
                .map_err(|_| NativeBindingError)?,
            service: Uuid::parse_str(&input.service_account_id).map_err(|_| NativeBindingError)?,
            api_key: Uuid::parse_str(&input.api_key_id).map_err(|_| NativeBindingError)?,
            input,
            body_sha,
            frame_sha: expected_frame,
        })
    }
    pub(crate) fn expected_version(&self) -> &str {
        &self.input.expected_end_user_version
    }
    pub(crate) fn deadline_ms(&self) -> &str {
        &self.input.deadline_ms
    }
    pub(crate) fn original_key(&self) -> &str {
        &self.input.original_idempotency_key
    }
    pub(crate) fn issuer(&self) -> &str {
        &self.input.deployment_issuer
    }
    pub(crate) fn api_key(&self) -> Uuid {
        self.api_key
    }
    pub(crate) fn body_sha(&self) -> &[u8; 32] {
        &self.body_sha
    }
    pub(crate) fn frame_sha(&self) -> &[u8; 32] {
        &self.frame_sha
    }
    pub(crate) fn matches(
        &self,
        scope: &QuotaScope,
        user: Option<&str>,
        api_key: Option<Uuid>,
        constraints: Option<EndUserAdmissionConstraints>,
    ) -> bool {
        scope.organization_id.0 == self.organization
            && scope.service_account_id.map(|id| id.0) == Some(self.service)
            && api_key == Some(self.api_key)
            && user == Some(self.input.end_user.as_str())
            && constraints.is_some_and(|c| {
                c.expected_version.to_string() == self.input.expected_end_user_version
                    && c.deadline_ms.to_string() == self.input.deadline_ms
            })
    }
}
