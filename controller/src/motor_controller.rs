//! Generalized motor controller that orchestrates motor driver outputs and current sensor monitoring.

#![deny(missing_docs)]

use crate::telemetry_controller::MotorTelemetryClient;
use crate::{MotorReader, MotorReceiver, MotorWriter, TelemetrySender};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::blocking_mutex::raw::RawMutex;
use model::calibration::Calibration;
use model::interfaces::{Motor, PowerMeasurementMode, PowerSensor, SpeedSensor, Tickable};
use model::telemetry::TelemetryClient;
use model::types::{MotorConfig, MotorSpeed, PeripheralError, SystemStatus};
use peripheral::ToPeripheralError;

use crate::tracing::{self, controller_context};
use crate::types::{MotorCalState, MotorSafetyStatus, MotorState};

/// The default tick interval of the motor controller, kept in sync with the motor driver's default tick interval.
pub const MOTOR_TICK_INTERVAL: embassy_time::Duration = peripheral::tmc6300::DEFAULT_TICK_INTERVAL;

/// The tick interval of the motor controller when inactive (1s).
pub const MOTOR_INACTIVE_TICK_INTERVAL: embassy_time::Duration =
    embassy_time::Duration::from_secs(1);

/// Startup blanking period (500 ms at 100Hz = 50 ticks) during which safety limits/cutoff checks are bypassed.
pub const MOTOR_STARTUP_BLANKING_TICKS: u32 = MotorConfig::DEFAULT.startup_blanking_ticks;

/// Default maximum current limit for the motor controller in milliamperes (2.5A).
pub const DEFAULT_MAX_CURRENT_MA: i32 = 2500;

/// Initial commutation step interval in controller ticks during motor startup soft-start ramp.
pub const STARTUP_COMMUTATION_STEP_TICKS: u32 = MotorConfig::DEFAULT.startup_commutation_step_ticks;

/// Base speed percentage divisor for calculating target commutation step interval ticks.
pub const COMMUTATION_SPEED_DIVISOR: u32 = MotorConfig::DEFAULT.commutation_speed_divisor;

/// Minimum commutation step interval in controller ticks.
pub const MIN_COMMUTATION_STEP_TICKS: u32 = MotorConfig::DEFAULT.min_commutation_step_ticks;

/// Maximum commutation step interval in controller ticks.
pub const MAX_COMMUTATION_STEP_TICKS: u32 = MotorConfig::DEFAULT.max_commutation_step_ticks;

/// Default physical maximum RPM for the freewheeling motor at 100% speed.
pub const DEFAULT_MAX_RPM: u32 = peripheral::tmc6300::TARGET_FREEWHEELING_MAX_RPM;

/// Target closed-loop operating current floor in milliamperes (450 mA).
pub const CLOSED_LOOP_CURRENT_FLOOR_MA: i32 = 450;

/// Target closed-loop operating current regulation ceiling in milliamperes (550 mA).
pub const CLOSED_LOOP_REGULATION_CEILING_MA: i32 = 550;

/// Target closed-loop maximum current ceiling in milliamperes (800 mA).
pub const CLOSED_LOOP_CURRENT_CEILING_MA: i32 = 800;

/// Minimum safe PWM duty cycle percentage to maintain driver operation.
pub const MIN_SAFE_DUTY_CYCLE: u8 = 10;

/// Number of 1 ms samples captured during an on-demand `motor hall` bench read when the motor is idle (400 ms).
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub const HALL_IDLE_SAMPLE_COUNT: u32 = 400;

/// Sampling interval in milliseconds between idle `motor hall` samples (1 kHz).
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub const HALL_IDLE_SAMPLE_INTERVAL_MS: u64 = 1;

/// Computes the target commutation step interval in controller ticks for a given commanded speed percentage (1..=100).
#[cfg_attr(
    all(target_arch = "arm", feature = "motor-core"),
    link_section = ".data.core1_func"
)]
pub const fn calculate_commutation_step_ticks(abs_speed: u8) -> u32 {
    MotorConfig::DEFAULT.calculate_commutation_step_ticks(abs_speed)
}

/// Safety limits for the motor controller.
pub struct MotorLimits {
    /// Minimum current threshold in mA for dry-run detection.
    pub min_current_ma: i32,
    /// Maximum current threshold in mA for stall detection.
    pub max_current_ma: i32,
    /// Physical maximum RPM at 100% duty cycle.
    pub max_rpm: u32,
    /// Maximum RPM limit for safety cut-off.
    pub rpm_limit: u32,
}

impl MotorLimits {
    /// Checks if the given RPM and current draw violate configured safety limits.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub fn check_limits(&self, rpm: u32, current_ma: i32) -> MotorSafetyStatus {
        if self.rpm_limit > 0 && rpm > self.rpm_limit {
            return MotorSafetyStatus::RpmExceeded(rpm);
        }
        if current_ma < self.min_current_ma {
            return MotorSafetyStatus::DryRun(current_ma);
        }
        if current_ma > self.max_current_ma {
            return MotorSafetyStatus::Stall(current_ma);
        }
        MotorSafetyStatus::Ok
    }
}

/// A generalized motor controller that orchestrates motor driver outputs, current sensor monitoring, and Hall speed sensing.
#[controller_context(core1_feature = "motor-core")]
pub struct MotorController<M, C, S> {
    state: MotorState,
    /// The physical or mock motor peripheral.
    pub motor: M,
    /// The physical or mock current sensor peripheral.
    pub current_sensor: C,
    /// The physical or mock speed sensor peripheral.
    pub speed_sensor: S,
    /// Last measured rotational speed in RPM from the speed sensor.
    last_measured_rpm: u32,
    /// Telemetry: last measured current in mA.
    last_current_ma: i32,
    speed: MotorSpeed,
    active_speed: MotorSpeed,
    calibration_present: bool,
    limits: MotorLimits,
    startup_ticks: u32,
    safety_bypass: bool,
    max_hardware_current_ma: i32,
    step_tick_counter: u32,
    commutation_interval_ticks: u32,
    config: MotorConfig,
    /// Indicates whether the motor is actively in its startup breakaway torque and deceleration ramp.
    in_startup_ramp: bool,
    /// Tracks consecutive overcurrent samples observed during closed-loop regulation.
    consecutive_overcurrent_samples: u8,
}

/// The filename of the motor calibration file.
pub const MOTOR_CALIBRATION_FILE_NAME: &str = "motor_cal.cbor";

/// Thread-safe cross-core proxy implementing MotorWriter and MotorReader
/// by sending commands over the message-passing channel and reading telemetry/current
/// using the request-response pattern.
pub struct MotorChannelSender {
    sender: crate::MotorSender<CriticalSectionRawMutex>,
}

impl MotorChannelSender {
    /// Creates a new MotorChannelSender proxy.
    pub fn new(sender: crate::MotorSender<CriticalSectionRawMutex>) -> Self {
        Self { sender }
    }
}

impl crate::MotorWriter for MotorChannelSender {
    async fn set_motor_speed(&mut self, speed: i8) -> Result<(), PeripheralError> {
        let motor_speed = MotorSpeed::new(speed).ok_or(PeripheralError::InvalidConfiguration)?;
        self.sender.send(MotorCommand::SetSpeed(motor_speed)).await;
        Ok(())
    }

    async fn set_motor_speed_rpm(&mut self, rpm: i32) -> Result<(), PeripheralError> {
        self.sender.send(MotorCommand::SetSpeedRpm(rpm)).await;
        Ok(())
    }

    async fn stop_motor(&mut self) -> Result<(), PeripheralError> {
        self.sender.send(MotorCommand::Stop).await;
        Ok(())
    }

    fn update_calibration(
        &mut self,
        cal: &model::calibration::MotorCalibration,
    ) -> Result<(), PeripheralError> {
        let _ = self.sender.try_send(MotorCommand::UpdateCalibration(*cal));
        Ok(())
    }

    async fn set_safety_bypass(&mut self, bypass: bool) -> Result<(), PeripheralError> {
        self.sender
            .send(MotorCommand::SetSafetyBypass(bypass))
            .await;
        Ok(())
    }
}

impl crate::MotorReader for MotorChannelSender {
    async fn read_motor_current_ma(&mut self) -> Result<i32, PeripheralError> {
        let signal = embassy_sync::signal::Signal::new();
        let cmd = MotorCommand::ReadCurrent(SendSignalPtr(&signal as *const _));
        self.sender.send(cmd).await;
        signal.wait().await
    }

    async fn read_motor_rpm(&mut self) -> Result<u32, PeripheralError> {
        let signal = embassy_sync::signal::Signal::new();
        let cmd = MotorCommand::ReadRpm(SendSignalU32Ptr(&signal as *const _));
        self.sender.send(cmd).await;
        signal.wait().await
    }

    async fn read_hall_rpm(&mut self, sample_when_idle: bool) -> Result<u32, PeripheralError> {
        let signal = embassy_sync::signal::Signal::new();
        let cmd =
            MotorCommand::ReadHallRpm(SendSignalU32Ptr(&signal as *const _), sample_when_idle);
        self.sender.send(cmd).await;
        signal.wait().await
    }
}

impl model::calibration::Calibration for MotorChannelSender {
    const CALIBRATION_FILE_NAME: &'static str = MOTOR_CALIBRATION_FILE_NAME;
    type Store = model::calibration::MotorCalibration;
}

impl<M: Motor + Tickable, C: PowerSensor, S: SpeedSensor> MotorController<M, C, S>
where
    <M as Motor>::Error: ToPeripheralError,
    <M as Tickable>::Error: ToPeripheralError,
    <C as PowerSensor>::Error: ToPeripheralError,
{
    /// Creates a new motor controller managing the specified motor, current sensor, and speed sensor
    /// using default canonical safety limits (2500 mA maximum current).
    pub fn new(motor: M, current_sensor: C, speed_sensor: S) -> Self {
        Self::new_with_config(motor, current_sensor, speed_sensor, MotorConfig::DEFAULT)
    }

    /// Creates a new motor controller managing the specified motor, current sensor, and speed sensor
    /// with a specific maximum current limit in milliamperes (e.g. configured via `app.toml`).
    pub fn new_with_max_current(
        motor: M,
        current_sensor: C,
        speed_sensor: S,
        max_current_ma: i32,
    ) -> Self {
        let mut config = MotorConfig::DEFAULT;
        config.default_max_current_ma = max_current_ma;
        Self::new_with_config(motor, current_sensor, speed_sensor, config)
    }

    /// Creates a new motor controller managing the specified motor, current sensor, and speed sensor
    /// with a custom [`MotorConfig`].
    pub fn new_with_config(
        motor: M,
        current_sensor: C,
        speed_sensor: S,
        config: MotorConfig,
    ) -> Self {
        Self {
            state: MotorState::Off,
            motor,
            current_sensor,
            speed_sensor,
            last_measured_rpm: 0,
            last_current_ma: 0,
            speed: MotorSpeed::ZERO,
            active_speed: MotorSpeed::ZERO,
            calibration_present: false,
            limits: MotorLimits {
                min_current_ma: 15,
                max_current_ma: config.default_max_current_ma,
                max_rpm: DEFAULT_MAX_RPM,
                rpm_limit: 0,
            },
            startup_ticks: 0,
            safety_bypass: false,
            max_hardware_current_ma: config.default_max_current_ma,
            step_tick_counter: 0,
            commutation_interval_ticks: 0,
            config,
            in_startup_ramp: false,
            consecutive_overcurrent_samples: 0,
        }
    }

    /// Returns a reference to the active [`MotorConfig`].
    pub fn config(&self) -> &MotorConfig {
        &self.config
    }

    /// Updates the active [`MotorConfig`].
    pub fn set_config(&mut self, config: MotorConfig) {
        self.limits.max_current_ma = config
            .default_max_current_ma
            .min(self.max_hardware_current_ma);
        self.config = config;
    }

    /// Returns the number of consecutive overcurrent samples observed during closed-loop regulation.
    pub fn consecutive_overcurrent_samples(&self) -> u8 {
        self.consecutive_overcurrent_samples
    }

    /// Gets the current operating state of the motor.
    pub fn state(&self) -> MotorState {
        self.state
    }

    /// Returns the active tick interval for the motor controller based on the motor driver's required tick interval.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub fn tick_interval(&self) -> embassy_time::Duration {
        let us = self.motor.tick_interval_us();
        if us == 0 {
            MOTOR_TICK_INTERVAL
        } else {
            embassy_time::Duration::from_micros(us as u64)
        }
    }

    /// Returns the active commutation step interval in controller ticks.
    pub fn commutation_interval_ticks(&self) -> u32 {
        self.commutation_interval_ticks
    }

    /// Returns the target commutation step interval in controller ticks for the commanded speed.
    pub fn target_commutation_step_ticks(&self) -> u32 {
        self.config
            .calculate_commutation_step_ticks(self.speed.get().unsigned_abs())
    }

    /// Returns whether the motor is actively in its startup breakaway torque and deceleration ramp.
    pub fn in_startup_ramp(&self) -> bool {
        self.in_startup_ramp
    }

    /// Gets the minimum current limit in mA.
    pub fn min_current_ma(&self) -> i32 {
        self.limits.min_current_ma
    }

    /// Gets the maximum current limit in mA.
    pub fn max_current_ma(&self) -> i32 {
        self.limits.max_current_ma
    }

    /// Sets the minimum and maximum current limits for load/stall safety checks,
    /// clamped to the controller's configured maximum hardware current limit.
    pub fn set_current_limits(&mut self, min_ma: i32, max_ma: i32) {
        self.limits.min_current_ma = min_ma;
        self.limits.max_current_ma = max_ma.min(self.max_hardware_current_ma);
    }

    /// Returns a reference to the active [`MotorLimits`].
    pub fn limits(&self) -> &MotorLimits {
        &self.limits
    }

    /// Returns the estimated rotational speed in RPM based on commanded speed and max_rpm calibration.
    pub fn estimated_rpm(&self) -> u32 {
        if self.state == MotorState::Off || self.limits.max_rpm == 0 {
            0
        } else {
            (self.active_speed.get().unsigned_abs() as u32) * self.limits.max_rpm / 100
        }
    }

    /// Returns the current rotational speed in RPM.
    ///
    /// If live Hall sensor measurements are available and non-zero, returns the measured RPM.
    /// Otherwise falls back to estimated RPM based on active speed duty cycle and `max_rpm` calibration.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub fn current_rpm(&self) -> u32 {
        if self.state == MotorState::Off {
            return 0;
        }
        if self.last_measured_rpm > 0 {
            self.last_measured_rpm
        } else if self.limits.max_rpm == 0 {
            0
        } else {
            (self.active_speed.get() as u32) * self.limits.max_rpm / 100
        }
    }

    /// Returns the last raw measured RPM from the Hall speed sensor.
    pub fn measured_rpm(&self) -> u32 {
        self.last_measured_rpm
    }

    /// Gets the last measured current in mA.
    pub fn last_current_ma(&self) -> i32 {
        self.last_current_ma
    }

    /// Returns the current motor telemetry data including measured and modeled velocity, current, and torque.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub fn motor_telemetry(&self) -> model::types::MotorTelemetry {
        let step_period_us = self
            .commutation_interval_ticks
            .saturating_mul(self.tick_interval().as_micros() as u32);
        let estimated_rpm = if self.state == MotorState::On && self.active_speed.get() != 0 {
            model::types::calculate_estimated_rpm(step_period_us)
        } else {
            0
        };
        let measured_rpm = self.last_measured_rpm;
        let current_ma = self.last_current_ma;
        let modeled_torque_unm = model::types::calculate_modeled_torque_unm(current_ma);
        let on_time_ns = if self.state == MotorState::On && self.active_speed.get() != 0 {
            800
        } else {
            0
        };
        let modeled_peak_current_ma =
            model::types::calculate_modeled_peak_current_ma(current_ma, on_time_ns);

        model::types::MotorTelemetry::new(
            self.speed,
            measured_rpm,
            estimated_rpm,
            current_ma,
            modeled_peak_current_ma,
            modeled_torque_unm,
        )
    }

    /// Directly reads the current draw (acting as a proxy for load torque) in mA from the sensor.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub async fn read_torque_ma(&mut self) -> Result<i32, PeripheralError> {
        if self.state == MotorState::Off {
            self.last_current_ma = 0;
            return Ok(0);
        }
        let current = self
            .current_sensor
            .read_current_ma()
            .await
            .map_err(|e| e.to_peripheral_error())?;
        self.last_current_ma = current;
        Ok(current)
    }

    /// Regulates the motor PWM duty cycle using closed-loop current feedback:
    /// - Dynamically boosts duty cycle toward 100% when current is below [`CLOSED_LOOP_CURRENT_FLOOR_MA`] (450 mA).
    /// - Actively throttles duty cycle downward when current exceeds [`CLOSED_LOOP_REGULATION_CEILING_MA`] (550 mA) to prevent thermal overload.
    /// - Throttles faster and tracks consecutive overcurrent samples when current exceeds the configured emergency stall ceiling (`max_current_ma` / 800 mA).
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    #[tracing::instrument(core1 = "core1", level = "trace")]
    pub fn regulate_current_closed_loop(&mut self, current_ma: i32) {
        if self.state != MotorState::On || self.speed == MotorSpeed::ZERO {
            self.consecutive_overcurrent_samples = 0;
        } else {
            let hard_ceiling = self.limits.max_current_ma;
            let reg_ceiling = CLOSED_LOOP_REGULATION_CEILING_MA;
            let floor = CLOSED_LOOP_CURRENT_FLOOR_MA;

            if current_ma > hard_ceiling {
                self.consecutive_overcurrent_samples =
                    self.consecutive_overcurrent_samples.saturating_add(1);
                let current_duty = self.motor.duty_cycle();
                let new_duty = current_duty.saturating_sub(10).max(MIN_SAFE_DUTY_CYCLE);
                if new_duty != current_duty {
                    let _ = self.motor.set_duty_cycle(new_duty);
                    #[cfg(all(target_arch = "arm", target_os = "none"))]
                    defmt::warn!(
                        "Current {} mA > hard ceiling {} mA, throttling duty cycle to {}%",
                        current_ma,
                        hard_ceiling,
                        new_duty
                    );
                }
            } else {
                self.consecutive_overcurrent_samples = 0;
                if current_ma > reg_ceiling {
                    let current_duty = self.motor.duty_cycle();
                    let new_duty = current_duty.saturating_sub(5).max(MIN_SAFE_DUTY_CYCLE);
                    if new_duty != current_duty {
                        let _ = self.motor.set_duty_cycle(new_duty);
                        #[cfg(all(target_arch = "arm", target_os = "none"))]
                        defmt::info!(
                            "Current {} mA > regulation ceiling {} mA, throttling duty cycle to {}%",
                            current_ma,
                            reg_ceiling,
                            new_duty
                        );
                    }
                } else if current_ma < floor {
                    let current_duty = self.motor.duty_cycle();
                    if current_duty < 100 {
                        let new_duty = current_duty.saturating_add(5).min(100);
                        let _ = self.motor.set_duty_cycle(new_duty);
                    }
                }
            }
        }
    }

    /// Ticks the control loop, reading current sensor input and updating safety states.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    #[tracing::instrument(
        core1 = "core1",
        name = "motor_controller::update",
        level = "info",
        skip(telemetry_client)
    )]
    pub async fn update(
        &mut self,
        mut telemetry_client: Option<&mut MotorTelemetryClient<CriticalSectionRawMutex>>,
    ) -> Result<(), PeripheralError> {
        let is_running = self.state == MotorState::On;

        let current = if is_running {
            // Read current sensor (torque proxy)
            self.read_torque_ma().await?
        } else {
            0
        };

        // Sample speed sensor to update measured RPM
        if let Ok(rpm) = self.speed_sensor.read_rpm() {
            self.last_measured_rpm = rpm;
        }

        // Closed-loop current regulation when running
        if is_running {
            self.regulate_current_closed_loop(current);
        }

        // If the motor is running, verify safety limits (RPM and load torque)
        if !self.safety_bypass
            && self.state == MotorState::On
            && !self.in_startup_ramp
            && self.startup_ticks > self.config.startup_blanking_ticks
        {
            let rpm = self.current_rpm();
            match self.limits.check_limits(rpm, current) {
                MotorSafetyStatus::RpmExceeded(_rpm_val) => {
                    self.handle_command(MotorCommand::Stop, telemetry_client.as_deref_mut())
                        .await;
                    #[cfg(all(target_arch = "arm", target_os = "none"))]
                    defmt::error!(
                        "RPM safety limit exceeded ({} RPM). Stopped motor.",
                        _rpm_val
                    );
                }
                MotorSafetyStatus::DryRun(_current_val) => {
                    self.handle_command(MotorCommand::Stop, telemetry_client.as_deref_mut())
                        .await;
                    #[cfg(all(target_arch = "arm", target_os = "none"))]
                    defmt::warn!(
                        "Low load / dry detected (current: {} mA). Stopped motor.",
                        _current_val
                    );
                }
                MotorSafetyStatus::Stall(_current_val) => {
                    // Trigger emergency stall shutdown only if overcurrent persists after throttling
                    if self.consecutive_overcurrent_samples >= 3 {
                        self.handle_command(MotorCommand::Stop, telemetry_client.as_deref_mut())
                            .await;
                        #[cfg(all(target_arch = "arm", target_os = "none"))]
                        defmt::error!(
                            "Motor stall detected (current: {} mA persists > limit {} mA). Stopped motor.",
                            _current_val,
                            self.limits.max_current_ma
                        );
                    }
                }
                MotorSafetyStatus::Ok => {
                    // Physical stall check via Hall sensor is disabled while Hall sensor support is temporarily removed [WORM-UNDULATING-SERPULA-688]
                }
            }
        }

        if let Some(client) = telemetry_client {
            let running = self.state == MotorState::On;
            let status = if running {
                model::types::MotorStatus::Running(self.motor_telemetry())
            } else {
                model::types::MotorStatus::Brake
            };
            client.report(status);
        }

        Ok(())
    }

    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    async fn set_running_state(&mut self, running: bool) -> Result<(), PeripheralError> {
        if running {
            if self.state == MotorState::Off {
                self.startup_ticks = 0;
                self.in_startup_ramp = true;
                self.consecutive_overcurrent_samples = 0;
                let target_interval = self
                    .config
                    .calculate_commutation_step_ticks(self.speed.get().unsigned_abs());
                self.commutation_interval_ticks = self
                    .config
                    .startup_commutation_step_ticks
                    .max(target_interval);
                self.step_tick_counter = 0;
                #[cfg(all(target_arch = "arm", target_os = "none"))]
                defmt::info!("Starting motor...");
                self.state = MotorState::On;
                self.current_sensor
                    .set_measurement_mode(PowerMeasurementMode::Continuous(true, true))
                    .await
                    .map_err(|e| e.to_peripheral_error())?;
            }
        } else {
            if self.state != MotorState::Off {
                #[cfg(all(target_arch = "arm", target_os = "none"))]
                defmt::info!("Stopping motor...");
            }
            self.state = MotorState::Off;
            self.in_startup_ramp = false;
            self.consecutive_overcurrent_samples = 0;
            self.active_speed = MotorSpeed::ZERO;
            self.speed = MotorSpeed::ZERO;
            self.last_measured_rpm = 0;
            self.last_current_ma = 0;
            self.step_tick_counter = 0;
            self.commutation_interval_ticks = 0;
            let stop_res = self.motor.stop();
            let _ = self
                .current_sensor
                .set_measurement_mode(PowerMeasurementMode::PowerDown)
                .await;
            stop_res.map_err(|e| e.to_peripheral_error())?;
        }
        Ok(())
    }

    /// Handles a received MotorCommand.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    #[tracing::instrument(
        core1 = "core1",
        name = "motor_controller::handle_command",
        level = "info",
        skip(cmd, telemetry_client)
    )]
    pub async fn handle_command(
        &mut self,
        cmd: MotorCommand,
        telemetry_client: Option<&mut MotorTelemetryClient<CriticalSectionRawMutex>>,
    ) {
        match cmd {
            MotorCommand::SetSpeed(speed) => {
                if speed != MotorSpeed::ZERO {
                    if !self.calibration_present && self.speed != speed {
                        #[cfg(all(target_arch = "arm", target_os = "none"))]
                        defmt::warn!(
                            "Warning, calibration is not present! Running with fallback limits."
                        );
                    }
                    self.speed = speed;
                    if let Err(e) = self.set_running_state(true).await {
                        if let Some(ref client) = telemetry_client {
                            client.report_error(e);
                        }
                    }
                } else {
                    self.speed = MotorSpeed::ZERO;
                    self.active_speed = MotorSpeed::ZERO;
                    if let Err(e) = self.set_running_state(false).await {
                        if let Some(ref client) = telemetry_client {
                            client.report_error(e);
                        }
                    }
                }
            }
            MotorCommand::SetSpeedRpm(rpm) => {
                let speed_val = if self.limits.max_rpm == 0 {
                    #[cfg(all(target_arch = "arm", target_os = "none"))]
                    defmt::warn!("Cannot set speed by RPM, max_rpm calibration is not set!");
                    0
                } else {
                    let val = (rpm * 100) / (self.limits.max_rpm as i32);
                    val.clamp(-100, 100)
                };
                let speed = MotorSpeed::new(speed_val as i8).unwrap_or(MotorSpeed::ZERO);
                if speed != MotorSpeed::ZERO {
                    if !self.calibration_present {
                        if self.speed != speed {
                            #[cfg(all(target_arch = "arm", target_os = "none"))]
                            defmt::error!("Cannot start motor, calibration is not present!");
                            self.speed = speed;
                        }
                    } else {
                        if let Err(e) = self.set_running_state(true).await {
                            if let Some(ref client) = telemetry_client {
                                client.report_error(e);
                            }
                        }
                        self.speed = speed;
                    }
                } else {
                    self.speed = MotorSpeed::ZERO;
                    self.active_speed = MotorSpeed::ZERO;
                    if let Err(e) = self.set_running_state(false).await {
                        if let Some(ref client) = telemetry_client {
                            client.report_error(e);
                        }
                    }
                }
            }
            MotorCommand::Stop => {
                self.speed = MotorSpeed::ZERO;
                self.active_speed = MotorSpeed::ZERO;
                if let Err(e) = self.set_running_state(false).await {
                    if let Some(ref client) = telemetry_client {
                        client.report_error(e);
                    }
                }
            }
            MotorCommand::UpdateCalibration(cal) => {
                let _ = self.update_calibration_ram(&cal);
            }
            MotorCommand::ReadCurrent(signal_ptr) => {
                let current = self.read_torque_ma().await;
                unsafe {
                    (*signal_ptr.0).signal(current);
                }
            }
            MotorCommand::ReadRpm(signal_ptr) => {
                if let Ok(rpm) = self.speed_sensor.read_rpm() {
                    self.last_measured_rpm = rpm;
                }
                let rpm = self.current_rpm();
                unsafe {
                    (*signal_ptr.0).signal(Ok(rpm));
                }
            }
            MotorCommand::ReadHallRpm(signal_ptr, sample_when_idle) => {
                #[cfg(all(target_arch = "arm", target_os = "none"))]
                if sample_when_idle && self.state == MotorState::Off {
                    for _ in 0..HALL_IDLE_SAMPLE_COUNT {
                        if let Ok(rpm) = self.speed_sensor.read_rpm() {
                            self.last_measured_rpm = rpm;
                        }
                        embassy_time::Timer::after_millis(HALL_IDLE_SAMPLE_INTERVAL_MS).await;
                    }
                }
                #[cfg(not(all(target_arch = "arm", target_os = "none")))]
                let _ = sample_when_idle;

                if let Ok(rpm) = self.speed_sensor.read_rpm() {
                    self.last_measured_rpm = rpm;
                }
                let hall_rpm = self.last_measured_rpm;
                unsafe {
                    (*signal_ptr.0).signal(Ok(hall_rpm));
                }
            }
            MotorCommand::SetSafetyBypass(bypass) => {
                self.safety_bypass = bypass;
            }
        }

        if let Some(client) = telemetry_client {
            let running = self.state == MotorState::On;
            let status = if running {
                model::types::MotorStatus::Running(self.motor_telemetry())
            } else {
                model::types::MotorStatus::Brake
            };
            client.report(status);
        }
    }

    /// Ticks the motor controller at a high frequency (e.g. 100Hz / every 10ms).
    /// This updates the ramping of the motor speed and runs the motor driver's duty cycle ticks.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    #[tracing::instrument(
        core1 = "core1",
        name = "motor_controller::tick_motor",
        level = "trace"
    )]
    pub async fn tick_motor(&mut self) -> Result<(), PeripheralError> {
        // Poll speed sensor on each motor tick to capture Hall pulse transitions
        if let Ok(rpm) = self.speed_sensor.read_rpm() {
            self.last_measured_rpm = rpm;
        }

        let state = self.state;
        let speed = self.speed;
        let mut active_speed = self.active_speed;

        let mut tick_result = Ok(());

        if state == MotorState::On {
            self.startup_ticks = self.startup_ticks.saturating_add(1);
            let effective_speed = speed;
            if active_speed != effective_speed {
                let prior_duty = self.motor.duty_cycle();
                active_speed = effective_speed;
                self.active_speed = active_speed;
                if active_speed == MotorSpeed::ZERO && speed == MotorSpeed::ZERO {
                    self.state = MotorState::Off;
                    let _ = self.motor.stop();
                    let _ = self
                        .current_sensor
                        .set_measurement_mode(PowerMeasurementMode::PowerDown)
                        .await;
                } else if let Err(e) = self.motor.set_speed(active_speed) {
                    let _ = self.set_running_state(false).await;
                    tick_result = Err(e.to_peripheral_error());
                } else if prior_duty > 0 {
                    let _ = self.motor.set_duty_cycle(prior_duty);
                }
            }
        } else if active_speed.get() != 0 {
            active_speed = MotorSpeed::ZERO;
            self.active_speed = active_speed;
            let _ = self.motor.stop();
        }

        // 2. Commutation step rate scaling and startup soft-start ramping
        if tick_result.is_ok() && self.active_speed.get() != 0 {
            let abs_speed = self.speed.get().unsigned_abs();
            let target_interval = self.config.calculate_commutation_step_ticks(abs_speed);

            if self.step_tick_counter == 0 {
                if let Err(e) = self.motor.tick().await {
                    let _ = self.set_running_state(false).await;
                    tick_result = Err(e.to_peripheral_error());
                }
            }

            if tick_result.is_ok() {
                self.step_tick_counter = self.step_tick_counter.saturating_add(1);
                if self.step_tick_counter >= self.commutation_interval_ticks {
                    self.step_tick_counter = 0;

                    // Soft-start ramp: gradually step commutation interval toward target interval
                    if self.commutation_interval_ticks > target_interval {
                        self.commutation_interval_ticks =
                            self.commutation_interval_ticks.saturating_sub(1);
                    } else if self.commutation_interval_ticks < target_interval {
                        self.commutation_interval_ticks =
                            self.commutation_interval_ticks.saturating_add(1);
                    } else {
                        self.in_startup_ramp = false;
                    }
                }
            }
        }

        tick_result
    }

    /// Runs the controller's control loop infinitely, reading from the command channel.
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub async fn run<MutexRaw: embassy_sync::blocking_mutex::raw::RawMutex, const N: usize>(
        &mut self,
        command_rx: MotorReceiver<MutexRaw, N>,
        telemetry_tx: TelemetrySender<
            CriticalSectionRawMutex,
            { crate::telemetry_controller::CHANNEL_CAPACITY },
        >,
    ) -> ! {
        let mut telemetry_client = MotorTelemetryClient::new(Some(telemetry_tx));
        // Put the current sensor into power-down mode on startup since the motor is off
        if let Err(e) = self
            .current_sensor
            .set_measurement_mode(PowerMeasurementMode::PowerDown)
            .await
        {
            telemetry_client.report_error(e.to_peripheral_error());
        }

        let mut last_telemetry = embassy_time::Instant::now();
        let mut ticker = embassy_time::Ticker::every(self.tick_interval());
        let mut was_active = false;

        loop {
            let active = self.state == MotorState::On || self.active_speed.get() != 0;

            if active {
                if !was_active {
                    ticker = embassy_time::Ticker::every(self.tick_interval());
                    was_active = true;
                }

                // Process any available commands non-blockingly
                while let Ok(cmd) = command_rx.try_receive() {
                    self.handle_command(cmd, Some(&mut telemetry_client)).await;
                }

                // Tick ramping and duty cycle
                if let Err(e) = self.tick_motor().await {
                    telemetry_client.report_error(e);
                    last_telemetry = embassy_time::Instant::now();
                    if let Err(update_err) = self.update(Some(&mut telemetry_client)).await {
                        telemetry_client.report_error(update_err);
                    }
                }

                // Run telemetry, safety, and current monitoring once per second
                let now = embassy_time::Instant::now();
                if now.duration_since(last_telemetry) >= MOTOR_INACTIVE_TICK_INTERVAL {
                    last_telemetry = now;
                    if let Err(e) = self.update(Some(&mut telemetry_client)).await {
                        telemetry_client.report_error(e);
                    }
                }

                ticker.next().await;
            } else {
                was_active = false;

                let now = embassy_time::Instant::now();
                let elapsed = now.duration_since(last_telemetry);
                if elapsed >= MOTOR_INACTIVE_TICK_INTERVAL {
                    last_telemetry = now;
                    if let Err(e) = self.update(Some(&mut telemetry_client)).await {
                        telemetry_client.report_error(e);
                    }
                } else {
                    let timeout = MOTOR_INACTIVE_TICK_INTERVAL - elapsed;
                    if let Some(cmd) = platform::with_timeout!(command_rx.receive(), timeout).await
                    {
                        self.handle_command(cmd, Some(&mut telemetry_client)).await;
                        while let Ok(next_cmd) = command_rx.try_receive() {
                            self.handle_command(next_cmd, Some(&mut telemetry_client))
                                .await;
                        }
                    }
                }
            }
        }
    }

    /// Bypasses the startup blanking period immediately (primarily for testing).
    pub fn bypass_startup_blanking(&mut self) {
        self.startup_ticks = self.config.startup_blanking_ticks + 1;
        self.in_startup_ramp = false;
    }

    /// Update the calibration parameters in RAM (Core 1).
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub fn update_calibration_ram(
        &mut self,
        cal: &model::calibration::MotorCalibration,
    ) -> Result<(), PeripheralError> {
        self.set_calibration_ram(cal);
        Ok(())
    }

    /// Set the calibration parameters in RAM (Core 1).
    #[cfg_attr(
        all(target_arch = "arm", feature = "motor-core"),
        link_section = ".data.core1_func"
    )]
    pub fn set_calibration_ram(&mut self, store: &model::calibration::MotorCalibration) {
        self.calibration_present = true;
        self.limits.min_current_ma = store.current_ma.low;
        self.limits.max_current_ma = store.current_ma.overload.min(self.max_hardware_current_ma);
        self.limits.max_rpm = store.max_rpm.unwrap_or(0);
        self.limits.rpm_limit = store.rpm_limit.unwrap_or(0);
    }
}

/// Thread-safe wrapper around a raw pointer to an embassy_sync::signal::Signal for i32.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SendSignalPtr(
    pub *const embassy_sync::signal::Signal<CriticalSectionRawMutex, Result<i32, PeripheralError>>,
);

unsafe impl Send for SendSignalPtr {}
unsafe impl Sync for SendSignalPtr {}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
impl core::fmt::Debug for SendSignalPtr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "SendSignalPtr({:p})", self.0)
    }
}

/// Thread-safe wrapper around a raw pointer to an embassy_sync::signal::Signal for u32.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SendSignalU32Ptr(
    pub *const embassy_sync::signal::Signal<CriticalSectionRawMutex, Result<u32, PeripheralError>>,
);

unsafe impl Send for SendSignalU32Ptr {}
unsafe impl Sync for SendSignalU32Ptr {}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
impl core::fmt::Debug for SendSignalU32Ptr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "SendSignalU32Ptr({:p})", self.0)
    }
}

/// One-way commands sent to the Motor Controller from the shell or app.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub enum MotorCommand {
    /// Set the motor speed (0-100)
    SetSpeed(model::types::MotorSpeed),
    /// Set the motor speed using a target RPM (signed)
    SetSpeedRpm(i32),
    /// Stop the motor
    Stop,
    /// Update the controller's active calibration in memory
    UpdateCalibration(model::calibration::MotorCalibration),
    /// Read the motor current draw in mA
    ReadCurrent(SendSignalPtr),
    /// Read the motor rotational speed in RPM
    ReadRpm(SendSignalU32Ptr),
    /// Read the raw Hall sensor rotational speed in RPM (`sample_when_idle` captures a short bench window when stopped)
    ReadHallRpm(SendSignalU32Ptr, bool),
    /// Enable or disable safety bypass
    SetSafetyBypass(bool),
}

impl<M: Motor + Tickable, C: PowerSensor, S: SpeedSensor> model::calibration::Calibration
    for MotorController<M, C, S>
where
    <M as Motor>::Error: ToPeripheralError,
    <M as Tickable>::Error: ToPeripheralError,
    <C as PowerSensor>::Error: ToPeripheralError,
{
    const CALIBRATION_FILE_NAME: &'static str = MOTOR_CALIBRATION_FILE_NAME;
    type Store = model::calibration::MotorCalibration;

    fn set_calibration(&mut self, store: &Self::Store) {
        self.set_calibration_ram(store);
    }

    fn get_calibration(&self) -> Self::Store {
        model::calibration::MotorCalibration {
            current_ma: model::calibration::FourPointCalibration::new(
                self.limits.min_current_ma,
                0,
                0,
                self.limits.max_current_ma,
            ),
            max_rpm: Some(self.limits.max_rpm),
            rpm_limit: Some(self.limits.rpm_limit),
        }
    }
}

impl<M: Motor + Tickable, C: PowerSensor, S: SpeedSensor> crate::MotorReader
    for MotorController<M, C, S>
where
    <C as PowerSensor>::Error: ToPeripheralError,
    <M as Motor>::Error: ToPeripheralError,
    <M as Tickable>::Error: ToPeripheralError,
{
    async fn read_motor_current_ma(&mut self) -> Result<i32, PeripheralError> {
        self.read_torque_ma().await
    }

    async fn read_motor_rpm(&mut self) -> Result<u32, PeripheralError> {
        if let Ok(rpm) = self.speed_sensor.read_rpm() {
            self.last_measured_rpm = rpm;
        }
        Ok(self.current_rpm())
    }

    async fn read_hall_rpm(&mut self, _sample_when_idle: bool) -> Result<u32, PeripheralError> {
        if let Ok(rpm) = self.speed_sensor.read_rpm() {
            self.last_measured_rpm = rpm;
        }
        Ok(self.last_measured_rpm)
    }
}

impl<M: Motor + Tickable, C: PowerSensor, S: SpeedSensor> crate::MotorWriter
    for MotorController<M, C, S>
where
    <C as PowerSensor>::Error: ToPeripheralError,
    <M as Motor>::Error: ToPeripheralError,
    <M as Tickable>::Error: ToPeripheralError,
{
    async fn set_motor_speed(&mut self, speed: i8) -> Result<(), PeripheralError> {
        let motor_speed = MotorSpeed::new(speed).ok_or(PeripheralError::InvalidConfiguration)?;
        if motor_speed != MotorSpeed::ZERO {
            self.set_running_state(true).await?;
            self.speed = motor_speed;
            self.active_speed = motor_speed;
            self.motor
                .set_speed(motor_speed)
                .map_err(|e| e.to_peripheral_error())?;
        } else {
            self.set_running_state(false).await?;
        }
        Ok(())
    }

    async fn set_motor_speed_rpm(&mut self, rpm: i32) -> Result<(), PeripheralError> {
        let max_rpm = self.limits.max_rpm;
        if max_rpm == 0 {
            return Err(PeripheralError::InvalidConfiguration);
        }
        let speed_val = (rpm * 100) / (max_rpm as i32);
        let speed_val_clamped = speed_val.clamp(-100, 100) as i8;
        self.set_motor_speed(speed_val_clamped).await
    }

    async fn stop_motor(&mut self) -> Result<(), PeripheralError> {
        self.set_running_state(false).await
    }
}

impl<'a> embedded_cli::arguments::FromArgument<'a> for MotorCalState {
    fn from_arg(arg: &'a str) -> Result<Self, embedded_cli::arguments::FromArgumentError<'a>> {
        match arg {
            "empty" => Ok(MotorCalState::Empty),
            "low" => Ok(MotorCalState::Low),
            "high" => Ok(MotorCalState::High),
            "overload" => Ok(MotorCalState::Overload),
            _ => Err(embedded_cli::arguments::FromArgumentError {
                value: arg,
                #[cfg(all(target_arch = "arm", target_os = "none", feature = "deferred-strings"))]
                expected: "",
                #[cfg(not(all(
                    target_arch = "arm",
                    target_os = "none",
                    feature = "deferred-strings"
                )))]
                expected: "one of 'empty', 'low', 'high', or 'overload'",
            }),
        }
    }
}

use platform::subcommand_enum;

subcommand_enum! {
    /// Motor subcommands for CLI processing.
    pub enum MotorSubcommand {
        /// Set motor speed
        Speed,
        /// Set motor speed using target RPM
        RpmSpeed = "rpm-speed",
        /// Stop motor
        Stop,
        /// Read motor current
        Current,
        /// Read measured motor speed in RPM
        Rpm,
        /// Read raw Hall sensor speed in RPM
        Hall,
        /// Calibrate motor
        Calibrate,
        /// Control safety bypass
        SafetyBypass = "safety-bypass",
    }
    "Invalid motor subcommand. Expected: speed, rpm-speed, stop, current, rpm, hall, calibrate, safety-bypass"
}

/// Processes motor-specific CLI subcommands.
pub async fn handle_motor_cli<
    W: embedded_io::Write<Error = E>,
    E: embedded_io::Error,
    C: crate::ShellConfig,
>(
    resolver: &impl crate::ShellDeviceResolver<C>,
    subcommand: Option<MotorSubcommand>,
    arg1: Option<&str>,
    arg2: Option<&str>,
    arg3: Option<&str>,
    partition_name: Option<&str>,
    writer: &mut embedded_cli::writer::Writer<'_, W, E>,
) -> Result<(), platform::cli::DefStr> {
    let motor_ctrl = resolver.resolve_motor_ctrl(None)?;
    let mut fs_buf = resolver.lock_fs_buffer()?;
    let fs_buf_static = unsafe { fs_buf.as_static_mut() };

    let cmd = subcommand.ok_or(platform::def_str!("Missing motor subcommand"))?;

    match cmd {
        MotorSubcommand::Speed => {
            let speed_str = arg1.ok_or(platform::def_str!("Missing speed parameter"))?;
            let speed = speed_str
                .parse::<i8>()
                .map_err(|_| platform::def_str!("Invalid speed parameter"))?;
            motor_ctrl
                .set_motor_speed(speed)
                .await
                .map_err(|_| platform::def_str!("Failed to set motor speed"))?;
            let current = motor_ctrl
                .read_motor_current_ma()
                .await
                .map_err(|_| platform::def_str!("Failed to read motor current"))?;
            platform::cli_writeln!(writer, "\r\nMotor current: {} mA", current);
            Ok(())
        }
        MotorSubcommand::RpmSpeed => {
            let rpm_str = arg1.ok_or(platform::def_str!("Missing RPM parameter"))?;
            let rpm = rpm_str
                .parse::<i32>()
                .map_err(|_| platform::def_str!("Invalid RPM parameter"))?;
            motor_ctrl.set_motor_speed_rpm(rpm).await.map_err(|_| {
                platform::def_str!(
                    "Failed to set motor speed by RPM (ensure motor is calibrated first)"
                )
            })?;
            let current = motor_ctrl
                .read_motor_current_ma()
                .await
                .map_err(|_| platform::def_str!("Failed to read motor current"))?;
            platform::cli_writeln!(writer, "\r\nMotor current: {} mA", current);
            Ok(())
        }
        MotorSubcommand::Stop => motor_ctrl
            .stop_motor()
            .await
            .map_err(|_| platform::def_str!("Failed to stop motor")),
        MotorSubcommand::Current => {
            let current = motor_ctrl
                .read_motor_current_ma()
                .await
                .map_err(|_| platform::def_str!("Failed to read motor current"))?;
            platform::cli_writeln!(writer, "\r\nMotor current: {} mA", current);
            Ok(())
        }
        MotorSubcommand::Rpm => {
            let rpm = motor_ctrl
                .read_motor_rpm()
                .await
                .map_err(|_| platform::def_str!("Failed to read motor RPM"))?;
            let hall_rpm = motor_ctrl
                .read_hall_rpm(false)
                .await
                .map_err(|_| platform::def_str!("Failed to read Hall sensor RPM"))?;
            platform::cli_writeln!(
                writer,
                "\r\nMotor speed: {} RPM (hall: {} RPM)",
                rpm,
                hall_rpm
            );
            Ok(())
        }
        MotorSubcommand::Hall => {
            let hall_rpm = motor_ctrl
                .read_hall_rpm(true)
                .await
                .map_err(|_| platform::def_str!("Failed to read Hall sensor RPM"))?;
            platform::cli_writeln!(writer, "\r\nHall sensor: {} RPM", hall_rpm);
            Ok(())
        }
        MotorSubcommand::Calibrate => {
            let state_str = arg1.ok_or(platform::def_str!("Missing calibration state"))?;
            let state = match state_str {
                "empty" => MotorCalState::Empty,
                "low" => MotorCalState::Low,
                "high" => MotorCalState::High,
                "overload" => MotorCalState::Overload,
                _ => {
                    return Err(platform::def_str!(
                        "Invalid calibration state. Expected: empty, low, high, overload"
                    ))
                }
            };
            let max_rpm = arg2.and_then(|s| s.parse::<u32>().ok());
            let rpm_limit = arg3.and_then(|s| s.parse::<u32>().ok());

            platform::cli_writeln!(writer, "\r\nStarting motor for calibration...");
            let _ = motor_ctrl.set_motor_speed(100).await;

            platform::cli_writeln!(writer, "Waiting 1 second for motor to ramp up...");
            embassy_time::Timer::after_millis(1000).await;

            let mut sum = 0;
            for _ in 0..5 {
                let current_val = motor_ctrl.read_motor_current_ma().await.map_err(|_| {
                    platform::def_str!("Failed to read current from motor controller")
                })?;
                sum += current_val;
                embassy_time::Timer::after_millis(100).await;
            }
            let current = sum / 5;

            let name = match state {
                MotorCalState::Empty => platform::def_str!("Empty"),
                MotorCalState::Low => platform::def_str!("Low"),
                MotorCalState::High => platform::def_str!("High"),
                MotorCalState::Overload => platform::def_str!("Overload"),
            };

            platform::cli_writeln!(
                writer,
                "Stopping motor and recording measured current for {} state: {} mA",
                name,
                current
            );
            let _ = motor_ctrl.stop_motor().await;

            let (map_fs, flash_ptr) = match resolver.resolve_partition(partition_name)? {
                crate::ResolvedPartition::Map(fs, ptr) => (fs, ptr),
                _ => {
                    return Err(platform::def_str!(
                        "Requested partition is not a map filesystem"
                    ))
                }
            };
            let flash_ref = unsafe { &mut *flash_ptr };
            let mut async_flash = platform::BlockingAsyncFlash(flash_ref);

            let mut buf = [0u8; 128];
            let cal = platform::flash::read_calibration_direct_blocking::<
                _,
                model::calibration::MotorCalibration,
            >(
                &mut async_flash,
                map_fs.clone(),
                fs_buf_static,
                C::MotorCtrl::CALIBRATION_FILE_NAME,
                &mut buf,
            )
            .unwrap_or_default();

            let mut cal = cal;
            let ref_point = model::calibration::FourPointRef::from(state);
            cal.current_ma[ref_point] = current;
            if let Some(max_rpm_val) = max_rpm {
                cal.max_rpm = Some(max_rpm_val);
                platform::cli_writeln!(
                    writer,
                    "Configuring physical maximum RPM to {} RPM.",
                    max_rpm_val
                );
            }
            if let Some(limit_val) = rpm_limit {
                cal.rpm_limit = Some(limit_val);
                platform::cli_writeln!(
                    writer,
                    "Configuring maximum RPM safety limit to {} RPM.",
                    limit_val
                );
            }

            let mut write_buf = [0u8; 128];
            platform::flash::write_calibration_direct_blocking(
                &mut async_flash,
                map_fs,
                fs_buf_static,
                C::MotorCtrl::CALIBRATION_FILE_NAME,
                &cal,
                &mut write_buf,
            )
            .map(|_| {
                let _ = motor_ctrl.update_calibration(&cal);
                platform::cli_writeln!(writer, "Saved motor {} calibration to flash.", name);
            })
            .map_err(|_| platform::def_str!("Error saving calibration to flash"))
        }
        MotorSubcommand::SafetyBypass => {
            let bypass_str = arg1.ok_or(platform::def_str!(
                "Missing safety bypass parameter (on/off)"
            ))?;
            let bypass = platform::cli::parse_bool_arg(bypass_str)?;
            motor_ctrl
                .set_safety_bypass(bypass)
                .await
                .map_err(|_| platform::def_str!("Failed to set safety bypass"))?;
            platform::cli_writeln!(writer, "\r\nSafety bypass set to {}.", bypass);
            Ok(())
        }
    }
}

/// Standard config implementation for MotorFeature.
pub struct MotorFeatureConfig<MutexRaw: RawMutex + 'static> {
    /// Motor channel sender
    pub motor_tx: Option<crate::MotorSender<MutexRaw>>,
    /// Maximum motor speed
    pub max_speed: MotorSpeed,
}

impl<MutexRaw: RawMutex + 'static> MotorFeatureConfig<MutexRaw> {
    /// Creates a new `MotorFeatureConfig`.
    pub fn new(motor_tx: Option<crate::MotorSender<MutexRaw>>, max_speed: MotorSpeed) -> Self {
        Self {
            motor_tx,
            max_speed,
        }
    }
}

impl<MutexRaw: RawMutex + 'static, const N: usize> crate::SystemFeature<MutexRaw, N>
    for MotorFeatureConfig<MutexRaw>
{
    fn on_state_changed(
        &self,
        _from: SystemStatus,
        _to: SystemStatus,
        support: crate::DeviceSupport,
        _battery_status: Option<crate::BatteryStatus>,
        _thermal_critical: bool,
    ) {
        if let Some(ref motor_tx) = self.motor_tx {
            if support.motor {
                let _ = motor_tx.try_send(crate::MotorCommand::SetSpeed(self.max_speed));
            } else {
                let _ = motor_tx.try_send(crate::MotorCommand::Stop);
            }
        }
    }
}
