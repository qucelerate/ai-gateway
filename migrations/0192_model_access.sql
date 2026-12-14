-- Model access per identity (D-056): an optional list of the model aliases a
-- team, service account, API key or user may call. Each entry is an exact
-- alias or a pattern in which `*` stands for any run of characters. A
-- request's alias must match an entry of every list that applies to it: its
-- key's, its service account's, that service account's team's and its
-- owner's. An empty list permits nothing; no row permits everything, as
-- before this migration.
--
-- Like keys, budgets and limits (D-013), the lists are read live when a key
-- is verified, not carried in configuration versions, so narrowing one
-- takes effect on the next request everywhere.
SET LOCAL lock_timeout = '3s';

CREATE TABLE gateway.model_access (
    organization_id UUID NOT NULL REFERENCES gateway.organization (id) ON DELETE CASCADE,
    -- Stable per organization and scope: the admin version resource's id.
    id UUID NOT NULL UNIQUE,
    scope_kind TEXT NOT NULL
        CHECK (scope_kind IN ('team', 'service-account', 'api-key', 'user')),
    team_id UUID,
    service_account_id UUID,
    api_key_id UUID,
    user_id UUID,
    -- Sorted and without duplicates, as the admin API stores them.
    aliases TEXT[] NOT NULL CHECK (
        cardinality(aliases) <= 200 AND array_position(aliases, NULL) IS NULL
    ),
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    PRIMARY KEY (organization_id, id),
    CONSTRAINT model_access_scope_ck CHECK (
        (scope_kind = 'team' AND team_id IS NOT NULL AND service_account_id IS NULL
            AND api_key_id IS NULL AND user_id IS NULL)
        OR (scope_kind = 'service-account' AND team_id IS NULL
            AND service_account_id IS NOT NULL AND api_key_id IS NULL AND user_id IS NULL)
        OR (scope_kind = 'api-key' AND team_id IS NULL AND service_account_id IS NULL
            AND api_key_id IS NOT NULL AND user_id IS NULL)
        OR (scope_kind = 'user' AND team_id IS NULL AND service_account_id IS NULL
            AND api_key_id IS NULL AND user_id IS NOT NULL)
    ),
    CONSTRAINT model_access_team_fk FOREIGN KEY (organization_id, team_id)
        REFERENCES gateway.team (organization_id, id) ON DELETE CASCADE,
    CONSTRAINT model_access_service_account_fk FOREIGN KEY (organization_id, service_account_id)
        REFERENCES gateway.service_account (organization_id, id) ON DELETE CASCADE,
    CONSTRAINT model_access_api_key_fk FOREIGN KEY (organization_id, api_key_id)
        REFERENCES gateway.api_key (organization_id, id) ON DELETE CASCADE,
    -- A user's list is their membership's: it goes when they leave.
    CONSTRAINT model_access_user_fk FOREIGN KEY (organization_id, user_id)
        REFERENCES gateway.organization_membership (organization_id, user_id) ON DELETE CASCADE
);

-- One list per scope. Key verification finds a request's lists through
-- these, one probe per scope.
CREATE UNIQUE INDEX model_access_team_uq
    ON gateway.model_access (organization_id, team_id) WHERE team_id IS NOT NULL;
CREATE UNIQUE INDEX model_access_service_account_uq
    ON gateway.model_access (organization_id, service_account_id)
    WHERE service_account_id IS NOT NULL;
CREATE UNIQUE INDEX model_access_api_key_uq
    ON gateway.model_access (organization_id, api_key_id) WHERE api_key_id IS NOT NULL;
CREATE UNIQUE INDEX model_access_user_uq
    ON gateway.model_access (organization_id, user_id) WHERE user_id IS NOT NULL;

-- A list's audit snapshots record its aliases before and after
-- (`model_aliases`). The allowlists only gain a value, so every recorded
-- event still satisfies them; otherwise as in 0185.
ALTER TABLE gateway.audit_event
    DROP CONSTRAINT audit_event_before_metadata_ck,
    DROP CONSTRAINT audit_event_after_metadata_ck,
    ADD CONSTRAINT audit_event_before_metadata_ck CHECK (
        before_metadata IS NULL OR (
            jsonb_typeof(before_metadata) = 'object'
            AND (before_metadata - ARRAY[
                'status', 'enabled', 'role', 'scopes', 'expires_at',
                'public_prefix', 'version', 'idempotency', 'model_aliases'
            ]) = '{}'::JSONB
            AND NOT (before_metadata ?| ARRAY[
                'bearer', 'secret', 'digest', 'pepper', 'plaintext_key',
                'idempotency_key'
            ]::TEXT[])
        )
    ),
    ADD CONSTRAINT audit_event_after_metadata_ck CHECK (
        after_metadata IS NULL OR (
            jsonb_typeof(after_metadata) = 'object'
            AND (after_metadata - ARRAY[
                'status', 'enabled', 'role', 'scopes', 'expires_at',
                'public_prefix', 'version', 'idempotency', 'model_aliases'
            ]) = '{}'::JSONB
            AND NOT (after_metadata ?| ARRAY[
                'bearer', 'secret', 'digest', 'pepper', 'plaintext_key',
                'idempotency_key'
            ]::TEXT[])
        )
    );

-- New admin resource and audit target type, extended in place as 0190 does
-- so a type another migration added is kept.
DO $$
DECLARE
    added CONSTANT TEXT := ', ''model_access''::text]';
    def TEXT;
BEGIN
    SELECT pg_get_constraintdef(oid) INTO STRICT def FROM pg_constraint
    WHERE conname = 'audit_event_entity_type_ck'
      AND conrelid = 'gateway.audit_event'::regclass;
    def := regexp_replace(def, '\s*NOT VALID\s*$', '');
    IF def !~ '\]\)\)\)$' THEN
        RAISE EXCEPTION 'unexpected audit_event_entity_type_ck: %', def;
    END IF;
    def := regexp_replace(def, '\]\)\)\)$', added || ')))');
    EXECUTE 'ALTER TABLE gateway.audit_event DROP CONSTRAINT audit_event_entity_type_ck, '
        || 'ADD CONSTRAINT audit_event_entity_type_ck ' || def || ' NOT VALID';

    SELECT pg_get_constraintdef(oid) INTO STRICT def FROM pg_constraint
    WHERE conname = 'admin_resource_version_type_ck'
      AND conrelid = 'gateway.admin_resource_version'::regclass;
    def := regexp_replace(def, '\s*NOT VALID\s*$', '');
    IF def !~ '\]\)\)\)$' THEN
        RAISE EXCEPTION 'unexpected admin_resource_version_type_ck: %', def;
    END IF;
    def := regexp_replace(def, '\]\)\)\)$', added || ')))');
    EXECUTE 'ALTER TABLE gateway.admin_resource_version '
        || 'DROP CONSTRAINT admin_resource_version_type_ck, '
        || 'ADD CONSTRAINT admin_resource_version_type_ck ' || def;
END
$$;
