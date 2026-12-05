//! Standalone interactive hardware bringup serial console shell.
//!
//! Provides a real-time command interface over UART0 for sending one-way commands
//! to controllers (fountain, thermal, power) using the embedded-cli parser.

#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_std)]
#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_main)]
#![deny(missing_docs)]
#![allow(static_mut_refs)]

#[cfg(all(target_arch = "arm", target_os = "none"))]
use cat_detector as app;

board::emit_project_metadata!();

#[cfg(all(target_arch = "arm", target_os = "none"))]
use {embassy_executor::Spawner, embedded_cli::cli::CliBuilder, platform::core_monitor};

#[cfg(all(target_arch = "arm", target_os = "none"))]
use controller::shell_controller::ShellController;

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    app::handle_panic(info);
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
controller::declare_active_shell_commands! {
    CatDetectorCli (CatDetectorCliProcessor)
}

/// Static holder for LED Sender to resolve lifetimes.
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub static mut LED_SENDER: Option<
    controller::LedSender<embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex, 4>,
> = None;

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[embassy_executor::task]
async fn led_task(led_ctrl: controller::led_controller::LedController<app::LedDevice>) {
    led_ctrl
        .run::<embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex, 4>(
            app::LED_CHANNEL.receiver(),
            app::TELEMETRY_CHANNEL.sender(),
        )
        .await;
}

/// Main asynchronous task driving the interactive bringup shell on Core 0.
#[cfg(all(target_arch = "arm", target_os = "none"))]
#[embassy_executor::task]
async fn shell_main_task(spawner: Spawner, p: embassy_rp::Peripherals) {
    use platform::cli::TargetExpect as _;
    platform::wire::set_boot_state(platform::wire::TargetBootState::Booting);
    // Initialize board peripherals using the unified board configuration
    let mut board = app::Board::init(p).await;

    // Route defmt logs and deferred CLI output onto the multiplexed wire protocol
    platform::defmt_logger::DefmtLogger::set_writer(
        &platform::defmt_logger::DEFAULT_WIRE_DEFMT_WRITER,
    );

    let writer = platform::wire::WireCliWriter;

    let Ok(mut cli): Result<
        embedded_cli::cli::Cli<platform::wire::WireCliWriter, core::convert::Infallible, _, _>,
        core::convert::Infallible,
    > = CliBuilder::default()
        .writer(writer)
        .prompt("\r\nshell> ")
        .build();

    // Print welcome text (deferred to .defmt under `deferred-strings`)
    let _ = cli.write(|writer| {
        platform::cli_writeln!(
            writer,
            r#"
       |\      _,,,---,,_
 Zzz   /,`.-'`'    -.  ;-;;,_
      |,4-  ) )-,_. ,\ (  `'-'
     '---''(_/--'  `-'\_)  
"#
        );
        platform::cli_writeln!(writer, "Type 'help' to print usage.");
        Ok(())
    });

    // Retrieve peripherals and store board in global OnceLock static
    let peripherals = board.take_peripherals();
    app::BOARD
        .set(board)
        .target_expect(platform::def_str!("Failed to set BOARD static"));
    let board_ref = app::BOARD
        .get()
        .target_expect(platform::def_str!("BOARD static not initialized"));

    // Initialize board peripherals and subcontrollers
    let mut controllers = app::init_controllers(board_ref, peripherals).await;

    // Initialize panic diagnostics and filesystem storage
    let fs_cfg = app::get_filesystem_config();

    core_monitor::init_core(
        Some(spawner),
        core_monitor::CpuId::Core0,
        app::Board::CORE_MONITOR_TIMEOUT_MS,
        app::Board::CORE_MONITOR_WARN_PCT,
        false,
    );

    // Retrieve pointers using the platformitized helper
    app::declare_shell_pointers!(fs_cfg.buffer, controllers, board_ref, pointers);

    // Boot Core 1 to run motor and sensor controllers, and configure Core 1 stack guard
    let core1 = app::steal_core1_peripheral();
    app::bootstrap_core1(core1, controllers.core1);

    let mut processor = ShellController::<app::CatDetectorShellConfig>::new(pointers);

    let mut local_proc = CatDetectorCliProcessor::new(&mut processor);

    platform::wire::set_boot_state(platform::wire::TargetBootState::Ready);
    platform::run_wire_shell_loop!(&mut cli, &mut local_proc, CatDetectorCli, "\r\nshell> ");
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[cortex_m_rt::entry]
fn main() -> ! {
    use platform::cli::TargetExpect as _;
    let p = embassy_rp::init(Default::default());
    let spawner_c0 = app::spawner_core0();
    spawner_c0
        .spawn(shell_main_task(spawner_c0, p))
        .target_expect(platform::def_str!("Failed to spawn shell_main_task"));
    app::run_executor(platform::types::CpuId::Core0);
}

/// Dummy host entry point to satisfy Cargo compilation requirements.
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
fn main() {}
