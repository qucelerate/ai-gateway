//! Accepted evidence only; absence and preflight snapshots grant no permission.
use super::accounting::{AccountingStoreError, ReservationRequest};
use crate::domain::{
    accounting::QuotaScope, identity::VerifiedIdentity, native_request::NativeRequestBinding,
};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, PgPool};
use uuid::Uuid;

#[derive(FromRow)]
struct Receipt {
    reservation_id: Uuid,
    request_fingerprint: Vec<u8>,
    expected_version: i64,
    deadline_ms: i64,
    native_binding_version: Option<i16>,
    native_operation: Option<String>,
    native_issuer: Option<String>,
    native_api_key_id: Option<Uuid>,
    native_body_sha256: Option<Vec<u8>>,
    native_frame_sha256: Option<Vec<u8>>,
}
const COLUMNS: &str = "reservation_id,request_fingerprint,expected_version,deadline_ms,native_binding_version,native_operation,native_issuer,native_api_key_id,native_body_sha256,native_frame_sha256";
async fn read(
    conn: &mut PgConnection,
    org: Uuid,
    service: Uuid,
    key: &str,
) -> Result<Option<Receipt>, sqlx::Error> {
    sqlx::query_as::<_,Receipt>(AssertSqlSafe(format!("SELECT {COLUMNS} FROM gateway.end_user_admission_receipt WHERE organization_id=$1 AND service_account_id=$2 AND idempotency_key=$3")))
        .bind(org).bind(service).bind(key).fetch_optional(conn).await
}
fn same_native(receipt: &Receipt, binding: &NativeRequestBinding) -> bool {
    receipt.expected_version.to_string() == binding.expected_version()
        && receipt.deadline_ms.to_string() == binding.deadline_ms()
        && receipt.native_binding_version == Some(1)
        && receipt.native_operation.as_deref() == Some("chat.stream")
        && receipt.native_issuer.as_deref() == Some(binding.issuer())
        && receipt.native_api_key_id == Some(binding.api_key())
        && receipt.native_body_sha256.as_deref() == Some(binding.body_sha().as_slice())
        && receipt.native_frame_sha256.as_deref() == Some(binding.frame_sha().as_slice())
}
pub(super) async fn existing(
    conn: &mut PgConnection,
    request: &ReservationRequest,
) -> Result<Option<Uuid>, AccountingStoreError> {
    let Some(service) = request.scope.service_account_id else {
        return Ok(None);
    };
    let key = request
        .native_binding
        .as_ref()
        .map_or(request.idempotency_key.as_str(), |b| b.original_key());
    let Some(receipt) = read(conn, request.scope.organization_id.0, service.0, key).await? else {
        return Ok(None);
    };
    let constraints_match = request.admission_constraints.is_some_and(|c| {
        c.expected_version == receipt.expected_version && c.deadline_ms == receipt.deadline_ms
    });
    let matches = match &request.native_binding {
        Some(binding) => {
            same_native(&receipt, binding)
                && (request.idempotency_key != binding.original_key()
                    || request.fingerprint.as_slice() == receipt.request_fingerprint.as_slice())
        }
        None => {
            receipt.native_binding_version.is_none()
                && request.fingerprint.as_slice() == receipt.request_fingerprint.as_slice()
        }
    };
    if !constraints_match || !matches {
        return Err(AccountingStoreError::IdempotencyConflict);
    }
    Ok(Some(receipt.reservation_id))
}
pub(super) async fn record(
    conn: &mut PgConnection,
    request: &ReservationRequest,
    reservation_id: Uuid,
    end_user_id: Option<Uuid>,
) -> Result<(), AccountingStoreError> {
    if request.continues_session() {
        return Ok(());
    }
    let Some(c) = request.admission_constraints else {
        return Ok(());
    };
    let service = request
        .scope
        .service_account_id
        .ok_or(AccountingStoreError::AdmissionConstraintsRequired)?;
    let user = end_user_id.ok_or(AccountingStoreError::AdmissionConstraintsRequired)?;
    let native = request.native_binding.as_ref();
    if native.is_some_and(|b| b.original_key() != request.idempotency_key) {
        return Err(AccountingStoreError::IdempotencyConflict);
    }
    sqlx::query("INSERT INTO gateway.end_user_admission_receipt (organization_id,service_account_id,idempotency_key,reservation_id,end_user_id,request_fingerprint,expected_version,deadline_ms,native_binding_version,native_operation,native_issuer,native_api_key_id,native_body_sha256,native_frame_sha256) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
        .bind(request.scope.organization_id.0).bind(service.0).bind(&request.idempotency_key).bind(reservation_id).bind(user).bind(request.fingerprint.as_slice()).bind(c.expected_version).bind(c.deadline_ms)
        .bind(native.map(|_|1i16)).bind(native.map(|_|"chat.stream")).bind(native.map(|b|b.issuer())).bind(native.map(|b|b.api_key())).bind(native.map(|b|b.body_sha().as_slice())).bind(native.map(|b|b.frame_sha().as_slice()))
        .execute(conn).await.map_err(|error|if error.as_database_error().is_some_and(|db|db.message()=="admission_receipt_capacity"){AccountingStoreError::AdmissionReceiptCapacity}else{error.into()})?;
    Ok(())
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NativePreflight {
    UnreservedSnapshot,
    InProgress,
    Terminal,
}
/// Cheap snapshot only. Reserve rechecks after any racing auxiliary token count.
pub(crate) async fn native_preflight(
    pool: &PgPool,
    identity: &VerifiedIdentity,
    binding: &NativeRequestBinding,
) -> Result<NativePreflight, AccountingStoreError> {
    let scope = QuotaScope::from_identity(identity)?;
    if !binding.matches(
        &scope,
        identity.end_user.as_deref(),
        identity.api_key_id.map(|id| id.0),
        identity.admission_constraints,
    ) {
        return Err(AccountingStoreError::IdempotencyConflict);
    }
    let service = identity.service_account_id.0;
    let org = identity.organization_id.0;
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '4000ms'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL lock_timeout = '2000ms'")
        .execute(&mut *tx)
        .await?;
    super::accounting::lock_idempotency_key(&mut tx, &scope, binding.original_key()).await?;
    if let Some(receipt) = read(&mut tx, org, service, binding.original_key()).await? {
        if !same_native(&receipt, binding) {
            return Err(AccountingStoreError::IdempotencyConflict);
        }
        let state:Option<String>=sqlx::query_scalar("WITH RECURSIVE chain AS (SELECT id,state,0 AS depth FROM gateway.accounting_reservation WHERE organization_id=$1 AND service_account_id=$2 AND id=$3 AND idempotency_key=$4 UNION ALL SELECT r.id,r.state,c.depth+1 FROM gateway.accounting_reservation r JOIN chain c ON r.failover_of=c.id WHERE r.organization_id=$1 AND r.service_account_id=$2 AND c.depth<15) SELECT state FROM chain ORDER BY depth DESC LIMIT 1")
            .bind(org).bind(service).bind(receipt.reservation_id).bind(binding.original_key()).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        return Ok(if state.as_deref() == Some("claimed") {
            NativePreflight::InProgress
        } else {
            NativePreflight::Terminal
        });
    }
    let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM gateway.accounting_reservation WHERE organization_id=$1 AND service_account_id=$2 AND idempotency_key=$3)").bind(org).bind(service).bind(binding.original_key()).fetch_one(&mut *tx).await?;
    if used {
        return Err(AccountingStoreError::IdempotencyConflict);
    }
    let user:Option<(Uuid,bool)>=sqlx::query_as("SELECT id,revoked_at IS NOT NULL FROM gateway.end_user WHERE organization_id=$1 AND service_account_id=$2 AND external_id=$3").bind(org).bind(service).bind(identity.end_user.as_deref()).fetch_optional(&mut *tx).await?;
    let Some((user, revoked)) = user else {
        return Err(AccountingStoreError::EndUserVersionConflict);
    };
    if revoked {
        return Err(AccountingStoreError::EndUserRevoked);
    }
    let version: Option<i64> =
        sqlx::query_scalar("SELECT gateway.end_user_admission_version($1,$2)")
            .bind(org)
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
    if version != identity.admission_constraints.map(|c| c.expected_version) {
        return Err(AccountingStoreError::EndUserVersionConflict);
    }
    super::end_users::check_admission_deadline(&mut tx, identity.admission_constraints).await?;
    tx.commit().await?;
    Ok(NativePreflight::UnreservedSnapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::native_binding::{NativeBindingInput, encode_native_binding_frame};

    fn native() -> NativeRequestBinding {
        let input = NativeBindingInput {
            version: 1,
            method: "POST".into(),
            operation: "chat.stream".into(),
            deployment_issuer: "gateway-test".into(),
            organization_id: "00000000-0000-0000-0000-000000000001".into(),
            service_account_id: "00000000-0000-0000-0000-000000000002".into(),
            api_key_id: "00000000-0000-0000-0000-000000000003".into(),
            end_user: "test-user".into(),
            original_idempotency_key: "original".into(),
            expected_end_user_version: "2".into(),
            deadline_ms: "1900000000000".into(),
            body_sha256: "ab".repeat(32),
        };
        let hash = encode_native_binding_frame(&input).unwrap().sha256();
        NativeRequestBinding::verify(input, [0xab; 32], hash).unwrap()
    }

    fn receipt(binding: &NativeRequestBinding) -> Receipt {
        Receipt {
            reservation_id: Uuid::nil(),
            request_fingerprint: vec![0; 32],
            expected_version: 2,
            deadline_ms: 1_900_000_000_000,
            native_binding_version: Some(1),
            native_operation: Some("chat.stream".into()),
            native_issuer: Some(binding.issuer().into()),
            native_api_key_id: Some(binding.api_key()),
            native_body_sha256: Some(binding.body_sha().to_vec()),
            native_frame_sha256: Some(binding.frame_sha().to_vec()),
        }
    }

    #[test]
    fn durable_native_match_requires_exact_constraints_and_all_metadata() {
        let binding = native();
        assert!(same_native(&receipt(&binding), &binding));
        let mutations: [fn(&mut Receipt); 8] = [
            |r| r.expected_version += 1,
            |r| r.deadline_ms += 1,
            |r| r.native_binding_version = None,
            |r| r.native_operation = Some("chat".into()),
            |r| r.native_issuer = Some("other-gateway".into()),
            |r| r.native_api_key_id = Some(Uuid::nil()),
            |r| r.native_body_sha256 = Some(vec![0; 32]),
            |r| r.native_frame_sha256 = Some(vec![0; 32]),
        ];
        for mutate in mutations {
            let mut altered = receipt(&binding);
            mutate(&mut altered);
            assert!(!same_native(&altered, &binding));
        }
    }
}
