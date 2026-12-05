# VCS Workstation, Code Review & Xerxes HUD Templates

## Architectural Purpose
<!-- bot-review: workflow-only -->
To document the design patterns, template hierarchies, and persistence protocols powering the System Shock 2 - Xerxes workstation (`tools/forge.py`).

---

## Core Invariants

### 1. Template Structure & Error Guardrails
<!-- bot-review: id=VCS_REVIEW.JINJA2_TEMPLATES -->
* **Jinja2 Rendering & Zero Inline JS**: All dashboard web interfaces (diff viewer, code review, worm matrix) are templated using Jinja2 in `tools/dashboard/templates/` (`diff_view.html.j2`, `diff_component.html.j2`, `code_review.html.j2`, `worm_report.html.j2`). Workstation `.html.j2` templates MUST contain zero inline executable `<script>` blocks and zero inline HTML `on*="..."` attributes, passing server boot configuration via `<script id="app-boot-config" type="application/json">{{ boot_config | tojson }}</script>` and loading ES modules from `/js/*` (see [JavaScript Style, Zero-Globals & Workstation Architecture](javascript_style_architecture.md)).
* **Tag Balancing & Overflow Containment**: Unified diff viewers must balance syntax highlighting tags across line breaks, pin diff text columns with `min-width: 0`, and enforce `white-space: nowrap !important` on top bar action buttons with `overflow-x: auto` on headers to prevent layout breakage.
* **High-Contrast Scrollbars**: Scrollbars across all views must provide high-contrast styling with standard copper tracks (`#1e130b`), thumb background (`#965a25`), and hover states (`#ffb800`).

### 2. Dual-Layer Persistence & R+M+W Markdown Synchronization
<!-- bot-review: workflow-only -->
* **SQLite Store as Primary Single Source of Truth**: Interactive mutations (review comments, file review statuses, worm creation, attachments, resolution notes) persist immediately to ACID SQLite databases (`target/code_review.sqlite`, `target/worms.sqlite`).
* **Bidirectional Markdown Sync (Read-Modify-Write)**: The server continuously synchronizes with `feedback/` (`feedback/CR_<commit>.md`, `feedback/WORM_<id>.md`). When on-disk files are edited externally, changes are detected via file modification time and safely merged without clobbering resolved statuses or existing notes.

### 3. CLI Parity & Subcommand Structure
<!-- bot-review: id=VCS_REVIEW.PRIVACY_REDACTION -->
* **Action-Topic Subcommands**: All workstation operations support corresponding CLI subcommands with consistent flags:
  - `list-reviews [--open] [--all-users] [--user <name>]`
  - `add-comment --file <path> --line <num> --body "<text>"`
  - `resolve-comment <id>`
  - `list-worms [--open] [--planned] [--severity <sev>] [--category <cat>]`
  - `add-worm "<title>" [--severity <sev>] [--category <cat>]`
  - `resolve-worm <id> --notes "<notes>"`
  - `add-task --id <id> --title "<Step>" [--command "<cmd>"]`
  - `attach-commit --id <id> --commit <hash>`
  - `accept-worm <id>`, `reject-worm <id>`
  - `sync`, `list-commits`, `commit [-m "<msg>"]`
* **Verification Checklist Mandate on Resolution**: When transitioning any defect to `RESOLVED`, the author MUST update the worm's review tasks and functional checklist (`review_tasks`) with concise verification steps and executable demonstration commands that verify the change from a user-experience perspective (e.g. `python tools/host.py cli ...`, interactive diagnostic shell, or UI inspection using `python tools/forge.py add-task --id <ID> --title "<Step>" --command "<cmd>"`). Do NOT use `pytest` commands as review verification tasks, as automated test suites already run during pre-commit checks and CI; verification commands should demonstrate the actual user experience change or visual fix to allow peer reviewers to independently verify the fix prior to acceptance (`accept-worm`).
* **Commit Author & Privacy Redaction**: Personal usernames, personal email addresses, and author identities (such as user nicknames and personal email domains) MUST be automatically elided and sanitized in the VCS engine (`GitEngine`), smartlog DAG models, commit info summaries, API responses, and web workstation UI templates (`code_review.html.j2`, `diff_view.html.j2`) into generic labels (`User`, `user@workspace`). Never leak the user's real or personal names in commit logs, smartlog displays, code review sessions, or git-tracked documentation.

### 4. Bidirectional Dashboard & Script Cross-Patching Mandate
<!-- bot-review: workflow-only -->
* **Automatic Cross-Repository Synchronization**: Any bug fix, feature enhancement, styling update, or refactoring applied to developer scripts, tooling, or dashboard components in one repository (`firmware` or `hardware`) that is applicable to the other repository MUST be automatically cross-patched and mirrored into that repository, and vice versa.
* **Synchronized Subsystems**: This includes, but is not limited to:
  - Remote cloud runner and lifecycle orchestration (`tools/anvil`, `tools/vast_manager.py`, `~/.anvil.env`, `~/.anvil.lock`).
  - VCS web workstation and dashboard backends (`tools/forge.py`, `tools/dashboard/provider/http_static.py`, `tools/dashboard/provider/vcs/git_engine.py`, `tools/dashboard/provider/worm_report/`).
  - Shared JavaScript ES modules and parallel unit tests (`tools/js/{core,diff,vcs,review,tracker}/` <-> `js/{core,diff,vcs,review,tracker}/` and `tools/tests/js/shared_*.test.mjs` <-> `tests/js/shared_*.test.mjs`), with zero `.js` exclusions in `GitEngine`.
  - Shared workstation templates (`diff_view.html.j2`, `diff_component.html.j2`, `code_review.html.j2`, `worm_report.html.j2`, `bug_report.html.j2`).
  - Smartlog DAG tree rendering, commit selection, node highlighting, and author identity sanitization.
* **Zero Disparity**: Never allow dashboard bug fixes or tooling improvements (such as node highlighting, reverse-proxying, detached branch persistence, or SSH port handling) to remain isolated in one repository when the other repository shares the same architecture or template.

### 5. Offline XERXES Bot Diff Review, Patch UI & Suppression Directives
<!-- bot-review: workflow-only -->
* **Offline Local-LLM Reviewer (`XERXES`)**: `python tools/bot_review.py` runs an offline local `llama-cpp-python` GGUF model (`qwen2.5-coder-3b-instruct-q4_k_m.gguf` cached in `~/.cache/forge_bot_review/models/`) as **`XERXES`** (`/static/bot-xerxes.svg`) over git diffs against `AGENTS.md` and `docs/*.md`, enforcing zero open `MUST_FIX` violations in `./tools/verify.py`, Forge PR submission / merge checks, and `.github/workflows/ci-gate.yml` (`pull_request` + `merge_group`).
* **Interactive Patch & Suppression Controls**: Every commit pill in Smartlog and Code Review exposes a one-click **`XERXES`** review button. Inline bot cards display unified diff previews with **`✓ Accept Patch`** (`POST /api/comment/apply_patch`, plus **`✓⚡ Accept & Amend`** on `HEAD`), **`✕ Reject`** (persists `CommentStatus.REJECTED` fingerprint in SQLite and `feedback/CR_*.md`), and **`🔇 Suppress`** (`LINE`, `FILE`, or `DOC_RULE`).
* **Source & Documentation Suppression Syntax**:
  - Source line/preceding-line pragma: `// bot-review: ignore[RULE_ID] -- reason` (or `# ...`, `{# ... #}`, `<!-- ... -->`).
  - Source file-wide pragma: `// bot-review: ignore-file[RULE_ID] -- reason`.
  - Documentation directives in `AGENTS.md` and `docs/*.md`: `<!-- bot-review: ignore-doc -->`, `<!-- bot-review: disable reason="..." -->`, `<!-- bot-review: status=draft -->`, `<!-- bot-review: workflow-only -->`, `<!-- bot-review: severity=PROPOSAL -->`, and `<!-- bot-review: id=RULE_ID -->`.

