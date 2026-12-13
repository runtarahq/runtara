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
        # The agent and the shared components (the workflow API's and the
        # runtime module), each a .wasm and a .meta.json, and the tools (the
        # compiler and the validator); nothing else.
        expected = {
            f"{name}.{extension}"
            for name in module.component_names(self.root)
            for extension in ("wasm", "meta.json")
        } | set(module.TOOLS)
        self.assertEqual({path.name for path in self.destination.iterdir()}, expected)
        self.assertEqual(len(expected), 8)
        self.assertFalse((self.destination / "runtara_agent_sftp.wasm").exists())
        self.assertTrue((self.source / "runtara_agent_sftp.wasm").exists())

    def test_missing_sidecar_fails_before_any_copy(self):
        (self.source / "runtara_agent_http.meta.json").unlink()
        with self.assertRaisesRegex(ValueError, "Missing component artifacts"):
            module.stage(self.root, self.source, self.destination)
        self.assertFalse(self.destination.exists())

    def test_the_runtime_module_ships_with_its_metadata(self):
        # A file without its .meta.json is not published into a release, and
        # a server finds the runtime module in the release it compiles from.
        name = "runtara_lisp_component"
        self.assertIn(name, module.component_names(self.root))
        self.assertNotIn(f"{name}.wasm", module.TOOLS)
        self.assertNotIn("runtara_rt_plain", module.component_names(self.root))
        module.stage(self.root, self.source, self.destination)
        self.assertTrue((self.destination / f"{name}.meta.json").is_file())
        (self.source / f"{name}.meta.json").unlink()
        with self.assertRaisesRegex(ValueError, f"Missing component artifacts: {name}.meta.json"):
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




class IntegrationsStagingTests(ComponentStagingTests):
    def integrations(self, mutate=None):
        import hashlib, json
        directory = self.root / "integrations"
        directory.mkdir(exist_ok=True)
        files = {
            "runtara_agent_acme.wasm": b"\0asm acme",
            "runtara_agent_acme.meta.json": b'{"id": "acme"}',
            "runtara_connection_acme_crm.meta.json": b'{"integrationId": "acme_crm"}',
        }
        for name, data in files.items():
            (directory / name).write_bytes(data)
        sha = lambda name: hashlib.sha256(files[name]).hexdigest()
        manifest = {
            "agentWit": module.AGENT_WIT,
            "hookApi": module.HOOK_API,
            "agents": [{"id": "acme", "wasm": "runtara_agent_acme.wasm", "wasmSha256": sha("runtara_agent_acme.wasm"),
                        "meta": "runtara_agent_acme.meta.json", "metaSha256": sha("runtara_agent_acme.meta.json")}],
            "connectionTypes": [{"id": "acme_crm", "meta": "runtara_connection_acme_crm.meta.json",
                                 "metaSha256": sha("runtara_connection_acme_crm.meta.json")}],
        }
        if mutate:
            mutate(manifest, directory)
        (directory / "manifest.json").write_text(json.dumps(manifest))
        return directory

    def test_integrations_are_staged_beside_runtaras_own(self):
        module.stage(self.root, self.source, self.destination, self.integrations())
        names = {path.name for path in self.destination.iterdir()}
        self.assertIn("runtara_agent_acme.wasm", names)
        self.assertIn("runtara_connection_acme_crm.meta.json", names)
        self.assertIn("runtara_agent_http.wasm", names)
        self.assertNotIn("manifest.json", names)

    def test_a_file_that_is_not_what_the_manifest_says_is_refused(self):
        def tamper(manifest, directory):
            (directory / "runtara_agent_acme.wasm").write_bytes(b"\0asm other")
        with self.assertRaisesRegex(ValueError, "not what the manifest says"):
            module.stage(self.root, self.source, self.destination, self.integrations(tamper))

    def test_an_agent_runtara_builds_is_refused_from_integrations(self):
        def collide(manifest, directory):
            import hashlib
            (directory / "runtara_agent_http.wasm").write_bytes(b"x")
            manifest["agents"].append({"id": "http", "wasm": "runtara_agent_http.wasm",
                                       "wasmSha256": hashlib.sha256(b"x").hexdigest(),
                                       "meta": "runtara_agent_acme.meta.json",
                                       "metaSha256": manifest["agents"][0]["metaSha256"]})
        with self.assertRaisesRegex(ValueError, "what runtara builds itself"):
            module.stage(self.root, self.source, self.destination, self.integrations(collide))

    def test_another_interface_is_refused(self):
        def other(manifest, directory):
            manifest["agentWit"] = "runtara:agent@2.0.0"
        with self.assertRaisesRegex(ValueError, "speak"):
            module.stage(self.root, self.source, self.destination, self.integrations(other))


if __name__ == "__main__":
    unittest.main()
