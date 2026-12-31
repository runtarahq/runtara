import Lake
open Lake DSL

-- The Aeneas release `scripts/extract.sh` translates with: keep the two in step.
require aeneas from git
  "https://github.com/AeneasVerif/aeneas" @ "b89ab1eb38812ae8d668fae9974bbb92ca3eb37f" / "backends" / "lean"

package «durable_keys_proofs»

@[default_target] lean_lib «Codec» {}
