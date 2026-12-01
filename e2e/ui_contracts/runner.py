"""Test registry, context lifecycle, CLI runner, and JUnit XML reporting (stdlib only)."""

from __future__ import annotations

import argparse
import fnmatch
import importlib
import pkgutil
import re
import sys
import time
import traceback
import unittest
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable

from ui_contracts.client import ApiClient
from ui_contracts.config import HarnessConfig
from ui_contracts.sealed import SealedConnectionHelper
from ui_contracts.sse import SseClient

if __name__ == "__main__":
    # Ensure `python3 -m ui_contracts.runner` shares one module/registry with
    # `from ui_contracts.runner import test` inside test modules.
    sys.modules["ui_contracts.runner"] = sys.modules[__name__]


@dataclass
class TestCase:
    """Registered contract test metadata and callable."""

    id: str
    tier: int
    feature: str
    description: str
    fn: Callable[["TestContext"], None]
    module: str = ""


_REGISTRY: list[TestCase] = []
_DISCOVERED = False


def test(
    *,
    id: str,
    tier: int,
    feature: str,
    description: str = "",
) -> Callable[[Callable[["TestContext"], None]], Callable[["TestContext"], None]]:
    """Decorator registering a UI API contract test."""
    if tier not in (1, 2, 3, 4):
        raise ValueError(f"Test {id}: tier must be 1, 2, 3, or 4, got {tier}")

    def decorator(fn: Callable[["TestContext"], None]) -> Callable[["TestContext"], None]:
        if any(existing.id == id for existing in _REGISTRY):
            raise ValueError(f"Duplicate test id registered: {id}")
        _REGISTRY.append(
            TestCase(
                id=id,
                tier=tier,
                feature=feature,
                description=description or (fn.__doc__ or "").strip(),
                fn=fn,
                module=fn.__module__,
            )
        )
        return fn

    return decorator


def clear_registry() -> None:
    """Clear registered tests (used by unit tests)."""
    global _DISCOVERED
    _REGISTRY.clear()
    _DISCOVERED = False


def get_registry() -> list[TestCase]:
    """Return a copy of currently registered tests."""
    return list(_REGISTRY)


def discover_tests(package_name: str = "ui_contracts.tests") -> list[TestCase]:
    """Import all `test_*` modules under `ui_contracts.tests` and return the registry."""
    global _DISCOVERED
    if not _DISCOVERED:
        pkg = importlib.import_module(package_name)
        pkg_paths = getattr(pkg, "__path__", None)
        if pkg_paths is not None:
            for mod_info in sorted(pkgutil.iter_modules(pkg_paths), key=lambda m: m.name):
                if mod_info.name.startswith("test_"):
                    importlib.import_module(f"{package_name}.{mod_info.name}")
        _DISCOVERED = True
    return get_registry()


@dataclass
class TestContext:
    """Per-test execution context providing role/tenant clients, SSE factory, sealing, and cleanup."""

    config: HarnessConfig
    client: ApiClient
    admin_client: ApiClient
    member_client: ApiClient | None
    viewer_client: ApiClient | None
    other_tenant_client: ApiClient
    readonly_client: ApiClient | None
    readwrite_client: ApiClient | None
    base_url: str
    tenant_id: str
    other_tenant_id: str
    auth_token: str | None
    sse_factory: Callable[..., SseClient]
    seal_helper: SealedConnectionHelper
    _cleanups: list[Callable[[], object]] = field(default_factory=list, repr=False)

    @classmethod
    def from_config(cls, config: HarnessConfig) -> "TestContext":
        owner_client = ApiClient(
            base_url=config.base_url,
            tenant_id=config.tenant_id,
            token=config.owner_token,
            timeout=config.request_timeout,
            origin=config.origin,
        )
        admin_client = owner_client.with_token(config.admin_token or config.owner_token)
        member_client = (
            owner_client.with_token(config.member_token) if config.member_token else None
        )
        viewer_client = (
            owner_client.with_token(config.viewer_token) if config.viewer_token else None
        )
        other_tenant_client = ApiClient(
            base_url=config.base_url,
            tenant_id=config.other_tenant_id,
            token=config.other_tenant_token,
            timeout=config.request_timeout,
            origin=config.origin,
        )
        readonly_client = (
            owner_client.with_token(config.api_key_read_only)
            if config.api_key_read_only
            else None
        )
        readwrite_client = (
            owner_client.with_token(config.api_key_read_write)
            if config.api_key_read_write
            else None
        )

        def _sse_factory(**kwargs: object) -> SseClient:
            defaults: dict[str, object] = {
                "base_url": config.base_url,
                "tenant_id": config.tenant_id,
                "token": config.owner_token,
                "origin": config.origin,
                "timeout": config.sse_timeout,
            }
            defaults.update(kwargs)
            return SseClient(**defaults)  # type: ignore[arg-type]

        return cls(
            config=config,
            client=owner_client,
            admin_client=admin_client,
            member_client=member_client,
            viewer_client=viewer_client,
            other_tenant_client=other_tenant_client,
            readonly_client=readonly_client,
            readwrite_client=readwrite_client,
            base_url=config.base_url,
            tenant_id=config.tenant_id,
            other_tenant_id=config.other_tenant_id,
            auth_token=config.owner_token,
            sse_factory=_sse_factory,
            seal_helper=SealedConnectionHelper(owner_client),
        )

    def add_cleanup(self, fn: Callable[[], object]) -> None:
        """Register a cleanup callback executed in LIFO order when the test finishes."""
        self._cleanups.append(fn)

    def cleanup(self) -> None:
        """Run all registered cleanups in LIFO order, raising the first error if any."""
        errors = self.run_cleanups()
        if errors:
            raise errors[0]

    def run_cleanups(self) -> list[Exception]:
        """Run all registered cleanups in LIFO order and return any raised exceptions."""
        errors: list[Exception] = []
        while self._cleanups:
            fn = self._cleanups.pop()
            try:
                fn()
            except Exception as exc:  # noqa: BLE001
                errors.append(exc)
        return errors


@dataclass
class TestOutcome:
    test_case: TestCase
    status: str  # "passed" | "failed" | "error"
    duration_s: float
    error_message: str = ""
    traceback_text: str = ""


def filter_tests(
    tests: list[TestCase],
    *,
    tier: str = "all",
    feature: str | None = None,
    pattern: str | None = None,
) -> list[TestCase]:
    """Filter test cases by tier, feature(s), and glob pattern."""
    selected = list(tests)
    if tier != "all":
        tier_num = int(tier)
        selected = [tc for tc in selected if tc.tier == tier_num]
    if feature:
        wanted = {part.strip().upper() for part in feature.split(",") if part.strip()}
        selected = [tc for tc in selected if tc.feature.upper() in wanted]
    if pattern:
        pat = pattern.lower()
        selected = [
            tc
            for tc in selected
            if fnmatch.fnmatch(tc.id.lower(), pat)
            or fnmatch.fnmatch(tc.feature.lower(), pat)
            or fnmatch.fnmatch(tc.description.lower(), pat)
        ]
    return selected


def run_tests(
    tests: list[TestCase],
    config: HarnessConfig,
) -> list[TestOutcome]:
    """Execute selected `TestCase` items with isolated per-test `TestContext`."""
    outcomes: list[TestOutcome] = []
    for tc in tests:
        ctx = TestContext.from_config(config)
        started = time.monotonic()
        status = "passed"
        err_msg = ""
        tb_text = ""
        try:
            tc.fn(ctx)
        except AssertionError as exc:
            status = "failed"
            err_msg = str(exc) or exc.__class__.__name__
            tb_text = traceback.format_exc()
        except Exception as exc:  # noqa: BLE001
            status = "error"
            err_msg = f"{exc.__class__.__name__}: {exc}"
            tb_text = traceback.format_exc()
        finally:
            cleanup_errors = ctx.run_cleanups()
            if cleanup_errors and status == "passed":
                status = "error"
                err_msg = f"Cleanup failed: {cleanup_errors[0]}"
                tb_text = "".join(
                    traceback.format_exception(
                        type(cleanup_errors[0]), cleanup_errors[0], cleanup_errors[0].__traceback__
                    )
                )
        duration = time.monotonic() - started
        outcomes.append(
            TestOutcome(
                test_case=tc,
                status=status,
                duration_s=duration,
                error_message=err_msg,
                traceback_text=tb_text,
            )
        )
    return outcomes


_XML_DISALLOWED_RE = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\ufffe\uffff]")


def _sanitize_xml_text(value: str) -> str:
    """Strip control characters disallowed in XML 1.0 (e.g. ANSI escape `\\x1b`)."""
    return _XML_DISALLOWED_RE.sub("", value)


def write_junit_xml(path: str | Path, outcomes: list[TestOutcome]) -> None:
    """Write test outcomes to a standard JUnit XML report."""
    total = len(outcomes)
    failures = sum(1 for o in outcomes if o.status == "failed")
    errors = sum(1 for o in outcomes if o.status == "error")
    total_time = sum(o.duration_s for o in outcomes)

    suite = ET.Element(
        "testsuite",
        attrib={
            "name": "ui_contracts",
            "tests": str(total),
            "failures": str(failures),
            "errors": str(errors),
            "time": f"{total_time:.3f}",
        },
    )
    for outcome in outcomes:
        tc_el = ET.SubElement(
            suite,
            "testcase",
            attrib={
                "classname": _sanitize_xml_text(
                    f"ui_contracts.T{outcome.test_case.tier}.{outcome.test_case.feature}"
                ),
                "name": _sanitize_xml_text(outcome.test_case.id),
                "time": f"{outcome.duration_s:.3f}",
            },
        )
        if outcome.status == "failed":
            fail_el = ET.SubElement(
                tc_el,
                "failure",
                attrib={"message": _sanitize_xml_text(outcome.error_message), "type": "AssertionError"},
            )
            fail_el.text = _sanitize_xml_text(outcome.traceback_text)
        elif outcome.status == "error":
            err_el = ET.SubElement(
                tc_el,
                "error",
                attrib={"message": _sanitize_xml_text(outcome.error_message), "type": "RuntimeError"},
            )
            err_el.text = _sanitize_xml_text(outcome.traceback_text)

    out_path = Path(path)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    tree = ET.ElementTree(suite)
    ET.indent(tree, space="  ")
    tree.write(out_path, encoding="utf-8", xml_declaration=True)


def run_self_test() -> int:
    """Run offline `unittest` suite (`ui_contracts.test_helpers`)."""
    suite = unittest.defaultTestLoader.loadTestsFromName("ui_contracts.test_helpers")
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def format_test_list(tests: list[TestCase]) -> str:
    """Render registered tests and tier/feature counts."""
    lines: list[str] = []
    tier_counts = {1: 0, 2: 0, 3: 0, 4: 0}
    feature_counts: dict[str, int] = {}
    for tc in tests:
        tier_counts[tc.tier] = tier_counts.get(tc.tier, 0) + 1
        feature_counts[tc.feature] = feature_counts.get(tc.feature, 0) + 1
        lines.append(f"  [T{tc.tier}] [{tc.feature}] {tc.id} — {tc.description}")
    lines.append("")
    lines.append(
        "Summary: "
        f"total={len(tests)} "
        f"tier1={tier_counts[1]} tier2={tier_counts[2]} "
        f"tier3={tier_counts[3]} tier4={tier_counts[4]}"
    )
    if feature_counts:
        feat_summary = ", ".join(f"{k}:{v}" for k, v in sorted(feature_counts.items()))
        lines.append(f"Features: {feat_summary}")
    return "\n".join(lines)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="python3 -m ui_contracts.runner",
        description="Opaque-box HTTP/CORS/SSE contract test runner for runtara-server.",
    )
    parser.add_argument(
        "--tier",
        choices=("all", "1", "2", "3", "4"),
        default="all",
        help="Run only tests in this tier (default: all).",
    )
    parser.add_argument(
        "--feature",
        default=None,
        help="Filter by feature id (e.g. F01 or F01,F02).",
    )
    parser.add_argument(
        "--pattern",
        default=None,
        help="Glob filter matched against test id, feature, or description.",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List matching registered tests without connecting to a server.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run offline helper unit tests (`ui_contracts.test_helpers`).",
    )
    parser.add_argument(
        "--junit-xml",
        default=None,
        help="Optional output path for JUnit XML results.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    all_tests = discover_tests()
    selected = filter_tests(
        all_tests,
        tier=args.tier,
        feature=args.feature,
        pattern=args.pattern,
    )

    if args.list:
        print(format_test_list(selected))
        return 0

    if not selected:
        print(
            f"ERROR: No tests matched filters (tier={args.tier}, feature={args.feature}, pattern={args.pattern}).",
            file=sys.stderr,
        )
        return 1

    config = HarnessConfig.from_env()
    print(f"Running {len(selected)} UI contract test(s) against {config.base_url} (tenant={config.tenant_id})")
    outcomes = run_tests(selected, config)

    for outcome in outcomes:
        tag = outcome.status.upper()
        tc = outcome.test_case
        print(f"[{tag}] [T{tc.tier}] [{tc.feature}] {tc.id} ({outcome.duration_s:.3f}s)")
        if outcome.status != "passed":
            print(f"  -> {outcome.error_message}")
            if outcome.traceback_text:
                for line in outcome.traceback_text.rstrip().splitlines():
                    print(f"     {line}")

    if args.junit_xml:
        write_junit_xml(args.junit_xml, outcomes)
        print(f"Wrote JUnit XML to {args.junit_xml}")

    passed = sum(1 for o in outcomes if o.status == "passed")
    failed = sum(1 for o in outcomes if o.status == "failed")
    errors = sum(1 for o in outcomes if o.status == "error")
    print(f"Result: {passed}/{len(outcomes)} passed, {failed} failed, {errors} errors")
    return 0 if (failed == 0 and errors == 0) else 1


if __name__ == "__main__":
    raise SystemExit(main())
