-- A browser page's credential for calling one model alias directly
-- (D-042): minted with an inference key by the app's server, bound to its
-- service account, key, alias, end user and the one page origin it may be
-- sent from, and stored as its SHA-256 only. Unlike a realtime secret it is
-- used for every call until it expires (at most an hour); the key's
-- revocation or expiry invalidates it at once, as the lookup checks the key
-- each time. Rows are kept (soft deletes only).
CREATE TABLE gateway.browser_client_secret (
    id UUID PRIMARY KEY,
    organization_id UUID NOT NULL REFERENCES gateway.organization (id),
    service_account_id UUID NOT NULL REFERENCES gateway.service_account (id),
    api_key_id UUID NOT NULL REFERENCES gateway.api_key (id),
    secret_hash BYTEA NOT NULL UNIQUE CHECK (octet_length(secret_hash) = 32),
    alias TEXT NOT NULL CHECK (octet_length(alias) BETWEEN 1 AND 128),
    end_user TEXT CHECK (end_user IS NULL OR octet_length(end_user) BETWEEN 1 AND 256),
    origin TEXT NOT NULL CHECK (octet_length(origin) BETWEEN 8 AND 512),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    expires_at TIMESTAMPTZ NOT NULL,
    CHECK (expires_at > created_at AND expires_at <= created_at + interval '3601 seconds')
);
CREATE INDEX browser_client_secret_api_key_idx
    ON gateway.browser_client_secret (api_key_id);
