//! Opt-in anonymous telemetry (D-050), against PostgreSQL and a local
//! listener: the installation id is created once and kept, one report is
//! claimed a day however many replicas ask, a failed report is retried, and
//! what reaches the endpoint is exactly the documented report.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL`; skips without it.

use std::sync::{Arc, Mutex};

use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use chrono::{Duration, Utc};
use gateway::{
    config::GatewayProfile,
    jobs::{
        egress::DeliveryPolicy,
        telemetry::{Outcome, REPORT_EVERY, TelemetryRunner},
    },
    persistence::telemetry::TelemetryStore,
};
use serde_json::Value;
use sqlx::{PgPool, postgres::PgPoolOptions};

async fn pool() -> Option<PgPool> {
    let url = match std::env::var("GATEWAY_TEST_DATABASE_URL") {
        Ok(url) => url,
        Err(_) if std::env::var_os("CI").is_some() => {
            panic!("GATEWAY_TEST_DATABASE_URL must be set in CI")
        }
        Err(_) => return None,
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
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

#[derive(Clone, Default)]
struct Endpoint {
    reports: Arc<Mutex<Vec<Value>>>,
    status: Arc<Mutex<u16>>,
}

async fn receive(State(endpoint): State<Endpoint>, Json(report): Json<Value>) -> StatusCode {
    endpoint.reports.lock().unwrap().push(report);
    StatusCode::from_u16(*endpoint.status.lock().unwrap()).unwrap()
}

async fn listen(endpoint: Endpoint) -> url::Url {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/reports", post(receive))
        .with_state(endpoint);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/v1/reports").parse().unwrap()
}

/// One test, since the installation row is one per database.
#[tokio::test]
async fn reports_once_a_day_with_a_kept_id_and_retries_failures() {
    let Some(pool) = pool().await else {
        return;
    };
    sqlx::query("DELETE FROM gateway.telemetry_installation")
        .execute(&pool)
        .await
        .unwrap();
    let store = TelemetryStore::new(pool.clone());
    let endpoint = Endpoint::default();
    *endpoint.status.lock().unwrap() = 503;
    let url = listen(endpoint.clone()).await;
    let runner = TelemetryRunner::new(store.clone(), url, GatewayProfile::Worker)
        .with_policy(DeliveryPolicy::allow_private_targets_for_tests());
    let now = Utc::now();

    // The endpoint fails: the claim is given back, so the next check retries.
    assert!(runner.run_once(now).await.is_err());
    let reported: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT reported_at FROM gateway.telemetry_installation")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reported, None, "a failed report is not counted as sent");

    *endpoint.status.lock().unwrap() = 204;
    assert_eq!(runner.run_once(now).await.unwrap(), Outcome::Sent);
    // Not due again within the day, from this replica or another.
    assert_eq!(
        runner.run_once(now + Duration::hours(1)).await.unwrap(),
        Outcome::NotDue
    );
    assert!(
        store
            .claim(now + Duration::hours(23), REPORT_EVERY)
            .await
            .unwrap()
            .is_none()
    );
    // Due again a day later, under the same id.
    assert_eq!(
        runner.run_once(now + REPORT_EVERY).await.unwrap(),
        Outcome::Sent
    );

    let reports = endpoint.reports.lock().unwrap().clone();
    assert_eq!(reports.len(), 3);
    let id: uuid::Uuid =
        sqlx::query_scalar("SELECT installation_id FROM gateway.telemetry_installation")
            .fetch_one(&pool)
            .await
            .unwrap();
    for report in &reports {
        let object = report.as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "installation_id",
                "installed_on",
                "kubernetes",
                "organizations",
                "profile",
                "requests_24h",
                "schema",
                "version"
            ]
        );
        assert_eq!(report["installation_id"], id.to_string());
        assert_eq!(report["profile"], "worker");
        assert_eq!(report["schema"], 1);
    }

    // Two replicas asking at once: exactly one claims the report.
    sqlx::query("UPDATE gateway.telemetry_installation SET reported_at = NULL")
        .execute(&pool)
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        store.claim(now + Duration::days(3), REPORT_EVERY),
        store.claim(now + Duration::days(3), REPORT_EVERY),
    );
    assert_eq!(
        [a.unwrap(), b.unwrap()]
            .iter()
            .filter(|claim| claim.is_some())
            .count(),
        1
    );

    sqlx::query("DELETE FROM gateway.telemetry_installation")
        .execute(&pool)
        .await
        .unwrap();
}
