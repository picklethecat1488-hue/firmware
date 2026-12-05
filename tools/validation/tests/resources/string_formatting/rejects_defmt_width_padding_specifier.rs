pub fn misaligned<W>(w: &mut W, p: u8) {
    platform::cli_writeln!(w, "GP{:<2} High", p);
}
