#[cfg(not(all(target_arch = "arm", target_os = "none")))]
pub fn take_pin_host(opt: Option<u8>) -> u8 {
    opt.expect("pin missing")
}
