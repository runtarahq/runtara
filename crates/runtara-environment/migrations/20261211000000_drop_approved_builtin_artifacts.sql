-- Retire approved_builtin_artifacts: presigned URLs are generated directly
-- by seal via POST /v1/connections/{id}/presign rather than TrustedExecutor.
DROP TRIGGER IF EXISTS approved_builtin_artifacts_append_only ON approved_builtin_artifacts;
DROP TABLE IF EXISTS approved_builtin_artifacts;
DROP FUNCTION IF EXISTS approved_builtin_artifacts_append_only();
