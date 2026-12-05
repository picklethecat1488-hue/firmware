//! GPIO diagnostic and status utilities.

include!(concat!(env!("OUT_DIR"), "/generated_gpio.rs"));

#[cfg(all(target_arch = "arm", target_os = "none"))]
use embassy_rp::gpio::Flex;

crate::subcommand_enum! {
    /// Subcommands for GPIO diagnostics.
    pub enum GpioSubcommand {
        /// Show all pin directions and levels.
        Status,
        /// Read the level of a single pin.
        Read,
        /// Set the logic level of a single pin (0 or 1).
        Set,
    }
    "status, read, set"
}

/// Sampled state of a single GPIO pad for `gpio status` / `gpio read` CLI tables.
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub enum GpioPinDisplayState {
    /// Assigned to an alternate hardware peripheral bus (I2C, PIO, UART, etc.).
    Alt,
    /// Configured as GPIO and reading logic Low (`0`).
    Low,
    /// Configured as GPIO and reading logic High (`1`).
    High,
}

/// Six-column compact GPIO row (`GP0..GP5`, etc.) rendered identically on target and host.
#[derive(Copy, Clone)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct GpioPinLevelsRow {
    /// Starting GPIO index for this 6-pin row (`0`, `6`, `12`, `18`, `24`).
    pub base_pin: u32,
    /// Sampled state of the 6 consecutive pins in this row.
    pub states: [GpioPinDisplayState; 6],
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl defmt::Format for GpioPinLevelsRow {
    fn format(&self, fmt: defmt::Formatter) {
        for (col, state) in self.states.iter().enumerate() {
            let p = self.base_pin + col as u32;
            if p < 10 {
                match state {
                    GpioPinDisplayState::Alt => defmt::write!(fmt, "GP{=u32} : Alt ", p),
                    GpioPinDisplayState::Low => defmt::write!(fmt, "GP{=u32} : 0   ", p),
                    GpioPinDisplayState::High => defmt::write!(fmt, "GP{=u32} : 1   ", p),
                }
            } else {
                match state {
                    GpioPinDisplayState::Alt => defmt::write!(fmt, "GP{=u32}: Alt ", p),
                    GpioPinDisplayState::Low => defmt::write!(fmt, "GP{=u32}: 0   ", p),
                    GpioPinDisplayState::High => defmt::write!(fmt, "GP{=u32}: 1   ", p),
                }
            }
        }
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl core::fmt::Display for GpioPinLevelsRow {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (col, state) in self.states.iter().enumerate() {
            let p = self.base_pin + col as u32;
            match state {
                GpioPinDisplayState::Alt => write!(f, "GP{:<2}: Alt ", p)?,
                GpioPinDisplayState::Low => write!(f, "GP{:<2}: 0   ", p)?,
                GpioPinDisplayState::High => write!(f, "GP{:<2}: 1   ", p)?,
            }
        }
        Ok(())
    }
}

/// Checks if a specific GPIO pin is at a high logic level given a bitmask.
#[inline]
pub fn is_pin_high(bitmask: u32, pin: u32) -> bool {
    (bitmask & (1 << pin)) != 0
}

fn emit_gpio_status_pin<W: embedded_io::Write<Error = E>, E: embedded_io::Error>(
    writer: &mut embedded_cli::writer::Writer<'_, W, E>,
    p: u32,
    state: GpioPinDisplayState,
) {
    if p < 10 {
        match state {
            GpioPinDisplayState::Alt => crate::cli_writeln!(writer, "GP{}   Alt", p),
            GpioPinDisplayState::High => crate::cli_writeln!(writer, "GP{}   High (1)", p),
            GpioPinDisplayState::Low => crate::cli_writeln!(writer, "GP{}   Low  (0)", p),
        }
    } else {
        match state {
            GpioPinDisplayState::Alt => crate::cli_writeln!(writer, "GP{}  Alt", p),
            GpioPinDisplayState::High => crate::cli_writeln!(writer, "GP{}  High (1)", p),
            GpioPinDisplayState::Low => crate::cli_writeln!(writer, "GP{}  Low  (0)", p),
        }
    }
}

/// Processes GPIO diagnostic CLI subcommands.
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub async fn handle_gpio_cli<W: embedded_io::Write<Error = E>, E: embedded_io::Error, R>(
    _resolver: &R,
    subcommand: Option<GpioSubcommand>,
    pin: Option<u32>,
    value: Option<u8>,
    writer: &mut embedded_cli::writer::Writer<'_, W, E>,
) -> Result<(), crate::cli::DefStr> {
    let cmd = subcommand
        .ok_or_else(|| crate::def_str!("Missing gpio subcommand (expected: status, read, set)"))?;

    macro_rules! steal_flex {
        ($pin_num:expr) => {
            core::mem::ManuallyDrop::new(Flex::new(unsafe {
                embassy_rp::gpio::AnyPin::steal($pin_num as u8)
            }))
        };
    }

    match cmd {
        GpioSubcommand::Status => {
            crate::cli_writeln!(writer, "GPIO Pin Status (0..29):");
            crate::cli_writeln!(writer, "Pin   Level");
            crate::cli_writeln!(writer, "-----------");
            for p in 0..NUM_GPIO_PINS {
                let state = if is_bus_assigned(p) {
                    GpioPinDisplayState::Alt
                } else {
                    let pad = steal_flex!(p);
                    if pad.is_high() {
                        GpioPinDisplayState::High
                    } else {
                        GpioPinDisplayState::Low
                    }
                };
                emit_gpio_status_pin(writer, p, state);
            }
        }
        GpioSubcommand::Read => {
            if let Some(p) = pin {
                if p >= NUM_GPIO_PINS {
                    return crate::def_err!("Invalid pin number (must be 0..29)");
                }
                if is_bus_assigned(p) {
                    crate::cli_writeln!(
                        writer,
                        "GP{} is configured for alternate function (not GPIO)",
                        p
                    );
                } else {
                    let pad = steal_flex!(p);
                    let lvl_val: u8 = if pad.is_high() { 1 } else { 0 };
                    crate::cli_writeln!(writer, "GP{} level is {}", p, lvl_val);
                }
            } else {
                crate::cli_writeln!(writer, "GPIO Pin Levels (0..29):");
                for row in 0..5 {
                    let base_pin = row * 6;
                    let mut states = [GpioPinDisplayState::Low; 6];
                    for (col, slot) in states.iter_mut().enumerate() {
                        let p = base_pin + col as u32;
                        *slot = if is_bus_assigned(p) {
                            GpioPinDisplayState::Alt
                        } else {
                            let pad = steal_flex!(p);
                            if pad.is_high() {
                                GpioPinDisplayState::High
                            } else {
                                GpioPinDisplayState::Low
                            }
                        };
                    }
                    let row_fmt = GpioPinLevelsRow { base_pin, states };
                    crate::cli_writeln!(writer, "{}", row_fmt);
                }
            }
        }
        GpioSubcommand::Set => {
            let p = pin.ok_or_else(|| {
                crate::def_str!("Missing pin number (expected: gpio set <pin> <0|1>)")
            })?;
            if p >= NUM_GPIO_PINS {
                return crate::def_err!("Invalid pin number (must be 0..29)");
            }
            if is_bus_assigned(p) {
                return crate::def_err!(
                    "Cannot set pin configured for alternate function (bus assigned)"
                );
            }
            let val = value.ok_or_else(|| {
                crate::def_str!("Missing pin value (expected: gpio set <pin> <0|1>)")
            })?;
            let mut pad = steal_flex!(p);
            pad.set_as_output();
            if val != 0 {
                pad.set_high();
                crate::cli_writeln!(writer, "GP{} set to High (1)", p);
            } else {
                pad.set_low();
                crate::cli_writeln!(writer, "GP{} set to Low (0)", p);
            }
        }
    }
    Ok(())
}

/// Processes GPIO diagnostic CLI subcommands (Mock version for host).
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
pub async fn handle_gpio_cli<W: embedded_io::Write<Error = E>, E: embedded_io::Error, R>(
    _resolver: &R,
    subcommand: Option<GpioSubcommand>,
    pin: Option<u32>,
    value: Option<u8>,
    writer: &mut embedded_cli::writer::Writer<'_, W, E>,
) -> Result<(), crate::cli::DefStr> {
    let cmd = subcommand
        .ok_or_else(|| crate::def_str!("Missing gpio subcommand (expected: status, read, set)"))?;
    match cmd {
        GpioSubcommand::Status => {
            crate::cli_writeln!(writer, "Mock GPIO Pin Status (0..29):");
            crate::cli_writeln!(writer, "Pin   Level");
            crate::cli_writeln!(writer, "-----------");
            for p in 0..NUM_GPIO_PINS {
                let state = if is_bus_assigned(p) {
                    GpioPinDisplayState::Alt
                } else {
                    GpioPinDisplayState::Low
                };
                emit_gpio_status_pin(writer, p, state);
            }
        }
        GpioSubcommand::Read => {
            if let Some(p) = pin {
                if p >= NUM_GPIO_PINS {
                    return crate::def_err!("Invalid pin number (must be 0..29)");
                }
                if is_bus_assigned(p) {
                    crate::cli_writeln!(
                        writer,
                        "GP{} is configured for alternate function (not GPIO)",
                        p
                    );
                } else {
                    crate::cli_writeln!(writer, "GP{} level is 0", p);
                }
            } else {
                crate::cli_writeln!(writer, "Mock GPIO Pin Levels (0..29):");
                for row in 0..5 {
                    let base_pin = row * 6;
                    let mut states = [GpioPinDisplayState::Low; 6];
                    for (col, slot) in states.iter_mut().enumerate() {
                        let p = base_pin + col as u32;
                        if is_bus_assigned(p) {
                            *slot = GpioPinDisplayState::Alt;
                        }
                    }
                    let row_fmt = GpioPinLevelsRow { base_pin, states };
                    crate::cli_writeln!(writer, "{}", row_fmt);
                }
            }
        }
        GpioSubcommand::Set => {
            let p = pin.ok_or_else(|| {
                crate::def_str!("Missing pin number (expected: gpio set <pin> <0|1>)")
            })?;
            if p >= NUM_GPIO_PINS {
                return crate::def_err!("Invalid pin number (must be 0..29)");
            }
            if is_bus_assigned(p) {
                return crate::def_err!(
                    "Cannot set pin configured for alternate function (bus assigned)"
                );
            }
            let val = value.ok_or_else(|| {
                crate::def_str!("Missing pin value (expected: gpio set <pin> <0|1>)")
            })?;
            if val != 0 {
                crate::cli_writeln!(writer, "Mock GP{} set to High (1)", p);
            } else {
                crate::cli_writeln!(writer, "Mock GP{} set to Low (0)", p);
            }
        }
    }
    Ok(())
}
