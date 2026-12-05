pub fn take_pin(opt: Option<u8>) -> u8 {
    opt.expect("pin missing")
}
