//! Target-specific ARM microcontroller debug hooks, bootrom state machines, and SRAM cache policies.
//!
//! Isolates SoC-specific debug peripheral quirks (such as Raspberry Pi RP2040's `TIMER.DBGPAUSE`,
//! Mask Boot ROM Core 1 FIFO wake sequence, and `PSM.frce_off.proc1` BPU comparator resets) from
//! the generic ARM Cortex-M debug architecture in [`crate::arm`].

pub mod generic_cortex_m;
pub mod rp2040;

pub use generic_cortex_m::GenericCortexMTargetHooks;
pub use rp2040::{
    Rp2040TargetHooks, RP2040_FLASH_BASE_ADDR, RP2040_TIMER_DBGPAUSE_ADDR,
    RP2040_TIMER_DBGPAUSE_CORE0_ONLY, WFE_STEP_TIMER_ADVANCE_MS,
};

use std::path::Path;

/// Inclusive/exclusive SRAM caching parameters governing [`crate::arm::HaltedSramCache`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SramCachePolicy {
    /// Inclusive lower byte address eligible for halted SRAM line caching.
    pub sram_start: u64,
    /// Exclusive upper byte address eligible for halted SRAM line caching (excludes MMIO).
    pub sram_end: u64,
    /// Power-of-two cache line byte width (`256` bytes by default).
    pub line_bytes: usize,
    /// Maximum cache line age in milliseconds during a single halt before re-fetching over SWD.
    pub ttl_ms: u64,
}

/// Minimal per-core MMIO & register primitive interface passed to [`ArmTargetHooks`] callbacks
/// so target-specific boot/timer hooks are decoupled from `probe_rs::Session` and unit-testable.
pub trait TargetCoreMmio {
    /// Return the number of cores exposed by the debug session.
    fn core_count(&self) -> usize;

    /// Return `true` if `core_idx` is currently in Debug Halt state.
    fn core_halted(&mut self, core_idx: usize) -> Result<bool, String>;

    /// Read the architectural Program Counter (`PC` / `r15`) of `core_idx`.
    fn read_pc(&mut self, core_idx: usize) -> Result<u32, String>;

    /// Read a 32-bit word at `addr` from `core_idx`'s memory view.
    fn read_word_32(&mut self, core_idx: usize, addr: u64) -> Result<u32, String>;

    /// Write a 32-bit word `value` at `addr` through `core_idx`'s memory view.
    fn write_word_32(&mut self, core_idx: usize, addr: u64, value: u32) -> Result<(), String>;

    /// Flush queued SWD/DAP transactions on `core_idx` and synchronize status if needed.
    fn flush_core(&mut self, core_idx: usize) -> Result<(), String>;
}

/// Pluggable SoC-specific ARM Cortex-M debug behavior hook interface.
pub trait ArmTargetHooks: Send {
    /// Canonical target hook identifier (e.g. `"rp2040"`, `"generic_cortex_m"`).
    fn target_kind(&self) -> &'static str;

    /// Return the halted SRAM cache line geometry and address range for this MCU.
    fn sram_cache_policy(&self) -> SramCachePolicy;

    /// Optionally resolve an internal Core 0 helper breakpoint address from `elf_path` used to
    /// re-arm secondary-core FPB comparators after an SoC power-on/reset pulse.
    fn resolve_secondary_reset_trap_addr(&self, _elf_path: Option<&Path>) -> Option<u64> {
        None
    }

    /// Reset internal boot-flow tracking state when the MCU undergoes reset.
    fn on_target_reset(&mut self) {}

    /// Observe a sampled or halted `pc` (Thumb bit cleared) on `core_idx` to track bootrom exit.
    fn observe_core_pc(&mut self, _core_idx: usize, _pc: u32) {}

    /// Configure SoC debug-pause registers (e.g. hardware timer pause masks) and clear reset vector catches.
    fn configure_debug_peripherals(&mut self, mmio: &mut dyn TargetCoreMmio);

    /// Release a secondary core if an early dual-core GDB attach halted it inside Mask Boot ROM
    /// prior to application multicore bringup.
    fn release_secondary_bootrom_if_halted(&mut self, _mmio: &mut dyn TargetCoreMmio) {}

    /// Return `true` when resuming `core_idx` requires checking [`Self::release_secondary_bootrom_if_halted`].
    fn needs_bootrom_release_check_on_resume(&self, _core_idx: usize, _core_count: usize) -> bool {
        false
    }

    /// Advance or unpause SoC hardware timers if needed while single-stepping past a `WFE`/`WFI` instruction.
    fn on_step_sleep_hint(&mut self, _core_idx: usize, _mmio: &mut dyn TargetCoreMmio) {}
}

/// Construct the appropriate [`ArmTargetHooks`] implementation for `chip`.
pub fn create_arm_target_hooks(chip: &str) -> Box<dyn ArmTargetHooks> {
    if chip.eq_ignore_ascii_case("rp2040") {
        Box::new(Rp2040TargetHooks::new())
    } else {
        Box::new(GenericCortexMTargetHooks::new())
    }
}
