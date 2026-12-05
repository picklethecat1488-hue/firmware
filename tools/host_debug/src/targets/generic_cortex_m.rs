//! Standard ARM Cortex-M (`ARMv6-M`, `ARMv7-M`, `ARMv8-M`) target hooks (`GenericCortexMTargetHooks`)
//! used for SoCs without RP2040-specific Boot ROM FIFO or `TIMER.DBGPAUSE` quirks (e.g. NXP MCX N947).

use crate::arm::{
    CORTEX_M_DEMCR_ADDR, CORTEX_M_DEMCR_VC_CORERESET_MASK, CORTEX_M_SRAM_END, CORTEX_M_SRAM_START,
    HALTED_SRAM_CACHE_LINE_BYTES, HALTED_SRAM_CACHE_TTL_MS,
};
use crate::targets::{ArmTargetHooks, SramCachePolicy, TargetCoreMmio};

/// Standard architectural ARM Cortex-M debug hook implementation.
#[derive(Copy, Clone, Debug, Default)]
pub struct GenericCortexMTargetHooks;

impl GenericCortexMTargetHooks {
    /// Construct a [`GenericCortexMTargetHooks`] instance.
    pub const fn new() -> Self {
        Self
    }
}

impl ArmTargetHooks for GenericCortexMTargetHooks {
    fn target_kind(&self) -> &'static str {
        "generic_cortex_m"
    }

    fn sram_cache_policy(&self) -> SramCachePolicy {
        SramCachePolicy {
            sram_start: CORTEX_M_SRAM_START,
            sram_end: CORTEX_M_SRAM_END,
            line_bytes: HALTED_SRAM_CACHE_LINE_BYTES,
            ttl_ms: HALTED_SRAM_CACHE_TTL_MS,
        }
    }

    fn configure_debug_peripherals(&mut self, mmio: &mut dyn TargetCoreMmio) {
        if let Ok(demcr) = mmio.read_word_32(0, CORTEX_M_DEMCR_ADDR) {
            if (demcr & CORTEX_M_DEMCR_VC_CORERESET_MASK) != 0 {
                let _ = mmio.write_word_32(
                    0,
                    CORTEX_M_DEMCR_ADDR,
                    demcr & !CORTEX_M_DEMCR_VC_CORERESET_MASK,
                );
                let _ = mmio.flush_core(0);
            }
        }
    }
}
