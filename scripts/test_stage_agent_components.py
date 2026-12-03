"""Regression tests for release staging from reused Cargo output directories."""

import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("stage_components", Path(__file__).with_name("stage-agent-components.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class ComponentStagingTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / "Cargo.toml").write_text('[workspace]\nresolver = "3"\nmembers = ["crates/agents/runtara-agent-http"]\n')
        agent = self.root / "crates/agents/runtara-agent-http"
        (agent / "src").mkdir(parents=True)
        (agent / "Cargo.toml").write_text('[package]\nname = "runtara-agent-http"\nversion = "0.0.0"\nedition = "2024"\n')
        (agent / "src/lib.rs").write_text("")
        self.source = self.root / "source"
        self.destination = self.root / "staged"
        self.source.mkdir()
        for name in module.component_names(self.root) + ["runtara_agent_sftp"]:
            for extension in ("wasm", "meta.json"):
                (self.source / f"{name}.{extension}").write_text(name)
        for tool in module.TOOLS:
            (self.source / tool).write_text(tool)

    def test_stale_removed_agent_is_excluded_and_source_is_preserved(self):
        module.stage(self.root, self.source, self.destination)
        # The agent and the shared components (the workflow API's, the
        # dry-run mock and the runtime modules), each a .wasm and a
        # .meta.json, and the tools (the compiler, the validator and the
        # runtime module of a bare module); nothing else.
        expected = {
            f"{name}.{extension}"
            for name in module.component_names(self.root)
            for extension in ("wasm", "meta.json")
        } | set(module.TOOLS)
        self.assertEqual({path.name for path in self.destination.iterdir()}, expected)
        self.assertEqual(len(expected), 16)
        self.assertFalse((self.destination / "runtara_agent_sftp.wasm").exists())
        self.assertTrue((self.source / "runtara_agent_sftp.wasm").exists())

    def test_missing_sidecar_fails_before_any_copy(self):
        (self.source / "runtara_agent_http.meta.json").unlink()
        with self.assertRaisesRegex(ValueError, "Missing component artifacts"):
            module.stage(self.root, self.source, self.destination)
        self.assertFalse(self.destination.exists())

    def test_the_runtime_modules_ship_with_their_metadata(self):
        # A file without its .meta.json is not published into a release, and
        # a server finds both runtime modules in the release it compiles from.
        for name in ("runtara_lisp_component", "runtara_rt_plain"):
            self.assertIn(name, module.component_names(self.root))
            self.assertNotIn(f"{name}.wasm", module.TOOLS)
        module.stage(self.root, self.source, self.destination)
        self.assertTrue((self.destination / "runtara_rt_plain.meta.json").is_file())
        (self.source / "runtara_rt_plain.meta.json").unlink()
        with self.assertRaisesRegex(ValueError, "Missing component artifacts: runtara_rt_plain.meta.json"):
            module.stage(self.root, self.source, self.root / "fresh")

    def test_the_compiler_ships_with_the_components(self):
        (self.source / module.TOOLS[0]).unlink()
        with self.assertRaisesRegex(ValueError, "Missing component artifacts"):
            module.stage(self.root, self.source, self.destination)

    def test_existing_destination_cannot_reintroduce_removed_agent(self):
        self.destination.mkdir()
        stale = self.destination / "runtara_agent_sftp.wasm"
        stale.write_text("old")
        with self.assertRaisesRegex(ValueError, "fresh staging directory"):
            module.stage(self.root, self.source, self.destination)
        self.assertEqual(stale.read_text(), "old")


if __name__ == "__main__":
    unittest.main()
