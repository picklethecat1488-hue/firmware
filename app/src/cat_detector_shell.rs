//! Standalone interactive hardware bringup console shell for Cat Detector.
//!
//! Provides a real-time command interface over `::wire` for dispatching diagnostic commands
//! to domain controllers using the `embedded-cli` parser.

#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_std)]
#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_main)]
#![deny(missing_docs)]
#![allow(static_mut_refs)]

#[cfg(all(target_arch = "arm", target_os = "none"))]
use {
    cat_detector as app,
    controller::{led_controller::LedController, shell_controller::ShellController},
    embassy_executor::Spawner,
    embedded_cli::cli::CliBuilder,
    platform::{cli::TargetExpect as _, cli_writeln, def_str, types::CpuId},
};

board::emit_project_metadata!();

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
async fn led_task(led_ctrl: LedController<app::LedDevice>) {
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
async fn shell_main_task(spawner: Spawner, p: embassy_rp::Peripherals) -> ! {
    init_wire_runtime();
    let mut board = app::Board::init(p).await;

    let Ok(mut cli): Result<
        embedded_cli::cli::Cli<::wire::WireCliWriter, core::convert::Infallible, _, _>,
        core::convert::Infallible,
    > = CliBuilder::default()
        .writer(::wire::WireCliWriter)
        .prompt("\r\nshell> ")
        .build();

    let _ = cli.write(|writer| {
        cli_writeln!(
            writer,
            r#"
       |\      _,,,---,,_
 Zzz   /,`.-'`'    -.  ;-;;,_
      |,4-  ) )-,_. ,\ (  `'-'
     '---''(_/--'  `-'\_)  
"#
        );
        cli_writeln!(writer, "Type 'help' to print usage.");
        Ok(())
    });

    let peripherals = board.take_peripherals();
    app::BOARD
        .set(board)
        .target_expect(def_str!("Failed to set BOARD static"));
    let board_ref = app::BOARD
        .get()
        .target_expect(def_str!("BOARD static not initialized"));

    let mut controllers = app::init_controllers(board_ref, peripherals).await;
    let fs_cfg = app::get_filesystem_config();
    app::Board::init_core0_monitor(Some(spawner), false);

    app::declare_shell_pointers!(fs_cfg.buffer, controllers, board_ref, pointers);

    let core1 = app::steal_core1_peripheral();
    app::bootstrap_core1(core1, controllers.core1);

    let mut processor = ShellController::<app::CatDetectorShellConfig>::new(pointers);
    let mut local_proc = CatDetectorCliProcessor::new(&mut processor);

    ::wire::run_shell_loop!(&mut cli, &mut local_proc, CatDetectorCli, "\r\nshell> ")
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[cortex_m_rt::entry]
fn main() -> ! {
    let p = embassy_rp::init(Default::default());
    let spawner_c0 = app::spawner_core0();
    spawner_c0
        .spawn(shell_main_task(spawner_c0, p))
        .target_expect(def_str!("Failed to spawn shell_main_task"));
    app::run_executor(CpuId::Core0);
}

/// Dummy host entry point to satisfy Cargo compilation requirements.
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
fn main() {}
