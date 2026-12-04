-- Removing a record (`docs/workflow-records.md`, "Removing records"): a
-- removal starts its label's next generation. Each run belongs to the
-- generation its label had when the run was bound to its image, and reads and
-- writes only that generation's `run_keys` row. A removed generation's row is
-- marked (`removed_at`) and read by no one but its own runs, which go on to
-- their end untouched; the cleanup worker deletes it once none of them is
-- left. Nothing waits for a removal and a removal waits for nothing but the
-- label's lock.

-- The current generation of each label that has been removed at least once;
-- a label with no row is in generation 0. `purge_below`: runs of a
-- generation below it are deleted once they end, not kept for retention.
CREATE TABLE run_label_generations (
    tenant_id TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    run_label VARCHAR(1024) NOT NULL,
    generation INTEGER NOT NULL,
    removed_at TIMESTAMPTZ NOT NULL,
    purge_below INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (tenant_id, workflow_id, run_label)
);

ALTER TABLE run_label_generations ENABLE ROW LEVEL SECURITY;
ALTER TABLE run_label_generations FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON run_label_generations
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

-- The generation a run belongs to, kept with its image binding.
ALTER TABLE instance_images ADD COLUMN label_generation INTEGER NOT NULL DEFAULT 0;

-- A row per label and generation; at most one not removed, which the
-- label's lock keeps so (`runtara_offer_run_key`, `runtara_remove_run_label`).
-- The index of live rows is not unique: an upsert resolves its conflict on
-- one unique index only and raises on any other, so two runs of a label
-- offered at once would fail on whichever the upsert did not name.
ALTER TABLE run_keys
    ADD COLUMN generation INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN removed_at TIMESTAMPTZ;
ALTER TABLE run_keys DROP CONSTRAINT run_keys_pkey;
ALTER TABLE run_keys ADD PRIMARY KEY (tenant_id, workflow_id, run_label, generation);
CREATE INDEX run_keys_live_idx ON run_keys (tenant_id, workflow_id, run_label)
    WHERE removed_at IS NULL;
CREATE INDEX run_keys_removed_idx ON run_keys (removed_at) WHERE removed_at IS NOT NULL;

-- The generation `label` of `workflow` is in now.
CREATE OR REPLACE FUNCTION runtara_label_generation(tenant TEXT, workflow TEXT, label TEXT)
RETURNS INTEGER
LANGUAGE sql STABLE AS $$
    SELECT coalesce((
        SELECT g.generation FROM run_label_generations g
         WHERE g.tenant_id = tenant AND g.workflow_id = workflow AND g.run_label = label
    ), 0)
$$;

-- A run joins its label's current generation when it is bound to its image,
-- under the label's lock (shared: binds do not wait for one another), so a
-- removal is wholly on one side of the bind or the other.
CREATE OR REPLACE FUNCTION runtara_stamp_label_generation() RETURNS TRIGGER
LANGUAGE plpgsql AS $$
DECLARE
    tenant TEXT;
    workflow TEXT;
    label TEXT;
BEGIN
    SELECT i.tenant_id, split_part(img.name, ':', 1), i.run_label
      INTO tenant, workflow, label
      FROM instances i
      JOIN images img ON img.image_id = NEW.image_id
     WHERE i.instance_id = NEW.instance_id;
    IF label IS NULL THEN
        RETURN NEW;
    END IF;
    -- Shared with every other bind of the label, exclusive with a removal
    -- (`runtara_remove_run_label`): a removal is wholly before this bind, and
    -- the run joins the next generation, or wholly after the bind's
    -- transaction, and finds the run's row there to mark.
    PERFORM pg_advisory_xact_lock_shared(
        hashtextextended(tenant || chr(31) || workflow || chr(31) || label, 0));
    NEW.label_generation := runtara_label_generation(tenant, workflow, label);
    RETURN NEW;
END
$$;

CREATE TRIGGER run_label_generation_on_image
    BEFORE INSERT ON instance_images
    FOR EACH ROW EXECUTE FUNCTION runtara_stamp_label_generation();

-- A label given to a run after it was bound to its image: the run joins
-- that label's current generation, then offers itself.
CREATE OR REPLACE FUNCTION runtara_run_key_on_label() RETURNS TRIGGER
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.run_label IS NOT NULL THEN
        PERFORM pg_advisory_xact_lock_shared(hashtextextended(
            NEW.tenant_id || chr(31) || split_part(img.name, ':', 1) || chr(31) || NEW.run_label, 0))
           FROM instance_images ii JOIN images img ON img.image_id = ii.image_id
          WHERE ii.instance_id = NEW.instance_id;
    END IF;
    UPDATE instance_images ii
       SET label_generation = runtara_label_generation(
               NEW.tenant_id, split_part(img.name, ':', 1), NEW.run_label)
      FROM images img
     WHERE ii.instance_id = NEW.instance_id AND img.image_id = ii.image_id
       AND NEW.run_label IS NOT NULL;
    PERFORM runtara_offer_run_key(NEW.instance_id);
    RETURN NULL;
END
$$;

DROP TRIGGER run_keys_on_label ON instances;
CREATE TRIGGER run_keys_on_label
    AFTER UPDATE OF run_label ON instances
    FOR EACH ROW WHEN (NEW.run_label IS DISTINCT FROM OLD.run_label)
    EXECUTE FUNCTION runtara_run_key_on_label();

-- Offers one run as its generation's newest. A run of a removed generation
-- offers itself to that generation's row, which is marked removed when it is
-- first written after the removal too.
--
-- Under the label's lock, shared, as a bind is: a removal is wholly before
-- the offer, which then reads the removal's generation and marks a removed
-- generation's row as it writes it, or wholly after the offer's transaction,
-- and marks the row the offer wrote. Without it an offer that began before a
-- removal committed would read the generation as it was and write a removed
-- generation's row live beside the next generation's.
CREATE OR REPLACE FUNCTION runtara_offer_run_key(offered TEXT) RETURNS VOID
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(hashtextextended(
            i.tenant_id || chr(31) || split_part(img.name, ':', 1) || chr(31) || i.run_label, 0))
       FROM instances i
       JOIN instance_images ii ON ii.instance_id = i.instance_id
       JOIN images img ON img.image_id = ii.image_id
      WHERE i.instance_id = offered AND i.run_label IS NOT NULL;
    INSERT INTO run_keys AS k
        (tenant_id, workflow_id, run_label, generation, removed_at, instance_id, image_name,
         run_created_at, state, state_updated_at, status, started_at, finished_at)
    SELECT i.tenant_id, split_part(img.name, ':', 1), i.run_label, ii.label_generation,
           CASE WHEN g.generation > ii.label_generation THEN g.removed_at END,
           i.instance_id, img.name,
           i.created_at, s.state, s.state_updated_at, i.status::text, i.started_at, i.finished_at
      FROM instances i
      JOIN instance_images ii ON ii.instance_id = i.instance_id
      JOIN images img ON img.image_id = ii.image_id
      LEFT JOIN instance_state s ON s.instance_id = i.instance_id
      LEFT JOIN run_label_generations g
        ON g.tenant_id = i.tenant_id
       AND g.workflow_id = split_part(img.name, ':', 1)
       AND g.run_label = i.run_label
     WHERE i.instance_id = offered
       AND i.run_label IS NOT NULL
       AND NOT EXISTS (
           SELECT 1 FROM instance_launches w
            WHERE w.instance_id = i.instance_id AND w.state = 'waiting'
       )
    ON CONFLICT (tenant_id, workflow_id, run_label, generation) DO UPDATE
       SET instance_id = EXCLUDED.instance_id,
           image_name = EXCLUDED.image_name,
           run_created_at = EXCLUDED.run_created_at,
           state = EXCLUDED.state,
           state_updated_at = EXCLUDED.state_updated_at,
           status = EXCLUDED.status,
           started_at = EXCLUDED.started_at,
           finished_at = EXCLUDED.finished_at
     WHERE k.instance_id = EXCLUDED.instance_id
        OR (coalesce(EXCLUDED.state_updated_at, '-infinity'), EXCLUDED.run_created_at, EXCLUDED.instance_id)
         > (coalesce(k.state_updated_at, '-infinity'), k.run_created_at, k.instance_id);
END
$$;

-- A run carries the state of its own generation: a run started before a
-- removal what its predecessors left, a run started after it nothing.
CREATE OR REPLACE FUNCTION runtara_carry_label_state(
    tenant TEXT, workflow TEXT, label TEXT, instance TEXT
) RETURNS VOID
LANGUAGE sql AS $$
    INSERT INTO instance_state (instance_id, state)
    SELECT instance, k.state
      FROM run_keys k
      JOIN instance_images ii ON ii.instance_id = instance
     WHERE k.tenant_id = tenant AND k.workflow_id = workflow AND k.run_label = label
       AND k.generation = ii.label_generation
       AND k.instance_id <> instance AND k.state IS NOT NULL
    ON CONFLICT (instance_id) DO NOTHING
$$;

-- Remove the record `label` of `workflow`: mark its row and start the next
-- generation. Under the label's lock, exclusive: no bind of the label is
-- halfway through. With `purge`, the removed generations' runs are deleted as they
-- end rather than kept for retention. Returns the new generation.
CREATE OR REPLACE FUNCTION runtara_remove_run_label(
    tenant TEXT, workflow TEXT, label TEXT, purge BOOLEAN
) RETURNS INTEGER
LANGUAGE plpgsql AS $$
DECLARE
    next_generation INTEGER;
BEGIN
    PERFORM runtara_label_lock(tenant, workflow, label);
    UPDATE run_keys SET removed_at = NOW()
     WHERE tenant_id = tenant AND workflow_id = workflow AND run_label = label
       AND removed_at IS NULL;
    INSERT INTO run_label_generations AS g
        (tenant_id, workflow_id, run_label, generation, removed_at, purge_below)
    VALUES (tenant, workflow, label, 1, NOW(), CASE WHEN purge THEN 1 ELSE 0 END)
    ON CONFLICT (tenant_id, workflow_id, run_label) DO UPDATE
       SET generation = g.generation + 1,
           removed_at = NOW(),
           purge_below = CASE WHEN purge THEN g.generation + 1 ELSE g.purge_below END
    RETURNING generation INTO next_generation;
    RETURN next_generation;
END
$$;
