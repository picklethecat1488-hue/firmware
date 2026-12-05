#![allow(static_mut_refs)]
use controller::motor_controller::MotorCommand;
controller::declare_shell_commands! {
    CliCommand (CliCommandProcessor) {
        Battery,
        Thermal,
        Motor,
        Sensor,
        Fs,
        System,
    }
}
use controller::shell_controller::{ShellController, ShellControllerPointers};
use controller::system_controller::SystemCommand;
use controller::{BatteryReader, MotorReader, MotorWriter, ProximityReader, ThermalReader};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embedded_cli::cli::CliBuilder;
use model::types::PeripheralError;

struct TestConfig;
controller::impl_shell_config! {
    TestConfig {
        Flash = MockFlash,
        Motor = MockMotor,
        I2c = DummyI2c,
        TempSensor = MockTempSensor,
        BatteryCtrl = MockBatteryCtrl,
        ThermalCtrl = MockThermalCtrl,
        SensorCtrl = MockSensorCtrl,
        MotorCtrl = MockMotorCtrl,
        SystemCtrl = embassy_sync::channel::Sender<'static, CriticalSectionRawMutex, SystemCommand, 16>,
    }
}
macro_rules! run_command {
    ($cli:expr, $bytes:expr, $proc:expr, $cmd_type:ty) => {
        for b in $bytes {
            let _ = $cli.process_byte::<$cmd_type, _>(*b, $proc);
        }
        if $proc.controller.has_pending_command() {
            let _ = $cli.write(|writer| {
                use core::fmt::Write as _;
                if let Err(err) =
                    futures::executor::block_on($proc.controller.execute_pending(writer))
                {
                    let _ = core::writeln!(writer, "Command failed: {}", err);
                }
                Ok::<(), core::convert::Infallible>(())
            });
        }
    };
    ($cli:expr, $bytes:expr, $proc:expr) => {
        run_command!($cli, $bytes, $proc, CliCommand)
    };
}

struct DummyWriter {
    output: std::vec::Vec<u8>,
}

impl DummyWriter {
    fn new() -> Self {
        Self {
            output: std::vec::Vec::new(),
        }
    }
}

impl embedded_io::ErrorType for DummyWriter {
    type Error = core::convert::Infallible;
}

impl embedded_io::Write for DummyWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.output.extend_from_slice(buf);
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

struct MockMotor;

impl model::interfaces::Motor for MockMotor {
    type Error = core::convert::Infallible;
    fn set_speed(&mut self, _speed: model::types::MotorSpeed) -> Result<(), Self::Error> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct MockFlash {
    data: [u8; 1024 * 64],
}

impl MockFlash {
    fn new() -> Self {
        Self {
            data: [0xFF; 1024 * 64],
        }
    }
}

impl embedded_storage::nor_flash::ErrorType for MockFlash {
    type Error = core::convert::Infallible;
}

impl embedded_storage::nor_flash::ReadNorFlash for MockFlash {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        bytes.copy_from_slice(&self.data[offset as usize..offset as usize + bytes.len()]);
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.data.len()
    }
}

impl embedded_storage::nor_flash::NorFlash for MockFlash {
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

struct MockBatteryCtrl;
impl BatteryReader for MockBatteryCtrl {
    async fn read_battery(&self) -> Result<(u32, u8), PeripheralError> {
        Ok((3800, 80))
    }
}

struct MockThermalCtrl;
impl ThermalReader for MockThermalCtrl {
    fn read_temperature(&self) -> Result<i32, PeripheralError> {
        Ok(25000)
    }
}

struct MockSensorCtrl {
    distance: u16,
}
impl ProximityReader for MockSensorCtrl {
    async fn read_distance(&mut self) -> Result<model::types::SensorReading, PeripheralError> {
        if self.distance == u16::MAX || self.distance >= 8190 {
            Ok(model::types::SensorReading::Invalid)
        } else {
            Ok(model::types::SensorReading::Proximity(self.distance))
        }
    }

    fn latest_distance(&self) -> model::types::SensorReading {
        if self.distance == u16::MAX || self.distance >= 8190 {
            model::types::SensorReading::Invalid
        } else {
            model::types::SensorReading::Proximity(self.distance)
        }
    }

    fn send_command(
        &mut self,
        cmd: controller::sensor_controller::SensorCommand,
    ) -> Result<(), PeripheralError> {
        match cmd {
            controller::sensor_controller::SensorCommand::ReadRawSensorsWithSignal(sig)
            | controller::sensor_controller::SensorCommand::ReadSensorsWithSignal(sig) => {
                let reading = if self.distance == u16::MAX || self.distance >= 8190 {
                    model::types::SensorReading::Invalid
                } else {
                    model::types::SensorReading::Proximity(self.distance)
                };
                let _ = unsafe { sig.set(Ok(reading)) };
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl model::calibration::Calibration for MockSensorCtrl {
    const CALIBRATION_FILE_NAME: &'static str = "vl53l0x_cal.cbor";
    type Store = model::calibration::Vl53l0xCalibration;
}

impl model::calibration::ApplyCalibration for MockSensorCtrl {
    type Input = model::types::SensorReading;
    type Output = model::types::SensorReading;
    type Error = model::calibration::CalibrationError;

    fn apply_calibration(&self, reading: Self::Input) -> Result<Self::Output, Self::Error> {
        match reading {
            model::types::SensorReading::Proximity(_) => Ok(reading),
            _ => Err(model::calibration::CalibrationError::NonProximityReading),
        }
    }
}

struct MockMotorCtrl {
    speed: core::cell::Cell<i8>,
}
impl MotorReader for MockMotorCtrl {
    async fn read_motor_current_ma(&mut self) -> Result<i32, PeripheralError> {
        Ok(120)
    }
}
impl MotorWriter for MockMotorCtrl {
    async fn set_motor_speed(&mut self, speed: i8) -> Result<(), PeripheralError> {
        self.speed.set(speed);
        Ok(())
    }
    async fn set_motor_speed_rpm(&mut self, rpm: i32) -> Result<(), PeripheralError> {
        let speed_val = (rpm * 100) / 3000;
        self.set_motor_speed(speed_val.clamp(-100, 100) as i8).await
    }
    async fn stop_motor(&mut self) -> Result<(), PeripheralError> {
        self.speed.set(0);
        let _ = MOTOR_CHANNEL.try_send(MotorCommand::Stop);
        Ok(())
    }
}

impl model::calibration::Calibration for MockMotorCtrl {
    const CALIBRATION_FILE_NAME: &'static str = "motor_cal.cbor";
    type Store = model::calibration::MotorCalibration;
}

struct MockTempSensor;
impl model::interfaces::TemperatureSensor for MockTempSensor {
    type Error = core::convert::Infallible;
    fn read_temperature_milli_c(&mut self) -> Result<i32, Self::Error> {
        Ok(22000)
    }
}

static MOTOR_CHANNEL: Channel<CriticalSectionRawMutex, MotorCommand, 4> = Channel::new();
static SYSTEM_CHANNEL: Channel<CriticalSectionRawMutex, SystemCommand, 16> = Channel::new();

#[test]
fn test_shell_controller_integration_each_command() {
    let mut i2c = DummyI2c;
    let mut motor = MockMotor;
    let mut flash = MockFlash::new();
    let mut battery_ctrl = MockBatteryCtrl;
    let mut thermal_ctrl = MockThermalCtrl;
    let mut sensor_north_ctrl = MockSensorCtrl { distance: 100 };
    let mut sensor_east_ctrl = MockSensorCtrl { distance: 200 };
    let mut sensor_west_ctrl = MockSensorCtrl { distance: 300 };
    let mut motor_ctrl = MockMotorCtrl {
        speed: core::cell::Cell::new(0),
    };
    let mut temp_sensor = MockTempSensor;

    let i2c_buses = &[controller::NamedDevice {
        name: "default",
        device: &mut i2c as *mut _,
    }];
    let motors = &[controller::NamedDevice {
        name: "default",
        device: &mut motor as *mut _,
    }];
    let flash_partitions = &[controller::NamedPartition {
        name: "default",
        partition: controller::FlashPartition {
            flash_ptr: &mut flash as *mut _,
            start_address: 0,
            end_address: 1024 * 64,
        },
        kind: controller::PartitionKind::Map,
    }];
    let batteries = &[controller::NamedDevice {
        name: "default",
        device: &mut battery_ctrl as *mut _,
    }];
    let thermals = &[controller::NamedDevice {
        name: "default",
        device: &mut thermal_ctrl as *mut _,
    }];
    let sensors = &[
        controller::NamedDevice {
            name: "north",
            device: &mut sensor_north_ctrl as *mut _,
        },
        controller::NamedDevice {
            name: "east",
            device: &mut sensor_east_ctrl as *mut _,
        },
        controller::NamedDevice {
            name: "west",
            device: &mut sensor_west_ctrl as *mut _,
        },
    ];
    let motor_ctrls = &[controller::NamedDevice {
        name: "default",
        device: &mut motor_ctrl as *mut _,
    }];
    let temp_sensors = &[controller::NamedDevice {
        name: "default",
        device: &mut temp_sensor as *mut _,
    }];

    let mut system_sender = SYSTEM_CHANNEL.sender();
    let system_ctrls = &[controller::NamedDevice {
        name: "default",
        device: &mut system_sender as *mut _,
    }];

    static mut TEST_FS_BUF_1: [u8; 4096] = [0u8; 4096];
    let pointers = ShellControllerPointers::<TestConfig> {
        i2c_buses,
        motors,
        flash_partitions,
        batteries,
        thermals,
        sensors,
        motor_ctrls,
        temp_sensors,
        system_ctrls,
        leds: &[],
        fs_buffer: unsafe { &mut TEST_FS_BUF_1 },
    };

    let mut shell = ShellController::<TestConfig>::new(pointers);
    let mut shell_proc = CliCommandProcessor::new(&mut shell);

    let writer = DummyWriter::new();
    let mut cli = CliBuilder::default().writer(writer).build().unwrap();

    // Help command first
    run_command!(&mut cli, b"help\n", &mut shell_proc);

    // 1. Motor command
    run_command!(&mut cli, b"motor speed 42\n", &mut shell_proc);
    assert_eq!(motor_ctrl.speed.get(), 42);

    // 2. Stop command
    run_command!(&mut cli, b"motor stop\n", &mut shell_proc);
    assert!(matches!(
        MOTOR_CHANNEL.try_receive(),
        Ok(MotorCommand::Stop)
    ));

    // 3. Battery command
    run_command!(&mut cli, b"battery status\n", &mut shell_proc);

    // 4. Thermal command
    run_command!(&mut cli, b"thermal status\n", &mut shell_proc);

    // 5. Proximity command
    run_command!(&mut cli, b"sensor status\n", &mut shell_proc);
    run_command!(&mut cli, b"sensor status 3\n", &mut shell_proc);

    // 8. Activity command
    run_command!(&mut cli, b"system activity\n", &mut shell_proc);
    assert!(matches!(
        system_chan_check(),
        Ok(SystemCommand::ActivityDetected)
    ));

    // 9. McuTemp command
    run_command!(&mut cli, b"thermal mcu\n", &mut shell_proc);

    // 10. CalNear command
    run_command!(&mut cli, b"sensor cal_near east\n", &mut shell_proc);

    // 11. CalFar command
    run_command!(&mut cli, b"sensor cal_far west\n", &mut shell_proc);

    // 12. CalMotor command
    run_command!(&mut cli, b"motor calibrate water_100ml\n", &mut shell_proc);

    run_command!(&mut cli, b"fs format\n", &mut shell_proc);

    run_command!(&mut cli, b"fs ls\n", &mut shell_proc);

    run_command!(&mut cli, b"uart\n", &mut shell_proc);

    // 13. Help command
    run_command!(&mut cli, b"help\n", &mut shell_proc);
}

fn system_chan_check() -> Result<SystemCommand, embassy_sync::channel::TryReceiveError> {
    SYSTEM_CHANNEL.try_receive()
}

#[test]
fn test_shell_controller_with_missing_controllers() {
    // Using module-level TestConfig

    let pointers = ShellControllerPointers::<TestConfig>::default();

    let mut shell = ShellController::<TestConfig>::new(pointers);
    let mut shell_proc = CliCommandProcessor::new(&mut shell);

    let writer = DummyWriter::new();
    let mut cli = CliBuilder::default().writer(writer).build().unwrap();

    // Verify commands fail gracefully when pointers/controllers are missing
    run_command!(&mut cli, b"motor speed 42\n", &mut shell_proc);

    run_command!(&mut cli, b"battery status\n", &mut shell_proc);

    run_command!(&mut cli, b"thermal status\n", &mut shell_proc);

    run_command!(&mut cli, b"sensor status\n", &mut shell_proc);
}

controller::declare_shell_commands! {
    TestWrapperCli (TestWrapperCliProcessor) {
        Motor,
        Sensor,
        Fs,
        System,
    }
}

#[test]
fn test_wrapper_processor_integration() {
    let mut i2c = DummyI2c;
    let mut motor = MockMotor;
    let mut flash = MockFlash::new();
    let mut battery_ctrl = MockBatteryCtrl;
    let mut thermal_ctrl = MockThermalCtrl;
    let mut sensor_north_ctrl = MockSensorCtrl { distance: 100 };
    let mut sensor_east_ctrl = MockSensorCtrl { distance: 200 };
    let mut sensor_west_ctrl = MockSensorCtrl { distance: 300 };
    let mut motor_ctrl = MockMotorCtrl {
        speed: core::cell::Cell::new(0),
    };
    let mut temp_sensor = MockTempSensor;

    let i2c_buses = &[controller::NamedDevice {
        name: "default",
        device: &mut i2c as *mut _,
    }];
    let motors = &[controller::NamedDevice {
        name: "default",
        device: &mut motor as *mut _,
    }];
    let flash_partitions = &[controller::NamedPartition {
        name: "default",
        partition: controller::FlashPartition {
            flash_ptr: &mut flash as *mut _,
            start_address: 0,
            end_address: 1024 * 64,
        },
        kind: controller::PartitionKind::Map,
    }];
    let batteries = &[controller::NamedDevice {
        name: "default",
        device: &mut battery_ctrl as *mut _,
    }];
    let thermals = &[controller::NamedDevice {
        name: "default",
        device: &mut thermal_ctrl as *mut _,
    }];
    let sensors = &[
        controller::NamedDevice {
            name: "north",
            device: &mut sensor_north_ctrl as *mut _,
        },
        controller::NamedDevice {
            name: "east",
            device: &mut sensor_east_ctrl as *mut _,
        },
        controller::NamedDevice {
            name: "west",
            device: &mut sensor_west_ctrl as *mut _,
        },
    ];
    let motor_ctrls = &[controller::NamedDevice {
        name: "default",
        device: &mut motor_ctrl as *mut _,
    }];
    let temp_sensors = &[controller::NamedDevice {
        name: "default",
        device: &mut temp_sensor as *mut _,
    }];

    static mut TEST_FS_BUF_2: [u8; 4096] = [0u8; 4096];
    let pointers = ShellControllerPointers::<TestConfig> {
        i2c_buses,
        motors,
        flash_partitions,
        batteries,
        thermals,
        sensors,
        motor_ctrls,
        temp_sensors,
        fs_buffer: unsafe { &mut TEST_FS_BUF_2 },
        ..Default::default()
    };

    let mut shell = ShellController::<TestConfig>::new(pointers);

    let mut wrapper_proc = TestWrapperCliProcessor::new(&mut shell);

    let writer = DummyWriter::new();
    let mut cli = CliBuilder::default().writer(writer).build().unwrap();

    // Send a motor command via the wrapper processor
    run_command!(
        &mut cli,
        b"motor speed 77\n",
        &mut wrapper_proc,
        TestWrapperCli
    );
    assert_eq!(motor_ctrl.speed.get(), 77);
}

#[test]
fn test_fs_buffer_guard_locking() {
    use controller::shell_controller::ShellDeviceResolver;

    // Test Case 1: Locking configured buffer
    static mut TEST_BUF: [u8; 128] = [0u8; 128];
    let pointers = ShellControllerPointers::<TestConfig> {
        fs_buffer: unsafe { &mut TEST_BUF },
        ..Default::default()
    };
    let shell = ShellController::<TestConfig>::new(pointers);

    // Initial lock should succeed
    {
        let mut guard = shell.lock_fs_buffer().expect("Initial lock failed");
        assert_eq!(guard.len(), 128);

        // Modify buffer through guard DerefMut
        guard[0] = 42;
        guard[1] = 99;
        assert_eq!(guard[0], 42);
        assert_eq!(guard[1], 99);

        // Attempting to lock again while held should fail
        let second_lock = shell.lock_fs_buffer();
        match second_lock {
            Err(e) => assert_eq!(e, "Filesystem scratch buffer is already locked"),
            _ => panic!("Expected second lock to fail"),
        }
    } // Guard dropped here, lock should release

    // Lock after drop should succeed
    {
        let guard = shell.lock_fs_buffer().expect("Lock after release failed");
        assert_eq!(guard[0], 42);
    }

    // Test Case 2: Unconfigured buffer
    let unconfigured_pointers = ShellControllerPointers::<TestConfig>::default();
    let unconfigured_shell = ShellController::<TestConfig>::new(unconfigured_pointers);
    let lock_res = unconfigured_shell.lock_fs_buffer();
    match lock_res {
        Err(e) => assert_eq!(e, "Filesystem scratch buffer is not configured"),
        _ => panic!("Expected lock on unconfigured buffer to fail"),
    }
}

#[derive(Clone)]
struct SharedWriter {
    output: std::sync::Arc<std::sync::Mutex<std::vec::Vec<u8>>>,
}

impl SharedWriter {
    fn new() -> Self {
        Self {
            output: std::sync::Arc::new(std::sync::Mutex::new(std::vec::Vec::new())),
        }
    }
}

impl embedded_io::ErrorType for SharedWriter {
    type Error = core::convert::Infallible;
}

impl embedded_io::Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.output.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[test]
fn test_sensor_calibration_bounds_checking() {
    let mut i2c = DummyI2c;
    let mut motor = MockMotor;
    let mut flash = MockFlash::new();
    let mut battery_ctrl = MockBatteryCtrl;
    let mut thermal_ctrl = MockThermalCtrl;
    // Set distance to 950 (which is >= MAX_CALIBRATION_RAW_MM (900))
    let mut sensor_north_ctrl = MockSensorCtrl { distance: 950 };
    let mut sensor_east_ctrl = MockSensorCtrl { distance: 200 };
    let mut sensor_west_ctrl = MockSensorCtrl { distance: 300 };
    let mut motor_ctrl = MockMotorCtrl {
        speed: core::cell::Cell::new(0),
    };
    let mut temp_sensor = MockTempSensor;

    let i2c_buses = &[controller::NamedDevice {
        name: "default",
        device: &mut i2c as *mut _,
    }];
    let motors = &[controller::NamedDevice {
        name: "default",
        device: &mut motor as *mut _,
    }];
    let flash_partitions = &[controller::NamedPartition {
        name: "default",
        partition: controller::FlashPartition {
            flash_ptr: &mut flash as *mut _,
            start_address: 0,
            end_address: 1024 * 64,
        },
        kind: controller::PartitionKind::Map,
    }];
    let batteries = &[controller::NamedDevice {
        name: "default",
        device: &mut battery_ctrl as *mut _,
    }];
    let thermals = &[controller::NamedDevice {
        name: "default",
        device: &mut thermal_ctrl as *mut _,
    }];
    let sensors = &[
        controller::NamedDevice {
            name: "north",
            device: &mut sensor_north_ctrl as *mut _,
        },
        controller::NamedDevice {
            name: "east",
            device: &mut sensor_east_ctrl as *mut _,
        },
        controller::NamedDevice {
            name: "west",
            device: &mut sensor_west_ctrl as *mut _,
        },
    ];
    let motor_ctrls = &[controller::NamedDevice {
        name: "default",
        device: &mut motor_ctrl as *mut _,
    }];
    let temp_sensors = &[controller::NamedDevice {
        name: "default",
        device: &mut temp_sensor as *mut _,
    }];

    let mut system_sender = SYSTEM_CHANNEL.sender();
    let system_ctrls = &[controller::NamedDevice {
        name: "default",
        device: &mut system_sender as *mut _,
    }];

    static mut TEST_FS_BUF_2: [u8; 4096] = [0u8; 4096];
    let pointers = ShellControllerPointers::<TestConfig> {
        i2c_buses,
        motors,
        flash_partitions,
        batteries,
        thermals,
        sensors,
        motor_ctrls,
        temp_sensors,
        system_ctrls,
        leds: &[],
        fs_buffer: unsafe { &mut TEST_FS_BUF_2 },
    };

    let mut shell = ShellController::<TestConfig>::new(pointers);
    let mut shell_proc = CliCommandProcessor::new(&mut shell);

    // 1. Test CalNear out of bounds
    let shared_writer = SharedWriter::new();
    let mut cli = CliBuilder::default()
        .writer(shared_writer.clone())
        .build()
        .unwrap();

    run_command!(&mut cli, b"sensor cal_near north\n", &mut shell_proc);

    let output_bytes = shared_writer.output.lock().unwrap();
    let output_str = String::from_utf8_lossy(&output_bytes);
    assert!(
        output_str.contains("Target too far") || output_str.contains("Target out of range"),
        "Unexpected output: {}",
        output_str
    );

    // 2. Test CalFar out of bounds
    let shared_writer_far = SharedWriter::new();
    let mut cli_far = CliBuilder::default()
        .writer(shared_writer_far.clone())
        .build()
        .unwrap();

    run_command!(&mut cli_far, b"sensor cal_far north\n", &mut shell_proc);

    let output_bytes_far = shared_writer_far.output.lock().unwrap();
    let output_str_far = String::from_utf8_lossy(&output_bytes_far);
    assert!(
        output_str_far.contains("Target too far") || output_str_far.contains("Target out of range"),
        "Unexpected output: {}",
        output_str_far
    );

    // 3. Verify async commands emit log_success/log_failure strictly AFTER execute_pending() completes
    shell_proc.controller.reset_completion_counts();
    let deferred_writer = SharedWriter::new();
    let mut deferred_cli = CliBuilder::default()
        .writer(deferred_writer.clone())
        .build()
        .unwrap();
    for b in b"sensor status\n" {
        let _ = deferred_cli.process_byte::<CliCommand, _>(*b, &mut shell_proc);
    }
    assert!(
        shell_proc.controller.has_pending_command(),
        "sensor status should queue a deferred pending command"
    );
    assert_eq!(
        shell_proc.controller.completion_counts(),
        (0, 0),
        "log_success must NOT fire before execute_pending() runs"
    );

    let _ = deferred_cli.write(|writer| {
        let res = futures::executor::block_on(shell_proc.controller.execute_pending(writer));
        assert!(res.is_ok());
        Ok::<(), core::convert::Infallible>(())
    });
    assert_eq!(
        shell_proc.controller.completion_counts(),
        (1, 0),
        "log_success must fire after execute_pending() completes"
    );

    for b in b"sensor cal_near north\n" {
        let _ = deferred_cli.process_byte::<CliCommand, _>(*b, &mut shell_proc);
    }
    assert_eq!(
        shell_proc.controller.completion_counts(),
        (1, 0),
        "log_failure/log_success must NOT fire before execute_pending() runs"
    );
    let _ = deferred_cli.write(|writer| {
        let res = futures::executor::block_on(shell_proc.controller.execute_pending(writer));
        assert!(res.is_err());
        Ok::<(), core::convert::Infallible>(())
    });
    assert_eq!(
        shell_proc.controller.completion_counts(),
        (1, 1),
        "log_failure must fire when execute_pending() returns Err"
    );
}
