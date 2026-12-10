//! A disposable database for tests that enroll forward-native scopes.
//!
//! Enrollment is permanent by design: the scope registry refuses deletion and
//! stops at 64 scopes, so tests must not enroll into the shared test database.
//! They use `GATEWAY_MIGRATION_TEST_DATABASE_URL` (a throwaway database CI
//! provisions, whose `gateway` schema the test role may drop and recreate),
//! rebuilt once per test binary, and reach it as the real least-privilege
//! data-plane role: `GATEWAY_TEST_DATA_PLANE_DATABASE_URL` with its database
//! swapped for the disposable one. Tests skip without both, and fail in CI.

use std::env;

use sqlx::{Connection, Executor, PgConnection, postgres::PgPoolOptions};
use tokio::sync::OnceCell;

pub struct ForwardNativeDatabase {
    /// The application role on the disposable database.
    pub app_url: String,
    /// `gateway_data_plane` on the same disposable database. Not every
    /// including test binary needs it.
    #[allow(dead_code)]
    pub data_plane_url: String,
}

/// Rebuilt once per test binary: binaries run one after another, and each
/// starts from an empty registry, so repeated runs never consume slots.
static REBUILT: OnceCell<()> = OnceCell::const_new();

pub async fn forward_native_database() -> Option<ForwardNativeDatabase> {
    let app = env::var("GATEWAY_MIGRATION_TEST_DATABASE_URL").ok();
    let data_plane = env::var("GATEWAY_TEST_DATA_PLANE_DATABASE_URL").ok();
    let (Some(app_url), Some(data_plane)) = (app, data_plane) else {
        if env::var_os("CI").is_some() || env::var_os("GITHUB_ACTIONS").is_some() {
            panic!(
                "GATEWAY_MIGRATION_TEST_DATABASE_URL and GATEWAY_TEST_DATA_PLANE_DATABASE_URL must be set in CI"
            );
        }
        eprintln!(
            "skipping: forward-native tests need GATEWAY_MIGRATION_TEST_DATABASE_URL and GATEWAY_TEST_DATA_PLANE_DATABASE_URL"
        );
        return None;
    };
    let mut data_plane_url = reqwest::Url::parse(&data_plane).unwrap();
    data_plane_url.set_path(reqwest::Url::parse(&app_url).unwrap().path());
    REBUILT
        .get_or_init(|| async {
            let mut connection = PgConnection::connect(&app_url).await.unwrap();
            connection
                .execute("DROP SCHEMA IF EXISTS gateway CASCADE")
                .await
                .unwrap();
            connection
                .execute("CREATE SCHEMA gateway AUTHORIZATION CURRENT_USER")
                .await
                .unwrap();
            connection.close().await.unwrap();
            // Pools are per runtime; this one closes before the cell is set.
            let pool = PgPoolOptions::new()
                .max_connections(2)
                .connect(&app_url)
                .await
                .unwrap();
            gateway::persistence::migrations::run(&pool)
                .await
                .unwrap_or_else(|error| panic!("disposable database migration failed: {error}"));
            pool.close().await;
        })
        .await;
    Some(ForwardNativeDatabase {
        app_url,
        data_plane_url: data_plane_url.to_string(),
    })
}
