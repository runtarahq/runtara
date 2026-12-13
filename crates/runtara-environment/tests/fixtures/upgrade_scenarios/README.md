The workflow upgrade cases of the Runtara Lisp compiler
(`runtarahq/runtara-compiler`, `examples/upgrade-scenarios/cases`), as
workflows that run on Runtara: each of the demo host's mock agents (`store`,
`billing`, `mail`, `crm`, `support`, `shipping`) is a call of the test agent
(`testkit`) answering what the mock answers, under the same step ids, in the
same branches, loops and parallel bodies. `PAUSE_MS` is the length of each
case's pause, set by the test. `run_upgrade_e2e_test.rs` runs each case.
