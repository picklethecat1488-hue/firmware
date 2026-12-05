//! ARM T32 (16-bit Thumb and 32-bit Thumb-2) instruction parser and static range-step analyzer.
//!
//! # Architectural Specifications & Attribution
//! All instruction bitfields, branch immediate sign-extensions (`I1`/`I2` `J1`/`J2` reconstruction),
//! `IT`-block flag semantics, and Flash Patch & Breakpoint (`FPB`/`BPU`) address comparator bounds
//! in this module are implemented directly from the public ARM architectural specifications:
//! - **ARMv6-M Architecture Reference Manual** (*ARM DDI 0419E*):
//!   - Section A5.2: *16-bit Thumb instruction encoding*
//!   - Section A5.3: *32-bit Thumb instruction encoding (`BL`, `B.W` / `UDF.W` / `MSR` / `MRS`)*
//!   - Section A6.7.75 / A6.7.76: *`WFE` (`0xBF20`) and `WFI` (`0xBF30`) hint encodings*
//!   - Section C1.8: *Breakpoint Unit (`BPU`, `BP_COMPn` `< 0x2000_0000` Code-region limit)*
//! - **ARMv7-M Architecture Reference Manual** (*ARM DDI 0403E*) & **ARMv8-M Architecture Reference Manual** (*ARM DDI 0553B*):
//!   - Section A5.2 / C2.2: *16-bit Thumb data-processing, special data, load/store, and `CBZ`/`CBNZ` encodings*
//!   - Section A5.3 / C2.3: *32-bit Thumb-2 `B<cond>.W` (`T3`), `B.W` (`T4`), modified-immediate ALU, load/store single & dual, and coprocessor/FPU encodings*
//!   - Section A7.7.259 / A7.7.261: *32-bit `WFE.W` (`0xF3AF_8002`) and `WFI.W` (`0xF3AF_8003`)*

use crate::arch::ProcessorArch;
use crate::isa::{InstructionSetBackend, StepDirtyRegs};
use std::collections::BTreeSet;

/// Exclusive upper address bound for ARMv6-M BPU v1 hardware comparators (`0x2000_0000`, ARM DDI 0419E C1.8).
pub const ARMV6M_HW_BP_LIMIT: u64 = 0x2000_0000;

/// Little-endian encoding of 16-bit Thumb `BKPT #0` (`0xBE00`, ARM DDI 0419E A6.7.12).
pub const THUMB_BKPT_0_LE: [u8; 2] = [0x00, 0xBE];

/// Little-endian encoding of 16-bit Thumb `WFE` (`0xBF20`, ARM DDI 0419E A6.7.75).
pub const THUMB_WFE_16_LE: [u8; 2] = [0x20, 0xBF];

/// Little-endian encoding of 16-bit Thumb `WFI` (`0xBF30`, ARM DDI 0419E A6.7.76).
pub const THUMB_WFI_16_LE: [u8; 2] = [0x30, 0xBF];

/// Little-endian encoding of 32-bit Thumb-2 `WFE.W` (`0xF3AF_8002`, ARM DDI 0403E A7.7.259).
pub const THUMB2_WFE_32_LE: [u8; 4] = [0xAF, 0xF3, 0x02, 0x80];

/// Little-endian encoding of 32-bit Thumb-2 `WFI.W` (`0xF3AF_8003`, ARM DDI 0403E A7.7.261).
pub const THUMB2_WFI_32_LE: [u8; 4] = [0xAF, 0xF3, 0x03, 0x80];

/// Maximum byte span (`4096` bytes) statically decoded by [`analyze_thumb_range_step`].
pub const MAX_STATIC_RANGE_ANALYSIS_BYTES: usize = 4096;

/// Minimum sequential instruction count (`3`) required to amortize programming a temporary FPB
/// comparator over instruction-by-instruction stepping.
pub const MIN_FAST_FORWARD_SEQ_STEPS: usize = 3;

/// Architectural register index for Stack Pointer (`SP` / `r13`).
const REG_SP: u16 = 13;

/// Architectural register index for Link Register (`LR` / `r14`).
const REG_LR: u16 = 14;

/// Architectural register index for Program Counter (`PC` / `r15`).
const REG_PC: u16 = 15;

/// First halfword threshold (`0xE800`) distinguishing 16-bit Thumb instructions (`< 0xE800`) from
/// 32-bit Thumb-2 two-halfword instructions (`>= 0xE800`, ARM DDI 0403E A5.1).
const THUMB32_PREFIX_MIN: u16 = 0xE800;

/// Return `true` if the ARM hardware FPB/BPU for `arch` can match instruction fetches at `addr`.
pub const fn supports_arm_hw_breakpoint_at(arch: ProcessorArch, addr: u64) -> bool {
    match arch {
        ProcessorArch::Armv6m => addr < ARMV6M_HW_BP_LIMIT,
        ProcessorArch::Armv7m | ProcessorArch::Armv8m => addr <= u32::MAX as u64,
    }
}

/// Return the architectural byte width (`2` or `4`) if `insn_bytes` starts with an ARM Thumb / Thumb-2
/// `WFE` or `WFI` low-power sleep-hint instruction (`WORM-LITHE-ENCHYTRAEID-678`).
pub fn decode_arm_thumb_sleep_hint_len(insn_bytes: &[u8]) -> Option<u32> {
    if insn_bytes.len() >= 2
        && (insn_bytes[0..2] == THUMB_WFE_16_LE || insn_bytes[0..2] == THUMB_WFI_16_LE)
    {
        return Some(2);
    }
    if insn_bytes.len() >= 4
        && (insn_bytes[0..4] == THUMB2_WFE_32_LE || insn_bytes[0..4] == THUMB2_WFI_32_LE)
    {
        return Some(4);
    }
    None
}

/// Compute `(dirty_gpr_mask, dirty_xpsr)` for a 16-bit Thumb instruction (`hw < 0xE800`) stepped
/// with `DHCSR.C_MASKINTS = 1` from `pc` to `next_pc` (ARM DDI 0419E Section A5.2).
///
/// Bit `r` (`0..=14`) in `dirty_gpr_mask` is `1` when core register `r` (`r0..r12, sp, lr`) may
/// have been modified by `hw`. Returns `None` for 32-bit Thumb-2 prefixes (`>= 0xE800`), system/trap
/// instructions (`SVC`, `UDF`, `BKPT`, `CPS`), `EXC_RETURN` in Handler mode, or unexpected `PC`
/// jumps so the caller conservatively refreshes all registers.
pub fn thumb16_dirty_core_regs(
    hw: u16,
    pc: u32,
    next_pc: u32,
    prev_xpsr: Option<u32>,
) -> Option<(u32, bool)> {
    const XPSR_IPSR_MASK: u32 = 0x0000_01FF;
    const XPSR_IT_MASK: u32 = 0x0600_FC00;
    const NON_CODE_PC_MIN: u32 = 0xF000_0000;

    if hw >= THUMB32_PREFIX_MIN || next_pc >= NON_CODE_PC_MIN {
        return None;
    }
    let in_it_block = prev_xpsr.map(|x| (x & XPSR_IT_MASK) != 0).unwrap_or(true);
    let in_handler = prev_xpsr.map(|x| (x & XPSR_IPSR_MASK) != 0).unwrap_or(true);
    let seq_next = next_pc == pc.wrapping_add(2);

    match hw >> 12 {
        // A5.2.1: Shift (immediate), add, subtract, move (`LSL`, `LSR`, `ASR`, `ADD`, `SUB` 3-reg/imm3).
        0x0 | 0x1 => seq_next.then_some((1u32 << (hw & 0x7), true)),
        // A5.2.1: Move/compare/add/subtract 8-bit immediate (`MOVS`, `CMP`, `ADDS`, `SUBS`).
        0x2 | 0x3 => {
            if !seq_next {
                return None;
            }
            let is_cmp_imm = (hw & 0xF800) == 0x2800;
            let mask = if is_cmp_imm {
                0
            } else {
                1u32 << ((hw >> 8) & 0x7)
            };
            Some((mask, true))
        }
        // A5.2.2 / A5.2.3 / A5.2.4: Data-processing, special data/branch-exchange, and PC-relative `LDR`.
        0x4 => {
            if (hw & 0x0800) != 0 {
                // `LDR Rt, [PC, #imm8]` (A5.2.4)
                return seq_next.then_some((1u32 << ((hw >> 8) & 0x7), in_it_block));
            }
            if (hw & 0x0C00) == 0 {
                // 16-bit ALU register data-processing (`Rdn = hw & 0x7`, A5.2.2)
                return seq_next.then_some((1u32 << (hw & 0x7), true));
            }
            match (hw >> 8) & 0x3 {
                0x0 => {
                    // `ADD Rdn, Rm` high-register form (A5.2.3)
                    let rdn = ((hw & 0x0080) >> 4) | (hw & 0x7);
                    if rdn == REG_PC {
                        None
                    } else {
                        seq_next.then_some((1u32 << rdn, in_it_block))
                    }
                }
                0x1 => {
                    // `CMP Rn, Rm` high-register form (A5.2.3)
                    seq_next.then_some((0, true))
                }
                0x2 => {
                    // `MOV Rd, Rm` high-register form (A5.2.3)
                    let rd = ((hw & 0x0080) >> 4) | (hw & 0x7);
                    if rd == REG_PC {
                        (!in_handler).then_some((0, in_it_block))
                    } else {
                        seq_next.then_some((1u32 << rd, in_it_block))
                    }
                }
                _ => {
                    // `BX Rm` / `BLX Rm` (A5.2.3); reject in Handler mode where `EXC_RETURN` unstacks r0..r3/r12/lr/pc/xpsr.
                    if in_handler {
                        None
                    } else {
                        let mask = if (hw & 0x0080) != 0 {
                            1u32 << REG_LR
                        } else {
                            0
                        };
                        Some((mask, in_it_block))
                    }
                }
            }
        }
        // A5.2.4: Load/store register offset (`STR`, `STRH`, `STRB`, `LDRSB`, `LDR`, `LDRH`, `LDRB`, `LDRSH`).
        0x5 => {
            if !seq_next {
                return None;
            }
            let is_store = (hw & 0x0E00) <= 0x0400;
            let mask = if is_store { 0 } else { 1u32 << (hw & 0x7) };
            Some((mask, in_it_block))
        }
        // A5.2.4: Load/store word/byte/halfword immediate offset (`Rt = hw & 0x7`).
        0x6..=0x8 => {
            if !seq_next {
                return None;
            }
            let is_store = (hw & 0x0800) == 0;
            let mask = if is_store { 0 } else { 1u32 << (hw & 0x7) };
            Some((mask, in_it_block))
        }
        // A5.2.4: Load/store SP-relative (`Rt = (hw >> 8) & 0x7`).
        0x9 => {
            if !seq_next {
                return None;
            }
            let is_store = (hw & 0x0800) == 0;
            let mask = if is_store {
                0
            } else {
                1u32 << ((hw >> 8) & 0x7)
            };
            Some((mask, in_it_block))
        }
        // A5.2.5: Generate PC-relative / SP-relative address (`ADR Rd, label` / `ADD Rd, SP, #imm8`).
        0xA => seq_next.then_some((1u32 << ((hw >> 8) & 0x7), in_it_block)),
        // A5.2.5: Miscellaneous 16-bit instructions (`ADD/SUB SP`, `PUSH`, `POP`, `CBZ`/`CBNZ`, `SXTH`/`UXTB`, `REV`).
        0xB => {
            if (hw & 0xFF00) == 0xB000 || (hw & 0xFE00) == 0xB400 {
                seq_next.then_some((1u32 << REG_SP, in_it_block))
            } else if (hw & 0xFE00) == 0xBC00 {
                let writes_pc = (hw & 0x0100) != 0;
                if (writes_pc && in_handler) || (!writes_pc && !seq_next) {
                    None
                } else {
                    Some((((hw as u32) & 0x00FF) | (1u32 << REG_SP), in_it_block))
                }
            } else if (hw & 0xF500) == 0xB100 {
                // ARMv7-M / ARMv8-M `CBZ` / `CBNZ`
                Some((0, in_it_block))
            } else if (hw & 0xFF00) == 0xB200 || (hw & 0xFF00) == 0xBA00 {
                seq_next.then_some((1u32 << (hw & 0x7), in_it_block))
            } else {
                None
            }
        }
        // A5.2.5: `STMIA Rn!, {reglist}` / `LDMIA Rn!, {reglist}`.
        0xC => {
            if !seq_next {
                return None;
            }
            let rn_bit = 1u32 << ((hw >> 8) & 0x7);
            if (hw & 0x0800) == 0 {
                Some((rn_bit, in_it_block))
            } else {
                Some((((hw as u32) & 0x00FF) | rn_bit, in_it_block))
            }
        }
        // A5.2.6: Conditional branch `B<cond> label` (`0xD000..0xDDFF`), excluding `UDF` (`0xDE..`) and `SVC` (`0xDF..`).
        0xD => {
            if (hw & 0x0E00) == 0x0E00 {
                None
            } else {
                Some((0, in_it_block))
            }
        }
        // A5.2.6: Unconditional 16-bit branch `B label` (`0xE000..0xE7FF`).
        0xE => Some((0, in_it_block)),
        _ => None,
    }
}

/// Static control-flow classification of a single Thumb / Thumb-2 instruction for range-step analysis.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum ThumbFlowKind {
    /// Fall-through instruction of byte width `2` or `4` that never branches or traps.
    Sequential(u32),
    /// Direct PC-relative conditional branch (`B<cond>`, `B<cond>.W`, `CBZ`, `CBNZ`).
    CondBranch { target: u32, fallthrough: u32 },
    /// Direct PC-relative unconditional branch (`B`, `B.W`) that does not link (`LR` untouched).
    UncondBranch { target: u32 },
    /// Indirect jump, call (`BL`/`BLX`), `PC`-writing load/ALU, sleep hint, or system trap requiring
    /// instruction-level stepping rather than hardware fast-forwarding.
    StopBefore,
}

/// Classify a single 16-bit Thumb or 32-bit Thumb-2 instruction at `insn_pc` into [`ThumbFlowKind`].
fn classify_thumb_insn_for_fast_forward(
    arch: ProcessorArch,
    insn_pc: u32,
    bytes: &[u8],
) -> ThumbFlowKind {
    if bytes.len() < 2 || decode_arm_thumb_sleep_hint_len(bytes).is_some() {
        return ThumbFlowKind::StopBefore;
    }
    let hw1 = u16::from_le_bytes([bytes[0], bytes[1]]);
    if hw1 < THUMB32_PREFIX_MIN {
        return match hw1 >> 12 {
            0x0..=0x3 => ThumbFlowKind::Sequential(2),
            0x4 => {
                if (hw1 & 0x0800) != 0 || (hw1 & 0x0C00) == 0 {
                    return ThumbFlowKind::Sequential(2);
                }
                match (hw1 >> 8) & 0x3 {
                    0x0 | 0x2 => {
                        let rd = ((hw1 & 0x0080) >> 4) | (hw1 & 0x7);
                        if rd == REG_PC {
                            ThumbFlowKind::StopBefore
                        } else {
                            ThumbFlowKind::Sequential(2)
                        }
                    }
                    0x1 => ThumbFlowKind::Sequential(2),
                    _ => ThumbFlowKind::StopBefore,
                }
            }
            0x5..=0xA | 0xC => ThumbFlowKind::Sequential(2),
            0xB => {
                // `ADD/SUB SP`, `PUSH`, `SXTH`/`UXTB`, `REV`, `POP` without `PC`, or `NOP` (`0xBF00`).
                if (hw1 & 0xFF00) == 0xB000
                    || (hw1 & 0xFE00) == 0xB400
                    || (hw1 & 0xFF00) == 0xB200
                    || (hw1 & 0xFF00) == 0xBA00
                    || (hw1 & 0xFF00) == 0xBC00
                    || hw1 == 0xBF00
                {
                    ThumbFlowKind::Sequential(2)
                } else if (hw1 & 0xF500) == 0xB100 {
                    // `CBZ` / `CBNZ` (`imm6 = i:imm5:'0'`, ARM DDI 0403E A7.7.21)
                    let imm6 = (((hw1 >> 9) & 1) << 6) | (((hw1 >> 3) & 0x1F) << 1);
                    ThumbFlowKind::CondBranch {
                        target: insn_pc.wrapping_add(4).wrapping_add(imm6 as u32),
                        fallthrough: insn_pc.wrapping_add(2),
                    }
                } else {
                    ThumbFlowKind::StopBefore
                }
            }
            0xD => {
                if (hw1 & 0x0E00) == 0x0E00 {
                    ThumbFlowKind::StopBefore
                } else {
                    // `B<cond>` encoding T1 (`SignExtend(imm8:'0') + PC + 4`)
                    let off = ((hw1 as i8) as i32) * 2;
                    let target = (insn_pc as i64 + 4 + off as i64) as u32;
                    ThumbFlowKind::CondBranch {
                        target,
                        fallthrough: insn_pc.wrapping_add(2),
                    }
                }
            }
            0xE => {
                // `B` encoding T2 (`SignExtend(imm11:'0') + PC + 4`)
                let raw11 = (hw1 & 0x07FF) as i32;
                let sext11 = (raw11 << 21) >> 21;
                let target = (insn_pc as i64 + 4 + (sext11 * 2) as i64) as u32;
                ThumbFlowKind::UncondBranch { target }
            }
            _ => ThumbFlowKind::StopBefore,
        };
    }

    if bytes.len() < 4 {
        return ThumbFlowKind::StopBefore;
    }
    let hw2 = u16::from_le_bytes([bytes[2], bytes[3]]);
    if (hw1 & 0xF800) == 0xF000 && (hw2 & 0x8000) != 0 {
        if (hw2 & 0xD000) == 0x9000 {
            // 32-bit `B.W` encoding T4 (`I1 = NOT(J1 EOR S); I2 = NOT(J2 EOR S)`, ARM DDI 0403E A7.7.12)
            let s = ((hw1 >> 10) & 1) as i32;
            let imm10 = (hw1 & 0x03FF) as i32;
            let j1 = ((hw2 >> 13) & 1) as i32;
            let j2 = ((hw2 >> 11) & 1) as i32;
            let imm11 = (hw2 & 0x07FF) as i32;
            let i1 = (!(j1 ^ s)) & 1;
            let i2 = (!(j2 ^ s)) & 1;
            let raw25 = (s << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1);
            let off = (raw25 << 7) >> 7;
            return ThumbFlowKind::UncondBranch {
                target: (insn_pc as i64 + 4 + off as i64) as u32,
            };
        }
        if (hw2 & 0xD000) == 0x8000 && ((hw1 >> 6) & 0xF) < 14 {
            // 32-bit `B<cond>.W` encoding T3 (`S:J2:J1:imm6:imm11:'0'`, ARM DDI 0403E A7.7.12)
            let s = ((hw1 >> 10) & 1) as i32;
            let imm6 = (hw1 & 0x003F) as i32;
            let j1 = ((hw2 >> 13) & 1) as i32;
            let j2 = ((hw2 >> 11) & 1) as i32;
            let imm11 = (hw2 & 0x07FF) as i32;
            let raw21 = (s << 20) | (j2 << 19) | (j1 << 18) | (imm6 << 12) | (imm11 << 1);
            let off = (raw21 << 11) >> 11;
            return ThumbFlowKind::CondBranch {
                target: (insn_pc as i64 + 4 + off as i64) as u32,
                fallthrough: insn_pc.wrapping_add(4),
            };
        }
        return ThumbFlowKind::StopBefore;
    }

    if arch == ProcessorArch::Armv6m {
        // ARMv6-M supports only 32-bit `BL`, `DMB`/`DSB`/`ISB`, and `MRS`/`MSR` (ARM DDI 0419E A5.3).
        return ThumbFlowKind::StopBefore;
    }

    // ARMv7-M / ARMv8-M 32-bit sequential Thumb-2 encodings (excluding any `PC` destination):
    if ((hw1 & 0xF800) == 0xF000 || (hw1 & 0xF800) == 0xF200) && (hw2 & 0x8000) == 0 {
        let rd = (hw2 >> 8) & 0xF;
        return if rd == REG_PC {
            ThumbFlowKind::StopBefore
        } else {
            ThumbFlowKind::Sequential(4)
        };
    }
    if (hw1 & 0xFE00) == 0xF800 {
        let rt = (hw2 >> 12) & 0xF;
        return if rt == REG_PC {
            ThumbFlowKind::StopBefore
        } else {
            ThumbFlowKind::Sequential(4)
        };
    }
    if (hw1 & 0xFE40) == 0xE800 {
        return if (hw2 & 0x8000) != 0 {
            ThumbFlowKind::StopBefore
        } else {
            ThumbFlowKind::Sequential(4)
        };
    }
    if (hw1 & 0xFE40) == 0xE840 {
        let rt = (hw2 >> 12) & 0xF;
        let rt2 = (hw2 >> 8) & 0xF;
        return if rt == REG_PC || rt2 == REG_PC {
            ThumbFlowKind::StopBefore
        } else {
            ThumbFlowKind::Sequential(4)
        };
    }
    if (hw1 & 0xFC00) == 0xEA00
        || (hw1 & 0xFF80) == 0xFA00
        || (hw1 & 0xFF00) == 0xFB00
        || (hw1 & 0xEC00) == 0xEC00
    {
        let rd = (hw2 >> 8) & 0xF;
        return if (hw1 & 0xEC00) != 0xEC00 && rd == REG_PC {
            ThumbFlowKind::StopBefore
        } else {
            ThumbFlowKind::Sequential(4)
        };
    }
    ThumbFlowKind::StopBefore
}

/// Statically analyze `[range_start, range_end)` instruction bytes (`rom_bytes` starting at `range_start`)
/// to determine a safe hardware FPB fast-forward target `target_pc` (`> cur_pc`, `<= range_end`) that
/// `cur_pc` is guaranteed to reach under `DHCSR.C_MASKINTS = 1` without escaping `[range_start, range_end]`
/// or bypassing any address in `stop_addrs`.
pub fn analyze_thumb_range_step(
    arch: ProcessorArch,
    rom_bytes: &[u8],
    cur_pc: u32,
    range_start: u32,
    range_end: u32,
    stop_addrs: &[u32],
) -> Option<u32> {
    let pc = cur_pc & !1;
    let start = range_start & !1;
    let end = range_end & !1;
    if pc < start || pc >= end || (pc & 1) != 0 {
        return None;
    }
    let span = (end - start) as usize;
    if span == 0 || span > MAX_STATIC_RANGE_ANALYSIS_BYTES || rom_bytes.len() < span {
        return None;
    }
    if stop_addrs.contains(&pc) {
        return None;
    }

    // 1. Whole-range closed-subgraph check (fast-forwards straight through inline loops & local branches to `end`).
    if supports_arm_hw_breakpoint_at(arch, end as u64)
        && !stop_addrs.iter().any(|&bp| bp > pc && bp < end)
    {
        let mut valid_boundaries = BTreeSet::new();
        let mut decoded = Vec::new();
        let mut cursor = start;
        let mut linear_ok = true;
        while cursor < end {
            valid_boundaries.insert(cursor);
            let off = (cursor - start) as usize;
            let flow = classify_thumb_insn_for_fast_forward(arch, cursor, &rom_bytes[off..span]);
            let step_len = match flow {
                ThumbFlowKind::Sequential(n) => n,
                ThumbFlowKind::CondBranch { fallthrough, .. } => fallthrough.wrapping_sub(cursor),
                ThumbFlowKind::UncondBranch { .. } => {
                    let hw1 = u16::from_le_bytes([rom_bytes[off], rom_bytes[off + 1]]);
                    if hw1 < THUMB32_PREFIX_MIN {
                        2
                    } else {
                        4
                    }
                }
                ThumbFlowKind::StopBefore => {
                    linear_ok = false;
                    break;
                }
            };
            if step_len == 0 || cursor.saturating_add(step_len) > end {
                linear_ok = false;
                break;
            }
            decoded.push((cursor, flow, cursor + step_len));
            cursor += step_len;
        }

        if linear_ok && cursor == end && valid_boundaries.contains(&pc) {
            let mut has_exit_to_end = false;
            let mut all_edges_closed = true;
            for &(insn_pc, flow, next_seq) in &decoded {
                match flow {
                    ThumbFlowKind::Sequential(_) => {
                        if next_seq == end {
                            has_exit_to_end = true;
                        } else if !valid_boundaries.contains(&next_seq) {
                            all_edges_closed = false;
                            break;
                        }
                    }
                    ThumbFlowKind::CondBranch {
                        target,
                        fallthrough,
                    } => {
                        if target == end || fallthrough == end {
                            has_exit_to_end = true;
                        }
                        let target_ok = target == end
                            || (target >= start
                                && target < end
                                && valid_boundaries.contains(&target));
                        let fall_ok = fallthrough == end || valid_boundaries.contains(&fallthrough);
                        if !target_ok || !fall_ok {
                            all_edges_closed = false;
                            break;
                        }
                    }
                    ThumbFlowKind::UncondBranch { target } => {
                        if target == end {
                            has_exit_to_end = true;
                        } else if target < start
                            || target >= end
                            || !valid_boundaries.contains(&target)
                        {
                            all_edges_closed = false;
                            break;
                        } else if target <= insn_pc {
                            // Reject unconditional self/backward spin loops (`loop {}`) unless a
                            // conditional branch in `[target, insn_pc]` provides an exit condition.
                            let has_loop_guard = decoded.iter().any(|&(cand_pc, cand_flow, _)| {
                                cand_pc >= target
                                    && cand_pc <= insn_pc
                                    && matches!(cand_flow, ThumbFlowKind::CondBranch { .. })
                            });
                            if !has_loop_guard {
                                all_edges_closed = false;
                                break;
                            }
                        }
                    }
                    ThumbFlowKind::StopBefore => {
                        all_edges_closed = false;
                        break;
                    }
                }
            }
            if all_edges_closed && has_exit_to_end && end > pc.saturating_add(4) {
                return Some(end);
            }
        }
    }

    // 2. Straight-line sequential prefix check up to the first branch / `BL` / `end`.
    let mut seq_pc = pc;
    let mut seq_steps = 0usize;
    while seq_pc < end {
        if seq_pc > pc && stop_addrs.contains(&seq_pc) {
            break;
        }
        let off = (seq_pc - start) as usize;
        match classify_thumb_insn_for_fast_forward(arch, seq_pc, &rom_bytes[off..span]) {
            ThumbFlowKind::Sequential(len) if seq_pc.saturating_add(len) <= end => {
                seq_pc += len;
                seq_steps += 1;
            }
            _ => break,
        }
    }
    if seq_steps >= MIN_FAST_FORWARD_SEQ_STEPS && supports_arm_hw_breakpoint_at(arch, seq_pc as u64)
    {
        return Some(seq_pc);
    }
    None
}

/// Concrete [`InstructionSetBackend`] for ARM T32 (`ARMv6-M` Thumb and `ARMv7-M` / `ARMv8-M` Thumb-2).
#[derive(Copy, Clone, Debug)]
pub struct ThumbIsaBackend {
    arch: ProcessorArch,
}

impl ThumbIsaBackend {
    /// Construct a [`ThumbIsaBackend`] specialized for the given ARM Cortex-M [`ProcessorArch`].
    pub const fn new(arch: ProcessorArch) -> Self {
        Self { arch }
    }
}

impl InstructionSetBackend for ThumbIsaBackend {
    fn isa_name(&self) -> &'static str {
        match self.arch {
            ProcessorArch::Armv6m => "thumb",
            ProcessorArch::Armv7m | ProcessorArch::Armv8m => "thumb2",
        }
    }

    fn software_breakpoint_opcode(&self) -> &'static [u8] {
        &THUMB_BKPT_0_LE
    }

    fn decode_sleep_hint_len(&self, insn_bytes: &[u8]) -> Option<u32> {
        decode_arm_thumb_sleep_hint_len(insn_bytes)
    }

    fn step_dirty_regs(
        &self,
        insn_bytes: &[u8],
        pc: u32,
        next_pc: u32,
        prev_status_reg: Option<u32>,
    ) -> Option<StepDirtyRegs> {
        if insn_bytes.len() < 2 {
            return None;
        }
        let hw = u16::from_le_bytes([insn_bytes[0], insn_bytes[1]]);
        let (dirty_gpr_mask, dirty_status_reg) =
            thumb16_dirty_core_regs(hw, pc, next_pc, prev_status_reg)?;
        Some(StepDirtyRegs {
            dirty_gpr_mask,
            dirty_status_reg,
        })
    }

    fn analyze_range_step(
        &self,
        rom_bytes: &[u8],
        cur_pc: u32,
        range_start: u32,
        range_end: u32,
        stop_addrs: &[u32],
    ) -> Option<u32> {
        analyze_thumb_range_step(
            self.arch,
            rom_bytes,
            cur_pc,
            range_start,
            range_end,
            stop_addrs,
        )
    }
}
