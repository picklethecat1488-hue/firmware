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
