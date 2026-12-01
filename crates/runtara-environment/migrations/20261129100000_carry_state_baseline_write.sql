-- Record carried label state as a synthetic non-truncatable baseline row in
-- `instance_state_writes` (`operation_id = repeat('0', 64)`) so
-- `prepare_retry_from_step` rebuilds `instance_state` on top of the carried
-- baseline instead of erasing carried keys.
CREATE OR REPLACE FUNCTION runtara_carry_label_state(
    tenant TEXT, workflow TEXT, label TEXT, instance TEXT
) RETURNS VOID
LANGUAGE plpgsql AS $$
DECLARE
    carried JSONB;
BEGIN
    SELECT k.state INTO carried
      FROM run_keys k
     WHERE k.tenant_id = tenant AND k.workflow_id = workflow AND k.run_label = label
       AND k.instance_id <> instance AND k.state IS NOT NULL;
    IF carried IS NULL THEN
        RETURN;
    END IF;

    INSERT INTO instance_state (instance_id, tenant_id, state)
    VALUES (instance, tenant, carried)
    ON CONFLICT (instance_id) DO NOTHING;

    IF FOUND THEN
        INSERT INTO instance_state_writes (instance_id, tenant_id, operation_id, patch)
        VALUES (instance, tenant, repeat('0', 64), carried)
        ON CONFLICT (instance_id, operation_id) DO NOTHING;
    END IF;
END
$$;
