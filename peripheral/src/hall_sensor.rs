//! Concrete driver implementation for digital Hall effect speed sensor.

#![deny(missing_docs)]

use crate::tracing;
use embedded_hal::digital::InputPin;
use model::interfaces::SpeedSensor;

/// Default number of Hall pulses per mechanical revolution (3-magnet impeller drive hub).
pub const DEFAULT_PULSES_PER_REV: u8 = 3;

/// Default measurement window interval for calculating live RPM in milliseconds (100ms = 10Hz calculation rate).
pub const DEFAULT_RPM_CALC_INTERVAL_MS: u32 = 100;

/// Default timeout in milliseconds with zero detected pulses before motor is considered stopped (0 RPM).
///
/// Sized to 1500 ms so slow continuous rotation down to ~15 RPM (3 pulses/rev = 1333 ms/pulse)
/// preserves live RPM readings between adjacent magnet passes without premature zeroing.
pub const DEFAULT_STOPPED_TIMEOUT_MS: u32 = 1500;

/// Driver for a digital Hall effect speed sensor (e.g., KY-003 / A3144 unipolar or AH3577 latching).
///
/// Measures rotational speed contactlessly by counting digital rising-edge transitions
/// triggered by magnets on the rotating impeller drive hub and computing microsecond
/// reciprocal inter-pulse periods across measurement windows.
pub struct HallSensor<P> {
    pin: P,
    last_state: bool,
    pulse_count: u32,
    interval_pulses: u32,
    current_rpm: u32,
    pulses_per_rev: u8,
    anchor_pulse_instant: Option<embassy_time::Instant>,
    last_calc_instant: Option<embassy_time::Instant>,
    last_pulse_instant: Option<embassy_time::Instant>,
}

impl<P: InputPin> HallSensor<P> {
    /// Creates a new Hall sensor driver instance with the default 3 pulses per revolution.
    pub fn new(pin: P) -> Self {
        Self::with_pulses_per_rev(pin, DEFAULT_PULSES_PER_REV)
    }

    /// Creates a new Hall sensor driver instance with a custom pulse-per-revolution count,
    /// seeding `last_state` from the pin's current logic level so idle pull-ups do not emit a phantom pulse.
    pub fn with_pulses_per_rev(mut pin: P, pulses_per_rev: u8) -> Self {
        let initial_state = pin.is_high().unwrap_or(false);
        Self {
            pin,
            last_state: initial_state,
            pulse_count: 0,
            interval_pulses: 0,
            current_rpm: 0,
            pulses_per_rev: if pulses_per_rev == 0 {
                1
            } else {
                pulses_per_rev
            },
            anchor_pulse_instant: None,
            last_calc_instant: None,
            last_pulse_instant: None,
        }
    }

    /// Polls the Hall sensor pin, detecting rising edges and updating pulse and inter-pulse interval counters.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub fn poll_state(&mut self) -> Result<(), P::Error> {
        let is_high = self.pin.is_high()?;
        if is_high && !self.last_state {
            let now = embassy_time::Instant::now();
            self.pulse_count = self.pulse_count.saturating_add(1);
            if let Some(prev) = self.last_pulse_instant {
                if now.duration_since(prev).as_millis() < DEFAULT_STOPPED_TIMEOUT_MS as u64 {
                    self.interval_pulses = self.interval_pulses.saturating_add(1);
                    if self.anchor_pulse_instant.is_none() {
                        self.anchor_pulse_instant = Some(prev);
                    }
                } else {
                    self.anchor_pulse_instant = Some(now);
                    self.interval_pulses = 0;
                }
            } else {
                self.anchor_pulse_instant = Some(now);
                self.interval_pulses = 0;
            }
            self.last_pulse_instant = Some(now);
        }
        self.last_state = is_high;
        Ok(())
    }

    /// Calculates and updates the current RPM given elapsed milliseconds since the last calculation.
    ///
    /// Clears the accumulated pulse counter upon calculation if new pulses were registered.
    /// If no pulses were registered, preserves the current RPM reading.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub fn update_rpm(&mut self, elapsed_ms: u32) {
        let now = embassy_time::Instant::now();
        if elapsed_ms > 0 && self.pulse_count > 0 {
            let ppr = self.pulses_per_rev as u64;
            let elapsed = elapsed_ms as u64;
            self.current_rpm = ((self.pulse_count as u64 * 60_000) / (ppr * elapsed)) as u32;
            self.pulse_count = 0;
            self.interval_pulses = 0;
            self.anchor_pulse_instant = self.last_pulse_instant;
            self.last_calc_instant = Some(now);
        } else if elapsed_ms > 0 {
            self.last_calc_instant = Some(now);
        }
    }

    /// Overrides or directly sets the current measured RPM value (useful for testing).
    pub fn set_rpm(&mut self, rpm: u32) {
        self.current_rpm = rpm;
    }

    /// Returns the timestamp of the most recently detected pulse edge.
    pub fn last_pulse_instant(&self) -> Option<embassy_time::Instant> {
        self.last_pulse_instant
    }

    /// Resets the accumulated pulse counter, calculated RPM, and timing state, re-seeding `last_state` from the pin.
    pub fn reset(&mut self) {
        self.last_state = self.pin.is_high().unwrap_or(self.last_state);
        self.pulse_count = 0;
        self.interval_pulses = 0;
        self.current_rpm = 0;
        self.anchor_pulse_instant = None;
        self.last_pulse_instant = None;
        self.last_calc_instant = None;
    }

    /// Returns the number of accumulated pulses since the last RPM calculation.
    pub fn pulse_count(&self) -> u32 {
        self.pulse_count
    }

    /// Returns the configured pulses per revolution.
    pub fn pulses_per_rev(&self) -> u8 {
        self.pulses_per_rev
    }
}

impl<P: InputPin> SpeedSensor for HallSensor<P> {
    type Error = P::Error;

    /// Reads the current measured rotational speed in RPM.
    ///
    /// Computes microsecond-exact reciprocal RPM from the elapsed time across consecutive
    /// Hall rising edges every [`DEFAULT_RPM_CALC_INTERVAL_MS`], retaining the active RPM
    /// between slow magnet passes and resetting to 0 after [`DEFAULT_STOPPED_TIMEOUT_MS`] of inactivity.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    #[tracing::instrument(core1 = "core1", level = "trace")]
    fn read_rpm(&mut self) -> Result<u32, Self::Error> {
        self.poll_state()?;
        let now = embassy_time::Instant::now();

        let mut timed_out = false;
        if let Some(last_pulse) = self.last_pulse_instant {
            if now.duration_since(last_pulse).as_millis() as u32 >= DEFAULT_STOPPED_TIMEOUT_MS {
                self.current_rpm = 0;
                self.pulse_count = 0;
                self.interval_pulses = 0;
                self.anchor_pulse_instant = None;
                self.last_calc_instant = Some(now);
                timed_out = true;
            }
        }

        if !timed_out {
            if self.interval_pulses > 0 {
                let elapsed_ms = self
                    .last_calc_instant
                    .map_or(DEFAULT_RPM_CALC_INTERVAL_MS, |last| {
                        now.duration_since(last).as_millis() as u32
                    });
                if elapsed_ms >= DEFAULT_RPM_CALC_INTERVAL_MS {
                    if let (Some(anchor), Some(latest)) =
                        (self.anchor_pulse_instant, self.last_pulse_instant)
                    {
                        let span_us = latest.duration_since(anchor).as_micros();
                        if span_us > 0 {
                            let ppr = self.pulses_per_rev as u64;
                            self.current_rpm = ((self.interval_pulses as u64 * 60_000_000)
                                / (ppr * span_us))
                                as u32;
                            self.anchor_pulse_instant = Some(latest);
                            self.interval_pulses = 0;
                            self.pulse_count = 0;
                            self.last_calc_instant = Some(now);
                        }
                    }
                }
            } else if self.last_calc_instant.is_none() {
                self.last_calc_instant = Some(now);
            }
        }

        Ok(self.current_rpm)
    }
}
