//! The response cache (D-045): the organization's policy row, cached
//! answers, and the hits they served.
//!
//! Entries are never deleted: every way an entry ends (expiry,
//! invalidation, being marked wrong, a policy change) marks it deleted with
//! a reason and clears its sealed answer and key in the same statement.

use chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::domain::{
    identity::{OrganizationId, UserAccountId},
    semantic_cache::{
        AliasCacheSetting, CacheEntryView, CacheMatch, CachePolicyInput, CachePolicyView,
        OriginalUsage, partition_scope,
    },
};

#[derive(Clone)]
pub struct SemanticCacheStore {
    pool: PgPool,
}

#[derive(FromRow)]
struct PolicyRow {
    enabled: bool,
    embedding_alias: Option<String>,
    aliases: serde_json::Value,
    version: Option<i64>,
    updated_at: DateTime<Utc>,
}

impl From<PolicyRow> for CachePolicyView {
    fn from(row: PolicyRow) -> Self {
        // Written only by the application, which checked its shape; a
        // document that no longer reads caches nothing.
        let aliases: Vec<AliasCacheSetting> =
            serde_json::from_value(row.aliases).unwrap_or_default();
        Self {
            enabled: row.enabled,
            embedding_alias: row.embedding_alias,
            aliases,
            version: row.version.and_then(|v| u64::try_from(v).ok()).unwrap_or(1),
            updated_at: Some(row.updated_at),
        }
    }
}

const POLICY_SELECT: &str =
    "SELECT p.enabled, p.embedding_alias, p.aliases, v.version, p.updated_at
    FROM gateway.organization_cache_policy p
    LEFT JOIN gateway.admin_resource_version v
      ON v.organization_id = p.organization_id
     AND v.resource_type = 'cache_policy' AND v.resource_id = p.id
    WHERE p.organization_id = $1";

/// The policy as the data plane reads it: without its admin version, which
/// is the control plane's (`admin_resource_version` is not granted to the
/// data plane role).
const SERVING_POLICY_SELECT: &str =
    "SELECT p.enabled, p.embedding_alias, p.aliases, NULL::bigint AS version, p.updated_at
    FROM gateway.organization_cache_policy p
    WHERE p.organization_id = $1";

/// Serializes writing entries against ending them, per organization: a
/// write holds it shared, a policy change or invalidation exclusively.
const WRITE_LOCK: &str = "hashtextextended('semantic_cache:' || $1::text, 0)";

/// Why an entry ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeletedReason {
    Expired,
    Invalidated,
    MarkedWrong,
    Policy,
    /// The end user the entry was scoped to was revoked (D-046).
    EndUserRevoked,
}

impl DeletedReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::Invalidated => "invalidated",
            Self::MarkedWrong => "marked_wrong",
            Self::Policy => "policy",
            Self::EndUserRevoked => "end_user_revoked",
        }
    }
}

/// A new entry, its answer sealed.
pub struct NewEntry {
    pub id: Uuid,
    pub organization_id: OrganizationId,
    pub alias: String,
    pub release_id: Uuid,
    pub partition: String,
    pub exact_key: [u8; 32],
    pub prefix_key: [u8; 32],
    /// The embedding alias and vector, for semantic matches.
    pub embedding: Option<(String, Vec<f32>)>,
    pub sealed_content: Vec<u8>,
    pub key_id: String,
    pub sealed_key: Vec<u8>,
    pub content_bytes: usize,
    pub service_account_id: Option<Uuid>,
    /// The app's ID for the end user an end-user-scoped entry is for; `None`
    /// for an entry shared more widely.
    pub end_user: Option<String>,
    pub source_request_id: Uuid,
    pub ttl_seconds: u32,
}

/// A live entry's sealed answer.
#[derive(Clone, Debug, FromRow)]
pub struct SealedEntry {
    pub id: Uuid,
    pub sealed_content: Vec<u8>,
    pub key_id: String,
    pub sealed_key: Vec<u8>,
}

/// A semantic candidate: an entry of the same prefix and its vector.
#[derive(Clone, Debug, FromRow)]
pub struct Candidate {
    pub id: Uuid,
    pub embedding: Vec<f32>,
}

/// What a hit recorded beside its settlement.
#[derive(Clone, Debug, PartialEq)]
pub struct CacheHitRecord {
    pub entry_id: Uuid,
    pub matched: CacheMatch,
    pub similarity: Option<f32>,
    pub original_usage: OriginalUsage,
}

#[derive(FromRow)]
struct EntryRow {
    id: Uuid,
    alias: String,
    release_id: Uuid,
    partition: String,
    service_account_id: Option<Uuid>,
    semantic: bool,
    content_bytes: i32,
    source_request_id: Uuid,
    hits: i64,
    last_hit_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    deleted_reason: Option<String>,
}

impl From<EntryRow> for CacheEntryView {
    fn from(row: EntryRow) -> Self {
        Self {
            id: row.id,
            alias: row.alias,
            release_id: row.release_id,
            scope: partition_scope(&row.partition).to_owned(),
            service_account_id: row.service_account_id,
            semantic: row.semantic,
            content_bytes: i64::from(row.content_bytes),
            source_request_id: row.source_request_id,
            hits: row.hits,
            last_hit_at: row.last_hit_at,
            created_at: row.created_at,
            expires_at: row.expires_at,
            deleted_at: row.deleted_at,
            deleted_reason: row.deleted_reason,
        }
    }
}

/// Live entries and their hits, per alias.
#[derive(Clone, Debug, FromRow, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AliasSummary {
    pub alias: String,
    pub live_entries: i64,
    pub hits: i64,
}

/// Which entries a listing returns.
#[derive(Clone, Debug, Default)]
pub struct EntryFilter {
    pub alias: Option<String>,
    pub include_deleted: bool,
    /// Entries listed after this one (older), newest first.
    pub before: Option<Uuid>,
    pub limit: i64,
}

const CLEAR: &str = "sealed_content = NULL, key_id = NULL, sealed_key = NULL";

impl SemanticCacheStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The organization's policy with its version, for the admin API; one
    /// never set caches nothing.
    pub async fn policy(
        &self,
        organization_id: OrganizationId,
    ) -> Result<CachePolicyView, sqlx::Error> {
        let row = sqlx::query_as::<_, PolicyRow>(POLICY_SELECT)
            .bind(organization_id.0)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map_or_else(CachePolicyView::unset, Into::into))
    }

    /// The organization's policy as requests are served by it, readable by
    /// the data plane role. Its `version` means nothing.
    pub async fn serving_policy(
        &self,
        organization_id: OrganizationId,
    ) -> Result<CachePolicyView, sqlx::Error> {
        let row = sqlx::query_as::<_, PolicyRow>(SERVING_POLICY_SELECT)
            .bind(organization_id.0)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map_or_else(CachePolicyView::unset, Into::into))
    }

    /// The policy on the caller's connection, locked until it commits, so
    /// a mutation reads what its own transaction wrote.
    pub async fn view(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
    ) -> Result<Option<CachePolicyView>, sqlx::Error> {
        let row = sqlx::query_as::<_, PolicyRow>(POLICY_SELECT)
            .bind(organization_id.0)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row.map(Into::into))
    }

    /// Insert or replace the policy. Returns true when a row was created.
    pub async fn upsert(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        id: Uuid,
        input: &CachePolicyInput,
        actor: UserAccountId,
    ) -> Result<bool, sqlx::Error> {
        let aliases = serde_json::to_value(&input.aliases)
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        sqlx::query_scalar::<_, bool>(
            "INSERT INTO gateway.organization_cache_policy
                 (organization_id, id, enabled, embedding_alias, aliases, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (organization_id) DO UPDATE
             SET enabled = EXCLUDED.enabled,
                 embedding_alias = EXCLUDED.embedding_alias,
                 aliases = EXCLUDED.aliases,
                 updated_by = EXCLUDED.updated_by,
                 updated_at = CURRENT_TIMESTAMP
             RETURNING (xmax = 0)",
        )
        .bind(organization_id.0)
        .bind(id)
        .bind(input.enabled)
        .bind(input.embedding_alias.as_deref())
        .bind(aliases)
        .bind(actor.0)
        .fetch_one(&mut *conn)
        .await
    }

    /// Ends the organization's live entries (`aliases`' only, when given),
    /// clearing their answers. Returns how many ended.
    pub async fn invalidate(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        aliases: Option<&[String]>,
        reason: DeletedReason,
        actor: Option<UserAccountId>,
    ) -> Result<u64, sqlx::Error> {
        // Waits for writes in flight, so the update below sees them; a write
        // that starts later waits for this transaction and then reads the
        // policy it committed.
        sqlx::query(AssertSqlSafe(format!(
            "SELECT pg_advisory_xact_lock({WRITE_LOCK})"
        )))
        .bind(organization_id.0)
        .execute(&mut *conn)
        .await?;
        let result = sqlx::query(AssertSqlSafe(format!(
            "UPDATE gateway.semantic_cache_entry
             SET deleted_at = CURRENT_TIMESTAMP, deleted_reason = $3, deleted_by = $4, {CLEAR}
             WHERE organization_id = $1 AND deleted_at IS NULL
               AND ($2::text[] IS NULL OR alias = ANY($2))"
        )))
        .bind(organization_id.0)
        .bind(aliases)
        .bind(reason.as_str())
        .bind(actor.map(|actor| actor.0))
        .execute(&mut *conn)
        .await?;
        Ok(result.rows_affected())
    }

    /// Ends the live entries of one end user's partition (D-046), clearing
    /// their answers, in the transaction that revokes the user. Holds the
    /// write lock exclusively, as [`Self::invalidate`] does: a write in
    /// flight commits first and is ended here, and a later one sees the
    /// revocation and skips (see [`Self::insert`]). Returns how many ended.
    pub async fn end_partition(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        partition: &str,
        actor: Option<UserAccountId>,
    ) -> Result<u64, sqlx::Error> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT pg_advisory_xact_lock({WRITE_LOCK})"
        )))
        .bind(organization_id.0)
        .execute(&mut *conn)
        .await?;
        let result = sqlx::query(AssertSqlSafe(format!(
            "UPDATE gateway.semantic_cache_entry
             SET deleted_at = CURRENT_TIMESTAMP, deleted_reason = $3, deleted_by = $4, {CLEAR}
             WHERE organization_id = $1 AND partition = $2 AND deleted_at IS NULL"
        )))
        .bind(organization_id.0)
        .bind(partition)
        .bind(DeletedReason::EndUserRevoked.as_str())
        .bind(actor.map(|actor| actor.0))
        .execute(&mut *conn)
        .await?;
        Ok(result.rows_affected())
    }

    /// Marks one entry wrong. `None` when the organization has no such
    /// entry; `Some(false)` when it had already ended.
    pub async fn mark_wrong(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        entry_id: Uuid,
        actor: UserAccountId,
    ) -> Result<Option<bool>, sqlx::Error> {
        let live: Option<bool> = sqlx::query_scalar(
            "SELECT deleted_at IS NULL FROM gateway.semantic_cache_entry
             WHERE organization_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(organization_id.0)
        .bind(entry_id)
        .fetch_optional(&mut *conn)
        .await?;
        match live {
            None => Ok(None),
            Some(false) => Ok(Some(false)),
            Some(true) => {
                sqlx::query(AssertSqlSafe(format!(
                    "UPDATE gateway.semantic_cache_entry
                     SET deleted_at = CURRENT_TIMESTAMP, deleted_reason = 'marked_wrong',
                         deleted_by = $3, {CLEAR}
                     WHERE organization_id = $1 AND id = $2 AND deleted_at IS NULL"
                )))
                .bind(organization_id.0)
                .bind(entry_id)
                .bind(actor.0)
                .execute(&mut *conn)
                .await?;
                Ok(Some(true))
            }
        }
    }

    /// The newest live, unexpired entry with `exact_key`.
    pub async fn find_exact(
        &self,
        organization_id: OrganizationId,
        alias: &str,
        partition: &str,
        exact_key: &[u8; 32],
    ) -> Result<Option<SealedEntry>, sqlx::Error> {
        sqlx::query_as::<_, SealedEntry>(
            "SELECT id, sealed_content, key_id, sealed_key
             FROM gateway.semantic_cache_entry
             WHERE organization_id = $1 AND alias = $2 AND partition = $3 AND exact_key = $4
               AND deleted_at IS NULL AND expires_at > CURRENT_TIMESTAMP
             ORDER BY created_at DESC, id DESC
             LIMIT 1",
        )
        .bind(organization_id.0)
        .bind(alias)
        .bind(partition)
        .bind(exact_key.as_slice())
        .fetch_optional(&self.pool)
        .await
    }

    /// The newest live, unexpired entries of `prefix_key` embedded by
    /// `embedding_alias`, at most `limit`.
    pub async fn candidates(
        &self,
        organization_id: OrganizationId,
        alias: &str,
        partition: &str,
        prefix_key: &[u8; 32],
        embedding_alias: &str,
        limit: i64,
    ) -> Result<Vec<Candidate>, sqlx::Error> {
        sqlx::query_as::<_, Candidate>(
            "SELECT id, embedding
             FROM gateway.semantic_cache_entry
             WHERE organization_id = $1 AND alias = $2 AND partition = $3 AND prefix_key = $4
               AND embedding_alias = $5 AND embedding IS NOT NULL
               AND deleted_at IS NULL AND expires_at > CURRENT_TIMESTAMP
             ORDER BY created_at DESC, id DESC
             LIMIT $6",
        )
        .bind(organization_id.0)
        .bind(alias)
        .bind(partition)
        .bind(prefix_key.as_slice())
        .bind(embedding_alias)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    /// A live, unexpired entry's sealed answer.
    pub async fn sealed(
        &self,
        organization_id: OrganizationId,
        entry_id: Uuid,
    ) -> Result<Option<SealedEntry>, sqlx::Error> {
        sqlx::query_as::<_, SealedEntry>(
            "SELECT id, sealed_content, key_id, sealed_key
             FROM gateway.semantic_cache_entry
             WHERE organization_id = $1 AND id = $2
               AND deleted_at IS NULL AND expires_at > CURRENT_TIMESTAMP",
        )
        .bind(organization_id.0)
        .bind(entry_id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Writes `entry`, live until its TTL passes by the database's clock,
    /// only while the organization's policy still caches its alias.
    /// Returns false when it did not. The write holds the organization's
    /// write lock shared, and reads the policy in a statement after taking
    /// it, so a change that turns the alias off (holding the lock
    /// exclusively to end entries) either waits for this write and then ends
    /// it, or commits first and this write sees it: no entry outlives the
    /// change that ended its alias. An advisory lock, not `FOR SHARE`,
    /// because the data plane role may not lock the policy row. The
    /// organization row's key-share lock, which the insert needs for its
    /// foreign key, is taken before it, as the exclusive holders take theirs,
    /// so the two never wait on each other.
    ///
    /// An end-user-scoped entry is not written once its end user is revoked
    /// (D-046): a request admitted before the revocation can finish after it,
    /// and its answer must not be kept. The revocation takes the same lock
    /// exclusively, so it either waits for this write and ends the entry, or
    /// commits first and this statement sees `revoked_at`.
    pub async fn insert(&self, entry: &NewEntry) -> Result<bool, sqlx::Error> {
        let (embedding_alias, embedding) = match &entry.embedding {
            Some((alias, vector)) => (Some(alias.as_str()), Some(vector.as_slice())),
            None => (None, None),
        };
        let mut transaction = self.pool.begin().await?;
        // The organization row first, then the write lock shared: the order
        // of the admin writes that end entries, which lock the row before
        // taking the write lock exclusively (0184).
        sqlx::query("SELECT gateway.lock_semantic_cache_write($1)")
            .bind(entry.organization_id.0)
            .execute(&mut *transaction)
            .await?;
        let inserted = sqlx::query(
            "INSERT INTO gateway.semantic_cache_entry
                 (id, organization_id, alias, release_id, partition, exact_key, prefix_key,
                  embedding_alias, embedding, sealed_content, key_id, sealed_key,
                  content_bytes, service_account_id, source_request_id, expires_at)
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15,
                    CURRENT_TIMESTAMP + make_interval(secs => $16)
             WHERE EXISTS (
                 SELECT 1 FROM gateway.organization_cache_policy p
                 WHERE p.organization_id = $2 AND p.enabled
                   AND p.aliases @> jsonb_build_array(jsonb_build_object('alias', $3::text)))
               AND ($17::text IS NULL OR NOT EXISTS (
                 SELECT 1 FROM gateway.end_user u
                 WHERE u.service_account_id = $14 AND u.external_id = $17
                   AND u.revoked_at IS NOT NULL))",
        )
        .bind(entry.id)
        .bind(entry.organization_id.0)
        .bind(&entry.alias)
        .bind(entry.release_id)
        .bind(&entry.partition)
        .bind(entry.exact_key.as_slice())
        .bind(entry.prefix_key.as_slice())
        .bind(embedding_alias)
        .bind(embedding)
        .bind(&entry.sealed_content)
        .bind(&entry.key_id)
        .bind(&entry.sealed_key)
        .bind(i32::try_from(entry.content_bytes).unwrap_or(i32::MAX))
        .bind(entry.service_account_id)
        .bind(entry.source_request_id)
        .bind(f64::from(entry.ttl_seconds))
        .bind(entry.end_user.as_deref())
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(inserted.rows_affected() == 1)
    }

    /// Records a hit in the transaction that settles it, and counts it on
    /// its entry.
    pub async fn record_hit(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        reservation_id: Uuid,
        trace_id: Uuid,
        hit: &CacheHitRecord,
    ) -> Result<(), sqlx::Error> {
        let tokens = |value: Option<u64>| value.and_then(|value| i64::try_from(value).ok());
        let inserted = sqlx::query(
            "INSERT INTO gateway.semantic_cache_hit
                 (trace_id, organization_id, reservation_id, entry_id, match, similarity,
                  original_input_tokens, original_output_tokens)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (trace_id) DO NOTHING",
        )
        .bind(trace_id)
        .bind(organization_id.0)
        .bind(reservation_id)
        .bind(hit.entry_id)
        .bind(hit.matched.as_str())
        .bind(hit.similarity)
        .bind(tokens(hit.original_usage.input_tokens))
        .bind(tokens(hit.original_usage.output_tokens))
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if inserted > 0 {
            sqlx::query(
                "UPDATE gateway.semantic_cache_entry
                 SET hits = hits + 1, last_hit_at = CURRENT_TIMESTAMP
                 WHERE organization_id = $1 AND id = $2",
            )
            .bind(organization_id.0)
            .bind(hit.entry_id)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }

    /// The organization's entries, newest first, never their content.
    pub async fn list(
        &self,
        organization_id: OrganizationId,
        filter: &EntryFilter,
    ) -> Result<Vec<CacheEntryView>, sqlx::Error> {
        let rows = sqlx::query_as::<_, EntryRow>(
            "SELECT id, alias, release_id, partition, service_account_id,
                    embedding IS NOT NULL AS semantic, content_bytes, source_request_id, hits,
                    last_hit_at, created_at, expires_at, deleted_at, deleted_reason
             FROM gateway.semantic_cache_entry
             WHERE organization_id = $1
               AND ($2::text IS NULL OR alias = $2)
               AND ($3 OR deleted_at IS NULL)
               AND ($4::uuid IS NULL OR (created_at, id) < (
                   SELECT b.created_at, b.id FROM gateway.semantic_cache_entry b
                   WHERE b.organization_id = $1 AND b.id = $4))
             ORDER BY created_at DESC, id DESC
             LIMIT $5",
        )
        .bind(organization_id.0)
        .bind(filter.alias.as_deref())
        .bind(filter.include_deleted)
        .bind(filter.before)
        .bind(filter.limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Per alias with live entries: how many, and the hits they served.
    /// Only live entries, which their TTL bounds: ended ones are kept for
    /// good, so counting them would grow without end.
    pub async fn summary(
        &self,
        organization_id: OrganizationId,
    ) -> Result<Vec<AliasSummary>, sqlx::Error> {
        sqlx::query_as::<_, AliasSummary>(
            "SELECT alias, count(*)::bigint AS live_entries,
                    COALESCE(sum(hits), 0)::bigint AS hits
             FROM gateway.semantic_cache_entry
             WHERE organization_id = $1 AND deleted_at IS NULL
               AND expires_at > CURRENT_TIMESTAMP
             GROUP BY alias
             ORDER BY alias",
        )
        .bind(organization_id.0)
        .fetch_all(&self.pool)
        .await
    }

    /// Ends up to `limit` entries past their TTL, clearing their answers.
    /// Returns how many ended; the worker repeats while a batch fills.
    pub async fn expire(&self, limit: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "UPDATE gateway.semantic_cache_entry
             SET deleted_at = CURRENT_TIMESTAMP, deleted_reason = 'expired', {CLEAR}
             WHERE id IN (
                 SELECT id FROM gateway.semantic_cache_entry
                 WHERE deleted_at IS NULL AND expires_at <= CURRENT_TIMESTAMP
                 ORDER BY expires_at
                 LIMIT $1
                 FOR UPDATE SKIP LOCKED)"
        )))
        .bind(limit)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}
