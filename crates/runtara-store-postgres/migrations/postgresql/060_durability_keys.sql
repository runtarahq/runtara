-- Runtara 16.0.0 keeps a run's durable records under one key scheme, the
-- durability keys (`runtara_durable_keys`): `each-order~3.charge_e7`, the
-- frames of the steps around a record, each with its pass, then which record
-- of the innermost step it is. The keys of every earlier format (the Lisp
-- plug's group and site keys with their module addresses, the runtime
-- module's own, the version-2 JSON keys and their attempt suffixes) are read
-- by nothing any more, and there is no migration of them: a run in flight
-- when this lands is not resumed.
-- Its artifact still writes keys of the old formats, which the workflow API
-- now refuses, so it fails at its first record instead of running its steps
-- again; it can be started again.
--
-- What goes is every row whose identity is such a key, or a hash of one:
--
-- - `checkpoints`: the records themselves (`checkpoint_id`), with their
--   scope. The `scope` column stays, as 049 made it, with its "C" collation
--   and 050's index: it now holds a row's frame path (the key without its
--   record, NULL for a state write's and a wait's), and a step's result
--   deletes the rows at its frame path and in the ranges `X.` and `X~` inside
--   it. 049's comment speaks of the old address; 049 is not edited, as no
--   committed migration is.
-- - `pending_checkpoint_signals`: custom signals waiting for a checkpoint
--   key.
-- - `instance_waits` and `instance_wait_targets`: waits for other runs,
--   whose `wait_id` is the hash of a wait's key.
-- - `instance_agent_continuations`: what a suspended agent call kept, by
--   `op_hash`, the hash of its call's key.
-- - `instance_state_writes`: the state writes, whose `operation_id` is the
--   hash of a state write's key. The state they made (`instance_state`) is
--   a run's data, not a key, and stays.
-- - `instance_input_requests` and `instance_input_parks`: input requests,
--   whose `signal_id` is a wait's key and `request_id` its hash, and the
--   runs parked on them.
-- - `instance_step_attempts`: the attempts a retry from a step archived,
--   whose `scope_id` is a pass in the old scope ids (`sc_<step>_<n>`).
--
-- What stays: the runs (`instances`, less the key they last recorded,
-- which names a row that is gone), their events, their errors and their
-- compensation log, which are their history and are read by nothing that
-- replays.
--
-- Rows of every tenant, asked for by name (056).
SELECT set_config('runtara.all_tenants', 'on', true);

DELETE FROM checkpoints;
DELETE FROM pending_checkpoint_signals;
DELETE FROM instance_wait_targets;
DELETE FROM instance_waits;
DELETE FROM instance_agent_continuations;
DELETE FROM instance_state_writes;
DELETE FROM instance_input_parks;
DELETE FROM instance_input_requests;
DELETE FROM instance_step_attempts;
UPDATE instances SET checkpoint_id = NULL WHERE checkpoint_id IS NOT NULL;
