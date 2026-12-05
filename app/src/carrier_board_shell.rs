//! Standalone interactive hardware bringup console shell for Carrier Board 2.0.
//!
//! Provides a real-time command interface over `::wire` (`swd`, `uart`, `ble`) for dispatching
//! diagnostic commands to Carrier Board 2.0 controllers using the `embedded-cli` parser.

#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_std)]
#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_main)]
#![deny(missing_docs)]
#![allow(static_mut_refs)]

#[cfg(all(target_arch = "arm", target_os = "none"))]
use {
    cat_detector::carrier_board as app,
    controller::shell_controller::ShellController,
    embassy_executor::Spawner,
    embedded_cli::cli::CliBuilder,
    platform::{cli::TargetExpect as _, cli_writeln, def_str, types::CpuId},
};

board::carrier_board::emit_project_metadata!();

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    app::handle_panic(info);
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
controller::declare_active_shell_commands! {
    CarrierBoardCli (CarrierBoardCliProcessor)
}

/// Main asynchronous task driving the Carrier Board 2.0 bringup shell on Core 0.
#[cfg(all(target_arch = "arm", target_os = "none"))]
#[embassy_executor::task]
async fn carrier_shell_main_task(spawner: Spawner) -> ! {
    init_wire_runtime();
    let mut board = app::Board::init().await;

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
+------------------------------------------------------------------+
|                                                                  |
|                             /\                                   |
|                | \         /  \         / |                      |
|                |  \       / /\ \       /  |                      |
|                |   \     / /  \ \     /   |                      |
|                |    \   /_/ /\ \_\   /    |                      |
|                 \    \    / /\ \    /    /                       |
|                  \    \  /_/  \_\  /    /                        |
|                   \    \          /    /                         |
|                    \    \   /\   /    /                          |
|                     \    \_/  \_/    /                           |
|                      \              /                            |
|                       \____________/                             |
|                                                                  |
|                ANTIGRAVITY // CARRIER BOARD 2.0                  |
|                 NXP MCX N947 DUAL CORTEX-M33                     |
+------------------------------------------------------------------+
"#
        );
        cli_writeln!(writer, "Type 'help' to print usage.");
        Ok(())
    });

    let peripherals = board.take_peripherals();
    app::BOARD
        .set(board)
        .target_expect(def_str!("Failed to set Carrier Board BOARD static"));
    let board_ref = app::BOARD
        .get()
        .target_expect(def_str!("Carrier Board BOARD static not initialized"));

    let mut controllers = app::init_controllers(board_ref, peripherals).await;
    let fs_cfg = app::get_filesystem_config();
    app::Board::init_core0_monitor(Some(spawner), false);

    app::declare_shell_pointers!(fs_cfg.buffer, controllers, board_ref, pointers);

    let mut processor = ShellController::<app::CarrierBoardShellConfig>::new(pointers);
    let mut local_proc = CarrierBoardCliProcessor::new(&mut processor);

    ::wire::run_shell_loop!(&mut cli, &mut local_proc, CarrierBoardCli, "\r\nshell> ")
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[cortex_m_rt::entry]
fn main() -> ! {
    let spawner_c0 = app::spawner_core0();
    spawner_c0
        .spawn(carrier_shell_main_task(spawner_c0))
        .target_expect(def_str!("Failed to spawn carrier_shell_main_task"));
    app::run_executor(CpuId::Core0);
}

/// Host entry point printing the Carrier Board 2.0 banner during host diagnostics.
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
fn main() {
    print!("{}", cat_detector::carrier_board::CARRIER_BOARD_BANNER);
}
