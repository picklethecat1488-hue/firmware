"""Regression tests for CI gate workflow configuration."""

from pathlib import Path
import yaml

WORKSPACE_ROOT = Path(__file__).resolve().parent.parent.parent


def test_ci_gate_workflow_concurrency_and_triggers() -> None:
    """Verify ci-gate.yml has concurrency cancellation and ready_for_review trigger."""
    ci_gate_path = WORKSPACE_ROOT / ".github" / "workflows" / "ci-gate.yml"
    assert ci_gate_path.exists(), "ci-gate.yml must exist"

    raw_text = ci_gate_path.read_text(encoding="utf-8")
    data = yaml.safe_load(raw_text)

    # 1. Concurrency configuration
    assert "concurrency" in data, "ci-gate.yml must define concurrency"
    concurrency = data["concurrency"]
    assert concurrency.get("cancel-in-progress") is True, "concurrency must enable cancel-in-progress: true"
    assert "github.workflow" in str(concurrency.get("group", "")), "concurrency group must include workflow name"

    # 2. Event triggers must include ready_for_review and merge_group
    on_dict = data.get("on") if "on" in data else data.get(True, {})
    on_pr = (on_dict or {}).get("pull_request", {})
    types = on_pr.get("types", [])
    assert "ready_for_review" in types, f"pull_request types must include 'ready_for_review', got: {types}"
    assert "opened" in types
    assert "synchronize" in types
    assert "reopened" in types
    assert "merge_group" in (on_dict or {}), "ci-gate.yml must trigger on merge_group"

    py_job = data.get("jobs", {}).get("validate-python", {})
    assert py_job.get("timeout-minutes", 0) > 0, "ci-gate.yml validate-python must define timeout-minutes"
    assert data.get("jobs", {}).get("validate", {}).get("timeout-minutes", 0) > 0, (
        "ci-gate.yml validate must define timeout-minutes"
    )
    py_steps = py_job.get("steps", [])
    bot_step = next((s for s in py_steps if "tools/bot_review.py --ci" in s.get("run", "")), None)
    assert bot_step is not None, "ci-gate.yml validate-python must run 'python tools/bot_review.py --ci'"
    model_cache_step = next(
        (s for s in py_steps if "forge_bot_review" in str(s.get("with", {}).get("path", ""))),
        None,
    )
    assert model_cache_step is not None, "ci-gate.yml validate-python must cache ~/.cache/forge_bot_review/models"
    assert model_cache_step.get("with", {}).get("save-always") is True, (
        "GGUF model cache step must set save-always: true so failed reviews still persist model weights"
    )
    hunk_cache_step = next(
        (s for s in py_steps if "bot_review_cache.sqlite" in str(s.get("with", {}).get("path", ""))),
        None,
    )
    assert hunk_cache_step is not None, "ci-gate.yml validate-python must cache target/bot_review_cache.sqlite"
    assert hunk_cache_step.get("with", {}).get("save-always") is True, (
        "Hunk evaluation cache step must set save-always: true so partial/failed runs persist evaluated hunks"
    )

    nightly_data = yaml.safe_load(
        (WORKSPACE_ROOT / ".github" / "workflows" / "nightly.yml").read_text(encoding="utf-8")
    )
    bot_job = nightly_data.get("jobs", {}).get("bot-rule-compliance")
    assert bot_job is not None, "nightly.yml must define dedicated 'bot-rule-compliance' job"
    assert not bot_job.get("continue-on-error"), "bot-rule-compliance job must not suppress failures"
    assert bot_job.get("timeout-minutes", 0) > 0, "nightly.yml bot-rule-compliance must define timeout-minutes"


def test_environment_yml_and_workflows_support_async_device_harness() -> None:
    """Verify environment.yml includes pytest-asyncio and CI workflows lint/test tools/device_tests."""
    env_path = WORKSPACE_ROOT / "environment.yml"
    env_data = yaml.safe_load(env_path.read_text(encoding="utf-8"))
    deps = env_data.get("dependencies", [])
    pip_deps = []
    for entry in deps:
        if isinstance(entry, dict) and "pip" in entry:
            pip_deps.extend(str(x) for x in entry["pip"])

    assert any(p.startswith("pytest-asyncio") for p in pip_deps), (
        f"environment.yml must include pytest-asyncio in pip dependencies, got: {pip_deps}"
    )
    assert any(p.startswith("pytest-timeout") for p in pip_deps), (
        f"environment.yml must include pytest-timeout for nightly --timeout flags, got: {pip_deps}"
    )
    assert any(p.startswith("debugpy") for p in pip_deps), (
        f"environment.yml must include debugpy in pip dependencies, got: {pip_deps}"
    )
    assert any(p.startswith("pluggy<1.7.0") for p in pip_deps)

    for wf_name in ("ci-gate.yml", "nightly.yml"):
        wf_text = (WORKSPACE_ROOT / ".github" / "workflows" / wf_name).read_text(encoding="utf-8")
        assert "tools/device_tests/" in wf_text, f"{wf_name} must lint tools/device_tests/"
        assert "test_device_harness.py" in wf_text, f"{wf_name} must run test_device_harness.py"
