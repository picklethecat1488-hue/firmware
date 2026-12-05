//! Cat Detector target application for Raspberry Pi Pico.

#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_std)]
#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_main)]
#![deny(missing_docs)]
#![allow(static_mut_refs)]

#[cfg(all(target_arch = "arm", target_os = "none"))]
use {
    app::{
        BATTERY_CHANNEL, FILESYSTEM_CHANNEL, LED_CHANNEL, SYSTEM_CHANNEL, TELEMETRY_CHANNEL,
        THERMAL_ACTION_CHANNEL, THERMAL_CHANNEL,
    },
    cat_detector as app,
    controller::{filesystem_controller, telemetry_controller::TelemetryController},
    embassy_executor::Spawner,
    model::calibration::{Calibration, MotorCalibration, Vl53l0xCalibration},
    platform::{
        cli::TargetExpect as _,
        def_str, flash,
        types::{CpuId, QueueFilesystem},
    },
};

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    app::handle_panic(info);
}

board::emit_project_metadata!();

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[platform::tracing::instrument(name = "boot", level = "info", skip(spawner, p))]
async fn init_cat_detector_app(spawner: Spawner, p: embassy_rp::Peripherals) {
    init_wire_runtime();
    let mut board = app::Board::init(p).await;
    let peripherals = board.take_peripherals();
    app::BOARD
        .set(board)
        .target_expect(def_str!("Failed to set BOARD static"));
    let board_ref = app::BOARD
        .get()
        .target_expect(def_str!("BOARD static not initialized"));
    let mut controllers = app::init_controllers(board_ref, peripherals).await;

    defmt::info!("Booting Cat Detector App...");

    let fs_cfg = app::get_filesystem_config();
    app::Board::init_core0_monitor(Some(spawner), true);

    let mut async_flash = fs_cfg.steal_flash();

    let mut cal_buf = [0u8; 128];
    let proximity_cal = flash::read_calibration_direct_blocking::<_, Vl53l0xCalibration>(
        &mut async_flash,
        fs_cfg.partition.clone(),
        fs_cfg.buffer,
        Vl53l0xCalibration::CALIBRATION_FILE_NAME,
        &mut cal_buf,
    )
    .unwrap_or_default();

    let mut motor_cal_buf = [0u8; 128];
    let motor_cal = flash::read_calibration_direct_blocking::<_, MotorCalibration>(
        &mut async_flash,
        fs_cfg.partition.clone(),
        fs_cfg.buffer,
        MotorCalibration::CALIBRATION_FILE_NAME,
        &mut motor_cal_buf,
    );

    let flash_mutex = fs_cfg.set_flash_mutex(embassy_sync::mutex::Mutex::new(async_flash));

    let fs_flash_mutex_ref = flash::SharedFlashMutex::new(flash_mutex);
    let profiling_flash = filesystem_controller::ProfilingFlash::new(fs_flash_mutex_ref);
    let mut fs_controller = filesystem_controller::FilesystemController::new(
        profiling_flash,
        fs_cfg.partition.clone(),
        fs_cfg.buffer,
    );
    fs_controller.set_telemetry(app::TELEMETRY_CHANNEL.sender());

    let _ = fs_controller.verify_and_repair().await;

    let client = filesystem_controller::FilesystemClient::new(app::FILESYSTEM_CHANNEL.sender());

    if let Some(cal) = motor_cal {
        controllers.core1.motor.set_calibration(&cal);
    }

    controllers
        .core1
        .sensor_north
        .set_calibration(&proximity_cal);
    controllers
        .core1
        .sensor_east
        .set_calibration(&proximity_cal);
    controllers
        .core1
        .sensor_west
        .set_calibration(&proximity_cal);

    let telemetry_flash_mutex_ref = flash::SharedFlashMutex::new(flash_mutex);
    let telemetry_ctrl = TelemetryController::new(
        telemetry_flash_mutex_ref,
        QueueFilesystem(app::Board::TELEMETRY_PARTITION_START..app::Board::TELEMETRY_PARTITION_END),
        client,
    );

    let core1 = app::steal_core1_peripheral();
    app::bootstrap_core1(core1, controllers.core1);

    app::spawn_core0_controllers!(spawner, controllers, fs_controller, telemetry_ctrl);
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[embassy_executor::task]
async fn bootstrap_task(spawner: Spawner, p: embassy_rp::Peripherals) -> ! {
    init_cat_detector_app(spawner, p).await;
    ::wire::run_control_loop().await
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[cortex_m_rt::entry]
fn main() -> ! {
    let p = embassy_rp::init(Default::default());
    let spawner_c0 = app::spawner_core0();

    spawner_c0
        .spawn(bootstrap_task(spawner_c0, p))
        .target_expect(def_str!("Failed to spawn bootstrap task"));
    app::run_executor(CpuId::Core0);
}

/// Host main entry point for testing and compilation verification.
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
fn main() {}
