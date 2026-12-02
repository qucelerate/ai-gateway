-- Realtime voice (D-039), step 2 of 2: a reservation names the realtime
-- session and response it holds, and the browser client secrets that open
-- sessions.
--
-- A session is one request: its own reservation (response 0, holding
-- nothing) is admitted as any request (one request per minute, one in
-- flight) and stays in flight until the session ends, however it ends. Each
-- response's reservation (1, 2, ...) is not admitted again and is not in
-- flight; its tokens count against tokens per minute. A response's hold
-- grows in place (amount, allocations, token bound and its trace's input
-- bound, never down) as the conversation grows before it starts, so only
-- what it adds is checked against budgets and token limits.
--
-- `accounting_reservation` is the one busy table this migration locks (see
-- 0150); nullable columns without defaults change only the catalog.
SET LOCAL lock_timeout = '3s';

ALTER TABLE gateway.accounting_reservation
    ADD COLUMN realtime_session_id UUID,
    ADD COLUMN realtime_response INTEGER,
    ADD CONSTRAINT accounting_reservation_realtime_ck CHECK (
        (realtime_session_id IS NULL AND realtime_response IS NULL)
        OR (realtime_session_id IS NOT NULL AND realtime_response >= 0
            AND batch_id IS NULL));

-- A browser's single-use credential for one realtime session: minted with
-- an inference key, bound to its service account, key, alias and end user,
-- and stored as its SHA-256 only. Spent (used_at) by the session it opens;
-- the key's revocation or expiry invalidates it, as the key's own check
-- does when it is spent. Rows are kept (soft deletes only).
CREATE TABLE gateway.realtime_client_secret (
    id UUID PRIMARY KEY,
    organization_id UUID NOT NULL REFERENCES gateway.organization (id),
    service_account_id UUID NOT NULL REFERENCES gateway.service_account (id),
    api_key_id UUID NOT NULL REFERENCES gateway.api_key (id),
    secret_hash BYTEA NOT NULL UNIQUE CHECK (octet_length(secret_hash) = 32),
    alias TEXT NOT NULL CHECK (octet_length(alias) BETWEEN 1 AND 128),
    end_user TEXT CHECK (end_user IS NULL OR octet_length(end_user) BETWEEN 1 AND 256),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ,
    CHECK (expires_at > created_at AND expires_at <= created_at + interval '601 seconds')
);
CREATE INDEX realtime_client_secret_api_key_idx
    ON gateway.realtime_client_secret (api_key_id);

-- As in 0166, the realtime link immutable too; a realtime response's hold
-- may only grow while it is held.
CREATE OR REPLACE FUNCTION gateway.prevent_price_snapshot_change()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.organization_id IS DISTINCT FROM NEW.organization_id
       OR OLD.team_id IS DISTINCT FROM NEW.team_id
       OR OLD.service_account_id IS DISTINCT FROM NEW.service_account_id
       OR OLD.idempotency_key IS DISTINCT FROM NEW.idempotency_key
       OR OLD.fingerprint IS DISTINCT FROM NEW.fingerprint
       OR (OLD.reserved_minor IS DISTINCT FROM NEW.reserved_minor
           AND NOT (OLD.realtime_session_id IS NOT NULL
                    AND OLD.state IN ('reserved', 'claimed') AND NEW.state = OLD.state
                    AND NEW.reserved_minor > OLD.reserved_minor))
       OR OLD.expires_at IS DISTINCT FROM NEW.expires_at
       OR OLD.output_token_cap IS DISTINCT FROM NEW.output_token_cap
       OR OLD.input_price_minor IS DISTINCT FROM NEW.input_price_minor
       OR OLD.output_price_minor IS DISTINCT FROM NEW.output_price_minor
       OR OLD.cached_input_price_minor IS DISTINCT FROM NEW.cached_input_price_minor
       OR OLD.reasoning_price_minor IS DISTINCT FROM NEW.reasoning_price_minor
       OR OLD.other_price_minor IS DISTINCT FROM NEW.other_price_minor
       OR OLD.price_version IS DISTINCT FROM NEW.price_version
       OR OLD.pricing_confidence IS DISTINCT FROM NEW.pricing_confidence
       OR OLD.currency IS DISTINCT FROM NEW.currency
       OR OLD.deployment IS DISTINCT FROM NEW.deployment
       OR OLD.model IS DISTINCT FROM NEW.model
       OR OLD.trace_id IS DISTINCT FROM NEW.trace_id
       OR OLD.catalog_release_id IS DISTINCT FROM NEW.catalog_release_id
       OR OLD.catalog_deployment_id IS DISTINCT FROM NEW.catalog_deployment_id
       OR OLD.catalog_price_id IS DISTINCT FROM NEW.catalog_price_id
       OR OLD.catalog_digest IS DISTINCT FROM NEW.catalog_digest
       OR OLD.failover_of IS DISTINCT FROM NEW.failover_of
       OR OLD.attempt IS DISTINCT FROM NEW.attempt
       OR OLD.image_price_minor IS DISTINCT FROM NEW.image_price_minor
       OR OLD.images IS DISTINCT FROM NEW.images
       OR OLD.image_size IS DISTINCT FROM NEW.image_size
       OR OLD.image_quality IS DISTINCT FROM NEW.image_quality
       OR OLD.audio_input_price_minor IS DISTINCT FROM NEW.audio_input_price_minor
       OR OLD.audio_output_price_minor IS DISTINCT FROM NEW.audio_output_price_minor
       OR OLD.second_price_minor IS DISTINCT FROM NEW.second_price_minor
       OR OLD.character_price_minor IS DISTINCT FROM NEW.character_price_minor
       OR OLD.realtime_session_id IS DISTINCT FROM NEW.realtime_session_id
       OR OLD.realtime_response IS DISTINCT FROM NEW.realtime_response
    THEN RAISE EXCEPTION 'accounting reservation fields are immutable'; END IF;
    IF OLD.settlement_fingerprint IS NOT NULL
       AND OLD.settlement_fingerprint IS DISTINCT FROM NEW.settlement_fingerprint
    THEN RAISE EXCEPTION 'settlement fingerprint is immutable'; END IF;
    IF NOT ((OLD.state='reserved' AND NEW.state IN ('reserved','claimed','expired'))
        -- A claimed attempt the provider refused before any work is
        -- released when the request fails over to another deployment.
        OR (OLD.state='claimed' AND NEW.state IN ('claimed','unknown','settled','released'))
        OR (OLD.state='unknown' AND NEW.state IN ('unknown','settled'))
        OR (OLD.state IN ('settled','expired','released') AND NEW.state=OLD.state))
    THEN RAISE EXCEPTION 'invalid accounting reservation transition'; END IF;
    RETURN NEW;
END;
$$;

-- As in 0122, a held allocation of a realtime response's hold may grow, as
-- its reservation does; a leased one never (realtime holds take no lease).
CREATE OR REPLACE FUNCTION gateway.prevent_allocation_mutation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.reservation_id<>NEW.reservation_id OR OLD.quota_bucket_id<>NEW.quota_bucket_id OR OLD.organization_id<>NEW.organization_id OR OLD.lease_id IS DISTINCT FROM NEW.lease_id THEN RAISE EXCEPTION 'accounting allocation fields are immutable'; END IF;
  IF OLD.reserved_minor<>NEW.reserved_minor
     AND NOT (OLD.state='held' AND NEW.state='held' AND NEW.reserved_minor > OLD.reserved_minor
              AND OLD.lease_id IS NULL
              AND EXISTS (SELECT 1 FROM gateway.accounting_reservation r
                          WHERE r.organization_id = OLD.organization_id AND r.id = OLD.reservation_id
                            AND r.realtime_session_id IS NOT NULL
                            AND r.state IN ('reserved', 'claimed')))
  THEN RAISE EXCEPTION 'accounting allocation fields are immutable'; END IF;
  IF OLD.state='held' AND NEW.state='settled' AND (NEW.settled_minor IS NULL OR NEW.usage_id IS NULL OR NEW.released_at IS NOT NULL) THEN RAISE EXCEPTION 'invalid settled allocation'; END IF;
  IF OLD.state='held' AND NEW.state='released' AND (NEW.settled_minor IS NOT NULL OR NEW.usage_id IS NOT NULL OR NEW.released_at IS NULL) THEN RAISE EXCEPTION 'invalid released allocation'; END IF;
  IF OLD.state='held' AND NEW.state='held' AND (NEW.settled_minor IS NOT NULL OR NEW.usage_id IS NOT NULL OR NEW.released_at IS NOT NULL) THEN RAISE EXCEPTION 'invalid held allocation'; END IF;
  IF OLD.state IN ('settled','released') AND (NEW.state<>OLD.state OR OLD.settled_minor IS DISTINCT FROM NEW.settled_minor OR OLD.usage_id IS DISTINCT FROM NEW.usage_id OR OLD.released_at IS DISTINCT FROM NEW.released_at) THEN RAISE EXCEPTION 'allocation state is immutable'; END IF;
  IF OLD.state NOT IN ('held','settled','released') OR NEW.state NOT IN ('held','settled','released') THEN RAISE EXCEPTION 'invalid allocation transition'; END IF;
  RETURN NEW;
END;
$$;

-- As in 0096, except that a realtime response's trace records its hold's
-- input bound as it grows (its metadata's `input_bound` with it).
CREATE OR REPLACE FUNCTION gateway.prevent_trace_mutation()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    grows BOOLEAN := false;
BEGIN
    IF OLD.input_bound IS DISTINCT FROM NEW.input_bound
       OR OLD.metadata IS DISTINCT FROM NEW.metadata THEN
        grows := NEW.input_bound > OLD.input_bound
            AND OLD.metadata - 'input_bound' = NEW.metadata - 'input_bound'
            AND EXISTS (SELECT 1 FROM gateway.accounting_reservation r
                        WHERE r.organization_id = OLD.organization_id
                          AND r.id = OLD.reservation_id
                          AND r.realtime_session_id IS NOT NULL
                          AND r.state IN ('reserved', 'claimed'));
    END IF;
    IF OLD.organization_id IS DISTINCT FROM NEW.organization_id
       OR OLD.team_id IS DISTINCT FROM NEW.team_id
       OR OLD.service_account_id IS DISTINCT FROM NEW.service_account_id
       OR OLD.reservation_id IS DISTINCT FROM NEW.reservation_id
       OR OLD.failover_of IS DISTINCT FROM NEW.failover_of
       OR OLD.attempt IS DISTINCT FROM NEW.attempt
       OR OLD.correlation_id IS DISTINCT FROM NEW.correlation_id
       OR OLD.operation IS DISTINCT FROM NEW.operation
       OR OLD.model IS DISTINCT FROM NEW.model
       OR (OLD.input_bound IS DISTINCT FROM NEW.input_bound AND NOT grows)
       OR OLD.output_cap IS DISTINCT FROM NEW.output_cap
       OR OLD.price_version IS DISTINCT FROM NEW.price_version
       OR OLD.pricing_confidence IS DISTINCT FROM NEW.pricing_confidence
       OR OLD.currency IS DISTINCT FROM NEW.currency
       OR (OLD.metadata IS DISTINCT FROM NEW.metadata AND NOT grows)
       OR OLD.catalog_release_id IS DISTINCT FROM NEW.catalog_release_id
       OR OLD.catalog_deployment_id IS DISTINCT FROM NEW.catalog_deployment_id
       OR OLD.catalog_price_id IS DISTINCT FROM NEW.catalog_price_id
       OR OLD.catalog_digest IS DISTINCT FROM NEW.catalog_digest
    THEN RAISE EXCEPTION 'inference trace metadata is immutable'; END IF;
    RETURN NEW;
END;
$$;

-- As in 0155, except for realtime sessions: the session's own reservation
-- (response 0) is admitted and in flight; its responses' are neither, and
-- count their tokens, a hold's growth counted as it grows.
CREATE OR REPLACE FUNCTION gateway.count_rate_limited_reservation()
RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    was BOOLEAN;
    now_in BOOLEAN;
    skip UUID[] := '{}';
    change BIGINT := 0;
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.batch_id IS NULL THEN
            IF NEW.rate_lease_id IS NOT NULL
               AND NEW.rate_admitted_at BETWEEN now() AND clock_timestamp() THEN
                PERFORM pg_advisory_xact_lock_shared(1918989413, hashtext(NEW.rate_lease_id::text));
                SELECT l.policy_ids INTO skip
                FROM gateway.rate_limit_lease l
                WHERE l.id = NEW.rate_lease_id AND l.returned_at IS NULL
                  AND gateway.rate_lease_counts(
                      l.organization_id, l.team_id, l.service_account_id, l.admissions,
                      l.created_at, l.valid_until, NEW.organization_id, NEW.team_id,
                      NEW.service_account_id, NEW.batch_id, NEW.rate_lease_ticket,
                      NEW.rate_admitted_at);
                skip := COALESCE(skip, '{}');
            END IF;
            -- A realtime session's responses (D-039) are neither admitted
            -- nor in flight (the session's own reservation is both); their
            -- tokens are counted, on a release row as any other change.
            PERFORM gateway.count_rate_limit_policies(
                NEW.organization_id, NEW.team_id, NEW.service_account_id, NEW.api_key_id,
                CASE WHEN COALESCE(NEW.realtime_response, 0) > 0 THEN 0 ELSE 1 END,
                NEW.created_at,
                CASE WHEN NEW.state IN ('reserved', 'claimed')
                          AND COALESCE(NEW.realtime_response, 0) = 0 THEN 1 ELSE 0 END,
                CASE WHEN COALESCE(NEW.realtime_response, 0) > 0
                     THEN (get_byte(uuid_send(NEW.id), 15) % 16)::SMALLINT
                     ELSE 0::SMALLINT END,
                skip, COALESCE(NEW.token_bound, 0),
                COALESCE(NEW.tokens_counted_at, NEW.created_at));
        END IF;
        RETURN NULL;
    ELSIF TG_OP = 'UPDATE' THEN
        IF NEW.batch_id IS NOT NULL THEN
            RETURN NULL;
        END IF;
        was := OLD.state IN ('reserved', 'claimed') AND COALESCE(OLD.realtime_response, 0) = 0;
        now_in := NEW.state IN ('reserved', 'claimed') AND COALESCE(NEW.realtime_response, 0) = 0;
        IF OLD.state NOT IN ('settled', 'released') AND NEW.state IN ('settled', 'released')
           AND gateway.rate_limit_tokens_covered(
               NEW.organization_id, NEW.team_id, NEW.service_account_id, NEW.api_key_id) THEN
            change := gateway.rate_limit_reservation_tokens(
                NEW.organization_id, NEW.id, NEW.state, NEW.token_bound)
                - COALESCE(NEW.token_bound, 0);
        ELSIF NEW.state IN ('reserved', 'claimed')
           AND (COALESCE(NEW.token_bound, 0) <> COALESCE(OLD.token_bound, 0)
                OR NEW.tokens_counted_at IS DISTINCT FROM OLD.tokens_counted_at)
           AND gateway.rate_limit_tokens_covered(
               NEW.organization_id, NEW.team_id, NEW.service_account_id, NEW.api_key_id) THEN
            -- A realtime response's hold grew, and is counted now: its
            -- whole bound moves from the second it was counted at (where a
            -- window that has passed it ignores the change) to the current
            -- one, so settling, releasing and recounting it all find it at
            -- `tokens_counted_at`.
            IF COALESCE(NEW.tokens_counted_at, NEW.created_at)
               IS DISTINCT FROM COALESCE(OLD.tokens_counted_at, OLD.created_at) THEN
                PERFORM gateway.count_rate_limit_policies(
                    OLD.organization_id, OLD.team_id, OLD.service_account_id, OLD.api_key_id, 0,
                    OLD.created_at, 0, (get_byte(uuid_send(OLD.id), 15) % 16)::SMALLINT, '{}',
                    -COALESCE(OLD.token_bound, 0),
                    COALESCE(OLD.tokens_counted_at, OLD.created_at));
                change := COALESCE(NEW.token_bound, 0);
            ELSE
                change := COALESCE(NEW.token_bound, 0) - COALESCE(OLD.token_bound, 0);
            END IF;
        END IF;
        IF was <> now_in OR change <> 0 THEN
            PERFORM gateway.count_rate_limit_policies(
                NEW.organization_id, NEW.team_id, NEW.service_account_id, NEW.api_key_id, 0,
                NEW.created_at, CASE WHEN was = now_in THEN 0 WHEN now_in THEN 1 ELSE -1 END,
                (get_byte(uuid_send(NEW.id), 15) % 16)::SMALLINT, '{}', change,
                COALESCE(NEW.tokens_counted_at, NEW.created_at));
        END IF;
        RETURN NULL;
    ELSE
        IF OLD.batch_id IS NULL AND OLD.state IN ('reserved', 'claimed')
           AND COALESCE(OLD.realtime_response, 0) = 0 THEN
            PERFORM gateway.count_rate_limit_policies(
                OLD.organization_id, OLD.team_id, OLD.service_account_id, OLD.api_key_id, 0,
                OLD.created_at, -1, (get_byte(uuid_send(OLD.id), 15) % 16)::SMALLINT, '{}', 0,
                OLD.created_at);
        END IF;
        RETURN NULL;
    END IF;
END;
$$;

-- As in 0121, and on a token bound's or counted second's change too: a
-- realtime response's hold growing.
DROP TRIGGER accounting_reservation_rate_limit_count ON gateway.accounting_reservation;
CREATE TRIGGER accounting_reservation_rate_limit_count
    AFTER INSERT OR DELETE OR UPDATE OF state, token_bound, tokens_counted_at
    ON gateway.accounting_reservation
    FOR EACH ROW EXECUTE FUNCTION gateway.count_rate_limited_reservation();

-- As in 0150, except that a held realtime response's tokens may be counted
-- again later, when its hold grows.
CREATE OR REPLACE FUNCTION gateway.prevent_reservation_rate_lease_change()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.rate_lease_id IS DISTINCT FROM NEW.rate_lease_id
       OR OLD.rate_lease_ticket IS DISTINCT FROM NEW.rate_lease_ticket
       OR OLD.rate_admitted_at IS DISTINCT FROM NEW.rate_admitted_at
       OR OLD.api_key_id IS DISTINCT FROM NEW.api_key_id
       OR (OLD.tokens_counted_at IS DISTINCT FROM NEW.tokens_counted_at
           AND NOT (COALESCE(OLD.realtime_response, 0) > 0
                    AND OLD.state IN ('reserved', 'claimed') AND NEW.state = OLD.state
                    AND NEW.tokens_counted_at
                        >= COALESCE(OLD.tokens_counted_at, OLD.created_at))) THEN
        RAISE EXCEPTION 'a reservation''s rate-limit admission is immutable';
    END IF;
    RETURN NEW;
END;
$$;

-- As in 0155, the recount without a session's responses' admissions or
-- flight.
CREATE OR REPLACE FUNCTION gateway.seed_rate_limit_counter(policy UUID)
RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    org UUID;
    kind TEXT;
    team UUID;
    account UUID;
    api_key UUID;
    tpm INTEGER;
    top BIGINT := floor(extract(epoch FROM clock_timestamp()))::BIGINT;
    counted INTEGER[];
    flight BIGINT;
    tokens BIGINT[] := array_fill(0::BIGINT, ARRAY[61]);
BEGIN
    SELECT p.organization_id, p.scope_kind, p.team_id, p.service_account_id, p.api_key_id,
           p.tokens_per_minute
    INTO org, kind, team, account, api_key, tpm
    FROM gateway.rate_limit_policy p WHERE p.id = policy;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    -- The leases' locks and then the counter's, as in 0145.
    PERFORM pg_advisory_xact_lock_shared(1918989413, hashtext(l.id::text))
    FROM (SELECT l.id FROM gateway.rate_limit_lease l
          WHERE l.organization_id = org AND l.returned_at IS NULL
            AND policy = ANY (l.policy_ids)
          ORDER BY l.id) l;
    PERFORM 1 FROM gateway.rate_limit_counter c WHERE c.policy_id = policy FOR UPDATE;
    WITH active AS (
        SELECT l.* FROM gateway.rate_limit_lease l
        WHERE l.organization_id = org AND l.returned_at IS NULL AND policy = ANY (l.policy_ids)
    ), admitted AS (
        SELECT floor(extract(epoch FROM r.created_at))::BIGINT AS second, 1 AS n
        FROM gateway.accounting_reservation r
        WHERE r.organization_id = org AND r.batch_id IS NULL
          AND COALESCE(r.realtime_response, 0) = 0
          AND (kind = 'organization' OR (kind = 'team' AND r.team_id = team)
               OR (kind = 'service-account' AND r.service_account_id = account)
               OR (kind = 'api-key' AND r.api_key_id = api_key))
          AND r.created_at >= to_timestamp(top - 60)
          AND NOT EXISTS (
              SELECT 1 FROM active a
              WHERE a.id = r.rate_lease_id
                AND gateway.rate_lease_counts(
                    a.organization_id, a.team_id, a.service_account_id, a.admissions,
                    a.created_at, a.valid_until, r.organization_id, r.team_id,
                    r.service_account_id, r.batch_id, r.rate_lease_ticket, r.rate_admitted_at))
        UNION ALL
        SELECT floor(extract(epoch FROM b.created_at))::BIGINT, 1
        FROM gateway.batch b
        WHERE b.organization_id = org
          AND (kind = 'organization' OR (kind = 'team' AND b.team_id = team)
               OR (kind = 'service-account' AND b.service_account_id = account)
               OR (kind = 'api-key' AND b.api_key_id = api_key))
          AND b.created_at >= to_timestamp(top - 60)
        UNION ALL
        SELECT a.counted_second, a.admissions FROM active a
    )
    SELECT array_agg(
               (SELECT COALESCE(sum(a.n), 0) FROM admitted a WHERE a.second = g.second)::INTEGER
               ORDER BY g.second % 61)
    INTO counted
    FROM generate_series(top - 60, top) AS g(second);
    WITH active AS (
        SELECT l.* FROM gateway.rate_limit_lease l
        WHERE l.organization_id = org AND l.returned_at IS NULL AND policy = ANY (l.policy_ids)
    )
    SELECT (SELECT count(*)
            FROM gateway.accounting_reservation r
            WHERE r.organization_id = org AND r.batch_id IS NULL
              AND r.state IN ('reserved', 'claimed')
              AND COALESCE(r.realtime_response, 0) = 0
              AND (kind = 'organization' OR (kind = 'team' AND r.team_id = team)
                   OR (kind = 'service-account' AND r.service_account_id = account)
                   OR (kind = 'api-key' AND r.api_key_id = api_key))
              AND NOT EXISTS (
                  SELECT 1 FROM active a
                  WHERE a.id = r.rate_lease_id
                    AND gateway.rate_lease_counts(
                        a.organization_id, a.team_id, a.service_account_id, a.admissions,
                        a.created_at, a.valid_until, r.organization_id, r.team_id,
                        r.service_account_id, r.batch_id, r.rate_lease_ticket,
                        r.rate_admitted_at)))
         + (SELECT COALESCE(sum(a.admissions - (
                SELECT count(*) FROM gateway.accounting_reservation r
                WHERE r.rate_lease_id = a.id AND r.state NOT IN ('reserved', 'claimed')
                  AND gateway.rate_lease_counts(
                      a.organization_id, a.team_id, a.service_account_id, a.admissions,
                      a.created_at, a.valid_until, r.organization_id, r.team_id,
                      r.service_account_id, r.batch_id, r.rate_lease_ticket,
                      r.rate_admitted_at))), 0)
            FROM active a)
         + (SELECT COALESCE(sum(x.released), 0)
            FROM gateway.rate_limit_release x WHERE x.policy_id = policy)
    INTO flight;
    IF tpm IS NOT NULL THEN
        -- One statement, one snapshot: the reservations' tokens and what
        -- the release rows hold.
        -- Set-based: the window's reservations once, each settled or
        -- released one joined to its latest usage (by the usage index), as
        -- rate_limit_reservation_tokens counts it; the release rows' rings
        -- once; both summed per second.
        WITH counted_tokens AS (
            SELECT floor(extract(epoch FROM COALESCE(r.tokens_counted_at, r.created_at)))::BIGINT
                       AS second,
                   CASE WHEN r.state IN ('settled', 'released') THEN COALESCE(
                            u.tokens,
                            CASE WHEN r.state = 'released' THEN 0
                                 ELSE COALESCE(r.token_bound, 0) END)
                        ELSE COALESCE(r.token_bound, 0) END AS n
            FROM gateway.accounting_reservation r
            LEFT JOIN LATERAL (
                SELECT CASE WHEN a.input_tokens IS NOT NULL OR a.output_tokens IS NOT NULL
                            THEN COALESCE(a.input_tokens, 0) + COALESCE(a.output_tokens, 0)
                                 + COALESCE(a.reasoning_tokens, 0) + COALESCE(a.other_tokens, 0)
                       END AS tokens
                FROM gateway.accounting_usage a
                WHERE a.organization_id = r.organization_id AND a.reservation_id = r.id
                ORDER BY a.recorded_at DESC, a.id DESC
                LIMIT 1) u ON r.state IN ('settled', 'released')
            WHERE r.organization_id = org AND r.batch_id IS NULL
              AND (kind = 'organization' OR (kind = 'team' AND r.team_id = team)
                   OR (kind = 'service-account' AND r.service_account_id = account)
                   OR (kind = 'api-key' AND r.api_key_id = api_key))
              -- Counted in the window: a realtime response's hold, grown
              -- (and counted again) up to its expiry, at most an hour and
              -- two minutes after it was made.
              AND r.created_at >= to_timestamp(top - 3900)
              AND COALESCE(r.tokens_counted_at, r.created_at) >= to_timestamp(top - 60)
        ), per_second AS (
            SELECT t.second, sum(t.n) AS n FROM counted_tokens t GROUP BY t.second
        ), released AS (
            SELECT t.second, sum(t.tokens) AS n
            FROM gateway.rate_limit_release x,
                 gateway.rate_limit_ring_seconds(x.token_slots, x.token_last_second) t
            WHERE x.policy_id = policy
            GROUP BY t.second
        )
        SELECT array_agg((COALESCE(c.n, 0) - COALESCE(x.n, 0))::BIGINT ORDER BY g.second % 61)
        INTO tokens
        FROM generate_series(top - 60, top) AS g(second)
        LEFT JOIN per_second c ON c.second = g.second
        LEFT JOIN released x ON x.second = g.second;
    END IF;
    INSERT INTO gateway.rate_limit_counter
        (policy_id, in_flight, last_second, slots, token_last_second, token_slots)
    VALUES (policy, flight, top, counted, top, tokens)
    ON CONFLICT (policy_id) DO UPDATE
    SET in_flight = EXCLUDED.in_flight, last_second = EXCLUDED.last_second,
        slots = EXCLUDED.slots, token_last_second = EXCLUDED.token_last_second,
        token_slots = EXCLUDED.token_slots;
END;
$$;
