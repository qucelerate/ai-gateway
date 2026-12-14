//! Browser client secrets (D-042): a page's credential for one model alias
//! from one origin (or, minted without one, a server's, from requests that
//! carry no origin), minted with an inference key, stored as its SHA-256
//! only, and used for every call until it expires.

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::domain::identity::{ApiKeyScope, VerifiedIdentity};

/// What every browser client secret starts with.
pub const SECRET_PREFIX: &str = "gwbs_";

#[derive(Clone)]
pub struct BrowserSecretStore {
    pool: PgPool,
}

/// A secret as minted: its value, shown once, and when it expires.
pub struct MintedSecret {
    pub value: String,
    pub expires_at: DateTime<Utc>,
}

/// What a valid secret stands for: the minting key's identity (its end
/// user the secret's), limited to the inference and embeddings scopes the
/// key has, and the alias and origin the secret is bound to (`None`: only
/// requests that carry no origin).
pub struct BrowserSecret {
    pub identity: VerifiedIdentity,
    pub alias: String,
    pub origin: Option<String>,
}

#[derive(FromRow)]
struct SecretRow {
    organization_id: Uuid,
    service_account_id: Uuid,
    team_id: Option<Uuid>,
    api_key_id: Uuid,
    scopes: Vec<String>,
    alias: String,
    end_user: Option<String>,
    origin: Option<String>,
    model_access: Option<sqlx::types::Json<Vec<Vec<String>>>>,
}

fn digest(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

impl BrowserSecretStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Mints a secret for `identity`'s key, bound to `alias`, its end user
    /// and `origin` (`None`: requests with no origin only), living
    /// `seconds`.
    pub async fn mint(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        origin: Option<&str>,
        seconds: u32,
    ) -> Result<MintedSecret, sqlx::Error> {
        let api_key_id = identity
            .api_key_id
            .ok_or_else(|| sqlx::Error::Protocol("a client secret needs an API key".into()))?;
        let value = format!(
            "{SECRET_PREFIX}{}",
            base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                crate::os_random::bytes::<32>()
            )
        );
        let expires_at: DateTime<Utc> = sqlx::query_scalar(
            "INSERT INTO gateway.browser_client_secret
                 (id, organization_id, service_account_id, api_key_id, secret_hash, alias,
                  end_user, origin, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, clock_timestamp(),
                     clock_timestamp() + make_interval(secs => $9))
             RETURNING expires_at",
        )
        .bind(Uuid::new_v4())
        .bind(identity.organization_id.0)
        .bind(identity.service_account_id.0)
        .bind(api_key_id.0)
        .bind(digest(&value))
        .bind(alias)
        .bind(identity.end_user.as_deref())
        .bind(origin)
        .bind(f64::from(seconds))
        .fetch_one(&self.pool)
        .await?;
        Ok(MintedSecret { value, expires_at })
    }

    /// The secret `secret` while it is unexpired and the key that minted it,
    /// its service account, owner and organization are still active; `None`
    /// otherwise. Checked on every call, so revoking the key ends every
    /// secret it minted at once.
    pub async fn find(&self, secret: &str) -> Result<Option<BrowserSecret>, sqlx::Error> {
        if !secret.starts_with(SECRET_PREFIX) || secret.len() > 128 {
            return Ok(None);
        }
        // The model access lists that apply (D-056), read live as the key is.
        let row = sqlx::query_as::<_, SecretRow>(sqlx::AssertSqlSafe(format!(
            "SELECT s.organization_id, s.service_account_id, sa.team_id, s.api_key_id,
                    k.scopes, s.alias, s.end_user, s.origin, {} AS model_access
             FROM gateway.browser_client_secret s
             JOIN gateway.api_key k
               ON k.id = s.api_key_id AND k.organization_id = s.organization_id
              AND k.service_account_id = s.service_account_id
             JOIN gateway.service_account sa
               ON sa.organization_id = k.organization_id AND sa.id = k.service_account_id
             JOIN gateway.user_account u ON u.id = sa.owner_user_id
             JOIN gateway.organization_membership om
               ON om.organization_id = sa.organization_id AND om.user_id = sa.owner_user_id
             JOIN gateway.organization o ON o.id = k.organization_id AND o.suspended_at IS NULL
             WHERE s.secret_hash = $1 AND s.expires_at > clock_timestamp()
               AND k.status = 'active' AND k.revoked_at IS NULL AND k.disabled_at IS NULL
               AND (k.expires_at IS NULL OR k.expires_at > clock_timestamp())
               AND sa.enabled AND u.enabled AND om.enabled",
            super::model_access::lists_column(
                "k.organization_id",
                "k.id",
                "sa.id",
                "sa.team_id",
                "sa.owner_user_id",
            )
        )))
        .bind(digest(secret))
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| BrowserSecret {
            identity: VerifiedIdentity {
                admission_constraints: None,
                model_access: super::model_access::access(row.model_access),
                organization_id: row.organization_id.into(),
                service_account_id: row.service_account_id.into(),
                team_id: row.team_id.map(Into::into),
                api_key_id: Some(row.api_key_id.into()),
                scopes: row
                    .scopes
                    .iter()
                    .filter_map(|value| value.parse().ok())
                    .filter(|scope| {
                        matches!(scope, ApiKeyScope::Inference | ApiKeyScope::Embeddings)
                    })
                    .collect(),
                end_user: row.end_user,
                // Not inherited from the minting key (D-048): a browser
                // client secret authenticates only the Gemini-shaped API and
                // Live, which make their own key for a request without one
                // (`gemini-<uuid>`) and never consult this setting.
                idempotency: Default::default(),
            },
            alias: row.alias,
            origin: row.origin,
        }))
    }
}
