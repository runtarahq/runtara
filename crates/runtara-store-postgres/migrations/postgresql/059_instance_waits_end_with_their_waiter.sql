-- A run that ends takes its own waits with it. A wait is kept for its waiter
-- to read and then release once its result is recorded; a waiter that
-- completes, fails or is cancelled while one is open, or before it released
-- one, never does, and its rows stayed until the run itself was pruned.
--
-- Deleted in the transaction that ends the run, by whoever writes the
-- status (raw SQL included), as 040's wake trigger is fired. Only the rows
-- the run is the waiter of go: a wait of another run on this one (a parent
-- waiting for it) is keyed by that other run, and is what 040's trigger
-- wakes. The target rows of the deleted waits are left to the reconciler,
-- which prunes those of waits that are gone, so that ending a run never
-- waits on a target row a finishing run is nudging.
--
-- A retry from a step makes the run live again and registers what it
-- waits for afresh.
-- Never modifies committed migrations 001..058.

CREATE OR REPLACE FUNCTION release_finished_waiter_waits() RETURNS trigger AS $$
BEGIN
    DELETE FROM instance_waits WHERE waiter_instance_id = NEW.instance_id;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS instance_waits_release_on_waiter_finish ON instances;
CREATE TRIGGER instance_waits_release_on_waiter_finish
    AFTER UPDATE OF status ON instances
    FOR EACH ROW
    WHEN (NEW.status IN ('completed', 'failed', 'cancelled')
          AND OLD.status NOT IN ('completed', 'failed', 'cancelled'))
    EXECUTE FUNCTION release_finished_waiter_waits();

-- The rows runs that already ended left behind: every tenant's, asked for
-- by name.
SELECT set_config('runtara.all_tenants', 'on', true);
DELETE FROM instance_waits AS w
USING instances AS i
WHERE i.instance_id = w.waiter_instance_id
  AND i.status IN ('completed', 'failed', 'cancelled');
