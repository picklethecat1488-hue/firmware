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
