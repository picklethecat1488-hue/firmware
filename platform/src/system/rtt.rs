//! SWD Real-Time Transfer (`_SEGGER_RTT`) ring buffers wrapped by `platform::wire` (`_XER_WIRE`).
//!
//! Preserves a standard SEGGER RTT Channel 0 (`"Terminal"`) control block in target SRAM so
//! external SEGGER RTT clients remain backward-compatible for interactive CLI bringup when
//! `deferred-strings` is disabled (`--no-default-features`), while `_XER_WIRE` multiplexes
//! `defmt`, `cli`, and control packets over Channel 0 Up and Down.

#![deny(missing_docs)]
#![allow(static_mut_refs)]

#[cfg(all(target_arch = "arm", target_os = "none"))]
use crate::defmt_logger::{RttProtocol, RttWriter};

/// Capacity in bytes of the shared SWD RTT Channel 0 Up ring buffer (`36_864` bytes = 36 KiB).
pub const RTT_UP_BUF_SIZE: usize = 36_864;

/// Capacity in bytes of the shared SWD RTT Channel 0 Down ring buffer (`512` bytes).
pub const RTT_DOWN_BUF_SIZE: usize = 512;

#[cfg(all(target_arch = "arm", target_os = "none"))]
const MODE_NON_BLOCKING_TRIM: usize = 1;

/// SEGGER RTT control block header (`1` Up channel + `1` Down channel on `"Terminal"`).
#[repr(C)]
pub struct RttHeader {
    /// Standard `"SEGGER RTT\0\0\0\0\0\0"` identifier string.
    pub id: [u8; 16],
    /// Number of target-to-host up channels (`1`).
    pub max_up_channels: usize,
    /// Number of host-to-target down channels (`1`).
    pub max_down_channels: usize,
    /// Target-to-host ring buffer channel descriptors.
    pub up_channels: [crate::defmt_logger::Channel; 1],
    /// Host-to-target ring buffer channel descriptors.
    pub down_channels: [crate::defmt_logger::Channel; 1],
}

unsafe impl Sync for RttHeader {}

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[no_mangle]
#[used]
/// Standard SEGGER RTT control block wrapped in memory by [`crate::wire::_XER_WIRE`].
pub static mut _SEGGER_RTT: RttHeader = RttHeader {
    id: *b"SEGGER RTT\0\0\0\0\0\0",
    max_up_channels: 1,
    max_down_channels: 1,
    up_channels: [crate::defmt_logger::Channel {
        name: TERMINAL_NAME.as_ptr(),
        buffer: unsafe { RTT_UP_BUFFER.as_mut_ptr() },
        size: RTT_UP_BUF_SIZE,
        write: core::sync::atomic::AtomicUsize::new(0),
        read: core::sync::atomic::AtomicUsize::new(0),
        flags: core::sync::atomic::AtomicUsize::new(MODE_NON_BLOCKING_TRIM),
    }],
    down_channels: [crate::defmt_logger::Channel {
        name: TERMINAL_NAME.as_ptr(),
        buffer: unsafe { RTT_DOWN_BUFFER.as_mut_ptr() },
        size: RTT_DOWN_BUF_SIZE,
        write: core::sync::atomic::AtomicUsize::new(0),
        read: core::sync::atomic::AtomicUsize::new(0),
        flags: core::sync::atomic::AtomicUsize::new(MODE_NON_BLOCKING_TRIM),
    }],
};

#[cfg(all(target_arch = "arm", target_os = "none"))]
static mut RTT_UP_BUFFER: [u8; RTT_UP_BUF_SIZE] = [0u8; RTT_UP_BUF_SIZE];

#[cfg(all(target_arch = "arm", target_os = "none"))]
static mut RTT_DOWN_BUFFER: [u8; RTT_DOWN_BUF_SIZE] = [0u8; RTT_DOWN_BUF_SIZE];

#[cfg(all(target_arch = "arm", target_os = "none"))]
static TERMINAL_NAME: [u8; 9] = *b"Terminal\0";

/// Reads raw bytes from `_SEGGER_RTT.down_channels[0]`.
pub fn read_rtt(buf: &mut [u8]) -> usize {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        _SEGGER_RTT.down_channels[0].read(buf)
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    {
        let _ = buf;
        0
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
pub(crate) unsafe fn flush_rtt_raw() {
    _SEGGER_RTT.up_channels[0].flush();
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
struct TargetDefmtSink;

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl RttWriter for TargetDefmtSink {
    fn write_all(&self, bytes: &[u8]) {
        unsafe {
            if let Some(writer) = crate::defmt_logger::ACTIVE_WRITER {
                writer.write_all(bytes);
            }
        }
    }

    fn flush(&self) {
        unsafe {
            if let Some(writer) = crate::defmt_logger::ACTIVE_WRITER {
                writer.flush();
            }
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
static DEFMT_ENCODER: RttProtocol<TargetDefmtSink> = RttProtocol::new(TargetDefmtSink);

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[defmt::global_logger]
struct Logger;

#[cfg(all(target_arch = "arm", target_os = "none"))]
unsafe impl defmt::Logger for Logger {
    fn acquire() {
        DEFMT_ENCODER.acquire();
    }
    unsafe fn write(bytes: &[u8]) {
        DEFMT_ENCODER.write(bytes);
    }
    unsafe fn flush() {
        DEFMT_ENCODER.flush();
    }
    unsafe fn release() {
        DEFMT_ENCODER.release();
    }
}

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

/// Read the current `(boot_state, shell_idle, epoch)` snapshot from `_SEGGER_RTT.down_channels[0].flags`.
pub fn current_rtt_status() -> (TargetBootState, bool, u16) {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        let raw = _SEGGER_RTT.down_channels[0]
            .flags
            .load(core::sync::atomic::Ordering::Acquire) as u32;
        let boot_state = decode_rtt_boot_state(raw);
        let (idle, epoch) = decode_rtt_shell_flags(raw);
        (boot_state, idle, epoch)
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    {
        (TargetBootState::Reset, false, 0)
    }
}

/// Update `_SEGGER_RTT.down_channels[0].flags` [`TargetBootState`] and return `(state, idle, epoch)`.
pub fn set_rtt_boot_state(state: TargetBootState) -> (TargetBootState, bool, u16) {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        let prev = _SEGGER_RTT.down_channels[0]
            .flags
            .load(core::sync::atomic::Ordering::Relaxed) as u32;
        let mode = prev & RTT_CHANNEL_MODE_MASK;
        let (was_idle, prev_epoch) = decode_rtt_shell_flags(prev);
        let next_idle = if matches!(state, TargetBootState::Faulted) {
            false
        } else {
            was_idle
        };
        let next_flags = encode_rtt_status_flags(mode, state, next_idle, prev_epoch) as usize;
        _SEGGER_RTT.down_channels[0]
            .flags
            .store(next_flags, core::sync::atomic::Ordering::Release);
        (state, next_idle, prev_epoch)
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    {
        (state, false, 0)
    }
}

/// Update `_SEGGER_RTT.down_channels[0].flags` shell-idle bit (advancing `epoch` on `!was_idle -> idle`)
/// and return `(boot_state, idle, epoch)`.
pub fn set_rtt_shell_idle(idle: bool) -> (TargetBootState, bool, u16) {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        let prev = _SEGGER_RTT.down_channels[0]
            .flags
            .load(core::sync::atomic::Ordering::Relaxed) as u32;
        let mode = prev & RTT_CHANNEL_MODE_MASK;
        let prev_boot = decode_rtt_boot_state(prev);
        let next_boot = if matches!(prev_boot, TargetBootState::Faulted) {
            TargetBootState::Faulted
        } else if idle {
            TargetBootState::Ready
        } else {
            prev_boot
        };
        let (was_idle, prev_epoch) = decode_rtt_shell_flags(prev);
        let next_epoch = if idle && !was_idle {
            prev_epoch.wrapping_add(1)
        } else {
            prev_epoch
        };
        let next_flags = encode_rtt_status_flags(mode, next_boot, idle, next_epoch) as usize;
        _SEGGER_RTT.down_channels[0]
            .flags
            .store(next_flags, core::sync::atomic::Ordering::Release);
        (next_boot, idle, next_epoch)
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    {
        let boot = if idle {
            TargetBootState::Ready
        } else {
            TargetBootState::Reset
        };
        (boot, idle, u16::from(idle))
    }
}

/// Check if `_SEGGER_RTT.down_channels[0]` has unread bytes.
pub fn rtt_has_input() -> bool {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        let write = _SEGGER_RTT.down_channels[0]
            .write
            .load(core::sync::atomic::Ordering::Acquire);
        let read = _SEGGER_RTT.down_channels[0]
            .read
            .load(core::sync::atomic::Ordering::Relaxed);
        read != write
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    false
}
