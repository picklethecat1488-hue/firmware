//! Architecture-neutral instruction set decoding and static control-flow analysis traits.
//!
//! Decouples instruction-level debugger optimizations—sleep-hint (`WFE`/`WFI`) detection,
//! single-step modified-register masks, and static range-step basic-block / loop fast-forwarding—
//! from transport and probe backends so additional instruction sets (e.g. RISC-V `RV32IMC` or
//! ARM `A32`) can plug into [`crate::server::DebugBackend`] alongside [`thumb::ThumbIsaBackend`].

pub mod thumb;

pub use thumb::{
    analyze_thumb_range_step, decode_arm_thumb_sleep_hint_len, supports_arm_hw_breakpoint_at,
    thumb16_dirty_core_regs, ThumbIsaBackend, MAX_STATIC_RANGE_ANALYSIS_BYTES,
    MIN_FAST_FORWARD_SEQ_STEPS, THUMB2_WFE_32_LE, THUMB2_WFI_32_LE, THUMB_BKPT_0_LE,
    THUMB_WFE_16_LE, THUMB_WFI_16_LE,
};

/// Architectural register-modification summary produced by [`InstructionSetBackend::step_dirty_regs`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StepDirtyRegs {
    /// Bitmask of general-purpose core register IDs (`bit r` for register `r` in `0..=14`) that
    /// may have been written by the stepped instruction.
    pub dirty_gpr_mask: u32,
    /// `true` if processor status flags (`xPSR` on ARM) may have changed during the step.
    pub dirty_status_reg: bool,
}

/// Pluggable instruction-set analyzer supporting single-step caching and range-step fast-forwarding.
pub trait InstructionSetBackend: Send + Sync {
    /// Human-readable instruction set identifier (e.g. `"thumb"`, `"thumb2"`).
    fn isa_name(&self) -> &'static str;

    /// Software breakpoint trap opcode bytes written to writable RAM when hardware comparators are unavailable.
    fn software_breakpoint_opcode(&self) -> &'static [u8];

    /// Return the architectural byte length (`2` or `4`) if `insn_bytes` begins with a low-power
    /// sleep-hint instruction (`WFE` / `WFI`) that would stall masked hardware single-stepping.
    fn decode_sleep_hint_len(&self, insn_bytes: &[u8]) -> Option<u32>;

    /// Conservatively identify which general-purpose registers and status flags could have been
    /// modified when stepping a single instruction from `pc` to `next_pc` with interrupts masked.
    ///
    /// Returns `None` when the instruction is unknown, system-level, or multi-register/trap-inducing,
    /// instructing the caller to invalidate the entire register cache conservatively.
    fn step_dirty_regs(
        &self,
        insn_bytes: &[u8],
        pc: u32,
        next_pc: u32,
        prev_status_reg: Option<u32>,
    ) -> Option<StepDirtyRegs>;

    /// Statically inspect `[range_start, range_end)` (`rom_bytes` starting at `range_start`) and
    /// return an optional hardware-breakpoint target address `target_pc` (`> cur_pc`, `<= range_end`)
    /// guaranteed to be reached under masked interrupts without escaping `[range_start, range_end]`
    /// or skipping any user/internal stop address in `stop_addrs`.
    fn analyze_range_step(
        &self,
        rom_bytes: &[u8],
        cur_pc: u32,
        range_start: u32,
        range_end: u32,
        stop_addrs: &[u32],
    ) -> Option<u32>;
}
