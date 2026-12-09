-- Inactive until an authorized service-account settings write enables it.
SET LOCAL lock_timeout = '3s';
ALTER TABLE gateway.end_user_setting
    ADD COLUMN admission_constraints_required BOOLEAN NOT NULL DEFAULT FALSE;

-- Data-plane DB roles must not gain direct admin-version reads or permission
-- to UPDATE settings (which would let them disable required admission).
CREATE FUNCTION gateway.lock_end_user_admission_setting(p_service UUID)
RETURNS TABLE(admission_constraints_required BOOLEAN, requirement TEXT, currency TEXT, default_plan_id UUID)
-- VOLATILE is intentional: after waiting on the scope, the subsequent SELECT
-- needs a fresh snapshot to see a concurrent first settings insertion.
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- Lock the scope even before its first settings row exists. The admin
    -- settings writer takes the exclusive counterpart before looking it up.
    PERFORM pg_advisory_xact_lock_shared(hashtextextended('gateway/end-user-setting:' || p_service::TEXT, 0));
    RETURN QUERY SELECT s.admission_constraints_required, s.requirement, s.currency::TEXT, s.default_plan_id
        FROM gateway.end_user_setting s WHERE s.service_account_id = p_service FOR SHARE;
END
$$;
CREATE FUNCTION gateway.end_user_admission_version(p_organization UUID, p_user UUID)
RETURNS BIGINT
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT COALESCE(v.version, 0) FROM gateway.end_user u
    LEFT JOIN gateway.admin_resource_version v ON v.organization_id = u.organization_id
        AND v.resource_type = 'end_user' AND v.resource_id = u.id
    WHERE u.organization_id = p_organization AND u.id = p_user
$$;
REVOKE ALL ON FUNCTION gateway.lock_end_user_admission_setting(UUID) FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.end_user_admission_version(UUID, UUID) FROM PUBLIC;
