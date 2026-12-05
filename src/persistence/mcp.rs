//! The MCP gateway's rows (D-043, migration 0175): a release's MCP servers,
//! discovery snapshots and approvals, the gateway's sessions, and the record
//! of every tool call.
//!
//! Data planes read servers, snapshots and approvals, and write sessions and
//! call records; snapshots and approvals are written by the control plane's
//! admin API. Nothing here is updated in place except a session's last use,
//! drift and end, and nothing is deleted.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::domain::{
    identity::{OrganizationId, UserAccountId},
    mcp::{McpAuth, SnapshotTool, ToolPolicy, diff},
};

#[derive(Clone)]
pub struct McpStore {
    pool: PgPool,
}

/// An MCP server as a release declares it.
#[derive(Clone, Debug, FromRow)]
pub struct ServerRow {
    pub release_id: Uuid,
    pub name: String,
    pub url: String,
    pub auth: String,
    pub header_name: Option<String>,
    pub credential: Option<String>,
}

impl ServerRow {
    pub fn auth(&self) -> Option<McpAuth> {
        McpAuth::parse(&self.auth)
    }
}

/// A server as the admin API lists it.
#[derive(Clone, Debug, Serialize)]
pub struct ServerView {
    pub name: String,
    pub url: String,
    pub auth: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// When the approval in force for this URL was made; `None` when no
    /// snapshot at this URL is approved, so agents see no tools.
    pub approved_at: Option<DateTime<Utc>>,
}

/// One discovery of a server.
#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub id: Uuid,
    pub server: String,
    pub url: String,
    pub release_id: Uuid,
    pub protocol_version: Option<String>,
    pub server_info: serde_json::Value,
    pub tools: Vec<SnapshotTool>,
    pub tool_count: i32,
    pub digest: String,
    pub discovered_by: Option<Uuid>,
    pub discovered_at: DateTime<Utc>,
}

#[derive(FromRow)]
struct SnapshotRow {
    id: Uuid,
    server: String,
    url: String,
    release_id: Uuid,
    protocol_version: Option<String>,
    server_info: serde_json::Value,
    tools: serde_json::Value,
    tool_count: i32,
    digest: String,
    discovered_by: Option<Uuid>,
    discovered_at: DateTime<Utc>,
}

impl SnapshotRow {
    fn snapshot(self) -> Result<Snapshot, sqlx::Error> {
        Ok(Snapshot {
            tools: serde_json::from_value(self.tools)
                .map_err(|error| sqlx::Error::Decode(Box::new(error)))?,
            id: self.id,
            server: self.server,
            url: self.url,
            release_id: self.release_id,
            protocol_version: self.protocol_version,
            server_info: self.server_info,
            tool_count: self.tool_count,
            digest: self.digest,
            discovered_by: self.discovered_by,
            discovered_at: self.discovered_at,
        })
    }
}

const SNAPSHOT_COLUMNS: &str = "s.id, s.server, s.url, s.release_id, s.protocol_version, \
     s.server_info, s.tools, s.tool_count, s.digest, s.discovered_by, s.discovered_at";

/// A snapshot to store.
pub struct NewSnapshot<'a> {
    pub organization_id: OrganizationId,
    pub server: &'a str,
    pub url: &'a str,
    pub release_id: Uuid,
    pub protocol_version: Option<&'a str>,
    pub server_info: serde_json::Value,
    pub tools: &'a [SnapshotTool],
    pub digest: &'a str,
    pub discovered_by: UserAccountId,
}

/// An approval of a snapshot.
#[derive(Clone, Debug, Serialize)]
pub struct Approval {
    pub id: Uuid,
    pub snapshot_id: Uuid,
    pub approved_by: Option<Uuid>,
    pub approved_at: DateTime<Utc>,
}

/// The approved snapshot in force for a server's URL, with its approval.
#[derive(Clone, Debug, Serialize)]
pub struct ApprovedSnapshot {
    #[serde(flatten)]
    pub snapshot: Snapshot,
    pub approval: Approval,
}

/// One of the gateway's sessions.
#[derive(Clone, Debug, FromRow)]
pub struct SessionRow {
    pub id: Uuid,
    pub organization_id: Uuid,
    pub service_account_id: Uuid,
    pub api_key_id: Uuid,
    pub server: String,
    pub url: String,
    pub upstream_session_id: Option<String>,
    pub drifted_tools: Vec<String>,
    pub last_used_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
}

/// A session to open.
pub struct NewSession<'a> {
    pub id: Uuid,
    pub token_digest: &'a [u8],
    pub organization_id: OrganizationId,
    pub service_account_id: Uuid,
    pub api_key_id: Uuid,
    pub server: &'a str,
    pub url: &'a str,
    pub upstream_session_id: Option<&'a str>,
}

/// Why a session ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionEnd {
    /// The client sent DELETE.
    Deleted,
    /// It sat idle longer than the gateway keeps sessions.
    Expired,
    /// The server no longer knows its session.
    UpstreamEnded,
}

impl SessionEnd {
    fn as_str(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::Expired => "expired",
            Self::UpstreamEnded => "upstream_ended",
        }
    }
}

/// How a tool call ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallOutcome {
    Ok,
    /// The server answered with a tool error (`isError`) or a JSON-RPC
    /// error.
    ToolError,
    /// The gateway refused it; it never reached the server.
    Refused,
    /// The server could not be reached, failed, or answered past the
    /// gateway's bounds.
    UpstreamFailure,
    /// It outlasted the call timeout.
    Timeout,
}

impl CallOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::ToolError => "tool_error",
            Self::Refused => "refused",
            Self::UpstreamFailure => "upstream_failure",
            Self::Timeout => "timeout",
        }
    }
}

/// A tool call to record.
#[derive(Clone, Debug)]
pub struct CallRecord {
    pub organization_id: OrganizationId,
    pub service_account_id: Uuid,
    pub team_id: Option<Uuid>,
    pub api_key_id: Option<Uuid>,
    pub end_user: Option<String>,
    pub session_id: Option<Uuid>,
    pub server: String,
    pub tool: String,
    pub request_id: String,
    pub started_at: DateTime<Utc>,
    pub latency_ms: i64,
    pub outcome: CallOutcome,
    pub error_code: Option<String>,
}

impl McpStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The server `name` of release `release_id`.
    pub async fn server_in_release(
        &self,
        organization_id: OrganizationId,
        release_id: Uuid,
        name: &str,
    ) -> Result<Option<ServerRow>, sqlx::Error> {
        sqlx::query_as::<_, ServerRow>(
            "SELECT release_id, name, url, auth, header_name, credential
             FROM gateway.catalog_mcp_server
             WHERE organization_id = $1 AND release_id = $2 AND name = $3",
        )
        .bind(organization_id.0)
        .bind(release_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await
    }

    /// Every server of release `release_id`, by name.
    pub async fn servers_in_release(
        &self,
        organization_id: OrganizationId,
        release_id: Uuid,
    ) -> Result<Vec<ServerRow>, sqlx::Error> {
        sqlx::query_as::<_, ServerRow>(
            "SELECT release_id, name, url, auth, header_name, credential
             FROM gateway.catalog_mcp_server
             WHERE organization_id = $1 AND release_id = $2
             ORDER BY name",
        )
        .bind(organization_id.0)
        .bind(release_id)
        .fetch_all(&self.pool)
        .await
    }

    /// The organization's active release, as administrators see it. Data
    /// planes serve the release of their configuration version instead.
    pub async fn active_release(
        &self,
        organization_id: OrganizationId,
    ) -> Result<Option<Uuid>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT release_id FROM gateway.catalog_active_release WHERE organization_id = $1",
        )
        .bind(organization_id.0)
        .fetch_optional(&self.pool)
        .await
    }

    /// The active release's servers, each with when its tools were approved
    /// for its URL.
    pub async fn active_servers(
        &self,
        organization_id: OrganizationId,
    ) -> Result<Vec<ServerView>, sqlx::Error> {
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                Option<String>,
                Option<String>,
                Option<DateTime<Utc>>,
            ),
        >(
            "SELECT m.name, m.url, m.auth, m.header_name, m.credential,
                    (SELECT max(a.approved_at) FROM gateway.mcp_tool_approval a
                     JOIN gateway.mcp_tool_snapshot s ON s.id = a.snapshot_id
                     WHERE a.organization_id = m.organization_id AND a.server = m.name
                       AND s.url = m.url)
             FROM gateway.catalog_active_release r
             JOIN gateway.catalog_mcp_server m
               ON m.organization_id = r.organization_id AND m.release_id = r.release_id
             WHERE r.organization_id = $1
             ORDER BY m.name",
        )
        .bind(organization_id.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(name, url, auth, header_name, credential, approved_at)| ServerView {
                    name,
                    url,
                    auth,
                    header_name,
                    credential,
                    approved_at,
                },
            )
            .collect())
    }

    pub async fn insert_snapshot(
        conn: &mut PgConnection,
        snapshot: &NewSnapshot<'_>,
    ) -> Result<Uuid, sqlx::Error> {
        let id = Uuid::new_v4();
        let tools = serde_json::to_value(snapshot.tools)
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        sqlx::query(
            "INSERT INTO gateway.mcp_tool_snapshot
                 (id, organization_id, server, url, release_id, protocol_version, server_info,
                  tools, tool_count, digest, discovered_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(id)
        .bind(snapshot.organization_id.0)
        .bind(snapshot.server)
        .bind(snapshot.url)
        .bind(snapshot.release_id)
        .bind(snapshot.protocol_version)
        .bind(&snapshot.server_info)
        .bind(tools)
        .bind(i32::try_from(snapshot.tools.len()).unwrap_or(i32::MAX))
        .bind(snapshot.digest)
        .bind(snapshot.discovered_by.0)
        .execute(&mut *conn)
        .await?;
        Ok(id)
    }

    /// A snapshot of the server, by id.
    pub async fn snapshot(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        server: &str,
        id: Uuid,
    ) -> Result<Option<Snapshot>, sqlx::Error> {
        sqlx::query_as::<_, SnapshotRow>(&format!(
            "SELECT {SNAPSHOT_COLUMNS} FROM gateway.mcp_tool_snapshot s
             WHERE s.organization_id = $1 AND s.server = $2 AND s.id = $3"
        ))
        .bind(organization_id.0)
        .bind(server)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .map(SnapshotRow::snapshot)
        .transpose()
    }

    /// The server's latest snapshot at `url`.
    pub async fn latest_snapshot(
        &self,
        organization_id: OrganizationId,
        server: &str,
        url: &str,
    ) -> Result<Option<Snapshot>, sqlx::Error> {
        sqlx::query_as::<_, SnapshotRow>(&format!(
            "SELECT {SNAPSHOT_COLUMNS} FROM gateway.mcp_tool_snapshot s
             WHERE s.organization_id = $1 AND s.server = $2 AND s.url = $3
             ORDER BY s.discovered_at DESC, s.id DESC LIMIT 1"
        ))
        .bind(organization_id.0)
        .bind(server)
        .bind(url)
        .fetch_optional(&self.pool)
        .await?
        .map(SnapshotRow::snapshot)
        .transpose()
    }

    /// The approval in force for the server at `url`: the latest one of a
    /// snapshot discovered there.
    pub async fn approved_snapshot(
        &self,
        organization_id: OrganizationId,
        server: &str,
        url: &str,
    ) -> Result<Option<ApprovedSnapshot>, sqlx::Error> {
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            snapshot: SnapshotRow,
            approval_id: Uuid,
            approved_by: Option<Uuid>,
            approved_at: DateTime<Utc>,
        }
        let row = sqlx::query_as::<_, Row>(&format!(
            "SELECT {SNAPSHOT_COLUMNS}, a.id AS approval_id, a.approved_by, a.approved_at
             FROM gateway.mcp_tool_approval a
             JOIN gateway.mcp_tool_snapshot s ON s.id = a.snapshot_id
             WHERE a.organization_id = $1 AND a.server = $2 AND s.url = $3
             ORDER BY a.approved_at DESC, a.id DESC LIMIT 1"
        ))
        .bind(organization_id.0)
        .bind(server)
        .bind(url)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let snapshot = row.snapshot.snapshot()?;
            Ok(ApprovedSnapshot {
                approval: Approval {
                    id: row.approval_id,
                    snapshot_id: snapshot.id,
                    approved_by: row.approved_by,
                    approved_at: row.approved_at,
                },
                snapshot,
            })
        })
        .transpose()
    }

    pub async fn approve(
        conn: &mut PgConnection,
        organization_id: OrganizationId,
        server: &str,
        snapshot_id: Uuid,
        actor: UserAccountId,
    ) -> Result<Approval, sqlx::Error> {
        let (id, approved_at): (Uuid, DateTime<Utc>) = sqlx::query_as(
            "INSERT INTO gateway.mcp_tool_approval
                 (id, organization_id, server, snapshot_id, approved_by)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id, approved_at",
        )
        .bind(Uuid::new_v4())
        .bind(organization_id.0)
        .bind(server)
        .bind(snapshot_id)
        .bind(actor.0)
        .fetch_one(&mut *conn)
        .await?;
        Ok(Approval {
            id,
            snapshot_id,
            approved_by: Some(actor.0),
            approved_at,
        })
    }

    /// What agents may see and call on the server at `url`: the approved
    /// snapshot's tools, less those a later discovery or `seen_drifted`
    /// (this session's listings) found with another schema.
    pub async fn tool_policy(
        &self,
        organization_id: OrganizationId,
        server: &str,
        url: &str,
        seen_drifted: &[String],
    ) -> Result<ToolPolicy, sqlx::Error> {
        let Some(approved) = self.approved_snapshot(organization_id, server, url).await? else {
            return Ok(ToolPolicy::default());
        };
        let approved_tools: std::collections::HashMap<String, String> = approved
            .snapshot
            .tools
            .iter()
            .map(|tool| (tool.name.clone(), tool.input_schema_digest.clone()))
            .collect();
        // A session's drift counts only while the approval it was seen
        // against holds: approving the new schema restores the tool.
        let mut drifted: HashSet<String> =
            ToolPolicy::still_drifted(&approved_tools, seen_drifted).collect();
        if let Some(latest) = self.latest_snapshot(organization_id, server, url).await?
            && latest.id != approved.snapshot.id
            && (latest.discovered_at, latest.id)
                > (approved.snapshot.discovered_at, approved.snapshot.id)
        {
            drifted.extend(diff(&approved.snapshot.tools, &latest.tools).changed);
        }
        Ok(ToolPolicy {
            approved: approved_tools,
            drifted,
        })
    }

    pub async fn create_session(&self, session: &NewSession<'_>) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO gateway.mcp_session
                 (id, token_digest, organization_id, service_account_id, api_key_id, server,
                  url, upstream_session_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(session.id)
        .bind(session.token_digest)
        .bind(session.organization_id.0)
        .bind(session.service_account_id)
        .bind(session.api_key_id)
        .bind(session.server)
        .bind(session.url)
        .bind(session.upstream_session_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The session whose id has `token_digest`, ended or not.
    pub async fn session(&self, token_digest: &[u8]) -> Result<Option<SessionRow>, sqlx::Error> {
        sqlx::query_as::<_, SessionRow>(
            "SELECT id, organization_id, service_account_id, api_key_id, server, url,
                    upstream_session_id, drifted_tools, last_used_at, ended_at
             FROM gateway.mcp_session WHERE token_digest = $1",
        )
        .bind(token_digest)
        .fetch_optional(&self.pool)
        .await
    }

    /// Marks the open session used now.
    pub async fn touch_session(&self, id: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE gateway.mcp_session SET last_used_at = CURRENT_TIMESTAMP
             WHERE id = $1 AND ended_at IS NULL",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Ends the session if it is open; whether this call ended it.
    pub async fn end_session(&self, id: Uuid, why: SessionEnd) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(
            "UPDATE gateway.mcp_session
             SET ended_at = CURRENT_TIMESTAMP, end_reason = $2
             WHERE id = $1 AND ended_at IS NULL",
        )
        .bind(id)
        .bind(why.as_str())
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Adds approved tools the session's listings showed with another
    /// schema.
    pub async fn add_drift(&self, id: Uuid, tools: &[String]) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE gateway.mcp_session
             SET drifted_tools = ARRAY(SELECT DISTINCT unnest(drifted_tools || $2::TEXT[]))
             WHERE id = $1",
        )
        .bind(id)
        .bind(tools)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_call(&self, call: &CallRecord) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO gateway.mcp_tool_call
                 (id, organization_id, service_account_id, team_id, api_key_id, end_user,
                  session_id, server, tool, request_id, started_at, latency_ms, outcome,
                  error_code)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(Uuid::new_v4())
        .bind(call.organization_id.0)
        .bind(call.service_account_id)
        .bind(call.team_id)
        .bind(call.api_key_id)
        .bind(&call.end_user)
        .bind(call.session_id)
        .bind(&call.server)
        .bind(&call.tool)
        .bind(&call.request_id)
        .bind(call.started_at)
        .bind(call.latency_ms)
        .bind(call.outcome.as_str())
        .bind(&call.error_code)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
