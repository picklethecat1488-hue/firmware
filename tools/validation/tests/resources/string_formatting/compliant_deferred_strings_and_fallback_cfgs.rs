#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SensorFault {
    BusTimeout,
}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
impl core::fmt::Display for SensorFault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "BusTimeout")
    }
}

#[cfg(not(feature = "deferred-strings"))]
pub fn bringup_fallback<W: core::fmt::Write>(w: &mut W, mv: u32) {
    let _ = core::writeln!(w, "Voltage: {} mV", mv);
}

pub fn log_and_cli<W>(writer: &mut W, mv: u32, reg: u8) -> Result<(), platform::cli::DefStr> {
    if mv == 0 {
        return platform::def_err!("Zero voltage reading");
    }
    defmt::info!("Cell voltage={=u32} mV (reg=0x{=u8:02x}) {{ok}}", mv, reg);
    platform::cli_writeln!(writer, "Temp: {}.{:03} C", 25, 4);
    Ok(())
}
