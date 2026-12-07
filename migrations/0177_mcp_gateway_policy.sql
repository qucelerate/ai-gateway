-- The MCP gateway, milestone 2 (Phase 15, D-044), step 2 of 2: a usage
-- row counts the tool calls it charges; each server may have a policy of
-- who may use which of its tools, their limits and their prices; and a
-- tool call's record is written when it is admitted, so the limits can
-- count the calls in flight, and finished once.
--
-- `accounting_usage` is the one busy table this migration locks (see
-- 0150); a nullable column without a default changes only the catalog.
SET LOCAL lock_timeout = '3s';

ALTER TABLE gateway.accounting_usage
    ADD COLUMN calls BIGINT
        CONSTRAINT accounting_usage_calls_ck CHECK (calls IS NULL OR calls >= 0);

-- A server's policy (D-044), by its name in the catalog, so it holds across
-- releases as approvals do. `access` (who may use the server and which of
-- its tools) is absent for a server open to every `mcp` key of the
-- organization; once set, only the service accounts and teams it names
-- may. `limits` are calls per minute and calls in flight per service
-- account, for the server's tools by default and for chosen tools; `prices`
-- what one call of a tool costs, in minor units of their currency. The
-- application checks each document's shape. Removing a policy marks it
-- deleted; nothing is deleted.
CREATE TABLE gateway.mcp_server_policy (
    id UUID PRIMARY KEY,
    organization_id UUID NOT NULL REFERENCES gateway.organization (id) ON DELETE CASCADE,
    server TEXT NOT NULL CHECK (server ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    access JSONB CHECK (access IS NULL OR jsonb_typeof(access) = 'object'),
    limits JSONB NOT NULL DEFAULT '{}'::JSONB CHECK (jsonb_typeof(limits) = 'object'),
    prices JSONB CHECK (prices IS NULL OR jsonb_typeof(prices) = 'object'),
    created_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    updated_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    deleted_at TIMESTAMPTZ,
    CONSTRAINT mcp_server_policy_server_uq UNIQUE (organization_id, server)
);

-- A call's record is written when the gateway admits or refuses it, with
-- the database's clock, which the limits and the worker count by. An
-- admitted call is in flight (no outcome or latency yet) until it ends;
-- `sent_at` is written just before the gateway sends it to its server,
-- and only while it is in flight; it is cleared when the call ends if the
-- gateway knows it was not sent after all (its connection never opened,
-- or the server refused it for a session it lost). So a call that ended
-- without it costs nothing, and the worker releases its reservation if
-- the gateway could not.
-- Its outcome, latency and trace are written once when it ends, and its
-- charge once its reservation is finalized. One the gateway never finished
-- (it stopped) is finished by the worker as `abandoned`, which the gateway
-- may still overwrite with how the call really ended.
ALTER TABLE gateway.mcp_tool_call
    ALTER COLUMN outcome DROP NOT NULL,
    ALTER COLUMN latency_ms DROP NOT NULL,
    ADD COLUMN sent_at TIMESTAMPTZ,
    ADD COLUMN trace_id UUID,
    ADD COLUMN amount_minor BIGINT CHECK (amount_minor IS NULL OR amount_minor >= 0),
    ADD COLUMN currency CHAR(3) CHECK (currency IS NULL OR currency ~ '^[A-Z]{3}$'),
    ADD CONSTRAINT mcp_tool_call_pending_ck CHECK ((outcome IS NULL) = (latency_ms IS NULL)),
    ADD CONSTRAINT mcp_tool_call_charge_ck CHECK ((amount_minor IS NULL) = (currency IS NULL));

-- The limits count one service account's calls of one tool.
CREATE INDEX mcp_tool_call_limit_idx
    ON gateway.mcp_tool_call (organization_id, service_account_id, server, tool, started_at DESC);
-- Calls in flight, for the worker.
CREATE INDEX mcp_tool_call_pending_idx
    ON gateway.mcp_tool_call (started_at)
    WHERE outcome IS NULL;

-- A call record changes only as a call goes: sent while in flight, ended
-- once (or again over the worker's `abandoned`), charged once; who made it
-- and when never change. The retention purge may delete it, as it deletes
-- other request records, and a deleted organization takes it with it.
CREATE OR REPLACE FUNCTION gateway.prevent_mcp_call_change()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF pg_trigger_depth() > 1
           OR current_setting('gateway.retention_purge', true) = 'on' THEN
            RETURN OLD;
        END IF;
        RAISE EXCEPTION 'MCP call records are never changed';
    END IF;
    IF NOT (NEW.id = OLD.id
            AND NEW.organization_id = OLD.organization_id
            AND NEW.service_account_id = OLD.service_account_id
            AND NEW.team_id IS NOT DISTINCT FROM OLD.team_id
            AND NEW.api_key_id IS NOT DISTINCT FROM OLD.api_key_id
            AND NEW.end_user IS NOT DISTINCT FROM OLD.end_user
            AND NEW.session_id IS NOT DISTINCT FROM OLD.session_id
            AND NEW.server = OLD.server
            AND NEW.tool = OLD.tool
            AND NEW.request_id = OLD.request_id
            AND NEW.started_at = OLD.started_at) THEN
        RAISE EXCEPTION 'MCP call records are never changed';
    END IF;
    -- Sent: in flight, once.
    IF OLD.outcome IS NULL AND NEW.outcome IS NULL THEN
        IF OLD.sent_at IS NULL AND NEW.sent_at IS NOT NULL
           AND NEW.trace_id IS NOT DISTINCT FROM OLD.trace_id
           AND NEW.amount_minor IS NULL THEN
            RETURN NEW;
        END IF;
        RAISE EXCEPTION 'MCP call records are never changed';
    END IF;
    IF NEW.outcome IS NULL THEN
        RAISE EXCEPTION 'MCP call records are never changed';
    END IF;
    -- Ended: once, or over the worker's `abandoned`; a charge stays, and
    -- `sent_at` stays or is cleared (the call was not sent after all).
    IF (OLD.outcome IS NULL
        OR (OLD.outcome = 'upstream_failure' AND OLD.error_code = 'abandoned'
            AND NEW.error_code IS DISTINCT FROM 'abandoned'))
       AND (NEW.sent_at IS NULL OR NEW.sent_at = OLD.sent_at) THEN
        IF OLD.amount_minor IS NULL
           OR (NEW.amount_minor = OLD.amount_minor AND NEW.currency = OLD.currency) THEN
            RETURN NEW;
        END IF;
        RAISE EXCEPTION 'MCP call records are never changed';
    END IF;
    -- Charged: once, after it ended.
    IF OLD.amount_minor IS NULL AND NEW.amount_minor IS NOT NULL
       AND NEW.sent_at IS NOT DISTINCT FROM OLD.sent_at
       AND NEW.outcome = OLD.outcome
       AND NEW.latency_ms = OLD.latency_ms
       AND NEW.error_code IS NOT DISTINCT FROM OLD.error_code
       AND NEW.trace_id IS NOT DISTINCT FROM OLD.trace_id THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'MCP call records are never changed';
END;
$$;
DROP TRIGGER mcp_tool_call_immutable ON gateway.mcp_tool_call;
CREATE TRIGGER mcp_tool_call_immutable
    BEFORE UPDATE OR DELETE ON gateway.mcp_tool_call
    FOR EACH ROW EXECUTE FUNCTION gateway.prevent_mcp_call_change();

-- Ended sessions go with the usage they served, at the same retention.
CREATE INDEX mcp_session_ended_idx
    ON gateway.mcp_session (organization_id, ended_at)
    WHERE ended_at IS NOT NULL;

-- The retention purge's totals count the MCP call and session records it
-- deletes with usage.
ALTER TABLE gateway.organization_retention_policy
    ADD COLUMN purged_mcp_tool_calls BIGINT NOT NULL DEFAULT 0
        CONSTRAINT organization_retention_policy_purged_mcp_calls_ck
        CHECK (purged_mcp_tool_calls >= 0),
    ADD COLUMN purged_mcp_sessions BIGINT NOT NULL DEFAULT 0
        CONSTRAINT organization_retention_policy_purged_mcp_sessions_ck
        CHECK (purged_mcp_sessions >= 0);
