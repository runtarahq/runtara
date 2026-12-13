-- A run moved to another image of its workflow (a run upgrade): its key's
-- row, if it is the key's newest, names the new image.
--
-- `runtara_offer_run_key` already rewrites a key's row that is this run's
-- (`k.instance_id = EXCLUDED.instance_id`), so offering the run again is
-- all a rebind needs. The generation the run joined when it was bound is
-- kept: `run_label_generation_on_image` stamps it on insert only, and a
-- rebind is no new bind.
--
-- A key is the workflow's: a run is never rebound to another workflow's
-- image, which would give it a second key under that workflow.
CREATE OR REPLACE FUNCTION runtara_run_key_on_rebind() RETURNS TRIGGER
LANGUAGE plpgsql AS $$
DECLARE
    old_workflow TEXT;
    new_workflow TEXT;
BEGIN
    SELECT split_part(name, ':', 1) INTO old_workflow FROM images WHERE image_id = OLD.image_id;
    SELECT split_part(name, ':', 1) INTO new_workflow FROM images WHERE image_id = NEW.image_id;
    IF old_workflow IS DISTINCT FROM new_workflow THEN
        RAISE EXCEPTION 'run % is rebound only to an image of its own workflow', NEW.instance_id;
    END IF;
    PERFORM runtara_offer_run_key(NEW.instance_id);
    RETURN NULL;
END
$$;

CREATE TRIGGER run_keys_on_rebind
    AFTER UPDATE OF image_id ON instance_images
    FOR EACH ROW WHEN (NEW.image_id IS DISTINCT FROM OLD.image_id)
    EXECUTE FUNCTION runtara_run_key_on_rebind();
