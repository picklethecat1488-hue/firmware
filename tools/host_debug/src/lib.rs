//! Dual-core `probe-rs` GDB Remote Serial Protocol (RSP) server and non-intrusive memory bridge.
//!
//! Exposes independent per-core GDB RSP TCP endpoints (`--gdb-core0-port`, `--gdb-core1-port`)
//! alongside a non-halting `:50000` memory bridge (`--rtt-bridge-port`) over a single shared
//! [`DebugBackend`]. Architecture-specific register layouts (`target.xml` rendered via Rinja),
//! instruction-set analyzers ([`isa`]), SoC target hooks ([`targets`]), and ARM Cortex-M hardware
//! FPB / SRAM `BKPT #0` management live in [`arch`], [`isa`], [`targets`], and [`arm`].

#![deny(missing_docs)]

pub mod arch;
pub mod arm;
pub mod isa;
pub mod probe_status;
pub mod rsp;
pub mod server;
pub mod session;
pub mod targets;

pub use arch::{
    parse_expedited_regnums_from_target_xml, MemoryRegionDescriptor, MemoryRegionKind,
    ProcessorArch, RegisterDescriptor, RegisterFeatureGroup, TargetArchProfile,
    TargetRegisterLayout,
};
pub use arm::{
    are_hw_breakpoint_registers_armed, build_arm_cortex_m_memory_regions,
    build_arm_cortex_m_register_layout, default_arm_hw_breakpoint_units,
    ensure_core_debug_enabled_for_fpb, resolve_arm_hw_breakpoint_units, ArmBreakpointManager,
    ArmCoreBreakpoints, ArmHardwareOps, HaltedSramCache, DEFAULT_ARMV6M_FPB_UNITS,
    DEFAULT_ARMV7M_ARMV8M_FPB_UNITS,
};
pub use isa::{
    analyze_thumb_range_step, decode_arm_thumb_sleep_hint_len, supports_arm_hw_breakpoint_at,
    thumb16_dirty_core_regs, InstructionSetBackend, StepDirtyRegs, ThumbIsaBackend,
};
pub use rsp::{
    decode_hex, encode_hex, extract_next_rsp_frame, format_rsp_packet, RspAction, RspCoreHandler,
    RspFrame, RspReplyCode,
};
pub use server::{
    run_debug_server_with_backend, start_debug_server_with_backend, DebugBackend,
    DebugServerConfig, DebugServerEvent, DebugServerHandle,
};
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
pub use session::open_probe_session_with_retry;
pub use session::{retry_probe_attach, PROBE_ATTACH_MAX_ATTEMPTS, PROBE_ATTACH_RETRY_DELAY_MS};
pub use targets::{
    create_arm_target_hooks, ArmTargetHooks, GenericCortexMTargetHooks, Rp2040TargetHooks,
    SramCachePolicy, TargetCoreMmio,
};
