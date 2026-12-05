#!/usr/bin/env python3
"""String Formatting & Deferred ELF String AST Validator (Tree-Sitter based).

Enforces four firmware target string-formatting invariants across embedded crates:
1. No target `core::fmt` macros (`write!`, `writeln!`, `format!`, `format_args!`, `print!`,
   `println!`, `eprint!`, `eprintln!`), `core::fmt::write` calls, `core::fmt::Write` imports,
   unqualified `panic!("...")` string panics, or un-gated `Debug` / `Display` impls & derives.
2. No `defmt::Debug2Format` or `defmt::Display2Format` runtime formatting adapters on target.
3. No `Result<..., &str>` / `Result<..., &'static str>` error types or raw `Err("...")` string
   literals in target-reachable code (must use typed `defmt::Format` enums or `DefStr`).
4. Compile-time string literal requirement, `defmt-parser` placeholder syntax validation, and
   exact placeholder-to-argument arity checks on all `defmt`, `tracing`, `cli_writeln!`,
   `def_str!`, and `def_err!` macro invocations.

Items or blocks explicitly gated to host (`not(... target_arch = "arm" ...)`, `#[cfg(test)]`) or
to the new-architecture bringup fallback (`not(... feature = "deferred-strings" ...)`) are exempt
from rules 1–3 while remaining subject to syntax checks where applicable.
"""

import os
import re
import sys
from typing import List, Optional, Sequence, Set, Tuple

from colorama import Fore, Style, init
from tree_sitter import Language, Parser
import tree_sitter_rust as tsrust

init(autoreset=True)

RUST_LANGUAGE = Language(tsrust.language())

TARGET_DIRS: Tuple[str, ...] = (
    "app/src",
    "board/src",
    "controller/src",
    "peripheral/src",
    "platform/src",
    "model/src",
)

FORBIDDEN_FMT_MACROS: Set[str] = {
    "write",
    "writeln",
    "format",
    "format_args",
    "print",
    "println",
    "eprint",
    "eprintln",
}

ALLOWED_SCOPED_WRITE_PREFIXES: Tuple[str, ...] = (
    "defmt::",
    "$crate::defmt::",
)

FORBIDDEN_DEFMT_ADAPTERS: Set[str] = {
    "Debug2Format",
    "Display2Format",
}

FORMAT_FIRST_MACROS: Set[str] = {
    "defmt::trace",
    "defmt::debug",
    "defmt::info",
    "defmt::warn",
    "defmt::error",
    "defmt::println",
    "defmt::panic",
    "tracing::trace",
    "tracing::debug",
    "tracing::info",
    "tracing::warn",
    "tracing::error",
    "tracing_defmt::trace",
    "tracing_defmt::debug",
    "tracing_defmt::info",
    "tracing_defmt::warn",
    "tracing_defmt::error",
    "log_warn",
    "target_panic",
}

SINGLE_LITERAL_MACROS: Set[str] = {
    "defmt::intern",
    "def_str",
    "def_err",
}

WRITER_FIRST_MACROS: Set[str] = {
    "defmt::write",
    "cli_writeln",
}

ASSERT_ONE_COND_MACROS: Set[str] = {
    "defmt::assert",
    "defmt::debug_assert",
    "defmt::unwrap",
}

ASSERT_TWO_COND_MACROS: Set[str] = {
    "defmt::assert_eq",
    "defmt::assert_ne",
    "defmt::debug_assert_eq",
    "defmt::debug_assert_ne",
}

VALID_DEFMT_TYPES: Set[str] = {
    "?",
    "[?]",
    "[u8]",
    "istr",
    "str",
    "bool",
    "char",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "f32",
    "f64",
}

VALID_DEFMT_HINTS: Set[str] = {
    "",
    "a",
    "b",
    "o",
    "x",
    "X",
    "?",
    "us",
    "ms",
    "tus",
    "tms",
    "ts",
    "iso8601ms",
    "iso8601s",
    "cbor",
}

ARRAY_TYPE_RE = re.compile(r"^\[(?:\?|u8);\s*\d+\]$")
BITFIELD_TYPE_RE = re.compile(r"^(\d+)\.\.(\d+)$")


def is_cfg_expr_exempt(cfg_inner: str) -> bool:
    """Return True when a `cfg(...)` predicate excludes default ARM `deferred-strings` builds."""
    compact = re.sub(r"\s+", "", cfg_inner)
    if compact == "test" or compact.startswith("test,") or ",test" in compact:
        return True
    if 'not(all(target_arch="arm",target_os="none"))' in compact:
        return True
    if 'not(target_arch="arm")' in compact:
        return True
    if 'not(all(target_arch="arm",target_os="none",feature="deferred-strings"))' in compact:
        return True
    if 'not(feature="deferred-strings")' in compact:
        return True
    return False


def extract_preceding_attributes(node) -> List[str]:
    """Collect inner `#![...]` attributes on containers and preceding sibling `#[...]` attributes on items."""
    attrs: List[str] = []
    container_types = (
        "source_file",
        "declaration_list",
        "block",
        "enum_variant_list",
        "field_declaration_list",
        "match_block",
    )
    for child in node.children:
        if child.type == "inner_attribute_item":
            attrs.append(child.text.decode("utf-8", errors="replace"))
        elif child.type == "attribute_item" and node.type not in container_types:
            attrs.append(child.text.decode("utf-8", errors="replace"))
    parent = node.parent
    if parent is None:
        return attrs
    idx = -1
    for i, sibling in enumerate(parent.children):
        if sibling.id == node.id:
            idx = i
            break
    k = idx - 1
    while k >= 0:
        sib = parent.children[k]
        if sib.type == "attribute_item":
            attrs.append(sib.text.decode("utf-8", errors="replace"))
            k -= 1
        elif sib.type in ("line_comment", "block_comment"):
            k -= 1
        else:
            break
    return attrs


def attrs_exempt_target_default(attr_texts: Sequence[str]) -> bool:
    """Return True if any `#[cfg(...)]` in `attr_texts` excludes default target builds."""
    for raw in attr_texts:
        stripped = raw.strip()
        if stripped.startswith("#[cfg(") and stripped.endswith(")]"):
            inner = stripped[len("#[cfg(") : -2]
            if is_cfg_expr_exempt(inner):
                return True
    return False


def unescape_rust_string_literal(raw_lit: str) -> Optional[str]:
    """Decode a Rust string or raw-string literal token into its character text."""
    text = raw_lit.strip()
    if text.startswith('r"') or text.startswith("r#"):
        hashes = 0
        pos = 1
        while pos < len(text) and text[pos] == "#":
            hashes += 1
            pos += 1
        if pos < len(text) and text[pos] == '"' and text.endswith('"' + "#" * hashes):
            end_idx = len(text) - 1 - hashes
            return text[pos + 1 : end_idx]
        return None
    if len(text) >= 2 and text[0] == '"' and text[-1] == '"':
        inner = text[1:-1]
        out: List[str] = []
        i = 0
        while i < len(inner):
            ch = inner[i]
            if ch != "\\":
                out.append(ch)
                i += 1
                continue
            if i + 1 >= len(inner):
                break
            nxt = inner[i + 1]
            if nxt == "n":
                out.append("\n")
                i += 2
            elif nxt == "r":
                out.append("\r")
                i += 2
            elif nxt == "t":
                out.append("\t")
                i += 2
            elif nxt == "0":
                out.append("\0")
                i += 2
            elif nxt in ("\\", '"', "'"):
                out.append(nxt)
                i += 2
            elif nxt == "\n":
                i += 2
                while i < len(inner) and inner[i] in (" ", "\t", "\r", "\n"):
                    i += 1
            elif nxt == "x" and i + 3 < len(inner):
                out.append(chr(int(inner[i + 2 : i + 4], 16)))
                i += 4
            elif nxt == "u" and i + 3 < len(inner) and inner[i + 2] == "{":
                close = inner.find("}", i + 3)
                if close != -1:
                    out.append(chr(int(inner[i + 3 : close], 16)))
                    i = close + 1
                else:
                    i += 2
            else:
                out.append(nxt)
                i += 2
        return "".join(out)
    return None


def split_top_level_macro_args(token_tree_text: str) -> List[str]:
    """Split a macro `(...)` / `[...]` / `{...}` token tree into top-level comma-separated args."""
    body = token_tree_text.strip()
    if len(body) < 2:
        return []
    inner = body[1:-1].strip()
    if not inner:
        return []

    args: List[str] = []
    cur: List[str] = []
    depth_paren = 0
    depth_bracket = 0
    depth_brace = 0
    in_str = False
    raw_hashes = -1
    in_char = False
    i = 0
    n = len(inner)

    while i < n:
        ch = inner[i]
        if raw_hashes >= 0:
            cur.append(ch)
            if ch == '"':
                hashes_matched = 0
                while (
                    i + 1 + hashes_matched < n and hashes_matched < raw_hashes and inner[i + 1 + hashes_matched] == "#"
                ):
                    hashes_matched += 1
                if hashes_matched == raw_hashes:
                    for _ in range(raw_hashes):
                        i += 1
                        cur.append(inner[i])
                    raw_hashes = -1
            i += 1
            continue

        if in_str:
            cur.append(ch)
            if ch == "\\" and i + 1 < n:
                i += 1
                cur.append(inner[i])
            elif ch == '"':
                in_str = False
            i += 1
            continue

        if in_char:
            cur.append(ch)
            if ch == "\\" and i + 1 < n:
                i += 1
                cur.append(inner[i])
            elif ch == "'":
                in_char = False
            i += 1
            continue

        if ch == "/" and i + 1 < n and inner[i + 1] == "/":
            nl = inner.find("\n", i + 2)
            i = n if nl == -1 else nl + 1
            continue

        if ch == "/" and i + 1 < n and inner[i + 1] == "*":
            end_c = inner.find("*/", i + 2)
            i = n if end_c == -1 else end_c + 2
            continue

        if ch == "r" and i + 1 < n and inner[i + 1] in ('"', "#"):
            k = i + 1
            h_cnt = 0
            while k < n and inner[k] == "#":
                h_cnt += 1
                k += 1
            if k < n and inner[k] == '"':
                cur.append(inner[i : k + 1])
                raw_hashes = h_cnt
                i = k + 1
                continue

        if ch == '"':
            in_str = True
            cur.append(ch)
            i += 1
            continue

        if ch == "'":
            # Distinguish character literal `'a'` / `'\n'` from lifetime `'a`
            close_q = inner.find("'", i + 1)
            if close_q != -1 and close_q - i <= 6 and not inner[i + 1 : close_q].startswith("static"):
                if inner[i + 1] == "\\" or close_q == i + 2:
                    in_char = True
                    cur.append(ch)
                    i += 1
                    continue

        if ch == "(":
            depth_paren += 1
        elif ch == ")":
            depth_paren = max(0, depth_paren - 1)
        elif ch == "[":
            depth_bracket += 1
        elif ch == "]":
            depth_bracket = max(0, depth_bracket - 1)
        elif ch == "{":
            depth_brace += 1
        elif ch == "}":
            depth_brace = max(0, depth_brace - 1)
        elif ch == "," and depth_paren == 0 and depth_bracket == 0 and depth_brace == 0:
            piece = "".join(cur).strip()
            if piece:
                args.append(piece)
            cur = []
            i += 1
            continue

        cur.append(ch)
        i += 1

    tail = "".join(cur).strip()
    if tail:
        args.append(tail)
    return args


def resolve_compile_time_format_arg(arg_expr: str) -> Tuple[Optional[str], bool]:
    """Resolve a compile-time string literal or `concat!(...)` expression.

    Returns `(resolved_string, contains_macro_metavar)`.
    """
    trimmed = arg_expr.strip()
    if "$" in trimmed:
        return None, True
    direct = unescape_rust_string_literal(trimmed)
    if direct is not None:
        return direct, False

    for prefix in ("concat!", "core::concat!", "std::concat!"):
        if trimmed.startswith(prefix):
            rest = trimmed[len(prefix) :].strip()
            parts = split_top_level_macro_args(rest)
            if not parts:
                return "", False
            segments: List[str] = []
            for part in parts:
                p_trim = part.strip()
                if "$" in p_trim:
                    return None, True
                lit = unescape_rust_string_literal(p_trim)
                if lit is None:
                    return None, False
                segments.append(lit)
            return "".join(segments), False

    return None, False


def validate_defmt_type_spec(type_spec: str) -> Optional[str]:
    """Validate the `=type` portion of a `defmt` format placeholder."""
    if type_spec in VALID_DEFMT_TYPES:
        return None
    if ARRAY_TYPE_RE.match(type_spec):
        return None
    m = BITFIELD_TYPE_RE.match(type_spec)
    if m:
        start = int(m.group(1))
        end = int(m.group(2))
        if 0 <= start < end <= 128:
            return None
        return f"invalid bitfield range '{type_spec}' (must satisfy 0 <= start < end <= 128)"
    return f"unsupported defmt type specifier '={type_spec}'"


def validate_defmt_display_hint(hint_spec: str) -> Optional[str]:
    """Validate the `:hint` portion of a `defmt` format placeholder, rejecting `core::fmt`-only padding."""
    if not hint_spec:
        return "empty display hint after ':'"
    if any(ch in hint_spec for ch in ("<", ">", "^", ".")):
        return (
            f"unsupported core::fmt alignment/precision specifier ':{hint_spec}' "
            f"(defmt only supports zero-padding like ':02' / ':04x')"
        )
    s = hint_spec
    if s.startswith("#"):
        s = s[1:]
    if s.startswith("0"):
        digits = 0
        while digits < len(s) and s[digits].isdigit():
            digits += 1
        s = s[digits:]
    elif s and s[0].isdigit():
        return f"unsupported space-width specifier ':{hint_spec}' in defmt format string (prefix with '0' for zero-pad)"

    if s not in VALID_DEFMT_HINTS:
        return f"unknown defmt display hint ':{hint_spec}'"
    return None


def validate_defmt_format_string_and_arity(fmt_str: str, num_args: int) -> Optional[str]:
    """Parse a `defmt` format string and verify placeholder syntax and exact argument arity."""
    i = 0
    n = len(fmt_str)
    next_implicit_idx = 0
    used_indices: Set[int] = set()

    while i < n:
        ch = fmt_str[i]
        if ch == "{":
            if i + 1 < n and fmt_str[i + 1] == "{":
                i += 2
                continue
            close = fmt_str.find("}", i + 1)
            if close == -1:
                return "unmatched '{' in format string"
            spec = fmt_str[i + 1 : close]
            if "{" in spec:
                return "nested or unmatched '{' inside placeholder"
            err = _parse_single_placeholder(spec, next_implicit_idx, used_indices)
            if isinstance(err, str):
                return err
            next_implicit_idx = err
            i = close + 1
        elif ch == "}":
            if i + 1 < n and fmt_str[i + 1] == "}":
                i += 2
                continue
            return "unmatched '}' in format string"
        else:
            i += 1

    for arg_i in range(num_args):
        if arg_i not in used_indices:
            return (
                f"argument {arg_i + 1} after format string is unused "
                f"(format string uses {len(used_indices)} argument(s), got {num_args})"
            )
    if used_indices:
        max_idx = max(used_indices)
        if max_idx >= num_args:
            return f"format string references argument index {max_idx}, but only {num_args} argument(s) were supplied"
    return None


def _parse_single_placeholder(spec: str, next_implicit_idx: int, used_indices: Set[int]):
    """Parse contents inside `{...}` and return updated `next_implicit_idx` or an error string."""
    rest = spec
    digits = 0
    while digits < len(rest) and rest[digits].isdigit():
        digits += 1
    if digits > 0:
        arg_idx = int(rest[:digits])
        rest = rest[digits:]
    else:
        arg_idx = next_implicit_idx
        next_implicit_idx += 1

    used_indices.add(arg_idx)

    if rest.startswith("="):
        rest = rest[1:]
        colon_pos = rest.find(":")
        if colon_pos == -1:
            type_part = rest
            hint_part = None
        else:
            type_part = rest[:colon_pos]
            hint_part = rest[colon_pos + 1 :]
        t_err = validate_defmt_type_spec(type_part)
        if t_err is not None:
            return t_err
        if hint_part is not None:
            h_err = validate_defmt_display_hint(hint_part)
            if h_err is not None:
                return h_err
        return next_implicit_idx

    if rest.startswith(":"):
        h_err = validate_defmt_display_hint(rest[1:])
        if h_err is not None:
            return h_err
        return next_implicit_idx

    if rest == "":
        return next_implicit_idx

    return f"malformed placeholder '{{{spec}}}'"


def normalize_macro_path(raw_macro_path: str) -> str:
    """Normalize crate/module prefixes on a macro path for classification."""
    path = re.sub(r"\s+", "", raw_macro_path)
    for prefix in ("$crate::", "crate::", "platform::", "platform::cli::", "::"):
        if path.startswith(prefix):
            path = path[len(prefix) :]
    return path


def is_str_reference_type(type_node) -> bool:
    """Return True when `type_node` is `&str` or `&'a str` / `&'static str`."""
    if type_node.type != "reference_type":
        return False
    for child in reversed(type_node.children):
        if child.type in ("primitive_type", "type_identifier"):
            return child.text == b"str"
    return False


def validate_macro_body_tokens(macro_node, content: bytes, lines: Sequence[bytes], filepath: str) -> int:
    """Inspect `macro_rules!` bodies for un-gated `impl Debug`/`Display`, `#[derive(Debug)]`, or `writeln!`."""
    errors = 0
    macro_text = macro_node.text.decode("utf-8", errors="replace")
    base_line = content[: macro_node.start_byte].count(b"\n") + 1

    # Detect un-gated `#[derive(... Debug ...)]` inside macro_rules! arms
    for m in re.finditer(r"#\[\s*derive\s*\(([^)]*)\)\s*\]", macro_text):
        traits = [t.strip() for t in m.group(1).split(",")]
        if "Debug" in traits:
            prefix_slice = macro_text[max(0, m.start() - 220) : m.start()]
            if not _text_has_trailing_exempt_cfg(prefix_slice):
                line_no = base_line + macro_text[: m.start()].count("\n")
                _report_error(
                    filepath,
                    line_no,
                    lines,
                    "Unconditional '#[derive(..., Debug)]' inside macro_rules! is forbidden on target; "
                    'use #[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))].',
                )
                errors += 1

    # Detect un-gated `impl ... Debug for` or `impl ... Display for` inside macro_rules!
    for m in re.finditer(r"\bimpl\b[^{;]*\b(?:core::fmt::|fmt::)?(Debug|Display)\s+for\b", macro_text):
        trait_name = m.group(1)
        prefix_slice = macro_text[max(0, m.start() - 220) : m.start()]
        if not _text_has_trailing_exempt_cfg(prefix_slice):
            line_no = base_line + macro_text[: m.start()].count("\n")
            _report_error(
                filepath,
                line_no,
                lines,
                f"Un-gated 'impl {trait_name}' inside macro_rules! is forbidden on target; "
                f'gate behind #[cfg(not(all(target_arch = "arm", target_os = "none")))].',
            )
            errors += 1

    # Detect un-gated `core::writeln!` / `writeln!` / `core::write!` / `format_args!` inside macro_rules!
    for m in re.finditer(
        r"(?<![:\w])((?:core::|std::|alloc::)?(?:writeln|write|format_args|format|println|print))\s*!", macro_text
    ):
        mac = m.group(1)
        # Check that it isn't `defmt::write!` / `defmt::println!` / `cli_writeln!`
        before = macro_text[max(0, m.start() - 16) : m.start()]
        if before.endswith("defmt::") or before.endswith("cli_"):
            continue
        # Check enclosing cfg in preceding 320 chars of the macro arm
        prefix_slice = macro_text[max(0, m.start() - 360) : m.start()]
        if not _text_has_enclosing_exempt_cfg(prefix_slice):
            line_no = base_line + macro_text[: m.start()].count("\n")
            _report_error(
                filepath,
                line_no,
                lines,
                f"Forbidden formatting macro '{mac}!' inside target-reachable macro_rules! arm.",
            )
            errors += 1

    return errors


def _text_has_trailing_exempt_cfg(prefix_slice: str) -> bool:
    """Return True if `prefix_slice` immediately precedes an item with an exempt `#[cfg(...)]`."""
    cfg_matches = list(re.finditer(r"#\[\s*cfg\s*\((.+?)\)\s*\]\s*$", prefix_slice, flags=re.DOTALL))
    if not cfg_matches:
        # Also check when another attribute sits between #[cfg(...)] and the item
        all_cfgs = list(re.finditer(r"#\[\s*cfg\s*\(([^]]+)\)\s*\]", prefix_slice))
        if all_cfgs:
            last = all_cfgs[-1]
            between = prefix_slice[last.end() :].strip()
            if not between or all(
                line.strip().startswith("#[") or line.strip().startswith("//") for line in between.splitlines()
            ):
                return is_cfg_expr_exempt(last.group(1))
        return False
    return is_cfg_expr_exempt(cfg_matches[-1].group(1))


def _text_has_enclosing_exempt_cfg(prefix_slice: str) -> bool:
    """Return True if `prefix_slice` within a macro arm is guarded by an exempt `#[cfg(...)]`."""
    for m in re.finditer(r"#\[\s*cfg\s*\((.+?)\)\s*\]", prefix_slice, flags=re.DOTALL):
        if is_cfg_expr_exempt(m.group(1)):
            return True
    return False


def _report_error(filepath: str, line_no: int, lines: Sequence[bytes], message: str) -> None:
    """Print a standardized AST validation error line."""
    line_str = lines[line_no - 1].decode("utf-8", errors="replace").strip() if 0 <= line_no - 1 < len(lines) else ""
    print(f"{Fore.RED}ERROR:{Style.RESET_ALL} {filepath}:{line_no} - {message}")
    if line_str:
        print(f"  Line: {line_str}")


def validate_file(filepath: str) -> int:
    """Parse and validate a single Rust source file for all 4 string-formatting rules."""
    with open(filepath, "rb") as f:
        content = f.read()

    lines = content.split(b"\n")
    parser = Parser(RUST_LANGUAGE)
    tree = parser.parse(content)
    errors = 0

    def line_of(node) -> int:
        return content[: node.start_byte].count(b"\n") + 1

    def check_macro_invocation(node, in_macro_def: bool, exempt_scope: bool) -> None:
        nonlocal errors
        macro_head_parts: List[str] = []
        token_tree_node = None
        for child in node.children:
            if child.type == "token_tree":
                token_tree_node = child
                break
            if child.type != "!":
                macro_head_parts.append(child.text.decode("utf-8", errors="replace"))
        if token_tree_node is None:
            return

        raw_macro_name = "".join(macro_head_parts).strip()
        compact_raw = re.sub(r"\s+", "", raw_macro_name)
        norm_name = normalize_macro_path(compact_raw)
        tt_text = token_tree_node.text.decode("utf-8", errors="replace")

        # Rule 1: Forbidden core::fmt / std::fmt macros in default target code
        if not exempt_scope:
            base_ident = compact_raw.split("::")[-1]
            is_allowed_scoped = compact_raw.startswith(ALLOWED_SCOPED_WRITE_PREFIXES) or norm_name.startswith("defmt::")
            if base_ident in FORBIDDEN_FMT_MACROS and not is_allowed_scoped:
                _report_error(
                    filepath,
                    line_of(node),
                    lines,
                    f"Target runtime formatting macro '{compact_raw}!' is forbidden; "
                    f"use defmt macros or platform::cli_writeln! (deferred to .defmt in .elf).",
                )
                errors += 1
                return

            if compact_raw in ("panic", "core::panic", "std::panic"):
                args = split_top_level_macro_args(tt_text)
                if args:
                    _report_error(
                        filepath,
                        line_of(node),
                        lines,
                        f"'{compact_raw}!(...)' embeds panic strings in target .rodata; use 'defmt::panic!(...)' instead.",
                    )
                    errors += 1
                    return

        # Rule 4: Static format-string grammar & placeholder arity check
        fmt_idx: Optional[int] = None
        single_literal_only = False
        args = split_top_level_macro_args(tt_text)

        if norm_name in FORMAT_FIRST_MACROS:
            fmt_idx = 0
        elif norm_name in SINGLE_LITERAL_MACROS:
            fmt_idx = 0
            single_literal_only = True
        elif norm_name in WRITER_FIRST_MACROS:
            if len(args) <= 1:
                return
            fmt_idx = 1
        elif norm_name in ASSERT_ONE_COND_MACROS:
            if len(args) >= 2:
                fmt_idx = 1
        elif norm_name in ASSERT_TWO_COND_MACROS:
            if len(args) >= 3:
                fmt_idx = 2

        if fmt_idx is None:
            return

        if len(args) <= fmt_idx:
            _report_error(
                filepath,
                line_of(node),
                lines,
                f"Macro '{compact_raw}!' is missing its static format string literal.",
            )
            errors += 1
            return

        resolved_fmt, has_metavar = resolve_compile_time_format_arg(args[fmt_idx])
        if has_metavar and in_macro_def:
            return
        if resolved_fmt is None:
            _report_error(
                filepath,
                line_of(node),
                lines,
                f"Macro '{compact_raw}!' requires a compile-time string literal at argument {fmt_idx + 1}, got '{args[fmt_idx]}'.",
            )
            errors += 1
            return

        trailing_args = len(args) - (fmt_idx + 1)
        if single_literal_only and trailing_args > 0:
            _report_error(
                filepath,
                line_of(node),
                lines,
                f"Macro '{compact_raw}!' interns a single static string literal and does not accept format arguments (got {trailing_args} extra arg(s)).",
            )
            errors += 1
            return

        if not single_literal_only:
            fmt_err = validate_defmt_format_string_and_arity(resolved_fmt, trailing_args)
            if fmt_err is not None:
                _report_error(
                    filepath,
                    line_of(node),
                    lines,
                    f"Invalid format string in '{compact_raw}!': {fmt_err}.",
                )
                errors += 1

    def traverse(node, exempt_scope: bool = False, in_macro_def: bool = False) -> None:
        nonlocal errors

        node_attrs = extract_preceding_attributes(node)
        local_exempt = exempt_scope or attrs_exempt_target_default(node_attrs)

        if node.type == "macro_definition":
            if not local_exempt:
                errors += validate_macro_body_tokens(node, content, lines, filepath)
            for child in node.children:
                traverse(child, local_exempt, True)
            return

        if node.type == "macro_invocation":
            check_macro_invocation(node, in_macro_def, local_exempt)
            # Still inspect nested expressions inside macro args for Debug2Format / Err("...")
            if not local_exempt:
                for child in node.children:
                    if child.type == "token_tree":
                        _scan_token_tree_for_adapters(child, content, lines, filepath)
            return

        if not local_exempt:
            # Rule 1b: Forbidden `use core::fmt::Write` / `use std::fmt::Write` or `Debug2Format`
            if node.type == "use_declaration":
                use_txt = re.sub(r"\s+", "", node.text.decode("utf-8", errors="replace"))
                if "fmt::Write" in use_txt:
                    _report_error(
                        filepath,
                        line_of(node),
                        lines,
                        "Importing 'fmt::Write' in target code is forbidden; use defmt::Format or platform::cli_writeln!.",
                    )
                    errors += 1
                for adapter in FORBIDDEN_DEFMT_ADAPTERS:
                    if adapter in use_txt:
                        _report_error(
                            filepath,
                            line_of(node),
                            lines,
                            f"Importing 'defmt::{adapter}' is forbidden; implement defmt::Format instead.",
                        )
                        errors += 1

            # Rule 1c: Forbidden `impl Debug for ...` / `impl Display for ...`
            elif node.type == "impl_item":
                trait_name = _extract_impl_trait_name(node)
                if trait_name in ("Debug", "Display"):
                    _report_error(
                        filepath,
                        line_of(node),
                        lines,
                        f"Un-gated 'impl {trait_name}' pulls core::fmt into target binaries; "
                        f'gate behind #[cfg(not(all(target_arch = "arm", target_os = "none")))].',
                    )
                    errors += 1

            # Rule 1d & Rule 2 & Rule 3b: Call expressions (`core::fmt::write`, `Debug2Format`, `Err("...")`)
            elif node.type == "call_expression" and node.children:
                callee = re.sub(r"\s+", "", node.children[0].text.decode("utf-8", errors="replace"))
                if callee in ("core::fmt::write", "std::fmt::write", "fmt::write"):
                    _report_error(
                        filepath,
                        line_of(node),
                        lines,
                        f"Direct call to '{callee}' is forbidden in target code.",
                    )
                    errors += 1
                elif callee.split("::")[-1] in FORBIDDEN_DEFMT_ADAPTERS:
                    adapter = callee.split("::")[-1]
                    _report_error(
                        filepath,
                        line_of(node),
                        lines,
                        f"'{callee}' invokes core::fmt on the target MCU; derive or implement defmt::Format instead (forbidden: {adapter}).",
                    )
                    errors += 1
                elif callee in ("Err", "core::result::Result::Err", "Result::Err") and len(node.children) >= 2:
                    args_node = node.children[1]
                    for arg_c in args_node.children:
                        if arg_c.type in ("string_literal", "raw_string_literal"):
                            _report_error(
                                filepath,
                                line_of(node),
                                lines,
                                "Raw string literal in 'Err(\"...\")' embeds error text in target .rodata; "
                                'use a typed error enum or platform::def_err!("...") (DefStr).',
                            )
                            errors += 1
                elif node.children[0].type == "field_expression" and len(node.children) >= 2:
                    field_node = node.children[0]
                    method_name = field_node.children[-1].text.decode("utf-8", errors="replace").strip()
                    if method_name == "expect":
                        args_node = node.children[1]
                        for arg_c in args_node.children:
                            if arg_c.type in ("string_literal", "raw_string_literal"):
                                _report_error(
                                    filepath,
                                    line_of(node),
                                    lines,
                                    "'.expect(\"...\")' embeds panic strings in target .rodata and invokes "
                                    "core::fmt::Debug on Result; use let...else with platform::target_panic! "
                                    "or defmt::unwrap! instead.",
                                )
                                errors += 1

            # Rule 3a: Forbidden `Result<..., &str>` / `Result<..., &'static str>`
            elif node.type == "generic_type" and len(node.children) >= 2:
                base_ty = re.sub(r"\s+", "", node.children[0].text.decode("utf-8", errors="replace"))
                if base_ty in ("Result", "core::result::Result", "std::result::Result"):
                    type_args_node = None
                    for ch in node.children:
                        if ch.type == "type_arguments":
                            type_args_node = ch
                            break
                    if type_args_node is not None:
                        ty_params = [c for c in type_args_node.children if c.type not in ("<", ">", ",")]
                        if len(ty_params) == 2 and is_str_reference_type(ty_params[1]):
                            _report_error(
                                filepath,
                                line_of(node),
                                lines,
                                "Target 'Result<T, &str>' embeds error strings in .rodata; "
                                "use a typed error enum or platform::cli::DefStr.",
                            )
                            errors += 1

        for child in node.children:
            traverse(child, local_exempt, in_macro_def)

    def _scan_token_tree_for_adapters(tt_node, raw_bytes: bytes, raw_lines: Sequence[bytes], fpath: str) -> None:
        nonlocal errors
        txt = tt_node.text.decode("utf-8", errors="replace")
        base_ln = raw_bytes[: tt_node.start_byte].count(b"\n") + 1
        for adapter in FORBIDDEN_DEFMT_ADAPTERS:
            for m in re.finditer(rf"\b{adapter}\b", txt):
                ln = base_ln + txt[: m.start()].count("\n")
                _report_error(
                    fpath,
                    ln,
                    raw_lines,
                    f"'defmt::{adapter}' invokes core::fmt on the target MCU; derive or implement defmt::Format instead.",
                )
                errors += 1

    traverse(tree.root_node)
    return errors


def _extract_impl_trait_name(impl_node) -> Optional[str]:
    """Return the final identifier of the trait in `impl Trait for Type`, or None for inherent impls."""
    saw_for = False
    before_for_nodes = []
    for child in impl_node.children:
        if child.type == "for" or child.text == b"for":
            saw_for = True
            break
        if child.type not in ("impl", "type_parameters"):
            before_for_nodes.append(child)
    if not saw_for or not before_for_nodes:
        return None
    trait_txt = re.sub(r"\s+", "", before_for_nodes[-1].text.decode("utf-8", errors="replace"))
    trait_txt = trait_txt.split("<")[0]
    return trait_txt.split("::")[-1]


def validate_string_formatting() -> int:
    """Scan all target firmware Rust files and return `0` when zero violations exist."""
    workspace_root = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
    total_errors = 0
    scanned_files = 0

    for target_dir in TARGET_DIRS:
        full_dir = os.path.join(workspace_root, target_dir)
        if not os.path.exists(full_dir):
            continue
        for root, dirs, files in os.walk(full_dir):
            dirs[:] = [d for d in dirs if d != "tests"]
            for fname in sorted(files):
                if fname.endswith(".rs") and fname not in ("build.rs", "mock.rs"):
                    abs_path = os.path.join(root, fname)
                    rel_path = os.path.relpath(abs_path, workspace_root)
                    total_errors += validate_file(rel_path)
                    scanned_files += 1

    if total_errors > 0:
        print(
            f"\n{Fore.RED}Validation FAILED: Found {total_errors} firmware string-formatting violation(s) "
            f"across {scanned_files} files.{Style.RESET_ALL}"
        )
        return 1

    print(
        f"{Fore.GREEN}Validation PASSED: Scanned {scanned_files} target files; "
        f"0 firmware string-formatting violations.{Style.RESET_ALL}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(validate_string_formatting())
