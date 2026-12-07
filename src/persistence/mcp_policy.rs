//! An MCP server's policy, its calls' admission under the policy's limits,
//! the calls list, and the worker's sweep (Phase 15 M2, D-044; migration
//! 0177).
//!
//! The policy row is written by the control plane's admin API and read by
//! data planes. A call's record is written when it is admitted (in flight)
//! or refused, and finished once; the worker finishes calls a process never
//! finished and ends idle sessions. Nothing here is deleted: removing a
//! policy marks it deleted.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use super::mcp::{CallOutcome, CallRecord, McpStore, SessionEnd};
use crate::domain::{
    identity::{OrganizationId, UserAccountId},
    mcp_policy::{
        CallLimit, CallLimitBreach, CallLimitKind, McpAccess, McpLimits, McpPolicyError,
        McpPolicyInput, McpPolicyView, McpPrices, McpServerPolicy,
    },
};

#[derive(FromRow)]
struct PolicyRow {
    server: String,
    access: Option<serde_json::Value>,
    limits: serde_json::Value,
    prices: Option<serde_json::Value>,
    version: Option<i64>,
    updated_at: DateTime<Utc>,
}

impl PolicyRow {
    /// The stored documents, which the admin API validated before writing,
    /// and whether any no longer reads (a hand edit). Unreadable access
    /// reads as nobody's; unreadable limits or prices read as none here,
    /// and the gateway refuses every call while they do (fails closed).
    fn view(self) -> (McpPolicyView, bool) {
        let mut unreadable = false;
        let access = self.access.map(|value| {
            serde_json::from_value::<McpAccess>(value).unwrap_or_else(|_| {
                unreadable = true;
                McpAccess::default()
            })
        });
        let limits = serde_json::from_value::<McpLimits>(self.limits).unwrap_or_else(|_| {
            unreadable = true;
            McpLimits::default()
        });
        let prices = self.prices.and_then(|value| {
            serde_json::from_value::<McpPrices>(value)
                .inspect_err(|_| unreadable = true)
                .ok()
        });
        let view = McpPolicyView {
            server: self.server,
            access,
            limits,
            prices,
            version: self
                .version
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or(1),
            updated_at: Some(self.updated_at),
        };
        (view, unreadable)
    }
}

const POLICY_SELECT: &str = "SELECT p.server, p.access, p.limits, p.prices, v.version, p.updated_at
    FROM gateway.mcp_server_policy p
    LEFT JOIN gateway.admin_resource_version v
      ON v.organization_id = p.organization_id
     AND v.resource_type = 'mcp_server' AND v.resource_id = p.id
    WHERE p.organization_id = $1 AND p.server = $2 AND p.deleted_at IS NULL";

/// What became of an admitted call: its charge and trace.
#[derive(Clone, Debug)]
pub struct CallFinish {
    pub outcome: CallOutcome,
    pub latency_ms: i64,
    pub error_code: Option<String>,
    pub trace_id: Option<Uuid>,
    /// What the call cost, in minor units of `currency`; `None` when it
    /// was never reserved, or is not settled yet.
    pub charge: Option<(i64, String)>,
    /// Whether the call is charged as sent. `false` clears the record's
    /// `sent_at`: the call was marked sent but its connection never opened,
    /// or the server refused it, so it costs nothing, and the worker
    /// releases its reservation if the gateway cannot.
    pub sent: bool,
}

/// One recorded call, as the admin API lists it.
#[derive(Clone, Debug, FromRow, Serialize)]
pub struct CallView {
    pub id: Uuid,
    pub server: String,
    pub tool: String,
    /// `ok`, `tool_error`, `refused`, `upstream_failure` or `timeout`;
    /// `in_flight` while the call has not ended.
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    pub service_account_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    pub request_id: String,
    pub started_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<i64>,
    /// The call's trace (D-017), when it was reserved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_minor: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

/// The calls list's filters, each optional.
#[derive(Clone, Debug, Default)]
pub struct CallQuery {
    pub server: Option<String>,
    pub tool: Option<String>,
    /// An outcome, or `in_flight`.
    pub outcome: Option<String>,
    pub service_account_id: Option<Uuid>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
}

impl CallQuery {
    /// The filters in one canonical string, which a page token is bound to.
    pub fn normalized(&self) -> String {
        format!(
            "server={};tool={};outcome={};sa={};from={};to={}",
            self.server.as_deref().unwrap_or_default(),
            self.tool.as_deref().unwrap_or_default(),
            self.outcome.as_deref().unwrap_or_default(),
            self.service_account_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            self.from.map(|at| at.to_rfc3339()).unwrap_or_default(),
            self.to.map(|at| at.to_rfc3339()).unwrap_or_default(),
        )
    }
}

/// The outcomes a calls list may filter on.
pub const CALL_OUTCOMES: [&str; 6] = [
    "ok",
    "tool_error",
    "refused",
    "upstream_failure",
    "timeout",
    "in_flight",
];

impl McpStore {
    /// The policy in force on server `server`: none set (or removed) is
    /// open, unlimited and unpriced.
    pub async fn server_policy(
        &self,
        organization_id: OrganizationId,
        server: &str,
    ) -> Result<McpServerPolicy, sqlx::Error> {
        // Data planes read the policy row alone: its admin version is the
        // control plane's.
        let row = sqlx::query_as::<_, PolicyRow>(
            "SELECT server, access, limits, prices, NULL::BIGINT AS version, updated_at
             FROM gateway.mcp_server_policy
             WHERE organization_id = $1 AND server = $2 AND deleted_at IS NULL",
        )
        .bind(organization_id.0)
        .bind(server)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map_or_else(McpServerPolicy::default, |row| {
            let price_version = format!("mcp-policy:{}", row.updated_at.timestamp_micros());
            let (view, unreadable) = row.view();
            if unreadable {
                tracing::error!(
                    server,
                    "an MCP server's stored policy does not read; its calls are refused"
                );
            }
            McpServerPolicy {
                access: view.access,
                limits: view.limits,
                prices: view.prices,
                price_version,
                unreadable,
            }
        }))
    }

    /// The policy on server `server` as the admin API shows it.
    pub async fn policy_view(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        server: &str,
    ) -> Result<Option<McpPolicyView>, sqlx::Error> {
        let row = sqlx::query_as::<_, PolicyRow>(POLICY_SELECT)
            .bind(organization_id.0)
            .bind(server)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row.map(|row| row.view().0))
    }

    /// The version a removed policy left, if the server had one.
    pub async fn removed_policy_version(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        server: &str,
    ) -> Result<Option<u64>, sqlx::Error> {
        let version: Option<i64> = sqlx::query_scalar(
            "SELECT v.version FROM gateway.mcp_server_policy p
             JOIN gateway.admin_resource_version v
               ON v.organization_id = p.organization_id
              AND v.resource_type = 'mcp_server' AND v.resource_id = p.id
             WHERE p.organization_id = $1 AND p.server = $2 AND p.deleted_at IS NOT NULL",
        )
        .bind(organization_id.0)
        .bind(server)
        .fetch_optional(&mut *conn)
        .await?;
        Ok(version.and_then(|version| u64::try_from(version).ok()))
    }

    /// Whether every service account and team the policy names is the
    /// organization's; each row is locked against deletion until the
    /// caller commits.
    pub async fn check_principals(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        input: &McpPolicyInput,
    ) -> Result<Result<(), McpPolicyError>, sqlx::Error> {
        let Some(access) = &input.access else {
            return Ok(Ok(()));
        };
        let found: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT id FROM gateway.team
             WHERE organization_id = $1 AND id = ANY($2) FOR KEY SHARE) t",
        )
        .bind(organization_id.0)
        .bind(&access.team_ids)
        .fetch_one(&mut *conn)
        .await?;
        if usize::try_from(found).ok() != Some(access.team_ids.len()) {
            return Ok(Err(McpPolicyError::UnknownTeam));
        }
        let found: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT id FROM gateway.service_account
             WHERE organization_id = $1 AND id = ANY($2) FOR KEY SHARE) s",
        )
        .bind(organization_id.0)
        .bind(&access.service_account_ids)
        .fetch_one(&mut *conn)
        .await?;
        if usize::try_from(found).ok() != Some(access.service_account_ids.len()) {
            return Ok(Err(McpPolicyError::UnknownServiceAccount));
        }
        Ok(Ok(()))
    }

    /// Writes the policy, replacing one in force or one removed. Returns
    /// whether the server had none in force.
    pub async fn upsert_policy(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        id: Uuid,
        server: &str,
        input: &McpPolicyInput,
        actor: UserAccountId,
    ) -> Result<bool, sqlx::Error> {
        let to_json = |value: serde_json::Result<serde_json::Value>| {
            value.map_err(|error| sqlx::Error::Encode(Box::new(error)))
        };
        let access = input
            .access
            .as_ref()
            .map(|access| to_json(serde_json::to_value(access)))
            .transpose()?;
        let limits = to_json(serde_json::to_value(&input.limits))?;
        let prices = input
            .prices
            .as_ref()
            .map(|prices| to_json(serde_json::to_value(prices)))
            .transpose()?;
        // Read the row first, in its own statement: a CTE that reads the row
        // the same statement's upsert changes sees nothing (Postgres skips rows
        // the current command changed), which made every replace look created.
        let active: Option<bool> = sqlx::query_scalar(
            "SELECT deleted_at IS NULL FROM gateway.mcp_server_policy
              WHERE organization_id = $1 AND server = $2 FOR UPDATE",
        )
        .bind(organization_id.0)
        .bind(server)
        .fetch_optional(&mut *conn)
        .await?;
        sqlx::query(
            "INSERT INTO gateway.mcp_server_policy
               (id, organization_id, server, access, limits, prices, created_by, updated_by)
             VALUES ($2, $1, $3, $4, $5, $6, $7, $7)
             ON CONFLICT (organization_id, server) DO UPDATE
                SET access = EXCLUDED.access,
                    limits = EXCLUDED.limits,
                    prices = EXCLUDED.prices,
                    updated_by = EXCLUDED.updated_by,
                    updated_at = CURRENT_TIMESTAMP,
                    deleted_at = NULL",
        )
        .bind(organization_id.0)
        .bind(id)
        .bind(server)
        .bind(access)
        .bind(limits)
        .bind(prices)
        .bind(actor.0)
        .execute(&mut *conn)
        .await?;
        let created = active != Some(true);
        Ok(created)
    }

    /// Marks the server's policy deleted, so the server is open, unlimited
    /// and unpriced again. Returns whether one was in force.
    pub async fn remove_policy(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        server: &str,
        actor: UserAccountId,
    ) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(
            "UPDATE gateway.mcp_server_policy
             SET deleted_at = CURRENT_TIMESTAMP, updated_at = CURRENT_TIMESTAMP, updated_by = $3
             WHERE organization_id = $1 AND server = $2 AND deleted_at IS NULL",
        )
        .bind(organization_id.0)
        .bind(server)
        .bind(actor.0)
        .execute(&mut *conn)
        .await?
        .rows_affected()
            == 1)
    }

    /// Admits a call under `limit` (its tool's limits, if any), writing its
    /// record in flight; one over a limit is written refused instead, with
    /// the limit's reason, and never sent. One service account's calls of
    /// one tool are admitted one at a time. Calls refused are not counted;
    /// a call in flight longer than `stale` (the call timeout and a grace)
    /// is taken as abandoned and not counted in flight. Every time is the
    /// database's, so replicas' clocks do not matter.
    pub async fn admit_call(
        &self,
        id: Uuid,
        record: &CallRecord,
        limit: Option<CallLimit>,
        stale: Duration,
    ) -> Result<Result<(), CallLimitBreach>, sqlx::Error> {
        let mut tx = self.pool().begin().await?;
        if let Some(limit) = limit {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(format!(
                    "mcp-call-limit:{}:{}:{}:{}",
                    record.organization_id.0, record.service_account_id, record.server, record.tool
                ))
                .execute(&mut *tx)
                .await?;
            // Started in the last minute and not refused; in flight and not
            // stale; and, when the minute is full, how long until the call
            // that took its last place leaves it.
            let (recent, in_flight, wait_ms): (i64, i64, Option<f64>) = sqlx::query_as(
                "WITH now AS (SELECT clock_timestamp() AS at),
                 calls AS (
                     SELECT c.started_at, c.outcome
                     FROM gateway.mcp_tool_call c, now
                     WHERE c.organization_id = $1 AND c.service_account_id = $2
                       AND c.server = $3 AND c.tool = $4
                       AND c.started_at > now.at - GREATEST(interval '60 seconds', $5::FLOAT8 * interval '1 millisecond')
                 ),
                 counted AS (
                     SELECT started_at FROM calls, now
                     WHERE started_at > now.at - interval '60 seconds'
                       AND (outcome IS NULL OR outcome <> 'refused')
                 )
                 SELECT
                     (SELECT count(*) FROM counted),
                     (SELECT count(*) FROM calls, now
                      WHERE outcome IS NULL AND started_at > now.at - $5::FLOAT8 * interval '1 millisecond'),
                     (SELECT EXTRACT(EPOCH FROM (started_at + interval '60 seconds' - now.at)) * 1000
                      FROM counted, now
                      ORDER BY started_at ASC
                      OFFSET GREATEST(0, (SELECT count(*) FROM counted) - $6) LIMIT 1)::FLOAT8",
            )
            .bind(record.organization_id.0)
            .bind(record.service_account_id)
            .bind(&record.server)
            .bind(&record.tool)
            .bind(i64::try_from(stale.as_millis()).unwrap_or(i64::MAX))
            .bind(i64::from(limit.calls_per_minute.unwrap_or(u32::MAX)))
            .fetch_one(&mut *tx)
            .await?;
            let mut breach = None;
            if let Some(max) = limit.max_concurrent
                && in_flight >= i64::from(max)
            {
                // No call's end can be foreseen: try again in a second.
                breach = Some(CallLimitBreach {
                    kind: CallLimitKind::Concurrency,
                    retry_after_seconds: 1,
                });
            }
            if breach.is_none()
                && let Some(max) = limit.calls_per_minute
                && recent >= i64::from(max)
            {
                breach = Some(CallLimitBreach {
                    kind: CallLimitKind::CallsPerMinute,
                    retry_after_seconds: retry_after(wait_ms),
                });
            }
            if let Some(breach) = breach {
                let refused = CallRecord {
                    outcome: CallOutcome::Refused,
                    latency_ms: 0,
                    error_code: Some(breach_reason(breach.kind).to_owned()),
                    ..record.clone()
                };
                insert_call(&mut tx, id, &refused, true).await?;
                tx.commit().await?;
                return Ok(Err(breach));
            }
        }
        insert_call(&mut tx, id, record, false).await?;
        tx.commit().await?;
        Ok(Ok(()))
    }

    /// Records that an admitted call is about to be sent to its server.
    /// `false` when it is no longer in flight (the worker took it as
    /// abandoned): it must not be sent.
    pub async fn mark_sent(&self, id: Uuid) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(
            "UPDATE gateway.mcp_tool_call SET sent_at = clock_timestamp()
             WHERE id = $1 AND outcome IS NULL AND sent_at IS NULL",
        )
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected()
            == 1)
    }

    /// Finishes a call admitted in flight, once; or one the worker took as
    /// abandoned while it was still running, which then reads as it really
    /// ended. `false` when neither matched (the caller logs it).
    pub async fn finish_call(&self, id: Uuid, finish: &CallFinish) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(
            "UPDATE gateway.mcp_tool_call
             SET outcome = $2, latency_ms = $3, error_code = $4, trace_id = $5,
                 amount_minor = COALESCE(amount_minor, $6),
                 currency = CASE WHEN amount_minor IS NULL THEN $7 ELSE currency END,
                 sent_at = CASE WHEN $8 THEN sent_at END
             WHERE id = $1
               AND (outcome IS NULL
                    OR (outcome = 'upstream_failure' AND error_code = 'abandoned'
                        AND $4 IS DISTINCT FROM 'abandoned'))",
        )
        .bind(id)
        .bind(finish.outcome.as_str())
        .bind(finish.latency_ms)
        .bind(&finish.error_code)
        .bind(finish.trace_id)
        .bind(finish.charge.as_ref().map(|(amount, _)| *amount))
        .bind(
            finish
                .charge
                .as_ref()
                .map(|(_, currency)| currency.as_str()),
        )
        .bind(finish.sent)
        .execute(self.pool())
        .await?
        .rows_affected()
            == 1)
    }

    /// Writes what an ended call cost, once its reservation was finalized.
    /// `false` when it already has a charge or has not ended.
    pub async fn charge_call(
        &self,
        id: Uuid,
        amount_minor: i64,
        currency: &str,
    ) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(
            "UPDATE gateway.mcp_tool_call SET amount_minor = $2, currency = $3
             WHERE id = $1 AND outcome IS NOT NULL AND amount_minor IS NULL",
        )
        .bind(id)
        .bind(amount_minor)
        .bind(currency)
        .execute(self.pool())
        .await?
        .rows_affected()
            == 1)
    }

    /// The organization's calls, newest first, `page_size` of them after
    /// `before` (the last of the previous page); and whether there are
    /// more.
    pub async fn list_calls(
        &self,
        organization_id: OrganizationId,
        query: &CallQuery,
        page_size: u32,
        before: Option<(DateTime<Utc>, Uuid)>,
    ) -> Result<(Vec<CallView>, bool), sqlx::Error> {
        let mut sql = QueryBuilder::<Postgres>::new(
            "SELECT id, server, tool, COALESCE(outcome, 'in_flight') AS outcome, error_code,
                    service_account_id, team_id, api_key_id, end_user, session_id, request_id,
                    started_at, latency_ms, trace_id, amount_minor, currency::TEXT AS currency
             FROM gateway.mcp_tool_call WHERE organization_id = ",
        );
        sql.push_bind(organization_id.0);
        if let Some(server) = &query.server {
            sql.push(" AND server = ").push_bind(server.clone());
        }
        if let Some(tool) = &query.tool {
            sql.push(" AND tool = ").push_bind(tool.clone());
        }
        match query.outcome.as_deref() {
            None => {}
            Some("in_flight") => {
                sql.push(" AND outcome IS NULL");
            }
            Some(outcome) => {
                sql.push(" AND outcome = ").push_bind(outcome.to_owned());
            }
        }
        if let Some(account) = query.service_account_id {
            sql.push(" AND service_account_id = ").push_bind(account);
        }
        if let Some(from) = query.from {
            sql.push(" AND started_at >= ").push_bind(from);
        }
        if let Some(to) = query.to {
            sql.push(" AND started_at < ").push_bind(to);
        }
        if let Some((at, id)) = before {
            sql.push(" AND (started_at, id) < (")
                .push_bind(at)
                .push(", ")
                .push_bind(id)
                .push(")");
        }
        sql.push(" ORDER BY started_at DESC, id DESC LIMIT ")
            .push_bind(i64::from(page_size) + 1);
        let mut items = sql
            .build_query_as::<CallView>()
            .fetch_all(self.pool())
            .await?;
        let more = items.len() > page_size as usize;
        items.truncate(page_size as usize);
        Ok((items, more))
    }

    /// The worker's sweep: ends sessions idle longer than `idle` (as
    /// `expired`), and finishes calls in flight longer than `stale` (their
    /// process stopped before it finished them) as upstream failures,
    /// `abandoned`, by the database's clock. A reservation of an abandoned
    /// call that was sent is recovered as every expired reservation is;
    /// one never sent is released by the caller of
    /// [`Self::unsent_reservations`].
    /// Returns how many sessions and calls it ended.
    pub async fn sweep(&self, idle: Duration, stale: Duration) -> Result<(u64, u64), sqlx::Error> {
        let millis = |duration: Duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        let sessions = sqlx::query(
            "UPDATE gateway.mcp_session
             SET ended_at = CURRENT_TIMESTAMP, end_reason = $2
             WHERE ended_at IS NULL
               AND last_used_at < clock_timestamp() - $1::FLOAT8 * interval '1 millisecond'",
        )
        .bind(millis(idle))
        .bind(SessionEnd::Expired.as_str())
        .execute(self.pool())
        .await?
        .rows_affected();
        let calls = sqlx::query(
            "UPDATE gateway.mcp_tool_call
             SET outcome = 'upstream_failure', error_code = 'abandoned',
                 latency_ms = GREATEST(0, (EXTRACT(EPOCH FROM (clock_timestamp() - started_at)) * 1000)::BIGINT)
             WHERE outcome IS NULL
               AND started_at < clock_timestamp() - $1::FLOAT8 * interval '1 millisecond'",
        )
        .bind(millis(stale))
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok((sessions, calls))
    }

    /// Calls that ended without being sent (no `sent_at`) whose
    /// reservation is still held, claimed or made unknown by expiry: the
    /// gateway could not release it (the client left while it was being
    /// reserved, the release failed, or the process stopped). Each as
    /// (organization, reservation), at most `limit`, oldest first. Found
    /// from the reservations not final, which are few, by the call id their
    /// idempotency key names.
    pub async fn unsent_reservations(&self, limit: i64) -> Result<Vec<(Uuid, Uuid)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT r.organization_id, r.id
             FROM gateway.accounting_reservation r
             JOIN gateway.mcp_tool_call c
               -- By the call's key, from the reservation's: the held
               -- reservations are few (found by state), the call history
               -- large. CASE keeps the cast to keys of the right form.
               ON c.id = CASE
                     WHEN r.idempotency_key ~ '^mcp-call:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                     THEN substr(r.idempotency_key, 10)::uuid
                   END
              AND c.organization_id = r.organization_id
             WHERE r.state IN ('claimed', 'unknown') AND r.calls = 1
               AND c.outcome IS NOT NULL AND c.sent_at IS NULL
             ORDER BY r.expires_at, r.id
             LIMIT $1",
        )
        .bind(limit)
        .fetch_all(self.pool())
        .await
    }
}

/// Whole seconds until a place in the minute frees, 1 to 60.
fn retry_after(wait_ms: Option<f64>) -> u32 {
    let Some(wait_ms) = wait_ms.filter(|ms| ms.is_finite()) else {
        return 60;
    };
    // Rounded up, within the minute.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seconds = (wait_ms / 1000.0).ceil().clamp(1.0, 60.0) as u32;
    seconds
}

/// The reason a limit's refusal gives (`data.reason`).
pub fn breach_reason(kind: CallLimitKind) -> &'static str {
    match kind {
        CallLimitKind::CallsPerMinute => "rate_limited",
        CallLimitKind::Concurrency => "concurrency_limited",
    }
}

/// Writes a call's record: in flight, or (`finished`) as it ended, its
/// start the database's clock less its latency.
pub(crate) async fn insert_call(
    conn: &mut PgConnection,
    id: Uuid,
    call: &CallRecord,
    finished: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO gateway.mcp_tool_call
             (id, organization_id, service_account_id, team_id, api_key_id, end_user,
              session_id, server, tool, request_id, started_at, latency_ms, outcome,
              error_code)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                 clock_timestamp() - COALESCE($11, 0)::FLOAT8 * interval '1 millisecond',
                 $11, $12, $13)",
    )
    .bind(id)
    .bind(call.organization_id.0)
    .bind(call.service_account_id)
    .bind(call.team_id)
    .bind(call.api_key_id)
    .bind(&call.end_user)
    .bind(call.session_id)
    .bind(&call.server)
    .bind(&call.tool)
    .bind(&call.request_id)
    .bind(finished.then_some(call.latency_ms))
    .bind(finished.then(|| call.outcome.as_str()))
    .bind(if finished {
        call.error_code.clone()
    } else {
        None
    })
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_retry_hint_rounds_up_within_the_minute() {
        assert_eq!(retry_after(None), 60);
        assert_eq!(retry_after(Some(f64::NAN)), 60);
        assert_eq!(retry_after(Some(-5.0)), 1);
        assert_eq!(retry_after(Some(1.0)), 1);
        assert_eq!(retry_after(Some(1_001.0)), 2);
        assert_eq!(retry_after(Some(59_999.0)), 60);
        assert_eq!(retry_after(Some(600_000.0)), 60);
    }
}
