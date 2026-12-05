//! Raspberry Pi RP2040 SoC-specific ARM Cortex-M0+ debug hooks (`Rp2040TargetHooks`).
//!
//! # Hardware References & Attribution
//! Implemented from the public **Raspberry Pi RP2040 Datasheet**:
//! - **Section 2.8.2** (*Launching Code on Processor Core 1*): Core 1 starts in Mask Boot ROM
//!   (`< 0x1000_0000`) waiting on the SIO inter-processor mailbox FIFO (`cmds = [0, 0, 1, vector_table, sp, entry]`).
//!   Halting Core 1 inside Boot ROM during GDB attach stalls Core 0's `spawn_core1` handshake unless
//!   Core 1 is allowed to run through Boot ROM, and pulsing `PSM.frce_off.proc1` resets Core 1's BPU comparators.
//! - **Section 4.6.5** (*`TIMER: DBGPAUSE` Register at `0x4005_4000 + 0x2C`*): Controls whether the
//!   shared 1 MHz timer pauses when Core 0 (`DBG0`, bit 1) or Core 1 (`DBG1`, bit 2) enters Debug Halt.
//! - **Section 2.6.2** (*SRAM Memory Map*): 264 KB on-chip SRAM mapped at `0x2000_0000 .. 0x2004_2000`
//!   within the standard Cortex-M SRAM region (`0x2000_0000 .. 0x4000_0000`).

use crate::arm::{
    CORTEX_M_DEMCR_ADDR, CORTEX_M_DEMCR_VC_CORERESET_MASK, CORTEX_M_DHCSR_ADDR,
    CORTEX_M_DHCSR_DBGKEY_ENABLE, CORTEX_M_SRAM_END, CORTEX_M_SRAM_START,
    HALTED_SRAM_CACHE_LINE_BYTES, HALTED_SRAM_CACHE_TTL_MS,
};
use crate::targets::{ArmTargetHooks, SramCachePolicy, TargetCoreMmio};
use std::path::Path;
use std::thread;
use std::time::Duration;

/// RP2040 1 MHz hardware `TIMER.DBGPAUSE` register address (`0x4005_4000 + 0x2C`, RP2040 Datasheet 4.6.5).
pub const RP2040_TIMER_DBGPAUSE_ADDR: u64 = 0x4005_402C;

/// `TIMER.DBGPAUSE` value (`DBG0 = 1 << 1, DBG1 = 0`) pausing `embassy_time` when Core 0 halts
/// without freezing Core 0 `.await` timers when Core 1 is halted.
pub const RP2040_TIMER_DBGPAUSE_CORE0_ONLY: u32 = 0x0000_0002;

/// Bounded duration (`8 ms`) to let the RP2040 1 MHz hardware timer advance when single-stepping
/// across a `WFE`/`WFI` sleep hint so pending `embassy_time` alarms mature on the next executor poll.
pub const WFE_STEP_TIMER_ADVANCE_MS: u64 = 8;

/// Base XIP flash address on RP2040 (`0x1000_0000`) distinguishing Mask Boot ROM (`< 0x1000_0000`)
/// from user application Flash (`>= 0x1000_0000`).
pub const RP2040_FLASH_BASE_ADDR: u32 = 0x1000_0000;

/// Dual-core RP2040 target debug state machine managing Boot ROM Core 1 release, `TIMER.DBGPAUSE`,
/// and `PSM.frce_off.proc1` secondary comparator re-arming.
#[derive(Clone, Debug)]
pub struct Rp2040TargetHooks {
    core1_left_bootrom: bool,
    core1_may_be_halted_in_bootrom: bool,
}

impl Default for Rp2040TargetHooks {
    fn default() -> Self {
        Self::new()
    }
}

impl Rp2040TargetHooks {
    /// Construct a fresh [`Rp2040TargetHooks`] in initial post-reset Boot ROM state.
    pub const fn new() -> Self {
        Self {
            core1_left_bootrom: false,
            core1_may_be_halted_in_bootrom: true,
        }
    }

    /// Return `true` once Core 1 has been observed executing at or above [`RP2040_FLASH_BASE_ADDR`].
    pub const fn core1_left_bootrom(&self) -> bool {
        self.core1_left_bootrom
    }
}

impl ArmTargetHooks for Rp2040TargetHooks {
    fn target_kind(&self) -> &'static str {
        "rp2040"
    }

    fn sram_cache_policy(&self) -> SramCachePolicy {
        SramCachePolicy {
            sram_start: CORTEX_M_SRAM_START,
            sram_end: CORTEX_M_SRAM_END,
            line_bytes: HALTED_SRAM_CACHE_LINE_BYTES,
            ttl_ms: HALTED_SRAM_CACHE_TTL_MS,
        }
    }

    fn resolve_secondary_reset_trap_addr(&self, elf_path: Option<&Path>) -> Option<u64> {
        elf_path.and_then(|p| tool_common::resolve_breakpoint_target(p, "multicore.rs:247").ok())
    }

    fn on_target_reset(&mut self) {
        self.core1_left_bootrom = false;
        self.core1_may_be_halted_in_bootrom = true;
    }

    fn observe_core_pc(&mut self, core_idx: usize, pc: u32) {
        if core_idx == 1 {
            let norm_pc = pc & !1;
            if norm_pc >= RP2040_FLASH_BASE_ADDR {
                self.core1_left_bootrom = true;
                self.core1_may_be_halted_in_bootrom = false;
            } else {
                self.core1_may_be_halted_in_bootrom = true;
            }
        }
    }

    fn configure_debug_peripherals(&mut self, mmio: &mut dyn TargetCoreMmio) {
        let _ = mmio.write_word_32(
            0,
            RP2040_TIMER_DBGPAUSE_ADDR,
            RP2040_TIMER_DBGPAUSE_CORE0_ONLY,
        );
        if let Ok(demcr) = mmio.read_word_32(0, CORTEX_M_DEMCR_ADDR) {
            if (demcr & CORTEX_M_DEMCR_VC_CORERESET_MASK) != 0 {
                let _ = mmio.write_word_32(
                    0,
                    CORTEX_M_DEMCR_ADDR,
                    demcr & !CORTEX_M_DEMCR_VC_CORERESET_MASK,
                );
            }
        }
        let _ = mmio.flush_core(0);
    }

    fn needs_bootrom_release_check_on_resume(&self, core_idx: usize, core_count: usize) -> bool {
        core_idx == 0
            && core_count >= 2
            && !self.core1_left_bootrom
            && self.core1_may_be_halted_in_bootrom
    }

    fn release_secondary_bootrom_if_halted(&mut self, mmio: &mut dyn TargetCoreMmio) {
        if mmio.core_count() < 2 || !self.core1_may_be_halted_in_bootrom {
            return;
        }
        let Ok(halted) = mmio.core_halted(1) else {
            return;
        };
        if halted {
            let c1_pc = mmio.read_pc(1).unwrap_or(0) & !1;
            if c1_pc < RP2040_FLASH_BASE_ADDR {
                if let Ok(demcr) = mmio.read_word_32(1, CORTEX_M_DEMCR_ADDR) {
                    if (demcr & CORTEX_M_DEMCR_VC_CORERESET_MASK) != 0 {
                        let _ = mmio.write_word_32(
                            1,
                            CORTEX_M_DEMCR_ADDR,
                            demcr & !CORTEX_M_DEMCR_VC_CORERESET_MASK,
                        );
                    }
                }
                let _ = mmio.write_word_32(1, CORTEX_M_DHCSR_ADDR, CORTEX_M_DHCSR_DBGKEY_ENABLE);
                let _ = mmio.flush_core(1);
            } else {
                self.core1_left_bootrom = true;
            }
        }
        self.core1_may_be_halted_in_bootrom = false;
    }

    fn on_step_sleep_hint(&mut self, core_idx: usize, mmio: &mut dyn TargetCoreMmio) {
        if core_idx == 0 {
            let _ = mmio.write_word_32(0, RP2040_TIMER_DBGPAUSE_ADDR, 0);
            let _ = mmio.flush_core(0);
            thread::sleep(Duration::from_millis(WFE_STEP_TIMER_ADVANCE_MS));
            let _ = mmio.write_word_32(
                0,
                RP2040_TIMER_DBGPAUSE_ADDR,
                RP2040_TIMER_DBGPAUSE_CORE0_ONLY,
            );
        }
    }
}
