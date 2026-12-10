-- Retire workflow_compilations.trusted_pins along with TrustedExecutor.
ALTER TABLE workflow_compilations
    DROP COLUMN IF EXISTS trusted_pins;
