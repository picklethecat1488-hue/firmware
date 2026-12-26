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

    jobs = data.get("jobs", {})
    expected_rust_jobs = ("lint-rust", "test-rust-debug", "test-rust-release", "build-firmware")
    for job_name in (
        *expected_rust_jobs,
        "validate",
        "lint-python-js",
        "test-python",
        "xerxes-review",
        "validate-python",
    ):
        assert job_name in jobs, f"ci-gate.yml must define '{job_name}' job"
        assert jobs[job_name].get("timeout-minutes", 0) > 0, f"ci-gate.yml {job_name} must define timeout-minutes"

    assert set(expected_rust_jobs).issubset(set(jobs["validate"].get("needs", []))), (
        "validate aggregator job must depend on all parallel Rust CI gate jobs"
    )

    py_job = jobs["validate-python"]
    assert {"lint-python-js", "test-python", "xerxes-review"}.issubset(set(py_job.get("needs", []))), (
        "validate-python aggregator job must depend on lint-python-js, test-python, and xerxes-review"
    )
    py_steps = jobs["xerxes-review"].get("steps", [])
    bot_step = next((s for s in py_steps if "tools/bot_review.py --ci" in s.get("run", "")), None)
    assert bot_step is not None, "ci-gate.yml xerxes-review must run 'python tools/bot_review.py --ci'"
    model_restore_step = next(
        (
            s
            for s in py_steps
            if s.get("uses", "").startswith("actions/cache/restore")
            and "forge_bot_review" in str(s.get("with", {}).get("path", ""))
        ),
        None,
    )
    model_save_step = next(
        (
            s
            for s in py_steps
            if s.get("uses", "").startswith("actions/cache/save")
            and "forge_bot_review" in str(s.get("with", {}).get("path", ""))
        ),
        None,
    )
    assert model_restore_step is not None and model_save_step is not None, (
        "ci-gate.yml must use split actions/cache/restore@v4 + actions/cache/save@v4 for GGUF weights"
    )
    assert "always()" in str(model_save_step.get("if", "")), (
        "GGUF model cache/save step must use always() so failed reviews still persist downloaded weights"
    )
    all_steps = [s for j in jobs.values() for s in j.get("steps", [])]
    assert all("save-always" not in s.get("with", {}) for s in all_steps), (
        "ci-gate.yml must not use deprecated actions/cache save-always input"
    )

    hunk_restore_step = next(
        (
            s
            for s in py_steps
            if s.get("uses", "").startswith("actions/cache/restore")
            and "bot_review_cache.sqlite" in str(s.get("with", {}).get("path", ""))
        ),
        None,
    )
    hunk_save_step = next(
        (
            s
            for s in py_steps
            if s.get("uses", "").startswith("actions/cache/save")
            and "bot_review_cache.sqlite" in str(s.get("with", {}).get("path", ""))
        ),
        None,
    )
    assert hunk_restore_step is not None and hunk_save_step is not None, (
        "ci-gate.yml must use split actions/cache/restore@v4 + actions/cache/save@v4 for target/bot_review_cache.sqlite"
    )
    assert "always()" in str(hunk_save_step.get("if", "")), (
        "Hunk evaluation cache/save step must use always() so partial/failed runs persist evaluated hunks"
    )

    nightly_data = yaml.safe_load(
        (WORKSPACE_ROOT / ".github" / "workflows" / "nightly.yml").read_text(encoding="utf-8")
    )
    bot_job = nightly_data.get("jobs", {}).get("bot-rule-compliance")
    assert bot_job is not None, "nightly.yml must define dedicated 'bot-rule-compliance' job"
    assert not bot_job.get("continue-on-error"), "bot-rule-compliance job must not suppress failures"
    assert bot_job.get("timeout-minutes", 0) > 0, "nightly.yml bot-rule-compliance must define timeout-minutes"

    bot_steps = bot_job.get("steps", [])
    assert all("save-always" not in s.get("with", {}) for s in bot_steps), (
        "nightly.yml must not use deprecated actions/cache save-always input"
    )
    slow_step = next((s for s in bot_steps if "test_bot_review_rules_slow.py" in s.get("run", "")), None)
    assert slow_step is not None, "nightly.yml bot-rule-compliance must execute test_bot_review_rules_slow.py"
    slow_cmd_lines = [
        ln.strip() for ln in slow_step.get("run", "").splitlines() if "test_bot_review_rules_slow.py" in ln
    ]
    assert slow_cmd_lines and any(("-n 0" in ln or "-n 1" in ln) for ln in slow_cmd_lines), (
        "WORM-FLEXIBLE-OLIGOCHAETE-33: test_bot_review_rules_slow.py must pass '-n 0' or '-n 1' to override "
        "pyproject.toml '-n auto' and prevent multi-worker Llama OpenMP thread oversubscription"
    )

    for job_name in ("test-python", "bot-rule-compliance"):
        n_steps = nightly_data.get("jobs", {}).get(job_name, {}).get("steps", [])
        conda_step = next((s for s in n_steps if "setup-miniconda" in s.get("uses", "")), None)
        assert conda_step is not None, f"nightly.yml {job_name} must configure setup-miniconda"
        conda_with = conda_step.get("with", {})
        assert conda_with.get("use-mamba") is True, f"nightly.yml {job_name} must enable use-mamba: true"
        assert "auto-activate-base" not in conda_with, (
            f"nightly.yml {job_name} must not pass deprecated auto-activate-base"
        )


def test_sharded_workflows_and_unique_artifacts() -> None:
    """Verify ci-gate, nightly, and release workflows shard Rust/test jobs with unique artifact names."""
    expected_shards_by_wf = {
        "ci-gate.yml": ("lint-rust", "test-rust-debug", "test-rust-release", "build-firmware", "validate"),
        "nightly.yml": (
            "lint-rust",
            "test-rust-debug",
            "test-rust-release",
            "lint-python-js",
            "test-python",
            "bot-rule-compliance",
            "build-host-tools",
            "build",
        ),
        "release.yml": (
            "lint-rust",
            "lint-python-js",
            "test-rust-debug",
            "test-rust-release",
            "validate",
            "build-host-tools",
            "build-and-release",
        ),
    }

    for wf_name, req_jobs in expected_shards_by_wf.items():
        wf_data = yaml.safe_load((WORKSPACE_ROOT / ".github" / "workflows" / wf_name).read_text(encoding="utf-8"))
        wf_jobs = wf_data.get("jobs", {})
        for job_name in req_jobs:
            assert job_name in wf_jobs, f"{wf_name} must define sharded job '{job_name}'"
            assert wf_jobs[job_name].get("timeout-minutes", 0) > 0, f"{wf_name} {job_name} must define timeout-minutes"

        artifact_names = [
            s.get("with", {}).get("name")
            for j in wf_jobs.values()
            for s in j.get("steps", [])
            if s.get("uses", "").startswith("actions/upload-artifact")
        ]
        assert len(artifact_names) == len(set(artifact_names)), (
            f"{wf_name} has duplicate upload-artifact names: {artifact_names}"
        )

    nightly_data = yaml.safe_load(
        (WORKSPACE_ROOT / ".github" / "workflows" / "nightly.yml").read_text(encoding="utf-8")
    )
    assert nightly_data.get("concurrency", {}).get("cancel-in-progress") is True
    nightly_needs = set(nightly_data["jobs"]["build"].get("needs", []))
    assert {"lint-rust", "test-rust-debug", "test-rust-release", "lint-python-js", "test-python"}.issubset(
        nightly_needs
    )

    release_data = yaml.safe_load(
        (WORKSPACE_ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
    )
    release_validate_needs = set(release_data["jobs"]["validate"].get("needs", []))
    assert {"lint-rust", "lint-python-js", "test-rust-debug", "test-rust-release"}.issubset(release_validate_needs)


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
