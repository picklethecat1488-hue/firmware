"""Behavioral unit tests for `tools/validation/validate_string_formatting.py`."""

import os
from pathlib import Path
import sys

import pytest

sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(__file__), "..")))

import validate_string_formatting as vsf

FIXTURES_DIR = Path(__file__).resolve().parent / "resources" / "string_formatting"

STRING_FORMATTING_FIXTURE_CASES = [
    ("compliant_deferred_strings_and_fallback_cfgs.rs", 0),
    ("compliant_concat_and_positional_defmt.rs", 0),
    ("compliant_host_gated_expect_literal.rs", 0),
    ("rejects_target_core_fmt_and_ungated_debug_display.rs", 7),
    ("rejects_macro_rules_ungated_derive_debug_and_writeln.rs", 2),
    ("rejects_defmt_debug2format_and_display2format.rs", 2),
    ("rejects_result_static_str_and_raw_err_literals.rs", 3),
    ("rejects_defmt_width_padding_specifier.rs", 1),
    ("rejects_defmt_too_many_args.rs", 1),
    ("rejects_defmt_missing_arg.rs", 1),
    ("rejects_defmt_dynamic_format_arg.rs", 1),
    ("rejects_def_err_with_extra_arg.rs", 1),
    ("rejects_target_item_with_trailing_host_cfg.rs", 1),
    ("rejects_target_expect_literal.rs", 1),
]


@pytest.mark.parametrize(("fixture_name", "expected_violations"), STRING_FORMATTING_FIXTURE_CASES)
def test_validate_string_formatting_fixture(fixture_name: str, expected_violations: int) -> None:
    """Verify `validate_file` reports the exact expected violation count for each Rust fixture."""
    fixture_path = FIXTURES_DIR / fixture_name
    assert fixture_path.is_file(), f"Missing fixture file: {fixture_path}"
    assert vsf.validate_file(str(fixture_path)) == expected_violations
