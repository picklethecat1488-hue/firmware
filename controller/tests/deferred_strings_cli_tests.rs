//! Integration tests exercising all CLI string-formatting paths migrated to `platform::cli_writeln!`,
//! `DefStr`, `RuntimeStr`, compile-time Rinja help tables, and 40-column `SensorStatusRow` alignment.

#![allow(static_mut_refs)]

use controller::shell_controller::{ShellController, ShellControllerPointers};
use controller::system_controller::SystemCommand;
use controller::{
    BatteryReader, LedWriter, MotorReader, MotorWriter, ProximityReader, ThermalReader,
};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embedded_cli::cli::CliBuilder;
use model::types::{PeripheralError, SensorReading, SystemLedState};
use std::cell::RefCell;
use std::rc::Rc;

controller::declare_shell_commands! {
    DeferredCli (DeferredCliProcessor) {
        Battery,
        Thermal,
        Motor,
        Sensor,
        Fs,
        System,
        Led,
    }
}

struct DeferredTestConfig;

controller::impl_shell_config! {
    DeferredTestConfig {
        Flash = TestFlash,
        Motor = DummyMotor,
        I2c = DummyI2c,
        TempSensor = ConfigurableTempSensor,
        BatteryCtrl = ConfigurableBatteryCtrl,
        ThermalCtrl = ConfigurableThermalCtrl,
        SensorCtrl = ConfigurableSensorCtrl,
        MotorCtrl = ConfigurableMotorCtrl,
        LedCtrl = ConfigurableLedCtrl,
        SystemCtrl = embassy_sync::channel::Sender<'static, CriticalSectionRawMutex, SystemCommand, 16>,
    }
}

#[derive(Clone)]
struct CaptureWriter {
    bytes: Rc<RefCell<std::vec::Vec<u8>>>,
}

impl CaptureWriter {
    fn new(bytes: Rc<RefCell<std::vec::Vec<u8>>>) -> Self {
        Self { bytes }
    }
}

impl embedded_io::ErrorType for CaptureWriter {
    type Error = core::convert::Infallible;
}

impl embedded_io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.bytes.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct DummyI2c;

impl embedded_hal_async::i2c::ErrorType for DummyI2c {
    type Error = core::convert::Infallible;
}

impl embedded_hal_async::i2c::I2c for DummyI2c {
    async fn read(&mut self, _address: u8, read: &mut [u8]) -> Result<(), Self::Error> {
        read.fill(0);
        Ok(())
    }
    async fn write(&mut self, _address: u8, _write: &[u8]) -> Result<(), Self::Error> {
        Ok(())
    }
    async fn write_read(
        &mut self,
        _address: u8,
        _write: &[u8],
        read: &mut [u8],
    ) -> Result<(), Self::Error> {
        read.fill(0);
        Ok(())
    }
    async fn transaction(
        &mut self,
        _address: u8,
        _operations: &mut [embedded_hal_async::i2c::Operation<'_>],
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct DummyMotor;

impl model::interfaces::Motor for DummyMotor {
    type Error = core::convert::Infallible;

    fn set_speed(&mut self, _speed: model::types::MotorSpeed) -> Result<(), Self::Error> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct TestFlash {
    data: [u8; 64 * 1024],
}

impl TestFlash {
    fn new() -> Self {
        Self {
            data: [0xFF; 64 * 1024],
        }
    }
}

impl embedded_storage::nor_flash::ErrorType for TestFlash {
    type Error = core::convert::Infallible;
}

impl embedded_storage::nor_flash::ReadNorFlash for TestFlash {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        bytes.copy_from_slice(&self.data[offset as usize..offset as usize + bytes.len()]);
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.data.len()
    }
}

impl embedded_storage::nor_flash::NorFlash for TestFlash {
    const WRITE_SIZE: usize = 4;
    const ERASE_SIZE: usize = 1024;

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        self.data[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        self.data[from as usize..to as usize].fill(0xFF);
        Ok(())
    }
}

struct ConfigurableBatteryCtrl {
    mv: u32,
    soc: u8,
}

impl BatteryReader for ConfigurableBatteryCtrl {
    async fn read_battery(&self) -> Result<(u32, u8), PeripheralError> {
        Ok((self.mv, self.soc))
    }
}

struct ConfigurableThermalCtrl {
    milli_c: i32,
}

impl ThermalReader for ConfigurableThermalCtrl {
    fn read_temperature(&self) -> Result<i32, PeripheralError> {
        Ok(self.milli_c)
    }
}

struct ConfigurableTempSensor {
    milli_c: i32,
}

impl model::interfaces::TemperatureSensor for ConfigurableTempSensor {
    type Error = core::convert::Infallible;

    fn read_temperature_milli_c(&mut self) -> Result<i32, Self::Error> {
        Ok(self.milli_c)
    }
}

#[derive(Clone, Copy)]
enum SensorReply {
    Distance(u16),
    Invalid,
    Fail,
}

struct ConfigurableSensorCtrl {
    reply: SensorReply,
}

impl ProximityReader for ConfigurableSensorCtrl {
    async fn read_distance(&mut self) -> Result<SensorReading, PeripheralError> {
        match self.reply {
            SensorReply::Distance(mm) => Ok(SensorReading::Proximity(mm)),
            SensorReply::Invalid => Ok(SensorReading::Invalid),
            SensorReply::Fail => Err(PeripheralError::DeviceNotAvailable),
        }
    }

    fn latest_distance(&self) -> SensorReading {
        match self.reply {
            SensorReply::Distance(mm) => SensorReading::Proximity(mm),
            _ => SensorReading::Invalid,
        }
    }

    fn send_command(
        &mut self,
        cmd: controller::sensor_controller::SensorCommand,
    ) -> Result<(), PeripheralError> {
        match cmd {
            controller::sensor_controller::SensorCommand::ReadRawSensorsWithSignal(sig)
            | controller::sensor_controller::SensorCommand::ReadSensorsWithSignal(sig) => {
                match self.reply {
                    SensorReply::Distance(mm) => {
                        let _ = unsafe { sig.set(Ok(SensorReading::Proximity(mm))) };
                        Ok(())
                    }
                    SensorReply::Invalid => {
                        let _ = unsafe { sig.set(Ok(SensorReading::Invalid)) };
                        Ok(())
                    }
                    SensorReply::Fail => Err(PeripheralError::DeviceNotAvailable),
                }
            }
            _ => Ok(()),
        }
    }
}

impl model::calibration::Calibration for ConfigurableSensorCtrl {
    const CALIBRATION_FILE_NAME: &'static str = "vl53l0x_cal.cbor";
    type Store = model::calibration::Vl53l0xCalibration;
}

impl model::calibration::ApplyCalibration for ConfigurableSensorCtrl {
    type Input = SensorReading;
    type Output = SensorReading;
    type Error = model::calibration::CalibrationError;

    fn apply_calibration(&self, reading: Self::Input) -> Result<Self::Output, Self::Error> {
        match reading {
            SensorReading::Proximity(_) => Ok(reading),
            _ => Err(model::calibration::CalibrationError::NonProximityReading),
        }
    }
}

struct ConfigurableMotorCtrl {
    speed: i8,
    bypass: bool,
}

impl MotorReader for ConfigurableMotorCtrl {
    async fn read_motor_current_ma(&mut self) -> Result<i32, PeripheralError> {
        Ok(480)
    }

    async fn read_motor_rpm(&mut self) -> Result<u32, PeripheralError> {
        Ok(2750)
    }

    async fn read_hall_rpm(&mut self, _sample_when_idle: bool) -> Result<u32, PeripheralError> {
        Ok(2680)
    }
}

impl MotorWriter for ConfigurableMotorCtrl {
    async fn set_motor_speed(&mut self, speed: i8) -> Result<(), PeripheralError> {
        self.speed = speed;
        Ok(())
    }

    async fn set_motor_speed_rpm(&mut self, _rpm: i32) -> Result<(), PeripheralError> {
        Ok(())
    }

    async fn stop_motor(&mut self) -> Result<(), PeripheralError> {
        self.speed = 0;
        Ok(())
    }

    async fn set_safety_bypass(&mut self, bypass: bool) -> Result<(), PeripheralError> {
        self.bypass = bypass;
        Ok(())
    }
}

impl model::calibration::Calibration for ConfigurableMotorCtrl {
    const CALIBRATION_FILE_NAME: &'static str = "motor_cal.cbor";
    type Store = model::calibration::MotorCalibration;
}

struct ConfigurableLedCtrl {
    last_pattern: SystemLedState,
    brightness: u8,
}

impl LedWriter for ConfigurableLedCtrl {
    async fn set_pattern(&mut self, pattern: SystemLedState) -> Result<(), PeripheralError> {
        self.last_pattern = pattern;
        Ok(())
    }

    async fn set_brightness(&mut self, brightness: u8) -> Result<(), PeripheralError> {
        self.brightness = brightness;
        Ok(())
    }
}

static TEST_SYS_CHANNEL: Channel<CriticalSectionRawMutex, SystemCommand, 16> = Channel::new();

fn dispatch_line<C: controller::ShellConfig>(
    cli: &mut embedded_cli::cli::Cli<
        CaptureWriter,
        core::convert::Infallible,
        [u8; 128],
        [u8; 128],
    >,
    buf: &Rc<RefCell<std::vec::Vec<u8>>>,
    proc: &mut DeferredCliProcessor<'_, '_, C>,
    cmd: &str,
) -> String {
    buf.borrow_mut().clear();
    for b in cmd.as_bytes() {
        let _ = cli.process_byte::<DeferredCli, _>(*b, proc);
    }
    let _ = cli.process_byte::<DeferredCli, _>(b'\n', proc);
    if proc.controller.has_pending_command() {
        let _ = cli.write(|writer| {
            if let Err(err) = futures::executor::block_on(proc.controller.execute_pending(writer)) {
                platform::cli_writeln!(writer, "Command failed: {}", err);
            }
            Ok::<(), core::convert::Infallible>(())
        });
    }
    String::from_utf8_lossy(&buf.borrow()).into_owned()
}

#[test]
fn test_deferred_help_menus_and_unknown_commands() {
    let mut flash = TestFlash::new();
    let mut fs_buf = [0u8; 512];
    let partitions = [controller::NamedPartition {
        name: "default",
        partition: controller::FlashPartition {
            flash_ptr: &mut flash as *mut _,
            start_address: 0,
            end_address: 32 * 1024,
        },
        kind: controller::PartitionKind::Map,
    }];
    let pointers = ShellControllerPointers::<DeferredTestConfig> {
        flash_partitions: &partitions,
        fs_buffer: &mut fs_buf,
        ..Default::default()
    };
    let mut ctrl = ShellController::new(pointers);
    let mut proc = DeferredCliProcessor::new(&mut ctrl);
    let out_buf = Rc::new(RefCell::new(Vec::new()));
    let mut cli = CliBuilder::default()
        .writer(CaptureWriter::new(Rc::clone(&out_buf)))
        .command_buffer([0u8; 128])
        .history_buffer([0u8; 128])
        .build()
        .unwrap();

    let all_help = dispatch_line(&mut cli, &out_buf, &mut proc, "help");
    assert!(all_help.contains("Commands:"));
    assert!(all_help.contains("battery"));
    assert!(all_help.contains("motor"));
    assert!(all_help.contains("sensor"));

    let motor_help = dispatch_line(&mut cli, &out_buf, &mut proc, "help motor");
    assert!(motor_help.contains("Usage: motor"));
    assert!(motor_help.contains("Subcommands:"));
    assert!(motor_help.contains("calibrate"));
    assert!(motor_help.contains("safety-bypass"));

    let unknown_help = dispatch_line(&mut cli, &out_buf, &mut proc, "help nonexistent");
    assert!(unknown_help.contains("Unknown command"));

    let unknown_cmd = dispatch_line(&mut cli, &out_buf, &mut proc, "nonexistent");
    assert!(unknown_cmd.contains("Unknown command: 'nonexistent'"));

    let bad_subcmd = dispatch_line(&mut cli, &out_buf, &mut proc, "motor invalid_sub");
    assert!(bad_subcmd.contains("Usage: motor"));
    assert!(bad_subcmd.contains("Subcommands:"));
}

#[test]
fn test_deferred_thermal_battery_motor_led_fs_and_sensor_table_formatting() {
    let mut flash = TestFlash::new();
    let mut fs_buf = [0u8; 1024];

    // Pre-populate `.dir` and a calibration entry (`Vl53l0xCalibration` with North low/high + East xtalk)
    {
        let async_flash = platform::BlockingAsyncFlash(&mut flash);
        let mut fs = controller::filesystem_controller::FilesystemController::new(
            async_flash,
            platform::types::MapFilesystem(0..32 * 1024),
            unsafe { core::mem::transmute::<&mut [u8], &'static mut [u8]>(&mut fs_buf[..]) },
        );
        futures::executor::block_on(fs.write_file("alpha.bin", b"1234")).unwrap();

        let mut cal = model::calibration::Vl53l0xCalibration::default();
        cal.sensors[model::types::Direction::North as usize].low = 20;
        cal.sensors[model::types::Direction::North as usize].high = 120;
        cal.xtalk_m_mcps[model::types::Direction::East as usize] = 42;
        let mut cbor_buf = [0u8; 128];
        let mut cursor = minicbor::encode::write::Cursor::new(&mut cbor_buf[..]);
        minicbor::encode(cal, &mut cursor).unwrap();
        let written = cursor.position();
        futures::executor::block_on(fs.write_file("vl53l0x_cal.cbor", &cbor_buf[..written]))
            .unwrap();
    }

    let mut temp_sensor = ConfigurableTempSensor { milli_c: -12_040 };
    let mut thermal_ctrl = ConfigurableThermalCtrl { milli_c: 25_004 };
    let mut battery_ctrl = ConfigurableBatteryCtrl { mv: 4125, soc: 91 };
    let mut sensor_north = ConfigurableSensorCtrl {
        reply: SensorReply::Distance(70),
    };
    let mut sensor_east = ConfigurableSensorCtrl {
        reply: SensorReply::Distance(100),
    };
    let mut sensor_west = ConfigurableSensorCtrl {
        reply: SensorReply::Invalid,
    };
    let mut sensor_extra = ConfigurableSensorCtrl {
        reply: SensorReply::Fail,
    };
    let mut motor_ctrl = ConfigurableMotorCtrl {
        speed: 0,
        bypass: false,
    };
    let mut led_ctrl = ConfigurableLedCtrl {
        last_pattern: SystemLedState::Off,
        brightness: 100,
    };
    let mut sys_tx = TEST_SYS_CHANNEL.sender();

    let partitions = [
        controller::NamedPartition {
            name: "default",
            partition: controller::FlashPartition {
                flash_ptr: &mut flash as *mut _,
                start_address: 0,
                end_address: 32 * 1024,
            },
            kind: controller::PartitionKind::Map,
        },
        controller::NamedPartition {
            name: "telemetry",
            partition: controller::FlashPartition {
                flash_ptr: &mut flash as *mut _,
                start_address: 32 * 1024,
                end_address: 64 * 1024,
            },
            kind: controller::PartitionKind::Queue,
        },
    ];
    let thermals = [controller::NamedDevice {
        name: "default",
        device: &mut thermal_ctrl as *mut _,
    }];
    let temp_sensors = [controller::NamedDevice {
        name: "cpu",
        device: &mut temp_sensor as *mut _,
    }];
    let batteries = [controller::NamedDevice {
        name: "default",
        device: &mut battery_ctrl as *mut _,
    }];
    let sensors = [
        controller::NamedDevice {
            name: "north",
            device: &mut sensor_north as *mut _,
        },
        controller::NamedDevice {
            name: "east",
            device: &mut sensor_east as *mut _,
        },
        controller::NamedDevice {
            name: "west",
            device: &mut sensor_west as *mut _,
        },
        controller::NamedDevice {
            name: "aux",
            device: &mut sensor_extra as *mut _,
        },
    ];
    let motor_ctrls = [controller::NamedDevice {
        name: "default",
        device: &mut motor_ctrl as *mut _,
    }];
    let leds = [controller::NamedDevice {
        name: "default",
        device: &mut led_ctrl as *mut _,
    }];
    let sys_ctrls = [controller::NamedDevice {
        name: "default",
        device: &mut sys_tx as *mut _,
    }];

    let pointers = ShellControllerPointers::<DeferredTestConfig> {
        flash_partitions: &partitions,
        thermals: &thermals,
        temp_sensors: &temp_sensors,
        batteries: &batteries,
        sensors: &sensors,
        motor_ctrls: &motor_ctrls,
        leds: &leds,
        system_ctrls: &sys_ctrls,
        fs_buffer: &mut fs_buf,
        ..Default::default()
    };

    let mut ctrl = ShellController::new(pointers);
    let mut proc = DeferredCliProcessor::new(&mut ctrl);
    let out_buf = Rc::new(RefCell::new(Vec::new()));
    let mut cli = CliBuilder::default()
        .writer(CaptureWriter::new(Rc::clone(&out_buf)))
        .command_buffer([0u8; 128])
        .history_buffer([0u8; 128])
        .build()
        .unwrap();

    // 1. Thermal zero-padded fractional & negative mC formatting
    let th_status = dispatch_line(&mut cli, &out_buf, &mut proc, "thermal status");
    assert!(
        th_status.contains("25.004 C"),
        "expected zero-padded fractional mC, got: {th_status}"
    );
    let th_mcu = dispatch_line(&mut cli, &out_buf, &mut proc, "thermal mcu");
    assert!(
        th_mcu.contains("-12.040 C"),
        "expected negative zero-padded mC, got: {th_mcu}"
    );

    // 2. Battery status formatting
    let bat_out = dispatch_line(&mut cli, &out_buf, &mut proc, "battery status");
    assert!(bat_out.contains("4125 mV"));
    assert!(bat_out.contains("91%"));

    // 3. Sensor status 40-char column alignment across Calibrated, XTalk, INVALID, and FAILED
    let sensor_out = dispatch_line(&mut cli, &out_buf, &mut proc, "sensor status");
    let non_empty_lines: Vec<&str> = sensor_out
        .lines()
        .filter(|l| l.contains("north") || l.contains("mm"))
        .collect();
    assert_eq!(non_empty_lines.len(), 2, "output was: {sensor_out}");
    let header_line = non_empty_lines[0].trim_start_matches('\r');
    let data_line = non_empty_lines[1].trim_start_matches('\r');
    assert_eq!(header_line.len(), 160);
    assert_eq!(data_line.len(), 160);
    assert_eq!(&header_line[0..5], "north");
    assert_eq!(&header_line[40..44], "east");
    assert_eq!(&header_line[80..84], "west");
    assert_eq!(&header_line[120..123], "aux");
    assert!(data_line[0..40].starts_with("70mm (cal: 50mm)"));
    assert!(data_line[40..80].starts_with("100mm (cal: 100mm, xtalk: 42mMCPS)"));
    assert!(data_line[80..120].starts_with("INVALID"));
    assert!(data_line[120..160].starts_with("FAILED"));

    // 4. Filesystem `ls` dynamic `RuntimeStr` rendering & telemetry format
    let fs_ls = dispatch_line(&mut cli, &out_buf, &mut proc, "fs ls");
    assert!(fs_ls.contains("alpha.bin"));
    assert!(fs_ls.contains("vl53l0x_cal.cbor"));
    let fs_fmt = dispatch_line(&mut cli, &out_buf, &mut proc, "fs format telemetry");
    assert!(fs_fmt.contains("Formatting successful! Telemetry cleared."));

    // 5. Motor, LED, and System CLI output & `DefStr` error reporting
    let motor_out = dispatch_line(&mut cli, &out_buf, &mut proc, "motor speed 65");
    assert!(motor_out.contains("Motor current: 480 mA"));
    let rpm_out = dispatch_line(&mut cli, &out_buf, &mut proc, "motor rpm");
    assert!(rpm_out.contains("Motor speed: 2750 RPM (hall: 2680 RPM)"));
    let hall_out = dispatch_line(&mut cli, &out_buf, &mut proc, "motor hall");
    assert!(hall_out.contains("Hall sensor: 2680 RPM"));
    let bypass_out = dispatch_line(&mut cli, &out_buf, &mut proc, "motor safety-bypass on");
    assert!(bypass_out.contains("Safety bypass set to true."));

    let led_bright = dispatch_line(&mut cli, &out_buf, &mut proc, "led brightness 45");
    assert!(led_bright.contains("LED brightness set to 45%"));
    let led_err = dispatch_line(&mut cli, &out_buf, &mut proc, "led brightness 150");
    assert!(led_err.contains("Command failed: Brightness must be between 0 and 100"));

    let sys_out = dispatch_line(&mut cli, &out_buf, &mut proc, "system activity");
    assert!(sys_out.contains("System activity recorded."));
}
