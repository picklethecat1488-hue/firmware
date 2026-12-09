# 🟢 `[WORM-FLEXIBLE-OLIGOCHAETE-33]` Nightly bot-rule-compliance times out (>900s) due to pytest-xdist -n auto spawning 4x competing Llama OpenMP pools

- **UUID**: `15756ca2-7df2-4b79-8fa3-5e75c579a7a9`
- **ID**: `WORM-FLEXIBLE-OLIGOCHAETE-33`
- **Status**: `RESOLVED`
- **Severity**: `HIGH`
- **Category**: `INFRASTRUCTURE`
- **Component**: `ci_workflows`
- **Resolved**: `2026-12-09 06:03:43 UTC`

#### Description

In Nightly run 48215784138 (job 148003109039), XERXES Per-Rule Compliance Suite failed after 1h17m with pytest-timeout (>900.0s). Because nightly.yml ran 'pytest --timeout=900 -m slow tools/tests/test_bot_review_rules_slow.py' without '-n 0', it inherited pyproject.toml's 'addopts = -n auto', spawning 4 xdist worker processes on a 4-vCPU runner where each worker loaded its own 2 GB GGUF Llama instance with 4 busy-spinning OpenMP threads (16 spinning threads / 4 vCPUs -> 45x barrier spinlock collapse: 807.7s for 1 rule call vs ~18s single-process). In addition, actions/cache@v4 deprecated 'save-always: true' and skipped Post cache saves on failed steps, and nightly.yml Setup Miniconda lacked 'use-mamba: true' and emitted deprecated 'auto-activate-base' warnings.

#### Attached Commits

- `3b00f62a`

#### Review Tasks & Functional Checklist

- [ ] Inspect single-process (-n 0) slow LLM compliance invocation and mamba setup in nightly.yml | `ag -C 3 'test_bot_review_rules_slow|use-mamba|actions/cache/' .github/workflows/nightly.yml` <!-- id:82904d3c -->
- [ ] Inspect split actions/cache/restore@v4 and always() actions/cache/save@v4 steps in ci-gate.yml | `ag -C 4 'actions/cache/' .github/workflows/ci-gate.yml` <!-- id:d0fdf48c -->
- [ ] Verify XERXES documentation rule index compatibility across AGENTS.md & docs/*.md | `python tools/bot_review.py --check-docs` <!-- id:b32e0893 -->

#### Resolution Notes

Passed -n 0 to test_bot_review_rules_slow.py in nightly.yml (preventing pyproject.toml -n auto from spawning 4 competing 4-thread Llama OpenMP worker processes on 4-vCPU runners), enabled use-mamba: true (removing deprecated auto-activate-base), replaced deprecated actions/cache save-always with split actions/cache/restore@v4 + always() actions/cache/save@v4 steps in ci-gate.yml and nightly.yml, added regression assertions in test_ci_workflows.py, and cross-patched to hardware.
