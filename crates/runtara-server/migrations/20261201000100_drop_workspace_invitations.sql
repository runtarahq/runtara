-- Invitations were recorded but never sent or accepted: drop them, and the
-- invitations onboarding staged.
DROP TABLE IF EXISTS workspace_invitations;

ALTER TABLE onboarding_setup DROP COLUMN IF EXISTS staged_invitations;
