# 🟢 `[WORM-RADIANT-POLYCHAETE-167]` Cross-patch SHUB/XERXES CI timeout fix: skip generated codegen files, scope prose/text-template routing, and coalesce 32k rule batches

- **UUID**: `e54e7bc3-f6cb-4af8-84c2-35307ba301b1`
- **ID**: `WORM-RADIANT-POLYCHAETE-167`
- **Status**: `RESOLVED`
- **Severity**: `HIGH`
- **Category**: `INFRASTRUCTURE`
- **Component**: `tools/dashboard/provider/code_review/bot_reviewer.py`
- **Resolved**: `2026-12-11 04:41:14 UTC`

#### Description

Cross-patch BUG-STRIDULATING-MOSQUITO-827 from hardware into firmware so bot_reviewer.py stays 100% byte-identical: (1) auto-suppress machine-generated source files containing '@generated' or 'Generated automatically via' headers in the first 15 lines; (2) route prose .md/.txt files strictly to AGENTS.PERSONAL_PRIVACY and .txt.j2/.md.j2 non-HTML templates to AGENTS.PERSONAL_PRIVACY + VCS_REVIEW.JINJA2_TEMPLATES; (3) increase MAX_RULES_CHARS_PER_BATCH to 32000 and MAX_HUNK_ADDED_LINES_PER_CHUNK to 160 so routed rule catalogs fit in a single KV-cached pass per chunk.

#### Attached Commits

- `24c97e8c6c7e`

#### Review Tasks & Functional Checklist

- [ ] Run XERXES offline diff compliance review on HEAD commit | `python tools/bot_review.py --revision HEAD` <!-- id:fcfefe5a -->
- [ ] Verify byte-identical bot_reviewer.py synchronization between firmware and hardware | `diff -u tools/dashboard/provider/code_review/bot_reviewer.py ../hardware/provider/code_review/bot_reviewer.py` <!-- id:746024de -->

#### Resolution Notes

Cross-patched BUG-STRIDULATING-MOSQUITO-827 byte-identically into firmware tools/dashboard/provider/code_review/bot_reviewer.py: auto-suppress '@generated'/'Generated automatically via' headers, scope .md/.txt and .txt.j2/.md.j2 rule routing, raise MAX_RULES_CHARS_PER_BATCH=32000 and MAX_HUNK_ADDED_LINES_PER_CHUNK=160, and add behavioral unit test in tools/tests/test_bot_review.py.
