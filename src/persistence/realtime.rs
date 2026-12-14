//! Browser client secrets for realtime sessions (D-039): minted with an
//! inference key, stored as their SHA-256 only, spent once.

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::domain::{
    identity::{ApiKeyScope, VerifiedIdentity},
    realtime::SECRET_PREFIX,
};

#[derive(Clone)]
pub struct RealtimeSecretStore {
    pool: PgPool,
}

/// A secret just minted: its value, shown once, and when it expires.
#[derive(Clone, Debug)]
pub struct MintedSecret {
    pub value: String,
    pub expires_at: DateTime<Utc>,
}

/// What a spent secret opens: the key's identity, with the end user it was
/// minted for, and the alias it is bound to.
#[derive(Clone, Debug)]
pub struct SpentSecret {
    pub identity: VerifiedIdentity,
    pub alias: String,
}

#[derive(FromRow)]
struct SpentRow {
    organization_id: Uuid,
    service_account_id: Uuid,
    team_id: Option<Uuid>,
    api_key_id: Uuid,
    scopes: Vec<String>,
    alias: String,
    end_user: Option<String>,
    model_access: Option<sqlx::types::Json<Vec<Vec<String>>>>,
}

fn digest(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

impl RealtimeSecretStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Mints a secret for `identity`'s key, bound to `alias` and its end
    /// user, living `seconds`.
    pub async fn mint(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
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
            "INSERT INTO gateway.realtime_client_secret
                 (id, organization_id, service_account_id, api_key_id, secret_hash, alias,
                  end_user, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, clock_timestamp(),
                     clock_timestamp() + make_interval(secs => $8))
             RETURNING expires_at",
        )
        .bind(Uuid::new_v4())
        .bind(identity.organization_id.0)
        .bind(identity.service_account_id.0)
        .bind(api_key_id.0)
        .bind(digest(&value))
        .bind(alias)
        .bind(identity.end_user.as_deref())
        .bind(f64::from(seconds))
        .fetch_one(&self.pool)
        .await?;
        Ok(MintedSecret { value, expires_at })
    }

    /// Spends `secret` once: the identity of the key that minted it while
    /// the secret is unexpired and unspent and the key, its service account,
    /// owner and organization are still active and the key may infer; `None`
    /// otherwise. One statement, so two sessions never open on one secret.
    /// Where `alias` is given, a secret bound to another is left unspent.
    pub async fn spend(
        &self,
        secret: &str,
        alias: Option<&str>,
    ) -> Result<Option<SpentSecret>, sqlx::Error> {
        if !secret.starts_with(SECRET_PREFIX) || secret.len() > 128 {
            return Ok(None);
        }
        // The model access lists that apply (D-056), read live as the key is.
        let row = sqlx::query_as::<_, SpentRow>(sqlx::AssertSqlSafe(format!(
            "UPDATE gateway.realtime_client_secret s
             SET used_at = clock_timestamp()
             FROM gateway.api_key k
             JOIN gateway.service_account sa
               ON sa.organization_id = k.organization_id AND sa.id = k.service_account_id
             JOIN gateway.user_account u ON u.id = sa.owner_user_id
             JOIN gateway.organization_membership om
               ON om.organization_id = sa.organization_id AND om.user_id = sa.owner_user_id
             JOIN gateway.organization o ON o.id = k.organization_id AND o.suspended_at IS NULL
             WHERE s.secret_hash = $1 AND s.used_at IS NULL AND s.expires_at > clock_timestamp()
               AND k.id = s.api_key_id AND k.organization_id = s.organization_id
               AND k.service_account_id = s.service_account_id
               AND k.status = 'active' AND k.revoked_at IS NULL AND k.disabled_at IS NULL
               AND (k.expires_at IS NULL OR k.expires_at > clock_timestamp())
               AND sa.enabled AND u.enabled AND om.enabled
               AND $2 = ANY (k.scopes)
               AND ($3::TEXT IS NULL OR s.alias = $3)
             RETURNING s.organization_id, s.service_account_id, sa.team_id, s.api_key_id,
                       k.scopes, s.alias, s.end_user, {} AS model_access",
            super::model_access::lists_column(
                "k.organization_id",
                "k.id",
                "sa.id",
                "sa.team_id",
                "sa.owner_user_id",
            )
        )))
        .bind(digest(secret))
        .bind(ApiKeyScope::Inference.as_str())
        .bind(alias)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| SpentSecret {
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
                    .collect(),
                end_user: row.end_user,
                // A realtime session keys its own reservations and never
                // reads an `Idempotency-Key`, so the minting key's setting
                // (D-048) has nothing to apply to.
                idempotency: Default::default(),
            },
            alias: row.alias,
        }))
    }
}
