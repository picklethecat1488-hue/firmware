pub fn missing_arg(a: u8) {
    defmt::warn!("two needed: {} and {}", a);
}
