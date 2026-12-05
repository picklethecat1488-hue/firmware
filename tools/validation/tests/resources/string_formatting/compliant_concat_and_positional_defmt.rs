pub fn good_concat(addr: u8, reg: u16) {
    defmt::warn!(
        concat!(
            "addr=0x{0=u8:02x} ",
            "reg=0x{1=u16:04x} again=0x{0=u8:02x}"
        ),
        addr,
        reg
    );
}
