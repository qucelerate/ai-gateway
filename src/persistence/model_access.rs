//! Model access lists (D-056): which aliases a team, service account, API
//! key or user may call.
//!
//! Key verification reads the lists that apply to a key in the same query
//! that verifies it ([`lists_column`]), so enforcing them costs no extra
//! round trip; the batch worker reads them again before it sends a job
//! ([`ModelAccessStore::for_identity`]).

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgConnection, PgPool, types::Json};
use uuid::Uuid;

use crate::domain::{
    identity::{OrganizationId, UserAccountId},
    model_access::{ModelAccess, ModelAccessScope, ModelAccessView},
};

/// A select-list expression: the aliases of every list that applies to a
/// key, as a JSON array of arrays (NULL where none does), given SQL
/// expressions for the organization, key, service account, team and owner.
pub(crate) fn lists_column(
    organization: &str,
    api_key: &str,
    service_account: &str,
    team: &str,
    owner: &str,
) -> String {
    format!(
        "(SELECT jsonb_agg(ma.aliases) FROM gateway.model_access ma
          WHERE ma.organization_id = {organization}
            AND (ma.api_key_id = {api_key} OR ma.service_account_id = {service_account}
                 OR ma.team_id = {team} OR ma.user_id = {owner}))"
    )
}

/// The access [`lists_column`] read.
pub(crate) fn access(lists: Option<Json<Vec<Vec<String>>>>) -> ModelAccess {
    lists.map_or_else(ModelAccess::unrestricted, |Json(lists)| {
        ModelAccess::from_lists(lists)
    })
}

#[derive(Clone)]
pub struct ModelAccessStore {
    pool: PgPool,
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    scope_kind: String,
    team_id: Option<Uuid>,
    service_account_id: Option<Uuid>,
    api_key_id: Option<Uuid>,
    user_id: Option<Uuid>,
    aliases: Vec<String>,
    version: Option<i64>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    updated_by: Option<Uuid>,
}

impl Row {
    fn view(self) -> ModelAccessView {
        ModelAccessView {
            id: self.id,
            scope_kind: self.scope_kind,
            scope_id: self
                .team_id
                .or(self.service_account_id)
                .or(self.api_key_id)
                .or(self.user_id)
                .unwrap_or_default(),
            aliases: self.aliases,
            version: self
                .version
                .and_then(|version| u64::try_from(version).ok())
                .unwrap_or(1),
            created_at: self.created_at,
            updated_at: self.updated_at,
            updated_by: self.updated_by,
        }
    }
}

const SELECT: &str = "SELECT m.id, m.scope_kind, m.team_id, m.service_account_id, m.api_key_id,
        m.user_id, m.aliases, v.version, m.created_at, m.updated_at, m.updated_by
 FROM gateway.model_access m
 LEFT JOIN gateway.admin_resource_version v
   ON v.organization_id = m.organization_id
  AND v.resource_type = 'model_access' AND v.resource_id = m.id";

impl ModelAccessStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// One page of the organization's lists ordered by id, after the
    /// `after` keyset. The flag reports whether more rows follow.
    pub async fn list(
        &self,
        organization_id: OrganizationId,
        page_size: u32,
        after: Option<Uuid>,
    ) -> Result<(Vec<ModelAccessView>, bool), sqlx::Error> {
        let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "{SELECT} WHERE m.organization_id = $1 AND ($2::uuid IS NULL OR m.id > $2)
             ORDER BY m.id LIMIT $3"
        )))
        .bind(organization_id.0)
        .bind(after)
        .bind(i64::from(page_size) + 1)
        .fetch_all(&self.pool)
        .await?;
        let has_more = rows.len() > page_size as usize;
        Ok((
            rows.into_iter()
                .take(page_size as usize)
                .map(Row::view)
                .collect(),
            has_more,
        ))
    }

    /// One list by its resource id.
    pub async fn get(
        &self,
        organization_id: OrganizationId,
        id: Uuid,
    ) -> Result<Option<ModelAccessView>, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        Self::view(&mut conn, organization_id, id).await
    }

    /// One list on the caller's connection, so a mutation reads what its own
    /// transaction wrote.
    pub async fn view(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        id: Uuid,
    ) -> Result<Option<ModelAccessView>, sqlx::Error> {
        Ok(sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "{SELECT} WHERE m.organization_id = $1 AND m.id = $2"
        )))
        .bind(organization_id.0)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .map(Row::view))
    }

    /// Insert or replace a scope's list. Returns true when a row was created.
    pub async fn upsert(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        id: Uuid,
        scope: ModelAccessScope,
        aliases: &[String],
        actor: UserAccountId,
    ) -> Result<bool, sqlx::Error> {
        let subject = |kind: &str| (scope.kind() == kind).then(|| scope.subject());
        sqlx::query_scalar::<_, bool>(
            "INSERT INTO gateway.model_access
                 (id, organization_id, scope_kind, team_id, service_account_id, api_key_id,
                  user_id, aliases, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (id) DO UPDATE
             SET aliases = EXCLUDED.aliases,
                 updated_by = EXCLUDED.updated_by,
                 updated_at = CURRENT_TIMESTAMP
             RETURNING (xmax = 0)",
        )
        .bind(id)
        .bind(organization_id.0)
        .bind(scope.kind())
        .bind(subject("team"))
        .bind(subject("service-account"))
        .bind(subject("api-key"))
        .bind(subject("user"))
        .bind(aliases)
        .bind(actor.0)
        .fetch_one(&mut *conn)
        .await
    }

    pub async fn delete(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        id: Uuid,
    ) -> Result<bool, sqlx::Error> {
        Ok(
            sqlx::query("DELETE FROM gateway.model_access WHERE organization_id = $1 AND id = $2")
                .bind(organization_id.0)
                .bind(id)
                .execute(&mut *conn)
                .await?
                .rows_affected()
                == 1,
        )
    }

    /// Whether the team, service account, API key or member a list names
    /// belongs to the organization, share-locked so it cannot go before the
    /// list referencing it commits. A revoked key still exists.
    pub async fn scope_exists(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        scope: ModelAccessScope,
    ) -> Result<bool, sqlx::Error> {
        let sql = match scope {
            ModelAccessScope::Team(_) => {
                "SELECT id FROM gateway.team WHERE organization_id = $1 AND id = $2 FOR SHARE"
            }
            ModelAccessScope::ServiceAccount(_) => {
                "SELECT id FROM gateway.service_account
                 WHERE organization_id = $1 AND id = $2 FOR SHARE"
            }
            ModelAccessScope::ApiKey(_) => {
                "SELECT id FROM gateway.api_key WHERE organization_id = $1 AND id = $2 FOR SHARE"
            }
            ModelAccessScope::User(_) => {
                "SELECT user_id FROM gateway.organization_membership
                 WHERE organization_id = $1 AND user_id = $2 FOR SHARE"
            }
        };
        Ok(sqlx::query_scalar::<_, Uuid>(sql)
            .bind(organization_id.0)
            .bind(scope.subject())
            .fetch_optional(&mut *conn)
            .await?
            .is_some())
    }

    /// The access of a service account and, where given, one of its keys, as
    /// the lists stand now: for work admitted earlier and sent later (a
    /// batch job), so narrowing access stops what has not gone out yet.
    pub async fn for_identity(
        pool: &PgPool,
        organization_id: Uuid,
        service_account_id: Uuid,
        api_key_id: Option<Uuid>,
    ) -> Result<ModelAccess, sqlx::Error> {
        let lists =
            sqlx::query_scalar::<_, Option<Json<Vec<Vec<String>>>>>(sqlx::AssertSqlSafe(format!(
                "SELECT {} FROM gateway.service_account sa
                 WHERE sa.organization_id = $1 AND sa.id = $2",
                lists_column(
                    "sa.organization_id",
                    "$3",
                    "sa.id",
                    "sa.team_id",
                    "sa.owner_user_id"
                )
            )))
            .bind(organization_id)
            .bind(service_account_id)
            .bind(api_key_id)
            .fetch_optional(pool)
            .await?
            .flatten();
        Ok(access(lists))
    }
}
