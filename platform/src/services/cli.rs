//! Shared CLI utilities, deferred `.defmt` string handles (`DefStr`), and helper macros.

/// Zero-allocation CLI cell and tabular row formatting utilities.
#[path = "cli_table.rs"]
pub mod table;

/// Helper macro constructing a [`table::FixedLabel`] with an interned [`DefStr`] and compile-time byte length.
#[macro_export]
macro_rules! fixed_label {
    ($lit:literal) => {
        $crate::cli::table::FixedLabel::new($crate::def_str!($lit), $lit.len())
    };
}

/// Extension trait providing a zero-`core::fmt` alternative to `Result::expect` and `Option::expect`.
///
/// Unlike `core::result::Result::expect`, [`TargetExpect::target_expect`] does not require
/// `E: core::fmt::Debug` and defers the panic message into `.defmt` on bare-metal ARM targets.
pub trait TargetExpect<T> {
    /// Returns the contained value, or triggers a target-compatible panic displaying `msg`.
    fn target_expect(self, msg: DefStr) -> T;
}

impl<T, E> TargetExpect<T> for Result<T, E> {
    #[inline]
    #[track_caller]
    fn target_expect(self, msg: DefStr) -> T {
        match self {
            Ok(val) => val,
            #[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
            Err(_) => crate::defmt::panic!("{}", msg),
            #[cfg(not(all(
                target_arch = "arm",
                target_os = "none",
                feature = "deferred-strings"
            )))]
            Err(_) => core::panic!("{}", msg.as_str()),
        }
    }
}

impl<T> TargetExpect<T> for Option<T> {
    #[inline]
    #[track_caller]
    fn target_expect(self, msg: DefStr) -> T {
        match self {
            Some(val) => val,
            #[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
            None => crate::defmt::panic!("{}", msg),
            #[cfg(not(all(
                target_arch = "arm",
                target_os = "none",
                feature = "deferred-strings"
            )))]
            None => core::panic!("{}", msg.as_str()),
        }
    }
}

/// Deferred firmware string reference.
///
/// When compiled for bare-metal ARM targets with the default `deferred-strings` feature enabled,
/// `DefStr` wraps a 16-bit `defmt::Str` symbol index stored in the unallocated `.defmt` `0 (INFO)`
/// section of the `.elf` file (`0` bytes in target `.rodata`). When `deferred-strings` is disabled
/// (`--no-default-features` bringup fallback) or on host targets, `DefStr` wraps `&'static str`.
#[derive(Copy, Clone)]
#[cfg_attr(
    not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")),
    derive(PartialEq, Eq)
)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct DefStr(
    #[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
    pub  defmt::Str,
    #[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
    pub  &'static str,
);

impl DefStr {
    /// Construct a [`DefStr`] from an interned `defmt::Str` index on bare-metal targets.
    #[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
    #[inline]
    pub const fn from_interned(interned: defmt::Str) -> Self {
        Self(interned)
    }

    /// Construct a [`DefStr`] from a static UTF-8 string slice in host or fallback builds.
    #[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
    #[inline]
    pub const fn from_static(text: &'static str) -> Self {
        Self(text)
    }

    /// Return the underlying `&'static str` in host or `--no-default-features` fallback builds.
    #[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
    #[inline]
    pub const fn as_str(&self) -> &'static str {
        self.0
    }
}

#[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
impl defmt::Format for DefStr {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "{=istr}", self.0);
    }
}

#[cfg(all(
    target_arch = "arm",
    target_os = "none",
    not(feature = "deferred-strings")
))]
impl defmt::Format for DefStr {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "{=str}", self.0);
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl core::fmt::Display for DefStr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0)
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl AsRef<str> for DefStr {
    fn as_ref(&self) -> &str {
        self.0
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl core::ops::Deref for DefStr {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl PartialEq<&str> for DefStr {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

/// Wrapper for dynamic runtime UTF-8 slices (such as flash directory filenames in `fs ls`)
/// that streams raw `{=str}` bytes over `defmt` on target without `core::fmt`.
#[derive(Copy, Clone)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct RuntimeStr<'a>(pub &'a str);

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl<'a> defmt::Format for RuntimeStr<'a> {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "{=str}", self.0);
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl<'a> core::fmt::Display for RuntimeStr<'a> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0)
    }
}

/// Intern a static string literal into `.defmt` (`DefStr`) when `deferred-strings` is active.
#[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
#[macro_export]
macro_rules! def_str {
    ($lit:literal) => {
        $crate::cli::DefStr::from_interned($crate::defmt::intern!($lit))
    };
}

/// Wrap `&'static str` into [`DefStr`] in host or `--no-default-features` fallback builds.
#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
#[macro_export]
macro_rules! def_str {
    ($lit:literal) => {
        $crate::cli::DefStr::from_static($lit)
    };
}

/// Return `Err(def_str!($lit))` without embedding `$lit` in target `.rodata` under `deferred-strings`.
#[macro_export]
macro_rules! def_err {
    ($lit:literal) => {
        ::core::result::Result::Err($crate::def_str!($lit))
    };
}

/// Panic with a deferred `.defmt` format string under `arm + none + deferred-strings`.
#[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
#[macro_export]
macro_rules! target_panic {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        $crate::defmt::panic!($fmt $(, $arg)*)
    };
}

/// Fall back to `core::panic!` on host test builds and `--no-default-features` bringup builds.
#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
#[macro_export]
macro_rules! target_panic {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        core::panic!($fmt $(, $arg)*)
    };
}

/// Emit a formatted CLI output line via `defmt::println!` (`level == None`) under `deferred-strings`.
#[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
#[macro_export]
macro_rules! cli_writeln {
    ($writer:expr $(,)?) => {{
        let _ = &$writer;
        $crate::defmt::println!("");
    }};
    ($writer:expr, $fmt:literal $(, $arg:expr)* $(,)?) => {{
        let _ = &$writer;
        $crate::defmt::println!($fmt $(, $arg)*);
    }};
}

/// Emit a formatted CLI output line directly to `$writer` on host or `--no-default-features` builds.
#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
#[macro_export]
macro_rules! cli_writeln {
    ($writer:expr $(,)?) => {{
        use core::fmt::Write as _;
        let _ = core::writeln!($writer);
    }};
    ($writer:expr, $fmt:literal $(, $arg:expr)* $(,)?) => {{
        use core::fmt::Write as _;
        let _ = core::writeln!($writer, $fmt $(, $arg)*);
    }};
}

/// Internal helper returning `""` for `FromArgumentError::expected` under `deferred-strings`.
#[doc(hidden)]
#[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
#[macro_export]
macro_rules! __subcommand_expected_str {
    ($err_msg:literal) => {
        ""
    };
}

/// Internal helper preserving `$err_msg` for `FromArgumentError::expected` on host / fallback builds.
#[doc(hidden)]
#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
#[macro_export]
macro_rules! __subcommand_expected_str {
    ($err_msg:literal) => {
        $err_msg
    };
}

/// Helper macro to generate CLI subcommand enums and implement `FromArgument`.
#[macro_export]
macro_rules! subcommand_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$vmeta:meta])*
                $variant:ident $(= $str_val:literal)?
            ),* $(,)?
        }
        $err_msg:literal
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq)]
        #[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
        #[cfg_attr(all(target_arch = "arm", target_os = "none"), derive($crate::defmt::Format))]
        $vis enum $name {
            $($(#[$vmeta])* $variant,)*
        }

        impl<'a> $crate::embedded_cli::arguments::FromArgument<'a> for $name {
            fn from_arg(arg: &'a str) -> Result<Self, $crate::embedded_cli::arguments::FromArgumentError<'a>> {
                $(
                    if $crate::subcommand_enum!(@match_variant arg, $variant $(, $str_val)?) {
                        return Ok(Self::$variant);
                    }
                )*
                Err($crate::embedded_cli::arguments::FromArgumentError {
                    value: arg,
                    expected: $crate::__subcommand_expected_str!($err_msg),
                })
            }
        }
    };

    (@match_variant $val:ident, $var:ident, $str_val:literal) => {
        $val.eq_ignore_ascii_case($str_val)
    };
    (@match_variant $val:ident, $var:ident) => {
        $val.eq_ignore_ascii_case(stringify!($var))
    };
}

/// Parses a boolean parameter from a string argument.
///
/// Supports `"on"`, `"off"`, `"true"`, `"false"`, `"1"`, `"0"` (case-insensitive).
///
/// # Errors
/// Returns a [`DefStr`] error if the input string cannot be parsed as a boolean.
pub fn parse_bool_arg(arg: &str) -> Result<bool, DefStr> {
    if arg.eq_ignore_ascii_case("on") || arg.eq_ignore_ascii_case("true") || arg == "1" {
        Ok(true)
    } else if arg.eq_ignore_ascii_case("off") || arg.eq_ignore_ascii_case("false") || arg == "0" {
        Ok(false)
    } else {
        crate::def_err!("Expected 'on', 'off', 'true', 'false', '1', or '0'")
    }
}
