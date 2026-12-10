//! The installation row behind opt-in anonymous telemetry (D-050): its
//! random id, and a claim on the day's report so that one worker replica
//! sends it. Counts are read across the whole installation and identify no
//! organization.

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// The most requests counted per organization: the report says only
/// "100k+" above that, so counting further is wasted work.
pub const REQUEST_COUNT_CAP: i64 = 100_001;

/// A claimed report: whoever holds it sends today's report.
#[derive(Clone, Debug, Eq, FromRow, PartialEq)]
pub struct ReportClaim {
    pub installation_id: Uuid,
    /// When the id was created: the report sends its date only.
    pub created_at: DateTime<Utc>,
    /// The claim's time, written as `reported_at`.
    pub claimed_at: DateTime<Utc>,
    /// `reported_at` before the claim, restored if the report fails.
    pub previous: Option<DateTime<Utc>>,
}

/// How much the installation is used, before bucketing.
#[derive(Clone, Copy, Debug, Default, Eq, FromRow, PartialEq)]
pub struct InstallationCounts {
    pub organizations: i64,
    /// Requests recorded in the window, at most [`REQUEST_COUNT_CAP`] per
    /// organization.
    pub requests: i64,
}

#[derive(Clone)]
pub struct TelemetryStore {
    pool: PgPool,
}

impl TelemetryStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Creates the installation's id if it has none, then claims the report
    /// when none was sent since `now - every`. `None`: not due, or another
    /// replica claimed it.
    pub async fn claim(
        &self,
        now: DateTime<Utc>,
        every: chrono::Duration,
    ) -> Result<Option<ReportClaim>, sqlx::Error> {
        sqlx::query(
            "INSERT INTO gateway.telemetry_installation (installation_id, created_at)
             VALUES ($1, $2) ON CONFLICT (singleton) DO NOTHING",
        )
        .bind(Uuid::new_v4())
        .bind(now)
        .execute(&self.pool)
        .await?;
        // The row is locked before the update re-checks `reported_at`, so a
        // second replica waiting on it finds the report already claimed.
        sqlx::query_as(
            "UPDATE gateway.telemetry_installation AS t
             SET reported_at = $1
             FROM (SELECT reported_at AS previous FROM gateway.telemetry_installation
                   FOR UPDATE) AS p
             WHERE t.reported_at IS NULL OR t.reported_at <= $2
             RETURNING t.installation_id, t.created_at, t.reported_at AS claimed_at, p.previous",
        )
        .bind(now)
        .bind(now - every)
        .fetch_optional(&self.pool)
        .await
    }

    /// Gives a claim back after its report failed, so the next tick tries
    /// again; a claim since taken by someone else is left alone.
    pub async fn release(&self, claim: &ReportClaim) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE gateway.telemetry_installation SET reported_at = $1
             WHERE reported_at = $2",
        )
        .bind(claim.previous)
        .bind(claim.claimed_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Organizations, and requests recorded since `since`. Each
    /// organization's count reads its own index range and stops at
    /// [`REQUEST_COUNT_CAP`], so the cost is bounded however busy the
    /// installation is.
    pub async fn counts(&self, since: DateTime<Utc>) -> Result<InstallationCounts, sqlx::Error> {
        sqlx::query_as(
            "SELECT
                 (SELECT count(*) FROM gateway.organization) AS organizations,
                 (SELECT COALESCE(sum(c.n), 0)::BIGINT
                  FROM gateway.organization AS o
                  CROSS JOIN LATERAL (
                      SELECT count(*) AS n FROM (
                          SELECT 1 FROM gateway.inference_trace AS t
                          WHERE t.organization_id = o.id AND t.recorded_at >= $1
                          LIMIT $2) AS l) AS c) AS requests",
        )
        .bind(since)
        .bind(REQUEST_COUNT_CAP)
        .fetch_one(&self.pool)
        .await
    }
}
