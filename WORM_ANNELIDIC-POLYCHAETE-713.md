# 🟢 `[WORM-ANNELIDIC-POLYCHAETE-713]` Nightly XERXES slow compliance suite fails on PERIPHERAL.RESOURCE_CONTENTION and max_tokens HTML quote truncation

- **UUID**: `9f81ffc1-23bd-4bd6-b5ff-f70aef2bd48c`
- **ID**: `WORM-ANNELIDIC-POLYCHAETE-713`
- **Status**: `RESOLVED`
- **Severity**: `HIGH`
- **Category**: `INFRASTRUCTURE`
- **Component**: `bot_review`
- **Resolved**: `2026-12-09 09:20:24 UTC`

#### Description

In Nightly run 48260759416 (job 148153741700), the first 24/27 rules passed in 15m06s and the 2.03 GB GGUF cache saved cleanly, but rule #25 (PERIPHERAL.RESOURCE_CONTENTION) returned 0 findings on CPU because its bad_content fixture contained an empty decoy critical_section::with(|_cs| {}) block closing before op.await and docs/peripheral_sharing.md did not explicitly name critical_section::acquire() / .lock() guards across .await. Additionally, on CPU rule #26 (VCS_REVIEW.JINJA2_TEMPLATES) hit max_tokens=1536 due to unescaped HTML attribute quotes inside GBNF JSON strings, truncating the closing ']}' and causing _parse_llm_findings_json to discard an otherwise valid MUST_FIX finding.

#### Attached Commits

- `de9f28f1`

#### Review Tasks & Functional Checklist

- [ ] Verify XERXES documentation rule index compatibility across AGENTS.md and docs/*.md | `python tools/bot_review.py --check-docs` <!-- id:c73fd3e0 -->
- [ ] Inspect clarified PERIPHERAL.RESOURCE_CONTENTION critical-section and bounded-queue invariant | `ag -A 5 'PERIPHERAL.RESOURCE_CONTENTION' docs/peripheral_sharing.md` <!-- id:fca7f1d9 -->
- [ ] Inspect _salvage_truncated_findings_payload recovery logic in bot_reviewer.py | `ag -A 28 'def _salvage_truncated_findings_payload' tools/dashboard/provider/code_review/bot_reviewer.py` <!-- id:826e6ed9 -->

#### Resolution Notes

Added _salvage_truncated_findings_payload (MAX_JSON_SALVAGE_PROBES = 64) in bot_reviewer.py (mirrored byte-identically to hardware) to recover valid finding objects when unescaped HTML/JS quotes cause GBNF JSON output to hit max_tokens, clarified PERIPHERAL.RESOURCE_CONTENTION in docs/peripheral_sharing.md and rules.yaml, and verified all 27/27 slow per-rule LLM compliance tests plus 4-thread CPU inference on rules #25-#27.
