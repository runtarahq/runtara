-- Persist the onboarding starter suggestion ID on pending start triggers so
-- creating a workflow from a suggested starter scaffolds its starter template (SYN-986).
ALTER TABLE invocation_trigger
    ADD COLUMN IF NOT EXISTS suggestion_id TEXT;
