-- End-user revocation, completed (D-046). 0179 added `revoked_at`; this adds
-- who revoked the user and the app's reason, a trigger that keeps all three
-- once set, the `end_user_revoked` reason for the response-cache entries a
-- revocation ends (D-045), and the `end_user.revoked` webhook event.
--
-- Nothing is deleted: a revoked user's row, plan, grants, reversals and
-- usage stay as they were. No data-plane privileges change: admission only
-- reads `revoked_at`, and the trigger needs no privileges of its own.
SET LOCAL lock_timeout = '3s';

-- `revoked_by` is the person or agent (both user accounts) that revoked the
-- user; NULL for revocations made before this migration or whose account was
-- since removed. `revoked_reason` is the app's, NULL only for revocations
-- made through the deprecated `PUT … {"revoked": true}`.
ALTER TABLE gateway.end_user
    ADD COLUMN revoked_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    ADD COLUMN revoked_reason TEXT
        CONSTRAINT end_user_revoked_reason_ck
        CHECK (revoked_reason IS NULL OR length(revoked_reason) BETWEEN 1 AND 255),
    ADD CONSTRAINT end_user_revocation_ck
        CHECK (revoked_at IS NOT NULL OR (revoked_by IS NULL AND revoked_reason IS NULL));

-- Revocation is final: once `revoked_at` is set, it and its actor and
-- reason never change. The one exception is `revoked_by` going NULL from a
-- foreign-key action (the account was deleted), which runs as a nested
-- statement.
CREATE FUNCTION gateway.retain_end_user_revocation() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF OLD.revoked_at IS NOT NULL AND (
        NEW.revoked_at IS DISTINCT FROM OLD.revoked_at
        OR NEW.revoked_reason IS DISTINCT FROM OLD.revoked_reason
        OR (NEW.revoked_by IS DISTINCT FROM OLD.revoked_by
            AND NOT (NEW.revoked_by IS NULL AND pg_trigger_depth() > 1))
    ) THEN
        RAISE EXCEPTION 'end_user_revoked: a revoked end user stays revoked'
            USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION gateway.retain_end_user_revocation() FROM PUBLIC;
CREATE TRIGGER end_user_revocation_final
    BEFORE UPDATE ON gateway.end_user
    FOR EACH ROW EXECUTE FUNCTION gateway.retain_end_user_revocation();

-- A revocation ends the user's response-cache entries in its own commit.
-- The content check (`semantic_cache_entry_content_ck`) is unchanged: an
-- entry ended for this reason is cleared like any other.
ALTER TABLE gateway.semantic_cache_entry
    DROP CONSTRAINT semantic_cache_entry_deleted_reason_check,
    ADD CONSTRAINT semantic_cache_entry_deleted_reason_check CHECK (deleted_reason IN
        ('expired', 'invalidated', 'marked_wrong', 'policy', 'end_user_revoked'));

-- The event type lists, as 0097 left them, plus `end_user.revoked`.
ALTER TABLE gateway.outbox_event
    DROP CONSTRAINT outbox_event_event_type_check,
    ADD CONSTRAINT outbox_event_event_type_check CHECK (event_type IN (
        'inference.finalized', 'reconciliation.opened', 'reconciliation.updated',
        'reconciliation.resolved', 'usage_export.failing', 'notification.created',
        'end_user.revoked'
    ));

ALTER TABLE gateway.webhook_endpoint
    DROP CONSTRAINT webhook_endpoint_event_types_check,
    ADD CONSTRAINT webhook_endpoint_event_types_check CHECK (
        cardinality(event_types) > 0
        AND event_types <@ ARRAY['inference.finalized', 'reconciliation.opened',
                                 'reconciliation.updated', 'reconciliation.resolved',
                                 'usage_export.failing', 'notification.created',
                                 'end_user.revoked']::TEXT[]
    );

ALTER TABLE gateway.webhook_delivery
    DROP CONSTRAINT webhook_delivery_event_type_check,
    ADD CONSTRAINT webhook_delivery_event_type_check CHECK (event_type IN (
        'inference.finalized', 'reconciliation.opened', 'reconciliation.updated',
        'reconciliation.resolved', 'usage_export.failing', 'notification.created',
        'end_user.revoked'
    ));

-- A response-cache write takes the organization's row lock (the KEY SHARE
-- its insert needs for the foreign key) before the organization's shared
-- cache-write lock, the order every exclusive holder uses: an admin write
-- such as a revocation or a cache-policy change locks the organization row
-- first and the cache-write lock after. Taking them the other way round can
-- deadlock with it. SECURITY DEFINER because the data plane role may not
-- lock the organization row itself.
CREATE FUNCTION gateway.lock_semantic_cache_write(p_organization UUID)
RETURNS VOID
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM 1 FROM gateway.organization WHERE id = p_organization FOR KEY SHARE;
    PERFORM pg_advisory_xact_lock_shared(hashtextextended('semantic_cache:' || p_organization::TEXT, 0));
END
$$;
REVOKE ALL ON FUNCTION gateway.lock_semantic_cache_write(UUID) FROM PUBLIC;
