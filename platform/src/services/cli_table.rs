//! Zero-allocation CLI cell and tabular row formatting utilities.
//!
//! Provides composable column-alignment wrappers ([`PadRight`], [`PadLeft`], [`Spaces`],
//! [`Hex8`], [`PrefixCell`], [`SuffixCell`], and [`PaddedRow`]) that implement both
//! `defmt::Format` on bare-metal ARM targets and `core::fmt::Display` in host or
//! `--no-default-features` builds without invoking `core::fmt` in deferred-string firmware.

use crate::cli::{DefStr, RuntimeStr};

/// Returns the number of base-10 ASCII digits required to render `val`.
#[inline]
pub const fn decimal_digits_u32(val: u32) -> usize {
    if val >= 1_000_000_000 {
        10
    } else if val >= 100_000_000 {
        9
    } else if val >= 10_000_000 {
        8
    } else if val >= 1_000_000 {
        7
    } else if val >= 100_000 {
        6
    } else if val >= 10_000 {
        5
    } else if val >= 1_000 {
        4
    } else if val >= 100 {
        3
    } else if val >= 10 {
        2
    } else {
        1
    }
}

/// Returns the number of base-10 ASCII digits required to render a `u16`.
#[inline]
pub const fn decimal_digits_u16(val: u16) -> usize {
    decimal_digits_u32(val as u32)
}

/// Returns the number of base-10 ASCII digits required to render a `usize`.
#[inline]
pub const fn decimal_digits_usize(val: usize) -> usize {
    if val > u32::MAX as usize {
        let mut n = 0;
        let mut rem = val;
        while rem > 0 {
            rem /= 10;
            n += 1;
        }
        n
    } else {
        decimal_digits_u32(val as u32)
    }
}

/// Computes the rendered character width of a tabular CLI cell value.
pub trait CellWidth {
    /// Visual character count rendered by this cell before padding.
    fn cell_width(&self) -> usize;
}

impl CellWidth for &str {
    #[inline]
    fn cell_width(&self) -> usize {
        self.len()
    }
}

impl CellWidth for RuntimeStr<'_> {
    #[inline]
    fn cell_width(&self) -> usize {
        self.0.len()
    }
}

impl CellWidth for u8 {
    #[inline]
    fn cell_width(&self) -> usize {
        decimal_digits_u32(*self as u32)
    }
}

impl CellWidth for u16 {
    #[inline]
    fn cell_width(&self) -> usize {
        decimal_digits_u16(*self)
    }
}

impl CellWidth for u32 {
    #[inline]
    fn cell_width(&self) -> usize {
        decimal_digits_u32(*self)
    }
}

impl CellWidth for usize {
    #[inline]
    fn cell_width(&self) -> usize {
        decimal_digits_usize(*self)
    }
}

impl CellWidth for bool {
    #[inline]
    fn cell_width(&self) -> usize {
        if *self {
            4
        } else {
            5
        }
    }
}

/// Emits `0` (`self.0`) ASCII space characters (`' '`) without heap allocation.
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct Spaces(pub usize);

impl CellWidth for Spaces {
    #[inline]
    fn cell_width(&self) -> usize {
        self.0
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl defmt::Format for Spaces {
    fn format(&self, fmt: defmt::Formatter) {
        let mut rem = self.0;
        while rem >= 16 {
            defmt::write!(fmt, "                ");
            rem -= 16;
        }
        while rem >= 8 {
            defmt::write!(fmt, "        ");
            rem -= 8;
        }
        while rem >= 4 {
            defmt::write!(fmt, "    ");
            rem -= 4;
        }
        while rem > 0 {
            defmt::write!(fmt, " ");
            rem -= 1;
        }
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl core::fmt::Display for Spaces {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut rem = self.0;
        while rem >= 16 {
            f.write_str("                ")?;
            rem -= 16;
        }
        while rem >= 8 {
            f.write_str("        ")?;
            rem -= 8;
        }
        while rem >= 4 {
            f.write_str("    ")?;
            rem -= 4;
        }
        while rem > 0 {
            f.write_str(" ")?;
            rem -= 1;
        }
        Ok(())
    }
}

/// Formats an 8-bit unsigned integer as a lowercase 2-digit hexadecimal value (`00`..`ff`).
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct Hex8(pub u8);

impl CellWidth for Hex8 {
    #[inline]
    fn cell_width(&self) -> usize {
        2
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl defmt::Format for Hex8 {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "{=u8:02x}", self.0);
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl core::fmt::Display for Hex8 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:02x}", self.0)
    }
}

/// Static deferred label paired with its compile-time ASCII byte width for aligned CLI cells.
#[derive(Copy, Clone)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct FixedLabel {
    /// Interned or static label text.
    pub text: DefStr,
    /// Visual character length of `text`.
    pub width: usize,
}

impl FixedLabel {
    /// Construct a [`FixedLabel`] from a [`DefStr`] and its explicit ASCII byte length.
    #[inline]
    pub const fn new(text: DefStr, width: usize) -> Self {
        Self { text, width }
    }
}

impl CellWidth for FixedLabel {
    #[inline]
    fn cell_width(&self) -> usize {
        self.width
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl defmt::Format for FixedLabel {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "{}", self.text);
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl core::fmt::Display for FixedLabel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.text, f)
    }
}

/// Concatenates two adjacent cell fragments (`prefix` + `value`) without intermediate buffers.
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct PairCell<A, B>(pub A, pub B);

impl<A: CellWidth, B: CellWidth> CellWidth for PairCell<A, B> {
    #[inline]
    fn cell_width(&self) -> usize {
        self.0.cell_width() + self.1.cell_width()
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl<A: defmt::Format, B: defmt::Format> defmt::Format for PairCell<A, B> {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "{}{}", self.0, self.1);
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl<A: core::fmt::Display, B: core::fmt::Display> core::fmt::Display for PairCell<A, B> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.0, f)?;
        core::fmt::Display::fmt(&self.1, f)
    }
}

/// Left-aligns inner cell `0` and appends trailing spaces up to minimum width `1` (`{:<width}`).
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct PadRight<T>(pub T, pub usize);

impl<T: CellWidth> CellWidth for PadRight<T> {
    #[inline]
    fn cell_width(&self) -> usize {
        let inner = self.0.cell_width();
        if inner > self.1 {
            inner
        } else {
            self.1
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl<T: CellWidth + defmt::Format> defmt::Format for PadRight<T> {
    fn format(&self, fmt: defmt::Formatter) {
        let pad = self.1.saturating_sub(self.0.cell_width());
        defmt::write!(fmt, "{}{}", self.0, Spaces(pad));
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl<T: CellWidth + core::fmt::Display> core::fmt::Display for PadRight<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let pad = self.1.saturating_sub(self.0.cell_width());
        core::fmt::Display::fmt(&self.0, f)?;
        core::fmt::Display::fmt(&Spaces(pad), f)
    }
}

/// Right-aligns inner cell `0` by prepending leading spaces up to minimum width `1` (`{:>width}`).
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct PadLeft<T>(pub T, pub usize);

impl<T: CellWidth> CellWidth for PadLeft<T> {
    #[inline]
    fn cell_width(&self) -> usize {
        let inner = self.0.cell_width();
        if inner > self.1 {
            inner
        } else {
            self.1
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl<T: CellWidth + defmt::Format> defmt::Format for PadLeft<T> {
    fn format(&self, fmt: defmt::Formatter) {
        let pad = self.1.saturating_sub(self.0.cell_width());
        defmt::write!(fmt, "{}{}", Spaces(pad), self.0);
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl<T: CellWidth + core::fmt::Display> core::fmt::Display for PadLeft<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let pad = self.1.saturating_sub(self.0.cell_width());
        core::fmt::Display::fmt(&Spaces(pad), f)?;
        core::fmt::Display::fmt(&self.0, f)
    }
}

/// Renders a horizontal slice of cells, each right-padded to `col_width` characters.
#[derive(Copy, Clone)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct PaddedRow<'a, T> {
    /// Active cell slice to render from left to right.
    pub cells: &'a [T],
    /// Fixed column width applied to each cell via [`PadRight`].
    pub col_width: usize,
    /// Emit a leading `"\r\n"` before the first column when `true`.
    pub leading_crlf: bool,
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl<'a, T: CellWidth + defmt::Format + Copy> defmt::Format for PaddedRow<'a, T> {
    fn format(&self, fmt: defmt::Formatter) {
        if self.leading_crlf {
            defmt::write!(fmt, "\r\n");
        }
        for cell in self.cells.iter() {
            defmt::write!(fmt, "{}", PadRight(*cell, self.col_width));
        }
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl<'a, T: CellWidth + core::fmt::Display + Copy> core::fmt::Display for PaddedRow<'a, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.leading_crlf {
            f.write_str("\r\n")?;
        }
        for cell in self.cells.iter() {
            core::fmt::Display::fmt(&PadRight(*cell, self.col_width), f)?;
        }
        Ok(())
    }
}
