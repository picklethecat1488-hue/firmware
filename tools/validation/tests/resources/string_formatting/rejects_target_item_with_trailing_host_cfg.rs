#[cfg(all(target_arch = "arm", target_os = "none"))]
pub fn target_entry<W: core::fmt::Write>(writer: &mut W) {
    let _ = core::writeln!(writer, "leak into rodata");
}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
fn main() {}
