//! Core execution and cooperative task stall monitoring library.

#![deny(missing_docs)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(all(target_arch = "arm", target_os = "none"))]
use cortex_m;
#[cfg(all(target_arch = "arm", target_os = "none"))]
use cortex_m_rt::exception;

pub use crate::types::{CoreMonitor, CoreStatus, CpuId};

/// Type alias for the stuck task callback mutex.
pub type StuckCallbackMutex = embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::RefCell<Option<fn()>>,
>;

/// Thread-safe registry for a custom callback when a stuck task is detected.
pub static ON_STUCK_DETECTED: StuckCallbackMutex =
    embassy_sync::blocking_mutex::Mutex::new(core::cell::RefCell::new(None));

/// Configurable number of processor cores.
#[cfg(feature = "dual-core")]
pub const NUM_CORES: usize = 2;
/// Configurable number of processor cores.
#[cfg(not(feature = "dual-core"))]
pub const NUM_CORES: usize = 1;

#[cfg(all(target_arch = "arm", target_os = "none", feature = "dual-core"))]
const SYSTICK_IRQ: usize = 15;

/// Global optional instances for each core.
pub static CORE_MONITORS: [CoreStatus; NUM_CORES] = [
    CoreStatus::new(CpuId::Core0),
    #[cfg(feature = "dual-core")]
    CoreStatus::new(CpuId::Core1),
];

/// Controls whether the heartbeat loop actually updates progress.
pub static HEARTBEAT_ACTIVE: AtomicBool = AtomicBool::new(true);

/// Global atomic storing Core 0's vector table address during boot.
pub static CORE0_VTOR: AtomicU32 = AtomicU32::new(0);

#[cfg(all(target_arch = "arm", target_os = "none"))]
core::arch::global_asm!(
    ".section .text.Core1_Reset_Handler,\"ax\",%progbits",
    ".global Core1_Reset_Handler",
    ".type Core1_Reset_Handler, %function",
    ".thumb_func",
    ".cfi_sections .debug_frame",
    "Core1_Reset_Handler:",
    ".cfi_startproc",
    ".cfi_undefined lr",
    "blx r0",
    "udf #0",
    ".cfi_endproc",
    ".size Core1_Reset_Handler, .-Core1_Reset_Handler",
);

#[cfg(all(target_arch = "arm", target_os = "none"))]
extern "C" {
    /// Canonical unmangled secondary-core reset entry trampoline for symbolic GDB / DWARF debugging.
    ///
    /// Marks `lr` as `.cfi_undefined` in `.debug_frame` so GDB backtraces on Core 1 terminate cleanly
    /// at `Core1_Reset_Handler` in both `debug` and `release` builds without spurious frames.
    pub fn Core1_Reset_Handler(entry: unsafe extern "C" fn() -> !) -> !;
}

/// The heartbeat task that periodically updates the executor progress timestamp.
#[embassy_executor::task(pool_size = NUM_CORES)]
pub async fn heartbeat_task(cpu_id: CpuId, interval_ms: u32) -> ! {
    let idx = cpu_id as usize;
    loop {
        if HEARTBEAT_ACTIVE.load(Ordering::Acquire) {
            let now_ms = embassy_time::Instant::now().as_millis() as u32;
            if idx < NUM_CORES {
                CORE_MONITORS[idx].update_progress(now_ms);
            }
        }
        embassy_time::Timer::after(embassy_time::Duration::from_millis(interval_ms as u64)).await;
    }
}

/// Initialize the core monitor for a specific processor core and optionally spawn the heartbeat task.
pub fn init_core(
    spawner: Option<embassy_executor::Spawner>,
    cpu_id: CpuId,
    timeout_ms: u32,
    warn_threshold_pct: u32,
    enabled: bool,
) {
    let idx = cpu_id as usize;
    if idx < NUM_CORES {
        let monitor = &CORE_MONITORS[idx];
        assert!(
            monitor.cpuid() == cpu_id,
            "Core ID mismatch during initialization"
        );
        let now_ms = embassy_time::Instant::now().as_millis() as u32;
        if cpu_id == CpuId::Core0 {
            unsafe {
                init_vector_table(CpuId::Core0);
            }
        }
        monitor
            .last_executor_progress
            .store(now_ms, Ordering::Release);
        monitor
            .stuck_detection_enabled
            .store(enabled, Ordering::Release);
        monitor.stuck_detected.store(false, Ordering::Release);
        monitor.panicked.store(false, Ordering::Release);
        monitor.timeout_ms.store(timeout_ms, Ordering::Release);
        monitor
            .warn_threshold_pct
            .store(warn_threshold_pct, Ordering::Release);
        monitor.last_warn_time_ms.store(0, Ordering::Release);
    }
    init_systick(cpu_id);

    if let Some(spawner) = spawner {
        let heartbeat_interval = (timeout_ms / 10).clamp(10, 1000);
        if spawner
            .spawn(heartbeat_task(cpu_id, heartbeat_interval))
            .is_err()
        {
            crate::target_panic!("Failed to spawn core monitor heartbeat task");
        }
    }
}

/// Mark a specific core as panicked.
pub fn set_core_panicked(cpu_id: CpuId, panicked: bool) {
    let idx = cpu_id as usize;
    if idx < NUM_CORES {
        CORE_MONITORS[idx].set_panicked(panicked);
    }
}

fn init_systick(cpu_id: CpuId) {
    let idx = cpu_id as usize;
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    {
        let _ = cpu_id;
        unsafe {
            #[cfg(feature = "dual-core")]
            if cpu_id != CpuId::Core0 {
                init_multicore_monitor(cpu_id);
            }

            let syst = &*cortex_m::peripheral::SYST::PTR;
            let sys_clock_hz = embassy_rp::clocks::clk_sys_freq();
            if idx < NUM_CORES {
                CORE_MONITORS[idx]
                    .sys_clock_hz
                    .store(sys_clock_hz, Ordering::Relaxed);
            }
            syst.rvr.write(sys_clock_hz - 1);
            syst.cvr.write(0);
            syst.csr.write(0x07);
        }
    }

    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    {
        if idx < NUM_CORES
            && !CORE_MONITORS[idx]
                .mock_thread_spawned
                .swap(true, Ordering::SeqCst)
        {
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_millis(20));
                unsafe {
                    check_liveness_host(cpu_id);
                }
            });
        }
    }
}

/// Perform the stuck detection check logic on host.
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
unsafe fn check_liveness_host(cpu_id: CpuId) {
    let idx = cpu_id as usize;
    if idx < NUM_CORES {
        CORE_MONITORS[idx].check_liveness(cpu_id);
    }
}

macro_rules! define_systick_handler {
    ($name:ident, $table_name:ident, $cpu:expr) => {
        #[cfg(all(target_arch = "arm", target_os = "none", feature = "dual-core"))]
        #[repr(align(256))]
        #[allow(dead_code)]
        struct AlignedTable([u32; 48]);

        #[cfg(all(target_arch = "arm", target_os = "none", feature = "dual-core"))]
        #[link_section = ".ram_vectors"]
        static mut $table_name: AlignedTable = AlignedTable([0; 48]);

        #[cfg(all(target_arch = "arm", target_os = "none", feature = "dual-core"))]
        #[no_mangle]
        /// SysTick exception handler for the designated secondary core.
        pub extern "C" fn $name() {
            if $cpu == CpuId::Core0 {
                panic!("Secondary core SysTick handler cannot be registered for Core 0");
            }
            let idx = $cpu as usize;
            CORE_MONITORS[idx].check_liveness($cpu);
        }
    };
}

#[cfg(all(target_arch = "arm", target_os = "none", feature = "dual-core"))]
unsafe fn init_multicore_monitor(cpu_id: CpuId) {
    let current_vtor = CORE0_VTOR.load(Ordering::Acquire);
    let src = if current_vtor != 0 {
        current_vtor as *const u32
    } else {
        (*cortex_m::peripheral::SCB::PTR).vtor.read() as *const u32
    };
    let dest = match cpu_id {
        CpuId::Core1 => core::ptr::addr_of_mut!(CORE1_VECTOR_TABLE) as *mut u32,
        _ => return,
    };
    for i in 0..48 {
        core::ptr::write_volatile(dest.add(i), core::ptr::read_volatile(src.add(i)));
    }
    // Vector SYSTICK_IRQ is SysTick
    let handler = match cpu_id {
        CpuId::Core1 => systick_handler_core1 as *const () as u32,
        _ => return,
    };
    core::ptr::write_volatile(dest.add(SYSTICK_IRQ), handler);
    (*cortex_m::peripheral::SCB::PTR).vtor.write(dest as u32);
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
/// Initialize the vector table and configure interrupts for the specified core.
///
/// # Safety
///
/// This function must be called only once per core during early initialization.
pub unsafe fn init_vector_table(cpu_id: CpuId) {
    match cpu_id {
        CpuId::Core0 => {
            let vtor = (*cortex_m::peripheral::SCB::PTR).vtor.read();
            CORE0_VTOR.store(vtor, Ordering::Release);
        }
        CpuId::Core1 => {
            let current_vtor = CORE0_VTOR.load(Ordering::Acquire);
            if current_vtor == 0 {
                defmt::panic!("Core 0 VTOR must be initialized before Core 1");
            }
            #[cfg(feature = "dual-core")]
            {
                init_multicore_monitor(CpuId::Core1);
                use embassy_rp::interrupt::InterruptExt as _;
                embassy_rp::interrupt::SIO_IRQ_PROC1.enable();
            }
        }
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
/// Fallback stub for init_vector_table on non-ARM/non-bare-metal targets.
///
/// # Safety
///
/// This is a stub and is always safe to call.
pub unsafe fn init_vector_table(_cpu_id: CpuId) {}

/// Periodic SysTick exception handler for Core 0.
#[cfg(all(target_arch = "arm", target_os = "none"))]
#[exception]
unsafe fn SysTick() {
    #[allow(clippy::needless_range_loop)]
    for i in 1..NUM_CORES {
        if CORE_MONITORS[i].is_panicked() {
            defmt::panic!("Core {} panicked", i);
        }
    }

    CORE_MONITORS[0].check_liveness(CpuId::Core0);

    // Wake interactive wire shell or control loop whenever down-channel input is queued
    if ::wire::wire_has_pending_rx() {
        ::wire::WIRE_RX_SIGNAL.signal(());
    }
}

define_systick_handler!(systick_handler_core1, CORE1_VECTOR_TABLE, CpuId::Core1);

impl CoreMonitor for CoreStatus {
    fn check_liveness(&self, cpu_id: CpuId) {
        let _idx = cpu_id as usize;
        let now_ms = embassy_time::Instant::now().as_millis() as u32;
        let last_progress = self.last_executor_progress.load(Ordering::Acquire);
        let elapsed = now_ms.saturating_sub(last_progress);

        let timeout_ms = self.timeout_ms.load(Ordering::Acquire);
        let warn_pct = self.warn_threshold_pct.load(Ordering::Acquire);
        let warn_threshold = (timeout_ms * warn_pct) / 100;

        if self.stuck_detection_enabled.load(Ordering::Acquire) && elapsed >= timeout_ms {
            self.stuck_detected.store(true, Ordering::Release);

            #[cfg(all(target_arch = "arm", target_os = "none"))]
            {
                // Preempt the stack frame to find where we got stuck
                let sp: u32;
                unsafe {
                    core::arch::asm!("mov {}, sp", out(reg) sp);
                }
                let stack_ptr = sp as *const u32;
                let preempted_pc = unsafe { *stack_ptr.add(6) };
                let preempted_lr = unsafe { *stack_ptr.add(5) };

                defmt::error!(
                    "Core Monitor: STUCK TASK DETECTED on Core {}! Stalled for {}ms (threshold: {}ms). PC: {=u32:08x}, LR: {=u32:08x}. Triggering panic...",
                    _idx,
                    elapsed,
                    timeout_ms,
                    preempted_pc,
                    preempted_lr
                );
                defmt::panic!("stuck task");
            }
            #[cfg(not(all(target_arch = "arm", target_os = "none")))]
            {
                eprintln!(
                    "Warning: Stuck task detected on host! Stalled for {}ms (limit: {}ms)",
                    elapsed, timeout_ms
                );
                // Trigger stuck callback on host
                critical_section::with(|cs| {
                    if let Some(cb) = *ON_STUCK_DETECTED.borrow(cs).borrow() {
                        cb();
                    }
                });
            }
        } else if self.stuck_detection_enabled.load(Ordering::Acquire) && elapsed >= warn_threshold
        {
            let should_warn = {
                let last_warn = self.last_warn_time_ms.load(Ordering::Acquire);
                if now_ms.saturating_sub(last_warn) >= 1000 {
                    self.last_warn_time_ms.store(now_ms, Ordering::Release);
                    true
                } else {
                    false
                }
            };
            if should_warn {
                #[cfg(all(target_arch = "arm", target_os = "none"))]
                defmt::warn!(
                    "Core Monitor: Task execution stalled on Core {}! Stuck threshold: {}%, elapsed: {}ms",
                    _idx,
                    warn_pct,
                    elapsed
                );
                #[cfg(not(all(target_arch = "arm", target_os = "none")))]
                eprintln!(
                    "Warning: Heartbeat stalled! Stuck threshold: {}%, elapsed: {}ms",
                    warn_pct, elapsed
                );
            }
        }
    }

    fn last_progress(&self) -> u32 {
        self.last_executor_progress.load(Ordering::Acquire)
    }

    fn update_progress(&self, now_ms: u32) {
        self.last_executor_progress.store(now_ms, Ordering::Release);
    }

    fn is_enabled(&self) -> bool {
        self.stuck_detection_enabled.load(Ordering::Acquire)
    }

    fn is_stuck(&self) -> bool {
        self.stuck_detected.load(Ordering::Acquire)
    }

    fn is_panicked(&self) -> bool {
        self.panicked.load(Ordering::Acquire)
    }

    fn set_panicked(&self, panicked: bool) {
        self.panicked.store(panicked, Ordering::Release);
    }

    fn cpuid(&self) -> CpuId {
        self.cpu_id
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
/// Configures the Cortex-M MPU to guard the bottom of a core's stack.
///
/// Uses Region 0 to protect a 256-byte area at `guard_addr`. If the stack pointer
/// exceeds this boundary, it immediately triggers a HardFault rather than silently
/// corrupting memory.
pub fn configure_mpu_stack_guard(stack_top: u32, stack_size: usize) {
    let guard_addr = stack_top - stack_size as u32;
    let cp = unsafe { cortex_m::peripheral::Peripherals::steal() };
    let mpu = cp.MPU;

    unsafe {
        // Disable MPU during configuration
        mpu.ctrl.write(0);

        // Configure Region 0 to guard the stack bottom
        mpu.rnr.write(0);
        mpu.rbar.write(guard_addr);
        // RASR attribute:
        // - XN (bit 28): 1 (Execute-Never)
        // - AP (bits 26:24): 000 (No Access)
        // - TEX, C, B: 000, 1, 1 (SRAM cache/buffer attributes) -> bit 17=1, bit 16=1
        // - SIZE (bits 5:1): 7 (256 bytes)
        // - ENABLE (bit 0): 1
        // Value: (1 << 28) | (1 << 17) | (1 << 16) | (7 << 1) | 1 = 0x1003_000F
        mpu.rasr.write(0x1003_000F);

        // Enable MPU with PRIVDEFENA=1 (enables default memory map for privileged access,
        // so that the rest of flash/RAM is accessible normally).
        mpu.ctrl.write(1 | (1 << 2));
    }
    defmt::info!("MPU stack guard configured at 0x{:08x}", guard_addr);
}

/// Core 1 command enum.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub enum Core1Command {
    /// Panic command.
    Panic,
}

/// Core 1 command channel.
pub static CORE1_COMMAND_CHANNEL: embassy_sync::channel::Channel<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    Core1Command,
    4,
> = embassy_sync::channel::Channel::new();

/// Core 1 command task loop.
#[cfg(all(target_arch = "arm", target_os = "none"))]
#[embassy_executor::task]
#[allow(clippy::never_loop)]
pub async fn core1_command_task(
    rx: embassy_sync::channel::Receiver<
        'static,
        embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
        Core1Command,
        4,
    >,
) {
    loop {
        let cmd = rx.receive().await;
        match cmd {
            Core1Command::Panic => {
                defmt::panic!("Simulated Core 1 panic");
            }
        }
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
thread_local! {
    /// Thread-local storage to track last triggered test panic core for testing.
    pub static LAST_PANICKED_CORE: core::cell::Cell<Option<u32>> = const { core::cell::Cell::new(None) };
}

/// Trigger a panic/crash on a specific core.
pub fn trigger_core_panic(core_id: u32) -> Result<(), crate::cli::DefStr> {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    {
        if core_id == 1 {
            CORE1_COMMAND_CHANNEL
                .sender()
                .try_send(Core1Command::Panic)
                .map_err(|_| crate::def_str!("Failed to send command to Core 1"))?;
            Ok(())
        } else {
            defmt::panic!("Simulated Core 0 panic");
        }
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    {
        LAST_PANICKED_CORE.with(|cell| cell.set(Some(core_id)));
        Ok(())
    }
}

crate::subcommand_enum! {
    /// Subcommands for Core Monitor diagnostics.
    pub enum CoreMonitorSubcommand {
        /// Show status of all cores.
        Status,
        /// Trigger a crash/panic on a core.
        Crash,
    }
    "status, crash"
}

/// Lifecycle state label for a monitored CPU core in `core status` CLI tables.
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub enum CoreRowState {
    /// Core is actively progressing.
    Running,
    /// Core exceeded its stall timeout.
    Stuck,
    /// Core entered the panic handler.
    Panicked,
}

impl CoreRowState {
    fn label(self) -> crate::cli::table::FixedLabel {
        match self {
            Self::Panicked => crate::fixed_label!("Panicked"),
            Self::Stuck => crate::fixed_label!("Stuck"),
            Self::Running => crate::fixed_label!("Running"),
        }
    }
}

/// Formatted single-core status row for `core status` CLI output.
#[derive(Copy, Clone)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct CoreMonitorRow {
    /// Core index (`0` or `1`).
    pub cpuid: usize,
    /// Current core health state.
    pub state: CoreRowState,
    /// Last executor progress timestamp in milliseconds.
    pub last_progress_ms: u32,
    /// Whether the core is marked stuck.
    pub stuck: bool,
    /// Whether the core is marked panicked.
    pub panicked: bool,
    /// Configured stall timeout in milliseconds.
    pub timeout_ms: u32,
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl defmt::Format for CoreMonitorRow {
    fn format(&self, fmt: defmt::Formatter) {
        use crate::cli::table::{PadRight, PairCell};
        defmt::write!(
            fmt,
            "{}{}{}{}{}{}",
            PadRight(PairCell(crate::fixed_label!("Core"), self.cpuid), 6),
            PadRight(self.state.label(), 13),
            PadRight(self.last_progress_ms, 15),
            PadRight(self.stuck, 7),
            PadRight(self.panicked, 10),
            PairCell(self.timeout_ms, crate::fixed_label!("ms"))
        );
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none", feature = "deferred-strings")))]
impl core::fmt::Display for CoreMonitorRow {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        use crate::cli::table::{PadRight, PairCell};
        write!(
            f,
            "{}{}{}{}{}{}",
            PadRight(PairCell(crate::fixed_label!("Core"), self.cpuid), 6),
            PadRight(self.state.label(), 13),
            PadRight(self.last_progress_ms, 15),
            PadRight(self.stuck, 7),
            PadRight(self.panicked, 10),
            PairCell(self.timeout_ms, crate::fixed_label!("ms"))
        )
    }
}

/// Processes Core Monitor diagnostic CLI subcommands.
pub fn handle_core_monitor_cli<W: embedded_io::Write<Error = E>, E: embedded_io::Error, R>(
    _resolver: &R,
    subcommand: Option<CoreMonitorSubcommand>,
    core: Option<&str>,
    writer: &mut embedded_cli::writer::Writer<'_, W, E>,
) -> Result<(), crate::cli::DefStr> {
    let cmd = subcommand.ok_or_else(|| {
        crate::def_str!("Missing core monitor subcommand (expected: status, crash)")
    })?;

    match cmd {
        CoreMonitorSubcommand::Status => {
            crate::cli_writeln!(writer, "Core Monitor Status:");
            crate::cli_writeln!(
                writer,
                "Core  Status       Last Progress  Stuck  Panicked  Timeout"
            );
            crate::cli_writeln!(
                writer,
                "----------------------------------------------------------"
            );
            for status in CORE_MONITORS.iter().take(NUM_CORES) {
                let state = if status.is_panicked() {
                    CoreRowState::Panicked
                } else if status.is_stuck() {
                    CoreRowState::Stuck
                } else {
                    CoreRowState::Running
                };
                let row = CoreMonitorRow {
                    cpuid: status.cpu_id as usize,
                    state,
                    last_progress_ms: status.last_progress(),
                    stuck: status.is_stuck(),
                    panicked: status.is_panicked(),
                    timeout_ms: status.timeout_ms.load(Ordering::Acquire),
                };
                crate::cli_writeln!(writer, "{}", row);
            }
        }
        CoreMonitorSubcommand::Crash => {
            let core_str = core.ok_or_else(|| {
                crate::def_str!("Missing target core for crash (expected: core0, core1)")
            })?;
            let core_id = match core_str {
                "core0" => 0,
                "core1" => 1,
                _ => return crate::def_err!("Invalid core name (must be core0 or core1)"),
            };
            trigger_core_panic(core_id)?;
        }
    }
    Ok(())
}
