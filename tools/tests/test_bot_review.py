"""Behavioral unit and HTTP integration tests for offline XERXES bot diff review."""

import json
from pathlib import Path
import shutil
import subprocess
import sys
import threading
from typing import List, Sequence, Tuple
import urllib.request

WORKSPACE_ROOT = Path(__file__).resolve().parent.parent.parent
DASHBOARD_DIR = WORKSPACE_ROOT / "tools" / "dashboard"
if str(DASHBOARD_DIR) not in sys.path:
    sys.path.insert(0, str(DASHBOARD_DIR))

from model.bot_review import (  # noqa: E402
    DiffChunkModel,
    DocRuleMode,
    DocRuleSectionModel,
    RawBotFindingModel,
)
from model.code_review import (  # noqa: E402
    CommentModel,
    CommentStatus,
    ReviewSeverity,
    SuppressScope,
)
from provider.code_review.bot_reviewer import (  # noqa: E402
    DEFAULT_LLM_CONTEXT_TOKENS,
    DEFAULT_LLM_MAX_OUTPUT_TOKENS,
    MAX_CONTEXT_CHARS_PER_CALL,
    MAX_HUNK_ADDED_LINES_PER_CHUNK,
    MAX_RULES_CHARS_PER_BATCH,
    BotDiffReviewer,
    BotReviewCache,
    DiffExtractor,
    DocumentationIndex,
    SuppressionInserter,
    SuppressionScanner,
    _build_review_messages,
    _parse_llm_findings_json,
    _partition_rule_batches,
    is_path_excluded_from_bot_review,
)
from provider.code_review.markdown_exporter import MarkdownReviewExporter  # noqa: E402
from provider.code_review.server import ReviewServer  # noqa: E402
from provider.code_review.sqlite_store import SQLiteReviewStore  # noqa: E402

BOT_FIXTURES_DIR = WORKSPACE_ROOT / "tools" / "tests" / "resources" / "bot_temp_repo"


class _DeterministicRuleBackend:
    """Deterministic mock LLMReviewBackend for fast behavioral testing."""

    def __init__(self) -> None:
        """Initialize call counter."""
        self.calls = 0

    @property
    def backend_id(self) -> str:
        """Return mock backend identifier."""
        return "mock-deterministic-v1"

    def evaluate_chunk(
        self,
        *,
        bot_name: str,
        repo_name: str,
        chunk: DiffChunkModel,
        rules: Sequence[DocRuleSectionModel],
    ) -> List[RawBotFindingModel]:
        """Flag `cortex_m::asm::delay` against `MCU_DECOUPLING.TIMING_DELAY` with a suggested fix."""
        self.calls += 1
        rule_ids = {r.rule_id for r in rules}
        if "MCU_DECOUPLING.TIMING_DELAY" not in rule_ids:
            return []
        if "cortex_m::asm::delay" not in chunk.numbered_context:
            return []
        target_line = chunk.end_line
        for raw_ln in chunk.numbered_context.splitlines():
            if raw_ln.startswith("L") and ": " in raw_ln and "cortex_m::asm::delay" in raw_ln:
                prefix = raw_ln.split(":", 1)[0]
                target_line = int(prefix[1:])
                break
        return [
            RawBotFindingModel(
                rule_id="MCU_DECOUPLING.TIMING_DELAY",
                severity=ReviewSeverity.MUST_FIX,
                start_line=target_line,
                end_line=target_line,
                message="Fixed CPU cycle delays (`cortex_m::asm::delay`) are prohibited.",
                original_lines="    cortex_m::asm::delay(1000);",
                replacement_lines="    embassy_time::Timer::after_millis(5).await;",
            )
        ]


def _init_temp_firmware_git_repo(repo_dir: Path) -> None:
    """Create an isolated temporary firmware git repository materialized from `resources/bot_temp_repo/repo`."""
    shutil.copytree(BOT_FIXTURES_DIR / "repo", repo_dir, dirs_exist_ok=True)
    subprocess.run(["git", "init", "-b", "main"], cwd=str(repo_dir), check=True, capture_output=True)
    subprocess.run(["git", "config", "user.name", "User"], cwd=str(repo_dir), check=True, capture_output=True)
    subprocess.run(
        ["git", "config", "user.email", "user@workspace"],
        cwd=str(repo_dir),
        check=True,
        capture_output=True,
    )
    subprocess.run(["git", "add", "."], cwd=str(repo_dir), check=True, capture_output=True)
    subprocess.run(["git", "commit", "-m", "chore: initial commit"], cwd=str(repo_dir), check=True, capture_output=True)


def test_jinja_prompt_templates_render_system_and_user_messages() -> None:
    """Verify Jinja2 system and user prompt templates render structured catalog and diff context."""
    chunk = DiffChunkModel(
        file_path="peripheral/src/delay.rs",
        diff_text="@@ -3,1 +3,1 @@\n+    cortex_m::asm::delay(1000);",
        numbered_context="L3: pub async fn wait_ready() {\nL4:     cortex_m::asm::delay(1000);\nL5: }",
        added_lines=[4],
        start_line=4,
        end_line=4,
    )
    rules = [
        DocRuleSectionModel(
            doc_path="docs/mcu_decoupling.md",
            rule_id="MCU_DECOUPLING.TIMING_DELAY",
            heading="Timing",
            heading_line=3,
            content="* Do NOT use `cortex_m::asm::delay`.",
        ),
        DocRuleSectionModel(
            doc_path="AGENTS.md",
            rule_id="AGENTS.HYGIENE",
            heading="Hygiene",
            heading_line=3,
            content="* Keep code clean.",
        ),
    ]
    messages = _build_review_messages(
        bot_name="XERXES",
        repo_name="firmware",
        chunk=chunk,
        rules=rules,
    )
    assert len(messages) == 2
    assert messages[0]["role"] == "system"
    assert (
        "You are XERXES, the automated architectural and documentation compliance code reviewer"
        in messages[0]["content"]
    )
    assert "for the `firmware` repository." in messages[0]["content"]
    assert messages[1]["role"] == "user"
    assert "=== RULE [MCU_DECOUPLING.TIMING_DELAY] (doc: @docs/mcu_decoupling.md) ===" in messages[1]["content"]
    assert "=== RULE [AGENTS.HYGIENE] (doc: @AGENTS.md) ===" in messages[1]["content"]
    assert "TARGET FILE: peripheral/src/delay.rs" in messages[1]["content"]
    assert "ADDED / MODIFIED LINE NUMBERS IN NEW FILE: L4" in messages[1]["content"]


def test_suppression_scanner_and_inserter_scopes(tmp_path: Path) -> None:
    """Verify inline, file-wide, and doc-rule suppression pragma insertion & scanning."""
    samples_dir = BOT_FIXTURES_DIR / "samples"
    rs_file = tmp_path / "driver.rs"
    shutil.copy2(samples_dir / "driver.rs", rs_file)
    rs_comment = CommentModel(
        id="c1",
        file_path="driver.rs",
        start_line=4,
        end_line=4,
        severity=ReviewSeverity.MUST_FIX,
        body="Violation",
        author="XERXES",
        rule_id="MCU_DECOUPLING.TIMING_DELAY",
        is_bot=True,
        created_at="2026-01-01T00:00:00Z",
    )
    SuppressionInserter.apply_suppression(
        repo_root=tmp_path,
        comment=rs_comment,
        scope=SuppressScope.LINE,
        reason="bootrom init",
    )
    sup = SuppressionScanner.parse_file_suppressions(rs_file.read_text(encoding="utf-8").splitlines())
    assert SuppressionScanner.is_suppressed(sup, "MCU_DECOUPLING.TIMING_DELAY", 5, 5)

    js_file = tmp_path / "panel.js"
    shutil.copy2(samples_dir / "panel.js", js_file)
    js_comment = CommentModel(
        id="c2",
        file_path="panel.js",
        start_line=1,
        end_line=1,
        severity=ReviewSeverity.MUST_FIX,
        body="Violation",
        author="XERXES",
        rule_id="JS_STYLE.ZERO_GLOBALS",
        is_bot=True,
        created_at="2026-01-01T00:00:00Z",
    )
    SuppressionInserter.apply_suppression(
        repo_root=tmp_path,
        comment=js_comment,
        scope=SuppressScope.FILE,
        reason="vendor wrapper",
    )
    js_sup = SuppressionScanner.parse_file_suppressions(js_file.read_text(encoding="utf-8").splitlines())
    assert SuppressionScanner.is_suppressed(js_sup, "JS_STYLE.ZERO_GLOBALS", 2, 2)

    shutil.copy2(BOT_FIXTURES_DIR / "repo" / "Cargo.toml", tmp_path / "Cargo.toml")
    shutil.copy2(samples_dir / "strict_agents.md", tmp_path / "AGENTS.md")
    doc_idx_before = DocumentationIndex(tmp_path)
    assert len(doc_idx_before.enforceable_rules) == 1
    doc_comment = CommentModel(
        id="c3",
        file_path="driver.rs",
        start_line=1,
        end_line=1,
        severity=ReviewSeverity.MUST_FIX,
        body="Violation",
        author="XERXES",
        rule_id="AGENTS.STRICT_RULE",
        doc_path="AGENTS.md",
        is_bot=True,
        created_at="2026-01-01T00:00:00Z",
    )
    SuppressionInserter.apply_suppression(
        repo_root=tmp_path,
        comment=doc_comment,
        scope=SuppressScope.DOC_RULE,
        reason="drafting update",
        doc_index=doc_idx_before,
    )
    doc_idx_after = DocumentationIndex(tmp_path)
    assert doc_idx_after.issues == []
    assert doc_idx_after.enforceable_rules == []
    assert doc_idx_after.get_rule("AGENTS.STRICT_RULE").mode == DocRuleMode.DISABLED


def test_bot_reviewer_caching_rejection_and_patch_amend(tmp_path: Path) -> None:
    """Verify XERXES persona, hunk caching, persistent REJECTED dismissal, and Accept & Amend."""
    _init_temp_firmware_git_repo(tmp_path)
    rs_path = tmp_path / "peripheral" / "src" / "delay.rs"
    shutil.copy2(BOT_FIXTURES_DIR / "samples" / "delay_bad.rs", rs_path)
    subprocess.run(["git", "add", "."], cwd=str(tmp_path), check=True, capture_output=True)
    subprocess.run(["git", "commit", "-m", "feat: cycle delay"], cwd=str(tmp_path), check=True, capture_output=True)
    head_before = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(tmp_path), check=True, capture_output=True, text=True
    ).stdout.strip()

    backend = _DeterministicRuleBackend()
    cache = BotReviewCache(tmp_path / "target" / "bot_review_cache.sqlite")
    sqlite_file = tmp_path / "target" / "code_review.sqlite"
    store = SQLiteReviewStore(sqlite_file)
    reviewer = BotDiffReviewer(
        repo_root=tmp_path,
        backend=backend,
        cache=cache,
        review_store=store,
        feedback_dir=tmp_path / "feedback",
        use_cache=True,
    )

    first_run = reviewer.review_revision(revision=head_before, persist=True)
    assert first_run.bot_name == "XERXES"
    assert first_run.llm_calls == 1
    assert first_run.open_must_fix_count == 1
    finding = first_run.findings[0]
    assert finding.is_bot is True
    assert finding.rule_id == "MCU_DECOUPLING.TIMING_DELAY"
    assert "-    cortex_m::asm::delay(1000);" in finding.suggested_patch
    assert "+    embassy_time::Timer::after_millis(5).await;" in finding.suggested_patch

    second_run = reviewer.review_revision(revision=head_before, persist=True)
    assert second_run.cache_hits == 1
    assert second_run.llm_calls == 0

    exporter = MarkdownReviewExporter(tmp_path)
    cr_commit_file = tmp_path / "feedback" / f"CR_{head_before}.md"
    parsed_session = exporter.parse_markdown_text(cr_commit_file.read_text(encoding="utf-8"))
    assert parsed_session is not None
    assert parsed_session.comments[0].rule_id == "MCU_DECOUPLING.TIMING_DELAY"

    srv = ReviewServer(
        repo_root=tmp_path,
        port=0,
        revisions=[head_before],
        sqlite_file=sqlite_file,
        feedback_dir=tmp_path / "feedback",
        bind_and_activate=False,
        bot_backend=backend,
    )
    apply_res = srv.apply_comment_patches(comment_ids=[finding.id], amend=True)
    assert apply_res["status"] == "ok"
    assert apply_res["amended_commit"] != head_before
    assert "embassy_time::Timer::after_millis(5).await;" in rs_path.read_text(encoding="utf-8")

    shutil.copy2(BOT_FIXTURES_DIR / "samples" / "delay_bad.rs", rs_path)
    work_run = reviewer.review_revision(revision="working", persist=True)
    assert work_run.open_must_fix_count == 1
    srv.update_comment_status(work_run.findings[0].id, CommentStatus.REJECTED, notes="not applicable")

    after_reject = reviewer.review_revision(revision="working", persist=True)
    assert after_reject.open_must_fix_count == 0
    assert after_reject.suppressed_count >= 1


def test_review_server_bot_http_endpoints(tmp_path: Path) -> None:
    """Verify /api/review/bot_run, /api/review/merge_check, and /api/comment/suppress over HTTP."""
    _init_temp_firmware_git_repo(tmp_path)
    rs_path = tmp_path / "peripheral" / "src" / "delay.rs"
    shutil.copy2(BOT_FIXTURES_DIR / "samples" / "delay_bad.rs", rs_path)

    review_srv = ReviewServer(
        repo_root=tmp_path,
        port=0,
        revisions=["working"],
        sqlite_file=tmp_path / "target" / "code_review.sqlite",
        feedback_dir=tmp_path / "feedback",
        bind_and_activate=True,
        bot_backend=_DeterministicRuleBackend(),
    )
    port = review_srv.actual_port
    thread = threading.Thread(target=review_srv.serve_forever, daemon=True)
    thread.start()

    try:
        req = urllib.request.Request(
            f"http://127.0.0.1:{port}/api/review/bot_run",
            data=json.dumps({"commit": "working"}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=10) as resp:
            bot_data = json.loads(resp.read().decode("utf-8"))
        assert bot_data["status"] == "ok"
        assert bot_data["bot_name"] == "XERXES"
        assert bot_data["open_must_fix_count"] == 1
        assert bot_data["findings_count"] == 1
        cid = bot_data["findings"][0]["id"]

        with urllib.request.urlopen(
            f"http://127.0.0.1:{port}/api/review/merge_check?revisions=working", timeout=10
        ) as resp:
            mc_before = json.loads(resp.read().decode("utf-8"))
        assert mc_before["merge_ready"] is False

        sup_req = urllib.request.Request(
            f"http://127.0.0.1:{port}/api/comment/suppress",
            data=json.dumps({"id": cid, "scope": "LINE", "reason": "bringup test"}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(sup_req, timeout=10) as resp:
            sup_data = json.loads(resp.read().decode("utf-8"))
        assert sup_data["status"] == "ok"
        assert sup_data["modified_file"] == "peripheral/src/delay.rs"
        assert "bot-review: ignore[MCU_DECOUPLING.TIMING_DELAY]" in rs_path.read_text(encoding="utf-8")

        with urllib.request.urlopen(
            f"http://127.0.0.1:{port}/api/review/merge_check?revisions=working", timeout=10
        ) as resp:
            mc_after = json.loads(resp.read().decode("utf-8"))
        assert mc_after["merge_ready"] is True
    finally:
        review_srv.shutdown()
        review_srv.server_close()


def test_large_hunk_and_rule_batching_bounds_context() -> None:
    """Verify oversized diff hunks and large multi-rule sets split cleanly within context limits."""
    lines = [f"pub const VAL_{idx}: u32 = {idx};" for idx in range(210)]
    raw_diff = (
        "diff --git a/model/src/large_mod.rs b/model/src/large_mod.rs\n"
        "--- a/model/src/large_mod.rs\n"
        "+++ b/model/src/large_mod.rs\n"
        "@@ -0,0 +1,210 @@\n" + "\n".join(f"+{ln}" for ln in lines)
    )
    file_map = {"model/src/large_mod.rs": lines}
    _, chunks = DiffExtractor.parse_unified_diff_into_chunks(
        raw_diff=raw_diff,
        line_loader=file_map.get,
    )
    assert len(chunks) == 2
    for chunk in chunks:
        assert len(chunk.added_lines) <= MAX_HUNK_ADDED_LINES_PER_CHUNK
        assert len(chunk.numbered_context) <= MAX_CONTEXT_CHARS_PER_CALL

    synth_rule_chars = 900
    synth_batch_cap = 2500
    synth_rules = [
        DocRuleSectionModel(
            doc_path="AGENTS.md",
            rule_id=f"AGENTS.RULE_{idx}",
            heading=f"Rule {idx}",
            heading_line=idx + 1,
            content="X" * synth_rule_chars,
            mode=DocRuleMode.ENFORCE,
            severity_cap=None,
            include_globs=[],
            exclude_globs=[],
            sha256=f"{idx:016x}",
        )
        for idx in range(4)
    ]
    batches = _partition_rule_batches(synth_rules, max_chars=synth_batch_cap)
    assert len(batches) >= 2
    for batch in batches:
        total_chars = sum(len(r.rule_id) + len(r.content) + 40 for r in batch)
        assert total_chars <= synth_batch_cap
    assert synth_batch_cap <= MAX_RULES_CHARS_PER_BATCH


def test_sapling_stacked_pr_ci_revision_evaluates_full_stack(tmp_path: Path, monkeypatch) -> None:
    """Verify `_resolve_ci_revision` evaluates the full unmerged stack from `origin/<base>` for Sapling and feature PRs."""
    tools_dir = WORKSPACE_ROOT / "tools"
    if str(tools_dir) not in sys.path:
        sys.path.insert(0, str(tools_dir))
    import bot_review as bot_review_cli

    repo_dir = tmp_path / "repo"
    repo_dir.mkdir(parents=True, exist_ok=True)
    _init_temp_firmware_git_repo(repo_dir)
    main_sha = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(repo_dir), check=True, capture_output=True, text=True
    ).stdout.strip()

    def _make_commit(rel_file: str, text: str, branch_ref: str) -> str:
        fp = repo_dir / rel_file
        fp.parent.mkdir(parents=True, exist_ok=True)
        fp.write_text(text, encoding="utf-8")
        subprocess.run(["git", "add", rel_file], cwd=str(repo_dir), check=True, capture_output=True)
        subprocess.run(["git", "commit", "-m", f"feat: {rel_file}"], cwd=str(repo_dir), check=True, capture_output=True)
        sha = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=str(repo_dir), check=True, capture_output=True, text=True
        ).stdout.strip()
        if branch_ref:
            subprocess.run(
                ["git", "update-ref", f"refs/remotes/origin/{branch_ref}", sha],
                cwd=str(repo_dir),
                check=True,
                capture_output=True,
            )
        return sha

    pr101_sha = _make_commit("a.rs", "pub const A: u32 = 1;\n", "pr101")
    pr102_sha = _make_commit("b.rs", "pub const B: u32 = 2;\n", "pr102")
    pr103_sha = _make_commit("c.rs", "pub const C: u32 = 3;\n", "pr103")

    ev_file = tmp_path / "event.json"
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(ev_file))

    # 1. Stacked Sapling PR #103 targeting main evaluates the full stack main..pr103
    ev_file.write_text(
        json.dumps(
            {
                "pull_request": {
                    "base": {"ref": "main", "sha": main_sha},
                    "head": {"ref": "pr103", "sha": pr103_sha},
                    "body": "---\n[//]: # (BEGIN SAPLING FOOTER)\nStack created with [Sapling].\n* __->__ #103\n* #102\n* #101",
                }
            }
        ),
        encoding="utf-8",
    )
    assert bot_review_cli._resolve_ci_revision(None, None, repo_root=repo_dir) == f"{main_sha}..{pr103_sha}"

    # 2. Bottom Sapling PR #101 diffs main..pr101
    ev_file.write_text(
        json.dumps(
            {
                "pull_request": {
                    "base": {"ref": "main", "sha": main_sha},
                    "head": {"ref": "pr101", "sha": pr101_sha},
                    "body": "---\n[//]: # (BEGIN SAPLING FOOTER)\n* __->__ #101",
                }
            }
        ),
        encoding="utf-8",
    )
    assert bot_review_cli._resolve_ci_revision(None, None, repo_root=repo_dir) == f"{main_sha}..{pr101_sha}"

    # 3. GitHub `--no-ff` 2-parent merge commits on `main` + stale `pull_request.base.sha` after lower PR merges
    subprocess.run(["git", "checkout", "-B", "main", main_sha], cwd=str(repo_dir), check=True, capture_output=True)
    prior_pr_sha = _make_commit("m0.rs", "pub const M0: u32 = 0;\n", "pr100")
    subprocess.run(["git", "reset", "--hard", main_sha], cwd=str(repo_dir), check=True, capture_output=True)
    subprocess.run(
        ["git", "merge", "--no-ff", "-m", "Merge pull request #100 from user/pr100", prior_pr_sha],
        cwd=str(repo_dir),
        check=True,
        capture_output=True,
    )
    stale_merge_base_sha = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(repo_dir), check=True, capture_output=True, text=True
    ).stdout.strip()
    # Merge pr101 into origin/main via a second 2-parent GitHub merge commit and delete origin/pr101
    subprocess.run(
        ["git", "merge", "--no-ff", "-m", "Merge pull request #101 from user/pr101", pr101_sha],
        cwd=str(repo_dir),
        check=True,
        capture_output=True,
    )
    merged_main_sha = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(repo_dir), check=True, capture_output=True, text=True
    ).stdout.strip()
    subprocess.run(
        ["git", "update-ref", "refs/remotes/origin/main", merged_main_sha],
        cwd=str(repo_dir),
        check=True,
        capture_output=True,
    )
    subprocess.run(
        ["git", "update-ref", "-d", "refs/remotes/origin/pr101"],
        cwd=str(repo_dir),
        check=True,
        capture_output=True,
    )
    # Even when pull_request.base.sha is a stale `--no-ff` merge commit (`stale_merge_base_sha`),
    # pr103 evaluates the full unmerged stack pr101..pr103 and pr102 evaluates pr101..pr102.
    ev_file.write_text(
        json.dumps(
            {
                "pull_request": {
                    "base": {"ref": "main", "sha": stale_merge_base_sha},
                    "head": {"ref": "pr103", "sha": pr103_sha},
                    "body": "---\n[//]: # (BEGIN SAPLING FOOTER)\nStack created with [Sapling].\n* __->__ #103\n* #102",
                }
            }
        ),
        encoding="utf-8",
    )
    assert bot_review_cli._resolve_ci_revision(None, None, repo_root=repo_dir) == f"{pr101_sha}..{pr103_sha}"

    ev_file.write_text(
        json.dumps(
            {
                "pull_request": {
                    "base": {"ref": "main", "sha": stale_merge_base_sha},
                    "head": {"ref": "pr102", "sha": pr102_sha},
                    "body": "---\n[//]: # (BEGIN SAPLING FOOTER)\nStack created with [Sapling].\n* #103\n* __->__ #102",
                }
            }
        ),
        encoding="utf-8",
    )
    assert bot_review_cli._resolve_ci_revision(None, None, repo_root=repo_dir) == f"{pr101_sha}..{pr102_sha}"

    # 4. Regular multi-commit feature branch PR (non-Sapling) diffs from its merge-base with main
    subprocess.run(
        ["git", "checkout", "-b", "feat/regular", main_sha], cwd=str(repo_dir), check=True, capture_output=True
    )
    _make_commit("f1.rs", "pub const F1: u32 = 1;\n", "")
    feat_tip = _make_commit("f2.rs", "pub const F2: u32 = 2;\n", "")
    ev_file.write_text(
        json.dumps(
            {
                "pull_request": {
                    "base": {"ref": "main", "sha": merged_main_sha},
                    "head": {"ref": "feat/regular", "sha": feat_tip},
                    "body": "Standard multi-commit feature PR.",
                }
            }
        ),
        encoding="utf-8",
    )
    assert bot_review_cli._resolve_ci_revision(None, None, repo_root=repo_dir) == f"{main_sha}..{feat_tip}"


def test_evaluate_chunks_groups_same_rule_batches_for_kv_prefix_reuse(tmp_path: Path) -> None:
    """Verify `evaluate_chunks` groups identical routed rule batches consecutively while preserving finding order."""
    repo_dir = tmp_path / "repo"
    repo_dir.mkdir(parents=True, exist_ok=True)
    _init_temp_firmware_git_repo(repo_dir)

    observed_batches: List[tuple] = []

    class _BatchOrderBackend:
        @property
        def backend_id(self) -> str:
            return "batch-order-v1"

        def evaluate_chunk(
            self,
            *,
            bot_name: str,
            repo_name: str,
            chunk: DiffChunkModel,
            rules: Sequence[DocRuleSectionModel],
        ) -> List[RawBotFindingModel]:
            sig = tuple(r.rule_id for r in rules)
            observed_batches.append((chunk.file_path, sig))
            return []

    reviewer = BotDiffReviewer(
        repo_root=repo_dir,
        backend=_BatchOrderBackend(),
        cache=BotReviewCache(tmp_path / "cache.sqlite"),
        review_store=SQLiteReviewStore(tmp_path / "review.sqlite"),
        feedback_dir=tmp_path / "feedback",
        use_cache=False,
    )
    interleaved_chunks = [
        DiffChunkModel(
            file_path="peripheral/src/a.rs",
            diff_text="@@ -0,0 +1,1 @@\n+pub const A: u32 = 1;",
            numbered_context="L1: pub const A: u32 = 1;",
            added_lines=[1],
            start_line=1,
            end_line=1,
        ),
        DiffChunkModel(
            file_path="README.md",
            diff_text="@@ -0,0 +1,1 @@\n+# Docs",
            numbered_context="L1: # Docs",
            added_lines=[1],
            start_line=1,
            end_line=1,
        ),
        DiffChunkModel(
            file_path="peripheral/src/b.rs",
            diff_text="@@ -0,0 +1,1 @@\n+pub const B: u32 = 2;",
            numbered_context="L1: pub const B: u32 = 2;",
            added_lines=[1],
            start_line=1,
            end_line=1,
        ),
    ]
    file_map = {
        "peripheral/src/a.rs": ["pub const A: u32 = 1;"],
        "README.md": ["# Docs"],
        "peripheral/src/b.rs": ["pub const B: u32 = 2;"],
    }
    reviewer.evaluate_chunks(revision="working", file_lines_map=file_map, chunks=interleaved_chunks)
    # Both .rs files share the exact same rule signature and must be evaluated back-to-back, not split by README.md
    rs_indices = [idx for idx, (fp, _sig) in enumerate(observed_batches) if fp.endswith(".rs")]
    assert rs_indices == [0, 1], f"Expected consecutive .rs rule-batch evaluation, got: {observed_batches}"


def test_parse_llm_findings_json_salvages_max_tokens_truncated_output() -> None:
    """Verify `_parse_llm_findings_json` recovers valid findings when `max_tokens` truncates trailing patch fields."""
    truncated_gbnf_json = (
        '{"analysis": "VIOLATION (VCS_REVIEW.JINJA2_TEMPLATES L4): Inline script block found in Jinja2 template.", '
        '"findings": [{"rule_id": "VCS_REVIEW.JINJA2_TEMPLATES", "severity": "MUST_FIX", '
        '"start_line": 4, "end_line": 7, '
        '"violating_code": "  <script>\\n    function openAuditModal() { alert(", '
        '"message": "Remove inline script block and pass boot config via <script id=", '
        '"original_lines": "  <script>\\n    function openAuditModal() { alert(", '
        '"replacement_lines": "  <button onclick=", '
        '"original_lines": "  <script>\\n    function openAuditModal'
    )
    salvaged = _parse_llm_findings_json(truncated_gbnf_json)
    assert len(salvaged) == 1
    assert salvaged[0].rule_id == "VCS_REVIEW.JINJA2_TEMPLATES"
    assert salvaged[0].severity == ReviewSeverity.MUST_FIX
    assert salvaged[0].start_line == 4
    assert salvaged[0].end_line == 7
    assert "<script>" in salvaged[0].violating_code


def test_generated_files_and_prose_template_routing_skip_redundant_batches(tmp_path: Path) -> None:
    """Verify generated codegen files make 0 LLM calls, prose/text templates scope rules, and rule catalogs fit in 1 batch."""
    doc_idx = DocumentationIndex(WORKSPACE_ROOT)

    # 1. Markdown/text docs containing domain words like 'wiring' route strictly to AGENTS.PERSONAL_PRIVACY
    deck_rules = [r.rule_id for r in doc_idx.route_rules_for_file("docs/pcb_wiring_overview.md")]
    assert deck_rules == ["AGENTS.PERSONAL_PRIVACY"]

    # 2. Non-HTML .txt.j2 / .md.j2 summary templates route only privacy + Jinja2 template rules, while .html.j2 keeps JS_STYLE
    txt_j2_rules = {r.rule_id for r in doc_idx.route_rules_for_file("tools/dashboard/templates/summary_report.txt.j2")}
    assert txt_j2_rules == {"AGENTS.PERSONAL_PRIVACY", "VCS_REVIEW.JINJA2_TEMPLATES"}
    html_j2_rules = {r.rule_id for r in doc_idx.route_rules_for_file("tools/dashboard/templates/code_review.html.j2")}
    assert "JS_STYLE.CANONICAL_LAYOUT" in html_j2_rules
    assert "VCS_REVIEW.JINJA2_TEMPLATES" in html_j2_rules

    # 3. Full routed rule set for Rust controller files fits in a single KV-cached rule batch
    rs_rules = doc_idx.route_rules_for_file("controller/src/motor_controller.rs")
    assert len(rs_rules) >= 15
    assert len(_partition_rule_batches(rs_rules)) == 1

    # 4. Auto-generated files ('@generated' or 'Generated automatically via' header) skip LLM evaluation (0 calls)
    repo_dir = tmp_path / "repo"
    repo_dir.mkdir(parents=True, exist_ok=True)
    _init_temp_firmware_git_repo(repo_dir)
    backend = _DeterministicRuleBackend()
    reviewer = BotDiffReviewer(
        repo_root=repo_dir,
        backend=backend,
        cache=BotReviewCache(tmp_path / "cache.sqlite"),
        review_store=SQLiteReviewStore(tmp_path / "review.sqlite"),
        feedback_dir=tmp_path / "feedback",
        use_cache=False,
    )
    gen_lines = [
        "// @generated automatically by tools/code_gen -- do not edit manually.",
        "pub fn delay_stub() {",
        "    cortex_m::asm::delay(1000);",
        "}",
    ]
    gen_chunk = DiffChunkModel(
        file_path="controller/src/generated_dispatch.rs",
        diff_text="@@ -0,0 +1,4 @@\n" + "\n".join(f"+{ln}" for ln in gen_lines),
        numbered_context="\n".join(f"L{i}: {ln}" for i, ln in enumerate(gen_lines, start=1)),
        added_lines=[1, 2, 3, 4],
        start_line=1,
        end_line=4,
    )
    res = reviewer.evaluate_chunks(
        revision="working",
        file_lines_map={"controller/src/generated_dispatch.rs": gen_lines},
        chunks=[gen_chunk],
    )
    assert res.llm_calls == 0
    assert backend.calls == 0
    assert res.suppressed_count == 1


def test_xerxes_excludes_cad_and_binary_assets_and_sorts_shared_rule_prefixes(tmp_path: Path) -> None:
    """Verify non-code CAD/PDF assets are excluded, token budgets stay tight, and shared prefixes run adjacently."""
    for rel in (
        "hardware/footprints/R_0402.kicad_mod",
        "hardware/symbols/DEMO.kicad_sym",
        "docs/datasheets/part.pdf",
        "hardware/board.kicad_pcb",
        "build/gerbers.zip",
    ):
        assert is_path_excluded_from_bot_review(rel), f"Expected {rel} to be excluded from XERXES review"

    assert DEFAULT_LLM_CONTEXT_TOKENS <= 12288
    assert DEFAULT_LLM_MAX_OUTPUT_TOKENS <= 768
    assert MAX_CONTEXT_CHARS_PER_CALL <= 4000

    repo_dir = tmp_path / "repo"
    repo_dir.mkdir(parents=True, exist_ok=True)
    _init_temp_firmware_git_repo(repo_dir)
    call_order: List[Tuple[str, Tuple[str, ...]]] = []

    class _PrefixOrderBackend:
        @property
        def backend_id(self) -> str:
            return "prefix-order-mock"

        def evaluate_chunk(
            self,
            *,
            bot_name: str,
            repo_name: str,
            chunk: DiffChunkModel,
            rules: Sequence[DocRuleSectionModel],
        ) -> List[RawBotFindingModel]:
            call_order.append((chunk.file_path, tuple(r.rule_id for r in rules)))
            return []

    reviewer = BotDiffReviewer(
        repo_root=repo_dir,
        backend=_PrefixOrderBackend(),
        cache=BotReviewCache(tmp_path / "cache.sqlite"),
        review_store=SQLiteReviewStore(tmp_path / "review.sqlite"),
        feedback_dir=tmp_path / "feedback",
        use_cache=False,
    )
    chunks = [
        DiffChunkModel(
            file_path="README.md",
            diff_text="@@ -0,0 +1,1 @@\n+# Docs",
            numbered_context="L1: # Docs",
            added_lines=[1],
            start_line=1,
            end_line=1,
        ),
        DiffChunkModel(
            file_path="controller/src/a.rs",
            diff_text="@@ -0,0 +1,1 @@\n+pub const A: u32 = 1;",
            numbered_context="L1: pub const A: u32 = 1;",
            added_lines=[1],
            start_line=1,
            end_line=1,
        ),
        DiffChunkModel(
            file_path="controller/src/b.rs",
            diff_text="@@ -0,0 +1,1 @@\n+pub const B: u32 = 2;",
            numbered_context="L1: pub const B: u32 = 2;",
            added_lines=[1],
            start_line=1,
            end_line=1,
        ),
    ]
    file_map = {
        "README.md": ["# Docs"],
        "controller/src/a.rs": ["pub const A: u32 = 1;"],
        "controller/src/b.rs": ["pub const B: u32 = 2;"],
    }
    reviewer.evaluate_chunks(revision="working", file_lines_map=file_map, chunks=chunks)
    rule_tuples = [rt for _fp, rt in call_order]
    assert rule_tuples == sorted(rule_tuples)


def test_ci_cpu_preset_and_max_llm_calls_bound_xerxes_review(tmp_path: Path, monkeypatch) -> None:
    """Verify ci-cpu preset resolves the 0.5B GGUF model, disables grammar when requested, and caps LLM calls."""
    from provider.code_review.bot_reviewer import (
        CI_CPU_GGUF_FILENAME,
        DEFAULT_GGUF_FILENAME,
        LlamaCppBackend,
        resolve_active_gguf_spec,
        resolve_default_model_path,
    )

    monkeypatch.delenv("BOT_REVIEW_MODEL_PRESET", raising=False)
    monkeypatch.delenv("BOT_REVIEW_MODEL_PATH", raising=False)
    assert resolve_active_gguf_spec()[0] == DEFAULT_GGUF_FILENAME
    assert resolve_default_model_path().name == DEFAULT_GGUF_FILENAME

    monkeypatch.setenv("BOT_REVIEW_MODEL_PRESET", "ci-cpu")
    assert resolve_active_gguf_spec()[0] == CI_CPU_GGUF_FILENAME
    assert resolve_default_model_path().name == CI_CPU_GGUF_FILENAME

    captured_kwargs: list[dict] = []

    class _FakeLlama:
        def create_chat_completion(self, **kwargs):
            captured_kwargs.append(kwargs)
            return {"choices": [{"message": {"content": '{"findings": []}'}}]}

    monkeypatch.setenv("BOT_REVIEW_DISABLE_GRAMMAR", "1")
    monkeypatch.setenv("BOT_REVIEW_MAX_OUTPUT_TOKENS", "128")
    backend = LlamaCppBackend(model_path=tmp_path / "dummy.gguf", auto_prefetch=False)
    monkeypatch.setattr(backend, "_get_llama", lambda: _FakeLlama())
    sample_chunk = DiffChunkModel(
        file_path="controller/src/a.rs",
        diff_text="@@ -0,0 +1,1 @@\n+pub const A: u32 = 1;",
        numbered_context="L1: pub const A: u32 = 1;",
        added_lines=[1],
        start_line=1,
        end_line=1,
    )
    backend.evaluate_chunk(bot_name="XERXES", repo_name="firmware", chunk=sample_chunk, rules=[])
    assert len(captured_kwargs) == 1
    assert "response_format" not in captured_kwargs[0]
    assert captured_kwargs[0]["max_tokens"] == 128

    repo_dir = tmp_path / "cap_repo"
    repo_dir.mkdir(parents=True, exist_ok=True)
    _init_temp_firmware_git_repo(repo_dir)
    (repo_dir / "AGENTS.md").write_text(
        "# Rules\n\n### 1. Code Rule\n<!-- bot-review: id=AGENTS.CODE_RULE -->\n* Keep code typed.\n",
        encoding="utf-8",
    )
    calls = 0

    class _CountingBackend:
        backend_id = "mock-counting-v1"

        def evaluate_chunk(self, *, bot_name, repo_name, chunk, rules):
            nonlocal calls
            calls += 1
            return []

    reviewer = BotDiffReviewer(
        repo_root=repo_dir,
        backend=_CountingBackend(),
        cache=BotReviewCache(tmp_path / "cap_cache.sqlite"),
        review_store=SQLiteReviewStore(tmp_path / "cap_review.sqlite"),
        feedback_dir=tmp_path / "cap_feedback",
        use_cache=True,
    )
    cap_chunks = [
        DiffChunkModel(
            file_path=f"controller/src/f{i}.rs",
            diff_text=f"@@ -0,0 +1,1 @@\n+pub const V{i}: u32 = {i};",
            numbered_context=f"L1: pub const V{i}: u32 = {i};",
            added_lines=[1],
            start_line=1,
            end_line=1,
        )
        for i in range(4)
    ]
    file_map = {f"controller/src/f{i}.rs": [f"pub const V{i}: u32 = {i};"] for i in range(4)}
    monkeypatch.setenv("BOT_REVIEW_MAX_LLM_CALLS", "2")
    res = reviewer.evaluate_chunks(revision="working", file_lines_map=file_map, chunks=cap_chunks)
    assert res.llm_calls == 2
    assert calls == 2


def test_llama_backend_splits_rules_and_trims_chunk_to_fit_context_window(tmp_path: Path, monkeypatch) -> None:
    """Verify LlamaCppBackend keeps 12288 default ctx and splits/trims oversized prompts to fit n_ctx."""
    from provider.code_review.bot_reviewer import (
        DEFAULT_LLM_CONTEXT_TOKENS,
        LlamaCppBackend,
    )

    assert DEFAULT_LLM_CONTEXT_TOKENS == 12288

    call_prompts: list[int] = []
    token_limit = 4096
    max_out = 256

    class _TokenCountingLlama:
        def n_ctx(self) -> int:
            return token_limit

        def tokenize(self, data: bytes, add_bos: bool = False) -> list[int]:
            return [1] * (len(data) // 2 + (1 if add_bos else 0))

        def create_chat_completion(self, **kwargs):
            toks = sum(len(m["content"].encode("utf-8")) // 2 + 1 for m in kwargs["messages"])
            assert toks + max_out <= token_limit, f"Requested tokens ({toks + max_out}) exceed {token_limit}"
            call_prompts.append(toks)
            idx = len(call_prompts)
            return {
                "choices": [
                    {
                        "message": {
                            "content": (
                                '{"findings": [{"rule_id": "R'
                                f"{idx}"
                                '", "severity": "NIT", "start_line": 1, "end_line": 1, '
                                '"violating_code": "VAL = 1", "message": "ok", '
                                '"original_lines": ["VAL = 1"], "replacement_lines": ["VAL = 2"]}]}'
                            )
                        }
                    }
                ]
            }

    monkeypatch.setenv("BOT_REVIEW_MAX_OUTPUT_TOKENS", str(max_out))
    backend = LlamaCppBackend(model_path=tmp_path / "dummy.gguf", auto_prefetch=False)
    monkeypatch.setattr(backend, "_get_llama", lambda: _TokenCountingLlama())

    big_rules = [
        DocRuleSectionModel(
            doc_path="AGENTS.md",
            rule_id=f"R{i}",
            heading=f"Rule {i}",
            heading_line=i,
            content="X" * 1600,
            sha256=f"sha-{i}",
        )
        for i in range(1, 5)
    ]
    sample_chunk = DiffChunkModel(
        file_path="controller/src/a.rs",
        diff_text="@@ -0,0 +1,1 @@\n+VAL = 1",
        numbered_context="L1: VAL = 1",
        added_lines=[1],
        start_line=1,
        end_line=1,
    )
    findings = backend.evaluate_chunk(bot_name="XERXES", repo_name="firmware", chunk=sample_chunk, rules=big_rules)
    assert len(call_prompts) >= 2
    assert len(findings) == len(call_prompts)

    call_prompts.clear()
    huge_chunk = DiffChunkModel(
        file_path="controller/src/a.rs",
        diff_text="D" * 5000,
        numbered_context="C" * 5000,
        added_lines=[1],
        start_line=1,
        end_line=1,
    )
    backend.evaluate_chunk(bot_name="XERXES", repo_name="firmware", chunk=huge_chunk, rules=big_rules[:1])
    assert len(call_prompts) == 1
    assert len(huge_chunk.numbered_context) == 5000
    assert len(huge_chunk.diff_text) == 5000


def test_drops_ungrounded_empty_and_generic_placeholder_findings(tmp_path: Path) -> None:
    """Verify empty-message stubs are not fabricated and ungrounded generic boilerplate findings are dropped."""
    raw_json = json.dumps(
        {
            "findings": [
                {"rule_id": "AGENTS.CONFIGURATION_DATA_MODEL", "severity": "MUST_FIX", "start_line": 1, "end_line": 1},
                {
                    "rule_id": "AGENTS.GEOMETRY_PROVIDERS",
                    "severity": "MUST_FIX",
                    "start_line": 1,
                    "end_line": 1,
                    "message": "   ",
                },
                {
                    "rule_id": "MCU_DECOUPLING.TIMING_DELAY",
                    "severity": "MUST_FIX",
                    "start_line": 1,
                    "end_line": 1,
                    "reason": "Avoid fixed CPU cycle delays.",
                    "violating_code": "cortex_m::asm::delay(1000);",
                },
            ]
        }
    )
    parsed = _parse_llm_findings_json(raw_json)
    assert len(parsed) == 1
    assert parsed[0].rule_id == "MCU_DECOUPLING.TIMING_DELAY"
    assert parsed[0].message == "Avoid fixed CPU cycle delays."

    # Truncated/corrupted trailing message with a grounded violating_code + matching analysis is recovered
    truncated_grounded = (
        '{"analysis": "VIOLATION (LOGGING.DEFERRED_STRINGS L12): Uses forbidden println!.", '
        '"findings": [{"rule_id": "LOGGING.DEFERRED_STRINGS", "severity": "MUST_FIX", '
        '"start_line": 12, "end_line": 12, "violating_code": "println!("}, '
        '"message\\": " , "original_lines\\": " ]} '
    )
    recovered = _parse_llm_findings_json(truncated_grounded)
    assert len(recovered) == 1
    assert recovered[0].rule_id == "LOGGING.DEFERRED_STRINGS"
    assert recovered[0].violating_code == "println!("
    assert "Uses forbidden println!" in recovered[0].message

    # Grounded violating_code without analysis still synthesizes a specific anchored message
    grounded_no_analysis = json.dumps(
        {
            "findings": [
                {
                    "rule_id": "LOGGING.DEFERRED_STRINGS",
                    "severity": "MUST_FIX",
                    "start_line": 12,
                    "end_line": 12,
                    "violating_code": "println!(",
                }
            ]
        }
    )
    recovered_no_analysis = _parse_llm_findings_json(grounded_no_analysis)
    assert len(recovered_no_analysis) == 1
    assert "println!(" in recovered_no_analysis[0].message

    repo_root = tmp_path / "repo"
    _init_temp_firmware_git_repo(repo_root)

    class _MixedStubBackend:
        @property
        def backend_id(self) -> str:
            return "mock-stub-filter-v1"

        def evaluate_chunk(
            self,
            *,
            bot_name: str,
            repo_name: str,
            chunk: DiffChunkModel,
            rules: Sequence[DocRuleSectionModel],
        ) -> List[RawBotFindingModel]:
            return [
                RawBotFindingModel(
                    rule_id="MCU_DECOUPLING.TIMING_DELAY",
                    severity=ReviewSeverity.MUST_FIX,
                    start_line=1,
                    end_line=1,
                    message="",
                ),
                RawBotFindingModel(
                    rule_id="MCU_DECOUPLING.TIMING_DELAY",
                    severity=ReviewSeverity.MUST_FIX,
                    start_line=1,
                    end_line=1,
                    message="Code violates repository rule MCU_DECOUPLING.TIMING_DELAY.",
                ),
                RawBotFindingModel(
                    rule_id="MCU_DECOUPLING.TIMING_DELAY",
                    severity=ReviewSeverity.MUST_FIX,
                    start_line=1,
                    end_line=1,
                    violating_code="cortex_m::asm::delay(1000);",
                    message="Use embassy_time::Timer instead of busy delay.",
                ),
            ]

    reviewer = BotDiffReviewer(repo_root=repo_root, backend=_MixedStubBackend(), use_cache=True)
    file_map = {"peripheral/src/delay.rs": ["cortex_m::asm::delay(1000);"]}
    chunks = [
        DiffChunkModel(
            file_path="peripheral/src/delay.rs",
            diff_text="@@ -0,0 +1,1 @@\n+cortex_m::asm::delay(1000);",
            numbered_context="L1: cortex_m::asm::delay(1000);",
            added_lines=[1],
            start_line=1,
            end_line=1,
        )
    ]
    result = reviewer.evaluate_chunks(revision="working", file_lines_map=file_map, chunks=chunks)
    assert len(result.findings) == 1
    assert result.open_must_fix_count == 1
    assert "Use embassy_time::Timer instead of busy delay." in result.findings[0].body

    cached_result = reviewer.evaluate_chunks(revision="working", file_lines_map=file_map, chunks=chunks)
    assert cached_result.cache_hits == 1
    assert len(cached_result.findings) == 1
    assert cached_result.open_must_fix_count == 1
