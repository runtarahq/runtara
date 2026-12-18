-- Allow users to skip / defer initial onboarding and explore the workspace first (SYN-964).
ALTER TABLE onboarding_setup
    ADD COLUMN IF NOT EXISTS skipped_at TIMESTAMPTZ;
