//! Opt-in anonymous telemetry (D-050): once a day, one worker replica sends
//! one small report, so that QuCelerate can count the installations that
//! run the gateway. Off unless the operator sets `GATEWAY_TELEMETRY=true`.
//!
//! The report is exactly [`Report`]: a random installation id, the date it
//! was created, the version, the process profile, whether it runs in
//! Kubernetes, and how many organizations and requests (last 24 hours) the
//! installation has, each as a coarse range. Nothing about an
//! organization, person, key, model, provider, prompt, address or host is
//! sent. The public docs (`operations/telemetry.md`) show the same fields.

use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use url::Url;
use uuid::Uuid;

use super::egress::{DeliveryPolicy, EgressError, pinned_client};
use crate::{
    config::GatewayProfile,
    persistence::telemetry::{InstallationCounts, ReportClaim, TelemetryStore},
};

/// How often a report is sent, at most.
pub const REPORT_EVERY: chrono::Duration = chrono::Duration::hours(24);
/// How often the worker checks whether a report is due, and retries a
/// failed one.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// The report's shape; the receiver refuses shapes it does not know.
pub const SCHEMA: u32 = 1;

/// Everything a report says. Adding a field is a change to D-050 and to
/// the public telemetry page.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Report {
    pub schema: u32,
    pub installation_id: Uuid,
    /// The day the installation id was created (UTC).
    pub installed_on: NaiveDate,
    pub version: &'static str,
    /// `all-in-one` or `worker`: the profile of the process reporting.
    pub profile: &'static str,
    pub kubernetes: bool,
    pub organizations: &'static str,
    pub requests_24h: &'static str,
}

impl Report {
    pub fn new(
        claim: &ReportClaim,
        counts: InstallationCounts,
        profile: GatewayProfile,
        kubernetes: bool,
    ) -> Self {
        Self {
            schema: SCHEMA,
            installation_id: claim.installation_id,
            installed_on: claim.created_at.date_naive(),
            version: env!("CARGO_PKG_VERSION"),
            profile: profile.as_str(),
            kubernetes,
            organizations: bucket(counts.organizations),
            requests_24h: bucket(counts.requests),
        }
    }
}

/// A count as a range by powers of ten, so a report never carries an exact
/// figure.
pub fn bucket(count: i64) -> &'static str {
    match count {
        i64::MIN..=0 => "0",
        1..=9 => "1-9",
        10..=99 => "10-99",
        100..=999 => "100-999",
        1_000..=9_999 => "1k-10k",
        10_000..=99_999 => "10k-100k",
        _ => "100k+",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    #[error("telemetry state could not be read or written")]
    Database(#[from] sqlx::Error),
    #[error("telemetry endpoint not reachable: {0:?}")]
    Egress(EgressError),
    #[error("telemetry report not delivered")]
    Send,
    #[error("telemetry endpoint answered {0}")]
    Status(u16),
}

/// What one check did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// A report was sent within the last day, or another replica is
    /// sending it.
    NotDue,
    Sent,
}

/// Sends the daily report; present on a worker only with telemetry on.
pub struct TelemetryRunner {
    store: TelemetryStore,
    url: Url,
    policy: DeliveryPolicy,
    profile: GatewayProfile,
    kubernetes: bool,
}

impl TelemetryRunner {
    pub fn new(store: TelemetryStore, url: Url, profile: GatewayProfile) -> Self {
        Self {
            store,
            url,
            policy: DeliveryPolicy::public_only(),
            profile,
            kubernetes: std::env::var_os("KUBERNETES_SERVICE_HOST").is_some(),
        }
    }

    /// Lets tests send to a local listener over plain HTTP.
    pub fn with_policy(mut self, policy: DeliveryPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Sends today's report if it is due and this replica claims it. A
    /// failed report gives its claim back, so the next check retries it.
    pub async fn run_once(&self, now: DateTime<Utc>) -> Result<Outcome, TelemetryError> {
        let Some(claim) = self.store.claim(now, REPORT_EVERY).await? else {
            return Ok(Outcome::NotDue);
        };
        let sent = self.report(&claim, now).await;
        if sent.is_err() {
            // The report failed already; a failed release only delays the
            // retry by a day.
            let _ = self.store.release(&claim).await;
        }
        sent.map(|()| Outcome::Sent)
    }

    async fn report(&self, claim: &ReportClaim, now: DateTime<Utc>) -> Result<(), TelemetryError> {
        let counts = self.store.counts(now - chrono::Duration::hours(24)).await?;
        let report = Report::new(claim, counts, self.profile, self.kubernetes);
        let builder = crate::tls::http_client_builder()
            .timeout(SEND_TIMEOUT)
            .user_agent(concat!("qucelerate-ai-gateway/", env!("CARGO_PKG_VERSION")));
        let client = pinned_client(&self.url, self.policy, builder)
            .await
            .map_err(TelemetryError::Egress)?;
        let response = client
            .post(self.url.clone())
            .json(&report)
            .send()
            .await
            .map_err(|_| TelemetryError::Send)?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(TelemetryError::Status(status.as_u16()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_sent_as_ranges() {
        let cases = [
            (-1, "0"),
            (0, "0"),
            (1, "1-9"),
            (9, "1-9"),
            (10, "10-99"),
            (999, "100-999"),
            (1_000, "1k-10k"),
            (99_999, "10k-100k"),
            (100_000, "100k+"),
            (i64::MAX, "100k+"),
        ];
        for (count, range) in cases {
            assert_eq!(bucket(count), range, "{count}");
        }
    }

    /// The report's JSON is the contract the public docs describe: exactly
    /// these keys, no others.
    #[test]
    fn a_report_has_exactly_the_documented_fields() {
        let claim = ReportClaim {
            installation_id: Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0001),
            created_at: "2026-12-10T08:30:00Z".parse().unwrap(),
            claimed_at: "2026-12-11T08:30:00Z".parse().unwrap(),
            previous: None,
        };
        let counts = InstallationCounts {
            organizations: 3,
            requests: 12_345,
        };
        let report = Report::new(&claim, counts, GatewayProfile::Worker, true);
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "schema": 1,
                "installation_id": "00000000-0000-4000-8000-000000000001",
                "installed_on": "2026-12-10",
                "version": env!("CARGO_PKG_VERSION"),
                "profile": "worker",
                "kubernetes": true,
                "organizations": "1-9",
                "requests_24h": "10k-100k",
            })
        );
    }
}
