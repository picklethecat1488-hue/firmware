# 🔴 `[WORM-MUDDY-MINER-676]` host_debug gets stuck on attach/continue when FP_CTRL reads 0 FPB units after --reset or >4 Flash breakpoints

- **UUID**: `11055957-3f69-4256-ab69-f6aa98966142`
- **ID**: `WORM-MUDDY-MINER-676`
- **Status**: `OPEN`
- **Severity**: `HIGH`
- **Category**: `INFRASTRUCTURE`
- **Component**: `tools/host_debug`

#### Description

When host_debug serve starts with --reset (halted_on_reset=false), RP2040 PSM reset clears DHCSR.C_DEBUGEN to 0, causing core0.available_breakpoint_units() to read FP_CTRL as 0x0 -> Ok(0) (bp_units = [0, 0]). Every subsequent  Flash breakpoint fails with E0E ('breakpoint slot exhausted'), causing GDB to abort -exec-continue/-exec-next with ^error while VS Code Cortex-Debug stays stuck in Running state. Also >4 Flash breakpoints (e.g. 4 user breakpoints + 1 BL step-over return breakpoint) fail with E0E instead of MRU slot eviction/restoration.
