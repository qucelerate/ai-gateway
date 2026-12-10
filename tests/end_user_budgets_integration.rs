#![allow(clippy::await_holding_lock)] // deliberate DB-guard serialization pattern in tests
//! Budgets per end user of an app (D-028): the allowance and credits a
//! request draws from, alongside the service account's budget.

use std::{
    env,
    sync::{Mutex, MutexGuard, OnceLock},
    time::Duration as StdDuration,
};

use chrono::{Duration, Utc};
use gateway::{
    AccountedChatRequest, AccountingPolicy, AccountingService, AccountingServiceError,
    AccountingStore, AccountingStoreError, ApiKeyPepper, BudgetAmount, Currency, IdentityStore,
    MembershipRole, PriceSnapshot, QuotaScope, VerifiedIdentity,
    domain::inference::{
        ChatMessage, ChatRequest, ChatResponse, ChatRole, CorrelationId, DeploymentModelReference,
        EmbeddingRequest, EmbeddingResponse, InferenceContext, ProviderAttemptIdempotencyKey,
        ProviderError, ProviderErrorCategory, SafeMetadata, TokenCounter, Usage, UsageSnapshot,
    },
    persistence::end_users::EndUserStore,
    provider::{ChatEventStream, InferenceProviderAdapter},
};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

static DATABASE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn database_guard() -> MutexGuard<'static, ()> {
    DATABASE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

async fn pool() -> Option<PgPool> {
    let url = env::var("GATEWAY_TEST_DATABASE_URL").ok()?;
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .connect(&url)
        .await
        .unwrap_or_else(|error| {
            panic!("GATEWAY_TEST_DATABASE_URL is configured but unreachable: {error}")
        });
    gateway::persistence::migrations::run(&pool)
        .await
        .unwrap_or_else(|error| panic!("configured test database migration failed: {error}"));
    Some(pool)
}

/// Uses 1 input and 1 output token: each request reserves 5 (1 input
/// counted, 4 output) at a price of 1 per token and settles at 2.
#[derive(Default)]
struct TwoTokenProvider {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl InferenceProviderAdapter for TwoTokenProvider {
    async fn count_chat_input_tokens(
        &self,
        _: &InferenceContext,
        _: &ChatRequest,
    ) -> Result<u64, ProviderError> {
        Ok(1)
    }

    async fn chat(
        &self,
        _: InferenceContext,
        _: ChatRequest,
    ) -> Result<ChatResponse, ProviderError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Hold the reservation a moment, so concurrent requests overlap.
        tokio::time::sleep(StdDuration::from_millis(20)).await;
        let usage = Usage::complete(
            TokenCounter::exact(1),
            TokenCounter::exact(1),
            None,
            None,
            None,
        )
        .unwrap();
        Ok(ChatResponse::new(
            None,
            "model".into(),
            vec![],
            Some(UsageSnapshot::final_(usage).unwrap()),
            SafeMetadata::default(),
        )
        .unwrap())
    }

    async fn chat_stream(
        &self,
        _: InferenceContext,
        _: ChatRequest,
    ) -> Result<ChatEventStream, ProviderError> {
        Err(ProviderError::new(ProviderErrorCategory::Unavailable))
    }

    async fn embeddings(
        &self,
        _: InferenceContext,
        _: EmbeddingRequest,
    ) -> Result<EmbeddingResponse, ProviderError> {
        Err(ProviderError::new(ProviderErrorCategory::Unavailable))
    }
}

struct App {
    pool: PgPool,
    generations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    service: AccountingService,
    identity: VerifiedIdentity,
    organization: Uuid,
    service_account: Uuid,
}

async fn constrained_user(app: &App, name: &str) -> (Uuid, VerifiedIdentity) {
    app.settings("required").await;
    let plan = app.plan("constrained", 1000).await;
    let user = app.user(name, Some(plan)).await;
    sqlx::query("INSERT INTO gateway.admin_resource_version (organization_id, resource_type, resource_id) VALUES ($1, 'end_user', $2)")
        .bind(app.organization).bind(user).execute(&app.pool).await.unwrap();
    sqlx::query("UPDATE gateway.end_user_setting SET admission_constraints_required=true WHERE service_account_id=$1")
        .bind(app.service_account).execute(&app.pool).await.unwrap();
    let mut identity = app.as_user(Some(name));
    identity.admission_constraints = Some(gateway::domain::end_user::EndUserAdmissionConstraints {
        expected_version: 1,
        deadline_ms: (Utc::now() + Duration::seconds(8)).timestamp_millis(),
    });
    (user, identity)
}
async fn bound_chat(
    app: &App,
    identity: &VerifiedIdentity,
    key: &str,
) -> Result<(), AccountingServiceError> {
    app.service
        .chat(
            identity,
            context(),
            request(),
            AccountedChatRequest::new(key),
        )
        .await
        .map(|_| ())
}

#[tokio::test]
async fn constrained_new_admissions_fail_closed_and_exact_accepted_replay_is_not_readmitted() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (user, identity) = constrained_user(&app, "constrained-owner").await;
    assert!(matches!(
        app.chat(Some("constrained-owner")).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::AdmissionConstraintsRequired
        ))
    ));
    assert!(matches!(
        app.chat(None).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::AdmissionConstraintsRequired
        ))
    ));
    for (version, deadline, expired) in [
        (2, Utc::now().timestamp_millis() + 8000, false),
        (1, 1, true),
        (1, Utc::now().timestamp_millis() + 60000, true),
    ] {
        let mut invalid = identity.clone();
        invalid.admission_constraints =
            Some(gateway::domain::end_user::EndUserAdmissionConstraints {
                expected_version: version,
                deadline_ms: deadline,
            });
        let error = bound_chat(&app, &invalid, &Uuid::new_v4().to_string())
            .await
            .unwrap_err();
        assert!(if expired {
            matches!(
                error,
                AccountingServiceError::Store(AccountingStoreError::AdmissionDeadlineExpired)
            )
        } else {
            matches!(
                error,
                AccountingServiceError::Store(AccountingStoreError::EndUserVersionConflict)
            )
        });
    }
    assert_eq!(app.service_account_consumed().await, 0);
    let key = Uuid::new_v4().to_string();
    bound_chat(&app, &identity, &key).await.unwrap();
    assert_eq!(app.allowance(user).await.0, 2);
    let mut changed = identity.clone();
    changed.admission_constraints.as_mut().unwrap().deadline_ms += 1;
    assert!(matches!(
        bound_chat(&app, &changed, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::IdempotencyConflict
        ))
    ));
    sqlx::query("UPDATE gateway.end_user SET revoked_at=CURRENT_TIMESTAMP WHERE id=$1")
        .bind(user)
        .execute(&app.pool)
        .await
        .unwrap();
    // Existing terminal reservations stay terminal, rather than being checked as
    // a new admission or invoking the provider/charging again after revocation.
    assert!(matches!(
        bound_chat(&app, &identity, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::NotClaimable
        ))
    ));
    assert_eq!(app.allowance(user).await.0, 2);
    assert!(matches!(
        bound_chat(&app, &identity, &Uuid::new_v4().to_string()).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::EndUserRevoked
        ))
    ));
}

#[tokio::test]
async fn admission_version_is_checked_after_waiting_for_the_user_lock() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (user, identity) = constrained_user(&app, "version-waiter").await;
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM gateway.end_user WHERE id=$1 FOR UPDATE")
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let key = Uuid::new_v4().to_string();
    let waiting = bound_chat(&app, &identity, &key);
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(StdDuration::from_millis(50), &mut waiting)
            .await
            .is_err()
    );
    sqlx::query("UPDATE gateway.admin_resource_version SET version=2 WHERE organization_id=$1 AND resource_type='end_user' AND resource_id=$2")
        .bind(app.organization).bind(user).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        waiting.await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::EndUserVersionConflict
        ))
    ));
    assert_eq!(app.service_account_consumed().await, 0);
}

#[tokio::test]
async fn admission_deadline_uses_database_clock_after_user_lock_waits() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (user, mut identity) = constrained_user(&app, "deadline-waiter").await;
    identity.admission_constraints.as_mut().unwrap().deadline_ms =
        Utc::now().timestamp_millis() + 200;
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM gateway.end_user WHERE id=$1 FOR UPDATE")
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let key = Uuid::new_v4().to_string();
    let waiting = bound_chat(&app, &identity, &key);
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(StdDuration::from_millis(350), &mut waiting)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    assert!(matches!(
        waiting.await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::AdmissionDeadlineExpired
        ))
    ));
    assert_eq!(app.service_account_consumed().await, 0);
}

#[tokio::test]
async fn expiry_at_the_final_reservation_decision_rolls_back_all_holds() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, mut identity) = constrained_user(&app, "late-insert").await;
    let capacity_before: i64 =
        sqlx::query_scalar("SELECT receipts FROM gateway.admission_receipt_global_capacity")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE FUNCTION gateway.test_admission_delay() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.organization_id='{}'::uuid THEN PERFORM pg_sleep(0.3); END IF; RETURN NEW; END $$; CREATE TRIGGER test_admission_delay BEFORE INSERT ON gateway.accounting_reservation FOR EACH ROW EXECUTE FUNCTION gateway.test_admission_delay();", app.organization))).execute(&app.pool).await.unwrap();
    identity.admission_constraints.as_mut().unwrap().deadline_ms =
        Utc::now().timestamp_millis() + 200;
    let result = bound_chat(&app, &identity, &Uuid::new_v4().to_string()).await;
    sqlx::raw_sql("DROP TRIGGER test_admission_delay ON gateway.accounting_reservation; DROP FUNCTION gateway.test_admission_delay();").execute(&app.pool).await.unwrap();
    assert!(matches!(
        result,
        Err(AccountingServiceError::Store(
            AccountingStoreError::AdmissionDeadlineExpired
        ))
    ));
    let reservations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.accounting_reservation WHERE organization_id=$1",
    )
    .bind(app.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(reservations, 0);
    let receipts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.end_user_admission_receipt WHERE organization_id=$1",
    )
    .bind(app.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(receipts, 0);
    let capacity_after: i64 =
        sqlx::query_scalar("SELECT receipts FROM gateway.admission_receipt_global_capacity")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(capacity_after, capacity_before);
    let org_capacity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.admission_receipt_org_capacity WHERE organization_id=$1",
    )
    .bind(app.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(org_capacity, 0);
    assert_eq!(app.service_account_consumed().await, 0);
}

#[tokio::test]
async fn expired_exact_accepted_key_keeps_its_original_idempotency_outcome() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, mut identity) = constrained_user(&app, "replay-owner").await;
    identity.admission_constraints.as_mut().unwrap().deadline_ms =
        Utc::now().timestamp_millis() + 300;
    let key = Uuid::new_v4().to_string();
    bound_chat(&app, &identity, &key).await.unwrap();
    tokio::time::sleep(StdDuration::from_millis(350)).await;
    assert!(matches!(
        bound_chat(&app, &identity, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::NotClaimable
        ))
    ));
    assert_eq!(app.service_account_consumed().await, 2);
}

#[tokio::test]
async fn required_constraints_cover_unpriced_mcp_calls_and_missing_settings_do_not_ignore_supplied_bindings()
 {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    constrained_user(&app, "unpriced-owner").await;
    let refused = app
        .service
        .hold_mcp_call(
            &app.as_user(Some("unpriced-owner")),
            Uuid::new_v4(),
            "local",
            "tool",
            &gateway::domain::mcp_policy::CallPrice {
                currency: "USD".into(),
                minor: 0,
            },
            "unpriced",
            StdDuration::from_secs(30),
        )
        .await;
    assert!(matches!(
        refused,
        Err(AccountingServiceError::Store(
            AccountingStoreError::AdmissionConstraintsRequired
        ))
    ));
    assert_eq!(app.service_account_consumed().await, 0);
    let Some(bare) = self::app(1000).await else {
        return;
    };
    let mut identity = bare.as_user(Some("unregistered"));
    identity.admission_constraints = Some(gateway::domain::end_user::EndUserAdmissionConstraints {
        expected_version: 1,
        deadline_ms: Utc::now().timestamp_millis() + 8000,
    });
    assert!(matches!(
        bound_chat(&bare, &identity, &Uuid::new_v4().to_string()).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::EndUserVersionConflict
        ))
    ));
    let users: i64 =
        sqlx::query_scalar("SELECT count(*) FROM gateway.end_user WHERE service_account_id=$1")
            .bind(bare.service_account)
            .fetch_one(&bare.pool)
            .await
            .unwrap();
    assert_eq!(users, 0);
}

fn capacity_owner_fixture() {
    let url = url::Url::parse(&env::var("GATEWAY_TEST_DATABASE_URL").unwrap()).unwrap();
    let owned = (url.port() == Some(55462)
        && url.path() == "/gateway_admission_receipts_test"
        && url.username() == "gateway_admission_app")
        || (url.port() == Some(55432)
            && url.path() == "/gateway"
            && url.username() == "gateway_app");
    assert!(
        matches!(url.scheme(), "postgres" | "postgresql")
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
            && owned
            && url.query().is_none()
            && url.fragment().is_none(),
        "explicit_owned_capacity_fixture_required"
    );
}
async fn capacity_fixture(app: &App, seed: Option<(i64, Option<(Uuid, i64)>)>) {
    capacity_owner_fixture();
    let mut tx = app.pool.begin().await.unwrap();
    // Explicit disposable table-owner DDL; failure restores guards by rollback.
    sqlx::raw_sql("ALTER TABLE gateway.admission_receipt_global_capacity DISABLE TRIGGER admission_receipt_global_capacity_guard; ALTER TABLE gateway.admission_receipt_org_capacity DISABLE TRIGGER admission_receipt_org_capacity_guard;").execute(&mut *tx).await.unwrap();
    if let Some((global, org)) = seed {
        sqlx::query("UPDATE gateway.admission_receipt_global_capacity SET receipts=$1")
            .bind(global)
            .execute(&mut *tx)
            .await
            .unwrap();
        if let Some((id, count)) = org {
            sqlx::query("INSERT INTO gateway.admission_receipt_org_capacity VALUES ($1,$2) ON CONFLICT (organization_id) DO UPDATE SET receipts=EXCLUDED.receipts").bind(id).bind(count).execute(&mut *tx).await.unwrap();
        }
    } else {
        // Restore counters from the retained receipts, never delete evidence.
        sqlx::raw_sql("INSERT INTO gateway.admission_receipt_global_capacity SELECT TRUE,count(*) FROM gateway.end_user_admission_receipt ON CONFLICT(singleton) DO UPDATE SET receipts=EXCLUDED.receipts; DELETE FROM gateway.admission_receipt_org_capacity; INSERT INTO gateway.admission_receipt_org_capacity SELECT organization_id,count(*) FROM gateway.end_user_admission_receipt GROUP BY organization_id;").execute(&mut *tx).await.unwrap();
    }
    sqlx::raw_sql("ALTER TABLE gateway.admission_receipt_global_capacity ENABLE TRIGGER admission_receipt_global_capacity_guard; ALTER TABLE gateway.admission_receipt_org_capacity ENABLE TRIGGER admission_receipt_org_capacity_guard;").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}
async fn receipt_count(app: &App) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM gateway.end_user_admission_receipt WHERE organization_id=$1",
    )
    .bind(app.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap()
}
async fn assert_capacity_refused_without_work(app: &App, identity: &VerifiedIdentity) {
    let key = Uuid::new_v4().to_string();
    assert!(matches!(
        bound_chat(app, identity, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::AdmissionReceiptCapacity
        ))
    ));
    assert_eq!(app.generations.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(app.service_account_consumed().await, 0);
    let held:i64=sqlx::query_scalar("SELECT COALESCE(sum(reserved_minor),0)::bigint FROM gateway.quota_bucket WHERE organization_id=$1").bind(app.organization).fetch_one(&app.pool).await.unwrap();
    assert_eq!(held, 0);
    assert_eq!(receipt_count(app).await, 0);
}

#[tokio::test]
async fn receipt_capacity_refuses_new_admission_but_preserves_exact_existing_replay() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, identity) = constrained_user(&app, "capacity-replay").await;
    let key = Uuid::new_v4().to_string();
    bound_chat(&app, &identity, &key).await.unwrap();
    let Some(other) = self::app(1000).await else {
        return;
    };
    let (_, other_identity) = constrained_user(&other, "capacity-new").await;
    capacity_fixture(&app, Some((100000, None))).await;
    assert!(matches!(
        bound_chat(&app, &identity, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::NotClaimable
        ))
    ));
    assert_eq!(app.generations.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_capacity_refused_without_work(&other, &other_identity).await;
    let orgs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.admission_receipt_org_capacity WHERE organization_id=$1",
    )
    .bind(other.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(orgs, 0);
    capacity_fixture(&app, None).await;
}

#[tokio::test]
async fn receipt_capacity_serializes_competing_admissions_at_the_last_global_slot() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, identity) = constrained_user(&app, "capacity-race-a").await;
    let Some(other) = self::app(1000).await else {
        return;
    };
    let (_, other_identity) = constrained_user(&other, "capacity-race-b").await;
    capacity_fixture(&app, Some((99999, None))).await;
    let akey = Uuid::new_v4().to_string();
    let bkey = Uuid::new_v4().to_string();
    let (a, b) = tokio::join!(
        bound_chat(&app, &identity, &akey),
        bound_chat(&other, &other_identity, &bkey)
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let error = if a.is_err() {
        a.unwrap_err()
    } else {
        b.unwrap_err()
    };
    assert!(matches!(
        error,
        AccountingServiceError::Store(AccountingStoreError::AdmissionReceiptCapacity)
    ));
    assert_eq!(receipt_count(&app).await + receipt_count(&other).await, 1);
    assert_eq!(
        app.generations.load(std::sync::atomic::Ordering::SeqCst)
            + other.generations.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    let total: i64 =
        sqlx::query_scalar("SELECT receipts FROM gateway.admission_receipt_global_capacity")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(total, 100000);
    capacity_fixture(&app, None).await;
}

#[tokio::test]
async fn receipt_per_organization_cap_does_not_exhaust_another_organizations_capacity() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, identity) = constrained_user(&app, "capacity-limited").await;
    let Some(other) = self::app(1000).await else {
        return;
    };
    let (_, other_identity) = constrained_user(&other, "capacity-independent").await;
    capacity_fixture(&app, Some((10000, Some((app.organization, 10000))))).await;
    assert_capacity_refused_without_work(&app, &identity).await;
    bound_chat(&other, &other_identity, &Uuid::new_v4().to_string())
        .await
        .unwrap();
    assert_eq!(receipt_count(&other).await, 1);
    capacity_fixture(&app, None).await;
}

#[tokio::test]
async fn missing_and_inconsistent_receipt_counters_fail_closed_without_provider_work() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, identity) = constrained_user(&app, "capacity-corruption").await;
    capacity_owner_fixture();
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::raw_sql("ALTER TABLE gateway.admission_receipt_global_capacity DISABLE TRIGGER admission_receipt_global_capacity_guard; DELETE FROM gateway.admission_receipt_global_capacity; ALTER TABLE gateway.admission_receipt_global_capacity ENABLE TRIGGER admission_receipt_global_capacity_guard;").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let error = bound_chat(&app, &identity, &Uuid::new_v4().to_string())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        AccountingServiceError::Store(AccountingStoreError::Database(_))
    ));
    assert_eq!(app.generations.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(app.service_account_consumed().await, 0);
    assert_eq!(receipt_count(&app).await, 0);
    capacity_fixture(&app, None).await;
    capacity_fixture(&app, Some((0, Some((app.organization, 1))))).await;
    assert!(matches!(
        bound_chat(&app, &identity, &Uuid::new_v4().to_string()).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::Database(_)
        ))
    ));
    assert_eq!(app.generations.load(std::sync::atomic::Ordering::SeqCst), 0);
    capacity_fixture(&app, None).await;
    bound_chat(&app, &identity, &Uuid::new_v4().to_string())
        .await
        .unwrap();
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::raw_sql("ALTER TABLE gateway.admission_receipt_org_capacity DISABLE TRIGGER admission_receipt_org_capacity_guard;").execute(&mut *tx).await.unwrap();
    sqlx::query("DELETE FROM gateway.admission_receipt_org_capacity WHERE organization_id=$1")
        .bind(app.organization)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql("ALTER TABLE gateway.admission_receipt_org_capacity ENABLE TRIGGER admission_receipt_org_capacity_guard;").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        bound_chat(&app, &identity, &Uuid::new_v4().to_string()).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::Database(_)
        ))
    ));
    assert_eq!(app.generations.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(receipt_count(&app).await, 1);
    capacity_fixture(&app, None).await;
}

#[tokio::test]
async fn private_receipt_counters_reject_direct_mutation_or_truncation() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, identity) = constrained_user(&app, "capacity-guard").await;
    bound_chat(&app, &identity, &Uuid::new_v4().to_string())
        .await
        .unwrap();
    for sql in [
        "UPDATE gateway.admission_receipt_global_capacity SET receipts=receipts+1",
        "DELETE FROM gateway.admission_receipt_global_capacity",
        "TRUNCATE gateway.admission_receipt_global_capacity",
        "UPDATE gateway.admission_receipt_org_capacity SET receipts=receipts+1",
        "DELETE FROM gateway.admission_receipt_org_capacity",
        "TRUNCATE gateway.admission_receipt_org_capacity",
    ] {
        assert!(sqlx::query(sql).execute(&app.pool).await.is_err(), "{sql}");
    }
}

// Accepted receipts are independent of retention's financial/trace graph.
async fn purge_receipt_test_accounting(app: &App) {
    sqlx::query("INSERT INTO gateway.organization_retention_policy (organization_id,id,trace_days,usage_days) VALUES ($1,$2,7,30)")
        .bind(app.organization).bind(Uuid::new_v4()).execute(&app.pool).await.unwrap();
    let purged = gateway::persistence::retention::RetentionStore::new(app.pool.clone())
        .purge(
            gateway::domain::retention::RetentionKind::Usage,
            app.organization,
            Utc::now() + Duration::days(31),
            100,
            Uuid::new_v4(),
        )
        .await
        .unwrap();
    assert_eq!(purged.reservations, 1);
}

#[tokio::test]
async fn durable_accepted_receipt_survives_real_retention_and_blocks_key_reuse() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (user, identity) = constrained_user(&app, "receipt-owner").await;
    let key = Uuid::new_v4().to_string();
    bound_chat(&app, &identity, &key).await.unwrap();
    let receipt: (Uuid,Uuid,i64,i64,Vec<u8>) = sqlx::query_as("SELECT reservation_id,end_user_id,expected_version,deadline_ms,request_fingerprint FROM gateway.end_user_admission_receipt WHERE organization_id=$1 AND service_account_id=$2 AND idempotency_key=$3")
        .bind(app.organization).bind(app.service_account).bind(&key).fetch_one(&app.pool).await.unwrap();
    assert_eq!(receipt.1, user);
    assert_eq!(receipt.2, 1);
    assert_eq!(
        receipt.3,
        identity.admission_constraints.unwrap().deadline_ms
    );
    assert_eq!(receipt.4.len(), 32);
    purge_receipt_test_accounting(&app).await;
    assert!(
        AccountingStore::new(app.pool.clone())
            .find_reservation(
                app.identity.organization_id,
                gateway::domain::accounting::ReservationId(receipt.0)
            )
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        bound_chat(&app, &identity, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::AdmissionReceiptRetained
        ))
    ));
    let mut changed = identity.clone();
    changed.admission_constraints.as_mut().unwrap().deadline_ms += 1;
    assert!(matches!(
        bound_chat(&app, &changed, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::IdempotencyConflict
        ))
    ));
    let mut dropped = identity.clone();
    dropped.admission_constraints = None;
    assert!(matches!(
        bound_chat(&app, &dropped, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::IdempotencyConflict
        ))
    ));
    let mut other = identity.clone();
    other.end_user = Some("another-user".into());
    assert!(matches!(
        bound_chat(&app, &other, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::IdempotencyConflict
        ))
    ));
    let mut rotated = identity.clone();
    rotated.api_key_id = Some(Uuid::new_v4().into());
    assert!(matches!(
        bound_chat(&app, &rotated, &key).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::AdmissionReceiptRetained
        ))
    ));
    let receipts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.end_user_admission_receipt WHERE organization_id=$1",
    )
    .bind(app.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    let reservations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.accounting_reservation WHERE organization_id=$1",
    )
    .bind(app.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(receipts, 1);
    assert_eq!(reservations, 0);
}

#[tokio::test]
async fn admission_receipt_is_append_only_even_for_retention_and_cannot_be_truncated() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, identity) = constrained_user(&app, "immutable-receipt").await;
    let key = Uuid::new_v4().to_string();
    bound_chat(&app, &identity, &key).await.unwrap();
    assert!(sqlx::query("UPDATE gateway.end_user_admission_receipt SET deadline_ms=deadline_ms+1 WHERE organization_id=$1").bind(app.organization).execute(&app.pool).await.is_err());
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SET LOCAL gateway.retention_purge = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        sqlx::query("DELETE FROM gateway.end_user_admission_receipt WHERE organization_id=$1")
            .bind(app.organization)
            .execute(&mut *tx)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    assert!(
        sqlx::query("TRUNCATE gateway.end_user_admission_receipt")
            .execute(&app.pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("TRUNCATE gateway.end_user_admission_receipt CASCADE")
            .execute(&app.pool)
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.end_user_admission_receipt WHERE organization_id=$1",
    )
    .bind(app.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn concurrent_exact_constrained_admission_records_one_receipt_and_one_charge() {
    let _guard = database_guard();
    let Some(app) = app(1000).await else {
        return;
    };
    let (_, identity) = constrained_user(&app, "concurrent-receipt").await;
    let key = Uuid::new_v4().to_string();
    let (a, b) = tokio::join!(
        bound_chat(&app, &identity, &key),
        bound_chat(&app, &identity, &key)
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let error = if a.is_err() {
        a.unwrap_err()
    } else {
        b.unwrap_err()
    };
    assert!(matches!(
        error,
        AccountingServiceError::AlreadyClaimed
            | AccountingServiceError::Store(AccountingStoreError::NotClaimable)
    ));
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.end_user_admission_receipt WHERE organization_id=$1",
    )
    .bind(app.organization)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    assert_eq!(app.service_account_consumed().await, 2);
}

impl App {
    /// The same key, for `end_user`.
    fn as_user(&self, end_user: Option<&str>) -> VerifiedIdentity {
        VerifiedIdentity {
            end_user: end_user.map(str::to_owned),
            ..self.identity.clone()
        }
    }

    async fn chat(&self, end_user: Option<&str>) -> Result<(), AccountingServiceError> {
        self.service
            .chat(
                &self.as_user(end_user),
                context(),
                request(),
                AccountedChatRequest::new(Uuid::new_v4().to_string()),
            )
            .await
            .map(|_| ())
    }

    async fn settings(&self, requirement: &str) {
        sqlx::query(
            "INSERT INTO gateway.end_user_setting
                 (service_account_id, organization_id, id, requirement, currency)
             VALUES ($1, $2, $3, $4, 'CRD')
             ON CONFLICT (service_account_id) DO UPDATE SET requirement = EXCLUDED.requirement",
        )
        .bind(self.service_account)
        .bind(self.organization)
        .bind(Uuid::new_v4())
        .bind(requirement)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn default_plan(&self, default_plan: Option<Uuid>) {
        sqlx::query(
            "UPDATE gateway.end_user_setting SET default_plan_id = $2 WHERE service_account_id = $1",
        )
        .bind(self.service_account)
        .bind(default_plan)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn plan(&self, name: &str, allowance: i64) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO gateway.end_user_plan
                 (id, organization_id, service_account_id, name, allowance_minor)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(self.organization)
        .bind(self.service_account)
        .bind(name)
        .bind(allowance)
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    async fn user(&self, external_id: &str, plan: Option<Uuid>) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO gateway.end_user (id, organization_id, service_account_id, external_id, plan_id)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (service_account_id, external_id) DO UPDATE SET plan_id = EXCLUDED.plan_id
             RETURNING id",
        )
        .bind(Uuid::new_v4())
        .bind(self.organization)
        .bind(self.service_account)
        .bind(external_id)
        .bind(plan)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// A grant of `amount` expiring in `days` (or never), as its quota bucket.
    async fn grant(&self, end_user: Uuid, amount: i64, days: Option<i64>) -> Uuid {
        let (grant, bucket) = (Uuid::new_v4(), Uuid::new_v4());
        let now = Utc::now();
        let expires = days.map(|days| now + Duration::days(days));
        sqlx::query(
            "INSERT INTO gateway.quota_bucket
                 (id, organization_id, service_account_id, scope_kind, end_user_id,
                  credit_grant_id, period_start, period_end, currency, limit_minor)
             VALUES ($1, $2, $3, 'end-user', $4, $5, $6, $7, 'CRD', $8)",
        )
        .bind(bucket)
        .bind(self.organization)
        .bind(self.service_account)
        .bind(end_user)
        .bind(grant)
        .bind(now - Duration::seconds(1))
        .bind(expires.unwrap_or_else(gateway::domain::end_user::never_expires))
        .bind(amount)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO gateway.end_user_credit_grant
                 (id, organization_id, service_account_id, end_user_id, reference,
                  amount_minor, currency, expires_at, quota_bucket_id)
             VALUES ($1, $2, $3, $4, $5, $6, 'CRD', $7, $8)",
        )
        .bind(grant)
        .bind(self.organization)
        .bind(self.service_account)
        .bind(end_user)
        .bind(format!("order-{grant}"))
        .bind(amount)
        .bind(expires)
        .bind(bucket)
        .execute(&self.pool)
        .await
        .unwrap();
        bucket
    }

    /// `(consumed, reserved, limit)` of the user's month allowance.
    async fn allowance(&self, end_user: Uuid) -> (i64, i64, i64) {
        sqlx::query_as(
            "SELECT consumed_minor, reserved_minor, limit_minor FROM gateway.quota_bucket
             WHERE end_user_id = $1 AND credit_grant_id IS NULL",
        )
        .bind(end_user)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// `(consumed, reserved)` of one credit bucket.
    async fn credit(&self, bucket: Uuid) -> (i64, i64) {
        sqlx::query_as(
            "SELECT consumed_minor, reserved_minor FROM gateway.quota_bucket WHERE id = $1",
        )
        .bind(bucket)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn service_account_consumed(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT consumed_minor FROM gateway.quota_bucket
             WHERE organization_id = $1 AND scope_kind = 'service-account'",
        )
        .bind(self.organization)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

async fn app(budget: i64) -> Option<App> {
    let pool = pool().await?;
    let identities = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(b"end-user-test-pepper").unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identities
        .create_organization(&format!("end-users-{suffix}"), "End users test")
        .await
        .unwrap();
    let user = identities
        .create_user(org.id, None, None, None, Some("test"))
        .await
        .unwrap();
    identities
        .add_organization_membership(org.id, user.id, MembershipRole::Owner)
        .await
        .unwrap();
    let account = identities
        .create_service_account(org.id, user.id, None, "app")
        .await
        .unwrap();
    let key = identities
        .create_api_key(
            org.id,
            account.id,
            &[gateway::domain::identity::ApiKeyScope::Inference],
            None,
            user.id,
        )
        .await
        .unwrap();
    let store = AccountingStore::new(pool.clone());
    let now = Utc::now();
    store
        .create_quota_bucket(
            &QuotaScope {
                organization_id: org.id,
                team_id: None,
                service_account_id: Some(account.id),
                api_key_id: None,
            },
            BudgetAmount::new(budget).unwrap(),
            &Currency::new("CRD").unwrap(),
            now - Duration::hours(1),
            now + Duration::hours(1),
        )
        .await
        .unwrap();
    let policy = AccountingPolicy::new(
        1024,
        std::num::NonZeroU32::new(4).unwrap(),
        StdDuration::from_secs(60),
        PriceSnapshot::new(1, 1, 0).unwrap(),
        Currency::new("CRD").unwrap(),
        [7; 32],
    )
    .unwrap()
    .with_chat_input_count_mode(gateway::domain::catalog::ChatInputCountMode::ProviderApiExact);
    let generations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Some(App {
        pool,
        generations: generations.clone(),
        service: AccountingService::new(
            store,
            std::sync::Arc::new(TwoTokenProvider { calls: generations }),
            policy,
        ),
        identity: VerifiedIdentity {
            admission_constraints: None,
            organization_id: org.id,
            service_account_id: account.id,
            team_id: None,
            api_key_id: Some(key.id),
            scopes: vec![],
            end_user: None,
        },
        organization: org.id.0,
        service_account: account.id.0,
    })
}

fn context() -> InferenceContext {
    InferenceContext::new(
        CorrelationId::new(),
        ProviderAttemptIdempotencyKey::new("attempt").unwrap(),
        DeploymentModelReference::new("deployment", "model").unwrap(),
    )
}

fn request() -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage {
            role: ChatRole::User,
            content: "hello".into(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            parts: Vec::new(),
        }],
        temperature: None,
        max_tokens: Some(4),
        ..Default::default()
    }
}

fn refusal(error: AccountingServiceError) -> gateway::domain::end_user::EndUserRefusal {
    match error {
        AccountingServiceError::Store(AccountingStoreError::EndUserQuotaExceeded(refusal)) => {
            refusal
        }
        other => panic!("expected an end-user refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn requests_spend_the_allowance_then_the_soonest_expiring_credits() {
    let _guard = database_guard();
    let Some(app) = app(1_000).await else {
        return;
    };
    app.settings("optional").await;
    let pro = app.plan("pro", 6).await;
    let alice = app.user("alice", Some(pro)).await;
    let later = app.grant(alice, 10, None).await;
    let sooner = app.grant(alice, 10, Some(30)).await;

    // Each request reserves 5 and settles at 2.
    app.chat(Some("alice")).await.unwrap();
    assert_eq!(app.allowance(alice).await, (2, 0, 6));
    // 4 left: reserves 4 of allowance and 1 of credit, settles 2 from the
    // allowance and gives the credit back.
    app.chat(Some("alice")).await.unwrap();
    assert_eq!(app.allowance(alice).await, (4, 0, 6));
    assert_eq!(app.credit(sooner).await, (0, 0));
    app.chat(Some("alice")).await.unwrap();
    assert_eq!(app.allowance(alice).await, (6, 0, 6));
    // Allowance gone: the grant that expires sooner pays, never the other.
    app.chat(Some("alice")).await.unwrap();
    assert_eq!(app.credit(sooner).await, (2, 0));
    assert_eq!(app.credit(later).await, (0, 0));
    // Every request was charged to the service account's budget as well.
    assert_eq!(app.service_account_consumed().await, 8);
    let traced: i64 =
        sqlx::query_scalar("SELECT count(*) FROM gateway.inference_trace WHERE end_user_id = $1")
            .bind(alice)
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(traced, 4);
    // Listed with this month's spend, from allowance and credits alike.
    let (users, _) = EndUserStore::new(app.pool.clone())
        .end_users(app.organization, app.service_account, 10, None, Utc::now())
        .await
        .unwrap();
    let listed = users.iter().find(|user| user.id == "alice").unwrap();
    assert_eq!(listed.spent_minor, Some(8));
    assert_eq!(listed.spent_currency.as_deref(), Some("CRD"));
    // Read from the ledger: traces deleted by retention leave it as it was.
    sqlx::query("DELETE FROM gateway.inference_trace WHERE end_user_id = $1")
        .bind(alice)
        .execute(&app.pool)
        .await
        .unwrap();
    let (users, _) = EndUserStore::new(app.pool.clone())
        .end_users(app.organization, app.service_account, 10, None, Utc::now())
        .await
        .unwrap();
    assert_eq!(users[0].spent_minor, Some(8));
    // A request still awaiting reconciliation (a charge observed, above
    // its reservation, but not settled) is not counted.
    let reservation = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gateway.accounting_reservation
             (id, organization_id, service_account_id, idempotency_key, fingerprint, state,
              reserved_minor, expires_at, output_token_cap, input_price_minor,
              output_price_minor, cached_input_price_minor, reasoning_price_minor,
              other_price_minor, price_version, pricing_confidence, currency, deployment,
              model, trace_id, end_user_id)
         VALUES ($1, $2, $3, $4, $5, 'unknown', 5, now() + interval '5 minutes', 4, 1, 1,
                 1, 1, 1, 'v1', 'known', 'CRD', 'deployment', 'model', $6, $7)",
    )
    .bind(reservation)
    .bind(app.organization)
    .bind(app.service_account)
    .bind(reservation.to_string())
    .bind(vec![7_u8; 32])
    .bind(Uuid::new_v4())
    .bind(alice)
    .execute(&app.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO gateway.accounting_usage
             (id, reservation_id, organization_id, currency, confidence, amount_minor,
              completeness, finality)
         VALUES ($1, $2, $3, 'CRD', 'exact', 50, 'complete', 'final')",
    )
    .bind(Uuid::new_v4())
    .bind(reservation)
    .bind(app.organization)
    .execute(&app.pool)
    .await
    .unwrap();
    let (users, _) = EndUserStore::new(app.pool.clone())
        .end_users(app.organization, app.service_account, 10, None, Utc::now())
        .await
        .unwrap();
    assert_eq!(users[0].spent_minor, Some(8));
}

#[tokio::test]
async fn a_user_past_their_allowance_and_credits_is_refused_while_others_are_served() {
    let _guard = database_guard();
    let Some(app) = app(1_000).await else {
        return;
    };
    app.settings("optional").await;
    let free = app.plan("free", 3).await;
    app.default_plan(Some(free)).await;
    // The first request fits only with a smaller output cap (1 input and 1
    // output, at 2 a token for output and reasoning), and settles at 2; the
    // 1 left cannot cover another.
    app.chat(Some("bob")).await.unwrap();
    let refused = refusal(app.chat(Some("bob")).await.unwrap_err());
    assert_eq!(refused.end_user, "bob");
    assert_eq!(refused.allowance_remaining, 1);
    assert_eq!(refused.credit_balance, 0);
    assert_eq!(refused.currency, "CRD");
    // Another user of the same app, on the same default plan, still fits,
    // and so does a request naming no user.
    app.chat(Some("carol")).await.unwrap();
    app.chat(None).await.unwrap();
    // Credits granted to bob let him through again.
    let bob = app.user("bob", None).await;
    app.grant(bob, 50, None).await;
    app.chat(Some("bob")).await.unwrap();
}

#[tokio::test]
async fn required_mode_and_unregistered_users_are_refused_before_any_charge() {
    let _guard = database_guard();
    let Some(app) = app(1_000).await else {
        return;
    };
    app.settings("required").await;
    assert!(matches!(
        app.chat(None).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::EndUserRequired
        ))
    ));
    // No default plan: a user the app never assigned is refused.
    assert!(matches!(
        app.chat(Some("dave")).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::EndUserNotRegistered
        ))
    ));
    let pro = app.plan("pro", 100).await;
    app.user("dave", Some(pro)).await;
    app.chat(Some("dave")).await.unwrap();
    assert_eq!(app.service_account_consumed().await, 2);
}

#[tokio::test]
async fn a_service_account_without_settings_records_its_end_users_without_limiting_them() {
    let _guard = database_guard();
    let Some(app) = app(1_000).await else {
        return;
    };
    app.chat(Some("erin")).await.unwrap();
    let (users, buckets): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM gateway.end_user WHERE service_account_id = $1),
                (SELECT count(*) FROM gateway.quota_bucket WHERE end_user_id IS NOT NULL
                   AND service_account_id = $1)",
    )
    .bind(app.service_account)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!((users, buckets), (1, 0));
    // Its spend is reported in the currency its requests used.
    let (listed, _) = EndUserStore::new(app.pool.clone())
        .end_users(app.organization, app.service_account, 10, None, Utc::now())
        .await
        .unwrap();
    assert_eq!(listed[0].spent_minor, Some(2));
    assert_eq!(listed[0].spent_currency.as_deref(), Some("CRD"));
}

#[tokio::test]
async fn a_plan_change_applies_from_the_next_request_and_keeps_the_months_spend() {
    let _guard = database_guard();
    let Some(app) = app(1_000).await else {
        return;
    };
    app.settings("optional").await;
    let free = app.plan("free", 3).await;
    let pro = app.plan("pro", 10).await;
    app.default_plan(Some(free)).await;
    app.chat(Some("frank")).await.unwrap();
    assert!(app.chat(Some("frank")).await.is_err());
    // An upgrade: 10 less the 2 already spent this month.
    let frank = app.user("frank", Some(pro)).await;
    app.chat(Some("frank")).await.unwrap();
    assert_eq!(app.allowance(frank).await, (4, 0, 10));
    // A downgrade below the spend leaves nothing until next month.
    app.user("frank", Some(free)).await;
    let refused = refusal(app.chat(Some("frank")).await.unwrap_err());
    assert_eq!(refused.allowance_remaining, 0);
    assert_eq!(app.allowance(frank).await.0, 4);
}

#[tokio::test]
async fn concurrent_requests_of_one_user_never_overspend_their_credits() {
    let _guard = database_guard();
    let Some(app) = app(1_000_000).await else {
        return;
    };
    app.settings("optional").await;
    let credits_only = app.plan("credits", 0).await;
    app.default_plan(Some(credits_only)).await;
    let gina = app.user("gina", None).await;
    let bucket = app.grant(gina, 13, None).await;
    let results = futures::future::join_all((0..50).map(|_| app.chat(Some("gina")))).await;
    let served = results.iter().filter(|result| result.is_ok()).count();
    for result in results {
        if let Err(error) = result {
            refusal(error);
        }
    }
    let (consumed, reserved) = app.credit(bucket).await;
    assert_eq!(reserved, 0);
    assert!(consumed <= 13, "credits overspent: {consumed}");
    assert_eq!(consumed, 2 * served as i64);
    assert!(served >= 1);
    // The allowance of a credits-only plan is never spent.
    assert_eq!(app.allowance(gina).await.0, 0);
}

#[tokio::test]
async fn revoked_users_cannot_spend_retained_credits_even_without_budget_settings() {
    let _guard = database_guard();
    let Some(app) = app(1_000).await else {
        return;
    };
    app.settings("optional").await;
    let plan = app.plan("zero", 0).await;
    let user = app.user("revoked-credit-owner", Some(plan)).await;
    let grant = app.grant(user, 50, None).await;
    app.chat(Some("revoked-credit-owner")).await.unwrap();
    assert_eq!(app.credit(grant).await, (2, 0));
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM gateway.end_user WHERE id=$1 FOR UPDATE")
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let pending_chat = app.chat(Some("revoked-credit-owner"));
    tokio::pin!(pending_chat);
    assert!(
        tokio::time::timeout(StdDuration::from_millis(50), &mut pending_chat)
            .await
            .is_err()
    );
    sqlx::query("UPDATE gateway.end_user SET revoked_at=CURRENT_TIMESTAMP WHERE id=$1")
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        pending_chat.await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::EndUserRevoked
        ))
    ));
    assert_eq!(app.credit(grant).await, (2, 0));
    assert_eq!(app.service_account_consumed().await, 2);
    let free_policy = AccountingPolicy::new(
        1024,
        std::num::NonZeroU32::new(4).unwrap(),
        StdDuration::from_secs(60),
        PriceSnapshot::new(0, 0, 0).unwrap(),
        Currency::new("CRD").unwrap(),
        [7; 32],
    )
    .unwrap()
    .with_chat_input_count_mode(gateway::domain::catalog::ChatInputCountMode::ProviderApiExact);
    let free_service = AccountingService::new(
        AccountingStore::new(app.pool.clone()),
        std::sync::Arc::new(TwoTokenProvider::default()),
        free_policy,
    );
    assert!(matches!(
        free_service
            .chat(
                &app.as_user(Some("revoked-credit-owner")),
                context(),
                request(),
                AccountedChatRequest::new(Uuid::new_v4().to_string())
            )
            .await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::EndUserRevoked
        ))
    ));
    let without_settings = self::app(1_000).await.unwrap();
    let unseen = without_settings.user("revoked-no-settings", None).await;
    sqlx::query("UPDATE gateway.end_user SET revoked_at=CURRENT_TIMESTAMP WHERE id=$1")
        .bind(unseen)
        .execute(&without_settings.pool)
        .await
        .unwrap();
    assert!(matches!(
        without_settings.chat(Some("revoked-no-settings")).await,
        Err(AccountingServiceError::Store(
            AccountingStoreError::EndUserRevoked
        ))
    ));
    assert_eq!(app.credit(grant).await, (2, 0));
    assert_eq!(app.service_account_consumed().await, 2);
}
