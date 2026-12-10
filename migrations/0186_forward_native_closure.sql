-- Internal forward-only fencing. No scope is enrolled by this migration.
-- A local closure says nothing about past admission, execution or settlement.
-- Bounded lock wait: never queue live accounting behind a long transaction
-- (the runner retries 55P03). The new columns are metadata-only; the CHECK is
-- NOT VALID here so no scan runs under ACCESS EXCLUSIVE. It still applies to
-- every new or updated row; 0188 validates it under SHARE UPDATE EXCLUSIVE and
-- 0187 builds the namespace index concurrently.
SET LOCAL lock_timeout = '3s';
ALTER TABLE gateway.accounting_reservation
 ADD COLUMN native_root_reservation_id UUID,
 ADD COLUMN native_root_idempotency_key TEXT,
 ADD CONSTRAINT accounting_native_root_complete CHECK (
  (native_root_reservation_id IS NULL) = (native_root_idempotency_key IS NULL)) NOT VALID;

CREATE TABLE gateway.native_admission_scope (
 organization_id UUID NOT NULL,
 service_account_id UUID NOT NULL,
 guard_version SMALLINT NOT NULL CHECK (guard_version = 1),
 guard_definition_md5 TEXT NOT NULL,
 enrolled_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
 admission_policy TEXT NOT NULL DEFAULT 'FORWARD_ONLY' CHECK (admission_policy = 'FORWARD_ONLY'),
 historical_coverage TEXT NOT NULL DEFAULT 'UNVERIFIED' CHECK (historical_coverage = 'UNVERIFIED'),
 PRIMARY KEY (organization_id, service_account_id)
);
CREATE TABLE gateway.native_admission_closure (
 organization_id UUID NOT NULL,
 service_account_id UUID NOT NULL,
 idempotency_key TEXT NOT NULL CHECK (length(btrim(idempotency_key)) > 0 AND octet_length(idempotency_key) <= 255),
 closed_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY (organization_id, service_account_id, idempotency_key)
);
-- Retained evidence has no cascading foreign keys and no retention escape.
CREATE TRIGGER native_admission_scope_immutable BEFORE UPDATE OR DELETE
 ON gateway.native_admission_scope FOR EACH ROW EXECUTE FUNCTION gateway.retain_end_user_admission_receipt();
CREATE TRIGGER native_admission_scope_no_truncate BEFORE TRUNCATE
 ON gateway.native_admission_scope FOR EACH STATEMENT EXECUTE FUNCTION gateway.retain_end_user_admission_receipt();
CREATE TRIGGER native_admission_closure_immutable BEFORE UPDATE OR DELETE
 ON gateway.native_admission_closure FOR EACH ROW EXECUTE FUNCTION gateway.retain_end_user_admission_receipt();
CREATE TRIGGER native_admission_closure_no_truncate BEFORE TRUNCATE
 ON gateway.native_admission_closure FOR EACH STATEMENT EXECUTE FUNCTION gateway.retain_end_user_admission_receipt();

CREATE FUNCTION gateway.native_admission_catalog_valid(o UUID, s UUID) RETURNS BOOLEAN
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE scope gateway.native_admission_scope%ROWTYPE; rel REGCLASS; t RECORD;
 name TEXT := 'a00_native_scope_' || md5(o::text || ':' || s::text);
BEGIN
 IF o IS NULL OR s IS NULL THEN RETURN FALSE; END IF;
 SELECT * INTO scope FROM gateway.native_admission_scope WHERE organization_id=o AND service_account_id=s;
 IF NOT FOUND OR scope.guard_version <> 1 THEN RETURN FALSE; END IF;
 IF scope.guard_definition_md5 <> md5(pg_get_functiondef('gateway.guard_native_admission_scope()'::regprocedure))
 OR NOT EXISTS (SELECT 1 FROM pg_proc WHERE oid='gateway.guard_native_admission_scope()'::regprocedure
                AND provolatile='v' AND prosecdef AND proconfig=ARRAY['search_path=pg_catalog, pg_temp']) THEN RETURN FALSE; END IF;
 FOREACH rel IN ARRAY ARRAY['gateway.accounting_reservation'::regclass,
                           'gateway.end_user_admission_receipt'::regclass,
                           'gateway.native_admission_closure'::regclass] LOOP
  SELECT * INTO t FROM pg_trigger WHERE tgrelid=rel AND tgname=name;
  IF NOT FOUND THEN RETURN FALSE; END IF;
  IF t.tgenabled <> 'O' OR t.tgisinternal OR t.tgtype <> 23 OR t.tgnargs <> 3
   OR t.tgfoid <> 'gateway.guard_native_admission_scope()'::regprocedure
   OR t.tgqual IS NOT NULL
   -- tgargs uses NUL separators; PostgreSQL TEXT cannot contain NUL.
   OR t.tgargs <> convert_to(o::text,'UTF8') || decode('00','hex') || convert_to(s::text,'UTF8') || decode('00','hex') || decode('3100','hex')
  THEN RETURN FALSE; END IF;
  IF EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid=rel AND NOT tgisinternal
             AND tgenabled <> 'D' AND (tgtype & 3)=3 AND (tgtype & 20)<>0 AND tgname < name
             AND tgfoid <> 'gateway.guard_native_admission_scope()'::regprocedure)
  THEN RETURN FALSE; END IF;
 END LOOP;
 RETURN TRUE;
END $$;

CREATE FUNCTION gateway.guard_native_admission_scope() RETURNS TRIGGER
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE o UUID := TG_ARGV[0]::uuid; s UUID := TG_ARGV[1]::uuid;
 key TEXT; root UUID; parent gateway.accounting_reservation%ROWTYPE;
BEGIN
 -- Catalog arguments recognize protection even across an old MVCC snapshot.
 -- UPDATE checks both OLD and NEW so namespace movement cannot escape a guard.
 IF TG_OP='UPDATE' THEN
  IF (OLD.organization_id=o AND OLD.service_account_id=s)
    OR (NEW.organization_id=o AND NEW.service_account_id=s) THEN
   IF OLD.organization_id IS DISTINCT FROM NEW.organization_id OR OLD.service_account_id IS DISTINCT FROM NEW.service_account_id
    OR OLD.idempotency_key IS DISTINCT FROM NEW.idempotency_key THEN RAISE EXCEPTION 'native_namespace_immutable'; END IF;
  ELSE RETURN NEW; END IF;
 ELSE
  IF NEW.organization_id IS DISTINCT FROM o OR NEW.service_account_id IS DISTINCT FROM s THEN RETURN NEW; END IF;
 END IF;
 IF current_setting('transaction_isolation') <> 'read committed' THEN
  RAISE EXCEPTION 'native_read_committed_required' USING ERRCODE='0A000';
 END IF;
 IF NOT gateway.native_admission_catalog_valid(o,s) THEN RAISE EXCEPTION 'native_catalog_unavailable'; END IF;
 key := NEW.idempotency_key;
 IF TG_TABLE_NAME='accounting_reservation' THEN
  IF TG_OP='UPDATE' THEN
   IF OLD.id IS DISTINCT FROM NEW.id
    OR OLD.native_root_reservation_id IS DISTINCT FROM NEW.native_root_reservation_id
    OR OLD.native_root_idempotency_key IS DISTINCT FROM NEW.native_root_idempotency_key
    OR OLD.failover_of IS DISTINCT FROM NEW.failover_of THEN RAISE EXCEPTION 'native_lineage_immutable'; END IF;
   -- Existing NULL lineage remains unverified. Normal settlement is unaffected.
   RETURN NEW;
  END IF;
  root := NEW.id;
  IF NEW.failover_of IS NOT NULL THEN
   SELECT * INTO parent FROM gateway.accounting_reservation WHERE id=NEW.failover_of
    AND organization_id=o AND service_account_id=s;
   IF NOT FOUND OR parent.native_root_reservation_id IS NULL THEN RAISE EXCEPTION 'native_parent_unknown'; END IF;
   root := parent.native_root_reservation_id; key := parent.native_root_idempotency_key;
  END IF;
 END IF;
 -- Separate SPI command: never block after legacy budget/failed-row locks.
 IF NOT pg_try_advisory_xact_lock(hashtextextended(o::text || ':' || s::text || ':' || key,0)) THEN
  RAISE EXCEPTION 'native_namespace_busy' USING ERRCODE='55P03';
 END IF;
 -- A continuation's own attempt key is also an inspected namespace: lock and
 -- check it too, so a closed key never gains an accounting row.
 IF TG_TABLE_NAME='accounting_reservation' AND NEW.idempotency_key IS DISTINCT FROM key THEN
  IF NOT pg_try_advisory_xact_lock(hashtextextended(o::text || ':' || s::text || ':' || NEW.idempotency_key,0)) THEN
   RAISE EXCEPTION 'native_namespace_busy' USING ERRCODE='55P03';
  END IF;
 END IF;
 -- VOLATILE SPI statements below refresh their RC snapshots after the lock.
 IF EXISTS (SELECT 1 FROM gateway.native_admission_closure WHERE organization_id=o AND service_account_id=s
            AND (idempotency_key=key OR (TG_TABLE_NAME='accounting_reservation' AND idempotency_key=NEW.idempotency_key)))
 THEN RAISE EXCEPTION 'native_future_closed'; END IF;
 IF TG_TABLE_NAME='native_admission_closure' THEN
  IF EXISTS (SELECT 1 FROM gateway.end_user_admission_receipt WHERE organization_id=o AND service_account_id=s AND idempotency_key=key)
   OR EXISTS (SELECT 1 FROM gateway.accounting_reservation WHERE organization_id=o AND service_account_id=s
              AND (idempotency_key=key OR native_root_idempotency_key=key)) THEN RAISE EXCEPTION 'native_admission_present'; END IF;
  IF NOT pg_try_advisory_xact_lock(hashtextextended('gateway:native-closure-capacity:v1',0)) THEN
   RAISE EXCEPTION 'native_closure_capacity_busy' USING ERRCODE='55P03';
  END IF;
  IF (SELECT count(*) FROM gateway.native_admission_closure)>=100000
   OR (SELECT count(*) FROM gateway.native_admission_closure WHERE organization_id=o)>=10000 THEN RAISE EXCEPTION 'native_closure_capacity'; END IF;
 ELSIF TG_TABLE_NAME='accounting_reservation' THEN
  IF NEW.failover_of IS NULL AND EXISTS (SELECT 1 FROM gateway.end_user_admission_receipt WHERE organization_id=o AND service_account_id=s AND idempotency_key=key)
   THEN RAISE EXCEPTION 'native_admission_present'; END IF;
  -- A purged root's retained descendants still name its original namespace.
  -- A replacement root under that key would become their live root, so refuse
  -- it. Reusing only the id under another key cannot adopt them: the live-root
  -- check below matches both the id and the original key.
  IF NEW.failover_of IS NULL AND EXISTS (SELECT 1 FROM gateway.accounting_reservation WHERE organization_id=o AND service_account_id=s
                                         AND native_root_idempotency_key=key)
   THEN RAISE EXCEPTION 'native_root_namespace_retained'; END IF;
  IF NEW.failover_of IS NOT NULL THEN
   -- Purged roots cannot be recreated through a retained descendant. Both
   -- locks refuse contention rather than waiting behind legacy row locks.
   PERFORM 1 FROM gateway.accounting_reservation WHERE id=root AND organization_id=o AND service_account_id=s
    AND idempotency_key=key AND native_root_reservation_id=id AND native_root_idempotency_key=key FOR KEY SHARE NOWAIT;
   IF NOT FOUND THEN RAISE EXCEPTION 'native_root_unknown'; END IF;
   PERFORM 1 FROM gateway.accounting_reservation WHERE id=NEW.failover_of AND organization_id=o AND service_account_id=s
    AND native_root_reservation_id=root AND native_root_idempotency_key=key FOR KEY SHARE NOWAIT;
   IF NOT FOUND THEN RAISE EXCEPTION 'native_parent_unknown'; END IF;
  END IF;
  NEW.native_root_reservation_id := root; NEW.native_root_idempotency_key := key;
 ELSE
  IF NOT EXISTS (SELECT 1 FROM gateway.accounting_reservation WHERE id=NEW.reservation_id AND organization_id=o AND service_account_id=s
                 AND native_root_reservation_id=id AND native_root_idempotency_key=key) THEN RAISE EXCEPTION 'native_receipt_root_unknown'; END IF;
 END IF;
 RETURN NEW;
END $$;

-- Prevent invented lineage outside enrollment and preserve retained lineage
-- after ordinary accounting settlement. NULL historical rows stay NULL.
CREATE FUNCTION gateway.retain_native_root_metadata() RETURNS TRIGGER
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 IF TG_OP='UPDATE' THEN
  IF OLD.native_root_reservation_id IS DISTINCT FROM NEW.native_root_reservation_id
   OR OLD.native_root_idempotency_key IS DISTINCT FROM NEW.native_root_idempotency_key
   THEN RAISE EXCEPTION 'native_lineage_immutable'; END IF;
 ELSIF NEW.native_root_reservation_id IS NOT NULL THEN
  IF NOT gateway.native_admission_catalog_valid(NEW.organization_id,NEW.service_account_id)
   THEN RAISE EXCEPTION 'native_lineage_unenrolled'; END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER z00_native_root_metadata BEFORE INSERT OR UPDATE
 ON gateway.accounting_reservation FOR EACH ROW EXECUTE FUNCTION gateway.retain_native_root_metadata();

-- Administrator-only explicit catalog enrollment. Bounded to 64 scopes because
-- each relation checks one trigger per enrolled scope. No runtime grant.
CREATE FUNCTION gateway.enroll_forward_native_scope(o UUID,s UUID) RETURNS VOID
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE rel REGCLASS; name TEXT := 'a00_native_scope_' || md5(o::text || ':' || s::text);
BEGIN
 IF o IS NULL OR s IS NULL THEN RAISE EXCEPTION 'native_scope_required'; END IF;
 IF current_setting('transaction_isolation') <> 'read committed' THEN RAISE EXCEPTION 'native_read_committed_required' USING ERRCODE='0A000'; END IF;
 LOCK TABLE gateway.accounting_reservation, gateway.end_user_admission_receipt,
  gateway.native_admission_closure, gateway.native_admission_scope IN SHARE ROW EXCLUSIVE MODE NOWAIT;
 IF EXISTS (SELECT 1 FROM gateway.native_admission_scope WHERE organization_id=o AND service_account_id=s) THEN
  IF NOT gateway.native_admission_catalog_valid(o,s) THEN RAISE EXCEPTION 'native_catalog_unavailable'; END IF;
  RETURN;
 END IF;
 IF (SELECT count(*) FROM gateway.native_admission_scope)>=64 THEN RAISE EXCEPTION 'native_scope_capacity'; END IF;
 -- A new enrollment cannot legitimize lineage invented before its catalog
 -- guard existed, or silently repair a partial registry/catalog restore.
 IF EXISTS (SELECT 1 FROM gateway.accounting_reservation WHERE organization_id=o AND service_account_id=s
            AND native_root_reservation_id IS NOT NULL) THEN RAISE EXCEPTION 'native_preexisting_lineage_unverified'; END IF;
 FOREACH rel IN ARRAY ARRAY['gateway.accounting_reservation'::regclass,'gateway.end_user_admission_receipt'::regclass,'gateway.native_admission_closure'::regclass] LOOP
  EXECUTE format('CREATE TRIGGER %I BEFORE INSERT OR UPDATE ON %s FOR EACH ROW EXECUTE FUNCTION gateway.guard_native_admission_scope(%L,%L,%L)',name,rel,o::text,s::text,'1');
 END LOOP;
 INSERT INTO gateway.native_admission_scope(organization_id,service_account_id,guard_version,guard_definition_md5)
 VALUES(o,s,1,md5(pg_get_functiondef('gateway.guard_native_admission_scope()'::regprocedure)));
 IF NOT gateway.native_admission_catalog_valid(o,s) THEN RAISE EXCEPTION 'native_catalog_unavailable'; END IF;
END $$;

CREATE FUNCTION gateway.inspect_native_admission(o UUID,s UUID,k TEXT) RETURNS JSONB
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE accepted BOOLEAN; accounted BOOLEAN; closed BOOLEAN; native BOOLEAN; state TEXT;
BEGIN
 IF current_setting('transaction_isolation')<>'read committed' THEN RAISE EXCEPTION 'native_read_committed_required' USING ERRCODE='0A000'; END IF;
 IF o IS NULL OR s IS NULL OR k IS NULL OR length(btrim(k))=0 OR octet_length(k)>255 THEN RAISE EXCEPTION 'native_namespace_required'; END IF;
 IF NOT pg_try_advisory_xact_lock(hashtextextended(o::text || ':' || s::text || ':' || k,0)) THEN
  RAISE EXCEPTION 'native_namespace_busy' USING ERRCODE='55P03';
 END IF;
 IF NOT gateway.native_admission_catalog_valid(o,s) THEN RAISE EXCEPTION 'native_catalog_unavailable'; END IF;
 SELECT EXISTS(SELECT 1 FROM gateway.end_user_admission_receipt WHERE organization_id=o AND service_account_id=s AND idempotency_key=k),
  EXISTS(SELECT 1 FROM gateway.end_user_admission_receipt WHERE organization_id=o AND service_account_id=s AND idempotency_key=k AND native_binding_version=1),
  EXISTS(SELECT 1 FROM gateway.accounting_reservation WHERE organization_id=o AND service_account_id=s AND (idempotency_key=k OR native_root_idempotency_key=k)),
  EXISTS(SELECT 1 FROM gateway.native_admission_closure WHERE organization_id=o AND service_account_id=s AND idempotency_key=k)
 INTO accepted,native,accounted,closed;
 state := CASE WHEN closed AND (accepted OR accounted) THEN 'INTEGRITY_CONFLICT'
  WHEN native THEN 'RETAINED_NATIVE_V1_ACCEPTANCE' WHEN accepted THEN 'NAMESPACE_ACCEPTANCE'
  WHEN accounted THEN 'CURRENT_ACCOUNTING' WHEN closed THEN 'FUTURE_CLOSED_LOCAL' ELSE 'UNKNOWN' END;
 RETURN jsonb_build_object('state',state,'past_acceptance','UNKNOWN','proof_eligible',false);
END $$;
CREATE FUNCTION gateway.close_future_native_admission(o UUID,s UUID,k TEXT) RETURNS JSONB
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE observation JSONB;
BEGIN
 observation := gateway.inspect_native_admission(o,s,k);
 IF observation->>'state'='UNKNOWN' THEN
  INSERT INTO gateway.native_admission_closure(organization_id,service_account_id,idempotency_key) VALUES(o,s,k);
  observation := gateway.inspect_native_admission(o,s,k);
 END IF;
 RETURN observation;
END $$;

REVOKE ALL ON gateway.native_admission_scope, gateway.native_admission_closure FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.native_admission_catalog_valid(UUID,UUID) FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.guard_native_admission_scope() FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.retain_native_root_metadata() FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.enroll_forward_native_scope(UUID,UUID) FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.inspect_native_admission(UUID,UUID,TEXT) FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.close_future_native_admission(UUID,UUID,TEXT) FROM PUBLIC;
