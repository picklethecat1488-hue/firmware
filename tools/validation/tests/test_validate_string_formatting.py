"""Behavioral unit tests for `tools/validation/validate_string_formatting.py`."""

import os
import sys
import tempfile

sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(__file__), "..")))

import validate_string_formatting as vsf


def _run_on_snippet(rust_code: str) -> int:
    """Write `rust_code` to a temporary `.rs` file and return the AST violation count."""
    with tempfile.NamedTemporaryFile(suffix=".rs", delete=False) as tmp:
        tmp.write(rust_code.encode("utf-8"))
        tmp_path = tmp.name
    try:
        return vsf.validate_file(tmp_path)
    finally:
        os.remove(tmp_path)


def test_compliant_deferred_strings_and_fallback_cfgs():
    """Verify compliant defmt, cli_writeln!, DefStr, host-gated Debug, and fallback-gated writeln! pass."""
    code = r"""
    #[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
    #[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum SensorFault {
        BusTimeout,
    }

    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    impl core::fmt::Display for SensorFault {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "BusTimeout")
        }
    }

    #[cfg(not(feature = "deferred-strings"))]
    pub fn bringup_fallback<W: core::fmt::Write>(w: &mut W, mv: u32) {
        let _ = core::writeln!(w, "Voltage: {} mV", mv);
    }

    pub fn log_and_cli<W>(writer: &mut W, mv: u32, reg: u8) -> Result<(), platform::cli::DefStr> {
        if mv == 0 {
            return platform::def_err!("Zero voltage reading");
        }
        defmt::info!("Cell voltage={=u32} mV (reg=0x{=u8:02x}) {{ok}}", mv, reg);
        platform::cli_writeln!(writer, "Temp: {}.{:03} C", 25, 4);
        Ok(())
    }
    """
    assert _run_on_snippet(code) == 0


def test_rejects_target_core_fmt_macros_imports_and_ungated_debug_display():
    """Verify Rule 1 catches writeln!, format_args!, fmt::Write, panic!("..."), and un-gated Debug/Display."""
    code = r"""
    use core::fmt::Write as _;

    pub struct BadType(pub u8);

    impl core::fmt::Debug for BadType {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "BadType({})", self.0)
        }
    }

    impl core::fmt::Display for BadType {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            core::fmt::write(f, format_args!("{}", self.0))
        }
    }

    pub fn bad_panic() {
        panic!("boom in rodata");
    }
    """
    assert _run_on_snippet(code) >= 6


def test_rejects_macro_rules_ungated_derive_debug_and_writeln():
    """Verify Rule 1 catches un-gated #[derive(Debug)] and core::writeln! inside macro_rules! definitions."""
    code = r"""
    macro_rules! bad_subcommand {
        ($name:ident) => {
            #[derive(Clone, Copy, Debug)]
            pub enum $name { A }
        };
    }

    macro_rules! bad_print {
        ($w:expr) => {
            let _ = core::writeln!($w, "hello");
        };
    }
    """
    assert _run_on_snippet(code) == 2


def test_rejects_defmt_debug2format_and_display2format():
    """Verify Rule 2 catches both defmt::Debug2Format and defmt::Display2Format."""
    code = r"""
    pub fn log_bad<E>(err: &E, msg: &u8) {
        defmt::error!("err: {:?}", defmt::Debug2Format(err));
        defmt::warn!("msg: {}", defmt::Display2Format(msg));
    }
    """
    assert _run_on_snippet(code) == 2


def test_rejects_result_static_str_and_raw_err_string_literals():
    """Verify Rule 3 catches Result<T, &'static str>, Result<T, &str>, and Err("...") literals."""
    code = r"""
    pub trait BusResolver {
        fn resolve(&self, name: Option<&str>) -> Result<u8, &'static str>;
    }

    pub fn parse_flag(s: &str) -> Result<bool, &str> {
        if s == "1" {
            Ok(true)
        } else {
            Err("expected 1")
        }
    }
    """
    assert _run_on_snippet(code) == 3


def test_validates_defmt_format_syntax_width_padding_and_argument_arity():
    """Verify Rule 4 catches dynamic format strings, core::fmt alignment specifiers, and arity mismatches."""
    bad_width = r"""
    pub fn misaligned<W>(w: &mut W, p: u8) {
        platform::cli_writeln!(w, "GP{:<2} High", p);
    }
    """
    assert _run_on_snippet(bad_width) == 1

    too_many_args = r"""
    pub fn extra_arg(a: u8, b: u8) {
        defmt::info!("only one: {}", a, b);
    }
    """
    assert _run_on_snippet(too_many_args) == 1

    missing_arg = r"""
    pub fn missing_arg(a: u8) {
        defmt::warn!("two needed: {} and {}", a);
    }
    """
    assert _run_on_snippet(missing_arg) == 1

    dynamic_fmt = r"""
    pub fn non_literal_fmt(msg: &str) {
        defmt::error!(msg);
    }
    """
    assert _run_on_snippet(dynamic_fmt) == 1

    extra_arg_on_def_str = r"""
    pub fn bad_def_err(x: u8) -> Result<(), platform::cli::DefStr> {
        platform::def_err!("code {}", x)
    }
    """
    assert _run_on_snippet(extra_arg_on_def_str) == 1

    valid_concat_and_positional = r"""
    pub fn good_concat(addr: u8, reg: u16) {
        defmt::warn!(concat!("VL53L0X: ", "addr=0x{0=u8:02x} reg=0x{1=u16:04x} again=0x{0=u8:02x}"), addr, reg);
    }
    """
    assert _run_on_snippet(valid_concat_and_positional) == 0


def test_host_cfg_at_bottom_of_file_does_not_exempt_earlier_target_items():
    """Verify a trailing #[cfg(not(...))] item in a file never exempts sibling target items."""
    code = r"""
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    pub fn target_entry<W: core::fmt::Write>(writer: &mut W) {
        let _ = core::writeln!(writer, "leak into rodata");
    }

    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    fn main() {}
    """
    assert _run_on_snippet(code) >= 1


def test_rule1_rejects_expect_with_string_literal_on_target():
    """Verify `.expect("...")` is rejected in target code while host-gated `.expect("...")` is allowed."""
    bad = r"""
    pub fn take_pin(opt: Option<u8>) -> u8 {
        opt.expect("pin missing")
    }
    """
    assert _run_on_snippet(bad) == 1

    good = r"""
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    pub fn take_pin_host(opt: Option<u8>) -> u8 {
        opt.expect("pin missing")
    }
    """
    assert _run_on_snippet(good) == 0
