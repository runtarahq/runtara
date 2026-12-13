-- When a sleeping run's wake was last claimed, until when the claim holds:
-- the wake scheduler sets it with the lease it gives the wake (the same time
-- it moves `sleep_until` to). Until then the run is about to be launched,
-- though it still reads as parked: a move onto another version
-- (`run_upgrade`) is refused while it holds. A wake queued in time launches
-- the run, and one held back lets the claim lapse, so nothing clears it.
ALTER TABLE instances ADD COLUMN wake_claimed_until TIMESTAMPTZ;
