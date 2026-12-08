# 🟢 `[WORM-MUDDY-MINER-676]` host_debug gets stuck on attach/continue when FP_CTRL reads 0 FPB units after --reset or >4 Flash breakpoints

- **UUID**: `11055957-3f69-4256-ab69-f6aa98966142`
- **ID**: `WORM-MUDDY-MINER-676`
- **Status**: `CLOSED`
- **Severity**: `HIGH`
- **Category**: `INFRASTRUCTURE`
- **Component**: `tools/host_debug`
- **Resolved**: `2026-12-08 02:29:29 UTC`
- **Accepted**: `2026-12-08 02:29:32 UTC`

#### Description

When host_debug serve starts with --reset (halted_on_reset=false), RP2040 PSM reset clears DHCSR.C_DEBUGEN to 0, causing core0.available_breakpoint_units() to read FP_CTRL as 0x0 -> Ok(0) (bp_units = [0, 0]). Every subsequent  Flash breakpoint fails with E0E ('breakpoint slot exhausted'), causing GDB to abort -exec-continue/-exec-next with ^error while VS Code Cortex-Debug stays stuck in Running state. Also >4 Flash breakpoints (e.g. 4 user breakpoints + 1 BL step-over return breakpoint) fail with E0E instead of MRU slot eviction/restoration.

#### Attached Commits

- `ee1500ca`

#### Review Tasks & Functional Checklist

- [ ] Set Flash hardware breakpoint (hbreak main), hit stop, single-step, and cleanly detach over host.py gdb-proxy after --reset without E0E slot exhaustion | `arm-none-eabi-gdb --nx --batch -ex 'set sysroot /' -ex 'source .vscode/cortex_debug_init.gdb' -ex 'target extended-remote | python3 -u tools/host.py debug gdb-proxy --core 0' -ex 'monitor reset halt' -ex 'maintenance flush register-cache' -ex 'hbreak main' -ex 'continue' -ex 'next' -ex 'detach' target/active_target.elf` <!-- id:121de1ce -->
- [ ] Inspect host_debug stream logs to confirm zero false breakpoint slot exhaustion warnings when setting 1-4 Flash breakpoints | `python tools/host.py logs --stream debug --lines 30` <!-- id:3ad2b02a -->

#### Resolution Notes

Asserted DHCSR.C_DEBUGEN = 1 (preserving S_HALT) before probing FP_CTRL.NUM_CODE in ArmProbeDebugBackend::from_session, and added resolve_arm_hw_breakpoint_units + ArmCoreBreakpoints::new architectural fallback (4 comparators on ARMv6-M, 8 on ARMv7-M/ARMv8-M) when post-reset FP_CTRL returns Ok(0) or Err so Flash  breakpoints never fail with E0E after RP2040 PSM --reset.
