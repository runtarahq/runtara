-- Native DSL 4.0 Lisp workflow source and decoupled visual LayoutSidecar.
-- Existing JSON DSL 3.9 rows keep lisp_source = NULL; Lisp workflows store
-- their canonical Clojure source in lisp_source and optional canvas layout in
-- layout_sidecar, with lightweight metadata summary in definition.
ALTER TABLE workflow_definitions
    ADD COLUMN IF NOT EXISTS lisp_source TEXT,
    ADD COLUMN IF NOT EXISTS layout_sidecar JSONB;
