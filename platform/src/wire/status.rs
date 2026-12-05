//! Zero-SRAM wire lifecycle state (`TargetBootState`), `_XER_WIRE` constants, and status-flag codecs.

/// 12-byte magic signature (`"XER_WIRE\0\0\0\0"`) identifying `_XER_WIRE` in target SRAM.
pub const XER_WIRE_MAGIC: [u8; 12] = *b"XER_WIRE\0\0\0\0";

/// Layout version (`1`) of `XerWireControlBlock`.
pub const XER_WIRE_HEADER_VERSION: u16 = 1;

/// Canonical ELF symbol name of the SWD wire control block wrapping `_SEGGER_RTT`.
pub const XER_WIRE_SYMBOL_NAME: &str = "_XER_WIRE";

/// Exact byte size of `XerWireControlBlock` on 32-bit ARM Cortex-M targets (`32` bytes).
pub const XER_WIRE_TARGET_BYTES: usize = 32;

/// Bit flag in `_SEGGER_RTT.down_channels[0].flags` asserted when the target shell loop is idle.
pub const RTT_SHELL_IDLE_FLAG: u32 = 1 << 8;

/// Bit shift of the 2-bit [`TargetBootState`] field in `_SEGGER_RTT.down_channels[0].flags` (`bits 9..=10`).
pub const RTT_BOOT_STATE_SHIFT: u32 = 9;

/// Bitmask isolating the 2-bit [`TargetBootState`] field in `_SEGGER_RTT.down_channels[0].flags`.
pub const RTT_BOOT_STATE_MASK: u32 = 0x3 << RTT_BOOT_STATE_SHIFT;

/// Bit shift of the 16-bit wrapping idle-transition epoch in `_SEGGER_RTT.down_channels[0].flags`.
pub const RTT_SHELL_EPOCH_SHIFT: u32 = 16;

/// Mask preserving SEGGER RTT channel mode bits (`0..=1`).
pub const RTT_CHANNEL_MODE_MASK: u32 = 0x3;

/// Lifecycle boot status published by every target firmware binary.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[repr(u8)]
pub enum TargetBootState {
    /// Power-on or hardware reset prior to `Board::init`.
    Reset = 0,
    /// Target bootstrap task is initializing peripherals and domain controllers.
    Booting = 1,
    /// Target boot completed and main executor / runtime tasks are active.
    Ready = 2,
    /// Unrecoverable panic or fatal fault occurred.
    Faulted = 3,
}

impl TargetBootState {
    /// Convert a raw 2-bit code (`0..=3`) into a [`TargetBootState`].
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 0x3 {
            1 => Self::Booting,
            2 => Self::Ready,
            3 => Self::Faulted,
            _ => Self::Reset,
        }
    }

    /// Canonical lowercase status token serialized in `host_cli boot-status` and NDJSON events.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::Booting => "booting",
            Self::Ready => "ready",
            Self::Faulted => "faulted",
        }
    }

    /// Return `true` once the firmware binary has reached [`TargetBootState::Ready`].
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// Encode RTT `down_channels[0].flags` combining channel `mode`, `boot_state`, `idle` state, and wrapping `epoch`.
pub const fn encode_rtt_status_flags(
    mode: u32,
    boot_state: TargetBootState,
    idle: bool,
    epoch: u16,
) -> u32 {
    let base = mode & RTT_CHANNEL_MODE_MASK;
    let boot_bits = ((boot_state as u32) & 0x3) << RTT_BOOT_STATE_SHIFT;
    let idle_bit = if idle { RTT_SHELL_IDLE_FLAG } else { 0 };
    base | boot_bits | idle_bit | ((epoch as u32) << RTT_SHELL_EPOCH_SHIFT)
}

/// Encode RTT `down_channels[0].flags` combining channel `mode`, `idle` state, and wrapping `epoch` (with `Ready` when `idle` is true).
pub const fn encode_rtt_shell_flags(mode: u32, idle: bool, epoch: u16) -> u32 {
    let boot_state = if idle {
        TargetBootState::Ready
    } else {
        TargetBootState::Reset
    };
    encode_rtt_status_flags(mode, boot_state, idle, epoch)
}

/// Decode [`TargetBootState`] from a 32-bit RTT `down_channels[0].flags` word.
pub const fn decode_rtt_boot_state(flags: u32) -> TargetBootState {
    TargetBootState::from_bits((flags & RTT_BOOT_STATE_MASK) >> RTT_BOOT_STATE_SHIFT)
}

/// Decode `(is_idle, epoch)` from a 32-bit RTT `down_channels[0].flags` word.
pub const fn decode_rtt_shell_flags(flags: u32) -> (bool, u16) {
    let idle = (flags & RTT_SHELL_IDLE_FLAG) != 0;
    let epoch = (flags >> RTT_SHELL_EPOCH_SHIFT) as u16;
    (idle, epoch)
}
