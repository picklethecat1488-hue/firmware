pub fn log_bad<E>(err: &E, msg: &u8) {
    defmt::error!("err: {:?}", defmt::Debug2Format(err));
    defmt::warn!("msg: {}", defmt::Display2Format(msg));
}
