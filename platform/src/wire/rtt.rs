//! Transport-gated SWD Real-Time Transfer (`_SEGGER_RTT`) ring buffers wrapped by `_XER_WIRE`.
//!
//! Compiled ONLY when the `swd-rtt` Cargo feature is enabled, and instantiated in SRAM ONLY
//! by boards whose `board.toml` stream descriptors select `"swd"` via [`declare_swd_rtt_transport!`].

#![deny(missing_docs)]
#![allow(static_mut_refs)]

use crate::codec::WireControlOp;
use crate::mux::{WireByteLink, WireEndpoint};
use crate::status::{
    decode_rtt_boot_state, decode_rtt_shell_flags, encode_rtt_status_flags, TargetBootState,
    RTT_CHANNEL_MODE_MASK,
};
use crate::WireRuntimeBackend;
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicUsize, Ordering};

const MODE_MASK: usize = 0b11;

/// Flag indicating block-if-full RTT write mode.
pub const MODE_BLOCK_IF_FULL: usize = 2;

/// Flag indicating non-blocking ring-buffer RTT write mode.
pub const MODE_NON_BLOCKING_TRIM: usize = 1;

/// Default SWD RTT Channel 0 Up ring capacity (`36_864` bytes = 36 KiB) when `up_size` is omitted.
pub const DEFAULT_SWD_RTT_UP_BUF_SIZE: usize = 36_864;

/// Default SWD RTT Channel 0 Down ring capacity (`512` bytes) when `down_size` is omitted.
pub const DEFAULT_SWD_RTT_DOWN_BUF_SIZE: usize = 512;

/// Maximum duration in microseconds to block in write/flush mode before dropping logs (`2` ms).
const MAX_WRITE_TIMEOUT_US: u64 = 2_000;

/// Consecutive timeout counter to detect debugger detachment and fall back to non-blocking.
static CONSECUTIVE_TIMEOUTS: AtomicU32 = AtomicU32::new(0);

/// Maximum consecutive timeouts before assuming the debugger detached and falling back (`200` ms).
const MAX_TIMEOUTS: u32 = 100;

/// Single SEGGER RTT SPSC ring-buffer channel descriptor (`24` bytes on 32-bit targets).
#[repr(C)]
pub struct Channel {
    /// Null-terminated ASCII channel name pointer (e.g. `"Terminal\0"`).
    pub name: *const u8,
    /// Pointer to the backing ring buffer in SRAM.
    pub buffer: *mut u8,
    /// Byte capacity of `buffer`.
    pub size: usize,
    /// Producer write index cursor (`0..size`).
    pub write: AtomicUsize,
    /// Consumer read index cursor (`0..size`).
    pub read: AtomicUsize,
    /// Mode bits (`[1:0]`) plus optional lifecycle status/idle/epoch bits on `down_channels[0]`.
    pub flags: AtomicUsize,
}

unsafe impl Sync for Channel {}

impl Channel {
    /// Write all bytes to the RTT channel with bounded debugger timeout fallback.
    pub fn write_all(&self, mut bytes: &[u8]) {
        let start = embassy_time::Instant::now();
        let mut timed_out = false;
        while !bytes.is_empty() {
            let consumed = if self.host_is_connected() {
                self.blocking_write(bytes)
            } else {
                self.nonblocking_write(bytes)
            };
            if consumed != 0 {
                bytes = &bytes[consumed..];
            } else if start.elapsed().as_micros() > MAX_WRITE_TIMEOUT_US {
                timed_out = true;
                break;
            }
        }

        if timed_out {
            let consecutive = CONSECUTIVE_TIMEOUTS.load(Ordering::Relaxed) + 1;
            CONSECUTIVE_TIMEOUTS.store(consecutive, Ordering::Relaxed);
            if consecutive > MAX_TIMEOUTS {
                self.flags.store(MODE_NON_BLOCKING_TRIM, Ordering::Relaxed);
                CONSECUTIVE_TIMEOUTS.store(0, Ordering::Relaxed);
            }
        } else {
            CONSECUTIVE_TIMEOUTS.store(0, Ordering::Relaxed);
        }
    }

    /// Perform a single non-wrapping/wrapping bounded write up to currently free ring capacity.
    pub fn blocking_write(&self, bytes: &[u8]) -> usize {
        if bytes.is_empty() {
            return 0;
        }
        let read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        let available = self.available_buffer_size(read, write);
        if available == 0 {
            return 0;
        }
        self.write_impl(bytes, write, available)
    }

    /// Atomically enqueue `frame` in its entirety (`true`), or write `0` bytes (`false`) if the
    /// ring buffer cannot hold the entire frame without tearing.
    pub fn try_write_frame_atomic(&self, frame: &[u8]) -> bool {
        if frame.is_empty() {
            return true;
        }
        if frame.len() >= self.size {
            return false;
        }
        if self.host_is_connected() {
            let start = embassy_time::Instant::now();
            loop {
                let read = self.read.load(Ordering::Acquire);
                let write = self.write.load(Ordering::Acquire);
                let avail = self.contiguous_or_wrapped_free(read, write);
                if avail >= frame.len() {
                    let _ = self.write_impl(frame, write, avail);
                    CONSECUTIVE_TIMEOUTS.store(0, Ordering::Relaxed);
                    return true;
                }
                if start.elapsed().as_micros() > MAX_WRITE_TIMEOUT_US {
                    let consecutive = CONSECUTIVE_TIMEOUTS.load(Ordering::Relaxed) + 1;
                    CONSECUTIVE_TIMEOUTS.store(consecutive, Ordering::Relaxed);
                    if consecutive > MAX_TIMEOUTS {
                        let prev = self.flags.load(Ordering::Relaxed);
                        self.flags.store(
                            (prev & !MODE_MASK) | MODE_NON_BLOCKING_TRIM,
                            Ordering::Release,
                        );
                        CONSECUTIVE_TIMEOUTS.store(0, Ordering::Relaxed);
                    }
                    return false;
                }
            }
        } else {
            let read = self.read.load(Ordering::Acquire);
            let write = self.write.load(Ordering::Acquire);
            let avail = self.contiguous_or_wrapped_free(read, write);
            if avail < frame.len() {
                return false;
            }
            let _ = self.write_impl(frame, write, avail);
            true
        }
    }

    fn contiguous_or_wrapped_free(&self, read_cursor: usize, write_cursor: usize) -> usize {
        if read_cursor > write_cursor {
            read_cursor - write_cursor - 1
        } else {
            (self.size - write_cursor) + read_cursor - 1
        }
    }

    fn nonblocking_write(&self, bytes: &[u8]) -> usize {
        let write = self.write.load(Ordering::Acquire);
        self.write_impl(bytes, write, self.size)
    }

    fn write_impl(&self, bytes: &[u8], cursor: usize, available: usize) -> usize {
        let len = bytes.len().min(available);
        unsafe {
            if cursor + len > self.size {
                let pivot = self.size - cursor;
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.buffer.add(cursor), pivot);
                core::ptr::copy_nonoverlapping(bytes.as_ptr().add(pivot), self.buffer, len - pivot);
            } else {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.buffer.add(cursor), len);
            }
        }
        self.write
            .store(cursor.wrapping_add(len) % self.size, Ordering::Release);
        len
    }

    /// Read up to `bytes.len()` contiguous bytes from the RTT channel, advancing `read`.
    pub fn read(&self, bytes: &mut [u8]) -> usize {
        if bytes.is_empty() {
            return 0;
        }
        let write = self.write.load(Ordering::Acquire);
        let read = self.read.load(Ordering::Relaxed);
        if read == write {
            return 0;
        }

        let len = if write > read {
            write - read
        } else {
            self.size - read
        }
        .min(bytes.len());

        unsafe {
            core::ptr::copy_nonoverlapping(self.buffer.add(read), bytes.as_mut_ptr(), len);
        }
        self.read.store((read + len) % self.size, Ordering::Release);
        len
    }

    /// Return `true` when unread bytes are queued in this channel.
    #[inline]
    pub fn has_data(&self) -> bool {
        self.read.load(Ordering::Relaxed) != self.write.load(Ordering::Acquire)
    }

    /// Wait up to `MAX_WRITE_TIMEOUT_US` for an attached blocking host reader to drain the ring.
    pub fn flush(&self) {
        if !self.host_is_connected() {
            return;
        }
        let start = embassy_time::Instant::now();
        let mut timed_out = false;
        while self.read.load(Ordering::Relaxed) != self.write.load(Ordering::Relaxed) {
            if start.elapsed().as_micros() > MAX_WRITE_TIMEOUT_US {
                timed_out = true;
                break;
            }
        }

        if timed_out {
            let consecutive = CONSECUTIVE_TIMEOUTS.load(Ordering::Relaxed) + 1;
            CONSECUTIVE_TIMEOUTS.store(consecutive, Ordering::Relaxed);
            if consecutive > MAX_TIMEOUTS {
                self.flags.store(MODE_NON_BLOCKING_TRIM, Ordering::Relaxed);
                CONSECUTIVE_TIMEOUTS.store(0, Ordering::Relaxed);
            }
        } else {
            CONSECUTIVE_TIMEOUTS.store(0, Ordering::Relaxed);
        }
    }

    fn host_is_connected(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & MODE_MASK == MODE_BLOCK_IF_FULL
    }

    fn available_buffer_size(&self, read_cursor: usize, write_cursor: usize) -> usize {
        if read_cursor > write_cursor {
            read_cursor - write_cursor - 1
        } else if read_cursor == 0 {
            self.size - write_cursor - 1
        } else {
            self.size - write_cursor
        }
    }
}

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
    pub up_channels: [Channel; 1],
    /// Host-to-target ring buffer channel descriptors.
    pub down_channels: [Channel; 1],
}

unsafe impl Sync for RttHeader {}

/// Memory-mapped SWD wire descriptor wrapping `_SEGGER_RTT` Channel 0 Up and Down ring buffers.
#[repr(C)]
pub struct XerWireControlBlock {
    /// Fixed `"XER_WIRE\0\0\0\0"` magic header verified by `host_cli` before polling.
    pub magic: [u8; 12],
    /// Structural layout version (`XER_WIRE_HEADER_VERSION = 1`).
    pub header_version: u16,
    /// Active runtime-negotiated maximum frame payload length in bytes.
    pub negotiated_mtu: AtomicU16,
    /// Cumulative count of outbound wire frames dropped when the up-channel ring was full.
    pub dropped_up_frames: AtomicU32,
    /// Pointer to the underlying `_SEGGER_RTT` control block in target SRAM.
    pub rtt_header: *mut RttHeader,
    /// Pointer to `_SEGGER_RTT.up_channels[0]` carrying multiplexed target-to-host frames.
    pub up_channel: *mut Channel,
    /// Pointer to `_SEGGER_RTT.down_channels[0]` carrying host-to-target frames (and raw RTT CLI fallback).
    pub down_channel: *mut Channel,
}

unsafe impl Sync for XerWireControlBlock {}

struct SwdRttLinkView {
    wire_block: *mut XerWireControlBlock,
}

impl WireByteLink for SwdRttLinkView {
    fn write_frame_atomic(&self, framed_bytes: &[u8]) -> bool {
        unsafe {
            let block = &*self.wire_block;
            let ok = (*block.up_channel).try_write_frame_atomic(framed_bytes);
            if !ok {
                let prev = block.dropped_up_frames.load(Ordering::Relaxed);
                block
                    .dropped_up_frames
                    .store(prev.wrapping_add(1), Ordering::Relaxed);
            }
            ok
        }
    }

    fn read_rx_bytes(&self, out: &mut [u8]) -> usize {
        unsafe { (*(*self.wire_block).down_channel).read(out) }
    }

    fn has_pending_rx(&self) -> bool {
        unsafe { (*(*self.wire_block).down_channel).has_data() }
    }
}

unsafe impl Send for SwdRttLinkView {}
unsafe impl Sync for SwdRttLinkView {}

/// Concrete [`WireRuntimeBackend`] binding a board's `_XER_WIRE` + `_SEGGER_RTT` SRAM control blocks.
pub struct SwdRttWireBackend<const ALLOW_RAW_CLI_FALLBACK: bool> {
    wire_block: *mut XerWireControlBlock,
    endpoint: WireEndpoint<ALLOW_RAW_CLI_FALLBACK>,
}

unsafe impl<const ALLOW_RAW_CLI_FALLBACK: bool> Send for SwdRttWireBackend<ALLOW_RAW_CLI_FALLBACK> {}
unsafe impl<const ALLOW_RAW_CLI_FALLBACK: bool> Sync for SwdRttWireBackend<ALLOW_RAW_CLI_FALLBACK> {}

impl<const ALLOW_RAW_CLI_FALLBACK: bool> SwdRttWireBackend<ALLOW_RAW_CLI_FALLBACK> {
    /// Bind `wire_block` (`_XER_WIRE` wrapping `_SEGGER_RTT`) into a static [`SwdRttWireBackend`].
    pub const fn new(wire_block: *mut XerWireControlBlock) -> Self {
        Self {
            wire_block,
            endpoint: WireEndpoint::new(),
        }
    }

    #[inline]
    fn link_view(&self) -> SwdRttLinkView {
        SwdRttLinkView {
            wire_block: self.wire_block,
        }
    }

    fn current_rtt_status(&self) -> (TargetBootState, bool, u16) {
        unsafe {
            let raw = (*(*self.wire_block).down_channel)
                .flags
                .load(Ordering::Acquire) as u32;
            let boot = decode_rtt_boot_state(raw);
            let (idle, epoch) = decode_rtt_shell_flags(raw);
            (boot, idle, epoch)
        }
    }

    #[inline]
    fn sync_mtu(&self) {
        unsafe {
            (*self.wire_block)
                .negotiated_mtu
                .store(self.endpoint.negotiated_mtu(), Ordering::Relaxed);
        }
    }
}

impl<const ALLOW_RAW_CLI_FALLBACK: bool> WireRuntimeBackend
    for SwdRttWireBackend<ALLOW_RAW_CLI_FALLBACK>
{
    fn is_dummy(&self) -> bool {
        false
    }

    fn write_stream(&self, stream_id: u8, payload: &[u8]) {
        let link = self.link_view();
        self.endpoint.send_stream(&link, stream_id, payload);
        self.sync_mtu();
    }

    fn flush_up(&self) {
        unsafe {
            (*(*self.wire_block).up_channel).flush();
        }
    }

    fn has_pending_rx(&self) -> bool {
        let link = self.link_view();
        self.endpoint.has_pending_cli_or_rx(&link)
    }

    fn read_cli(&self, buf: &mut [u8]) -> usize {
        let link = self.link_view();
        let n = self
            .endpoint
            .read_cli(&link, buf, || self.current_rtt_status());
        self.sync_mtu();
        n
    }

    fn poll_control(&self) {
        let link = self.link_view();
        let _ = self.endpoint.poll_rx(&link, || self.current_rtt_status());
        self.sync_mtu();
    }

    fn set_boot_state(&self, state: TargetBootState) {
        let (boot_state, shell_idle, epoch) = unsafe {
            let down = &*(*self.wire_block).down_channel;
            let prev = down.flags.load(Ordering::Relaxed) as u32;
            let mode = prev & RTT_CHANNEL_MODE_MASK;
            let (was_idle, prev_epoch) = decode_rtt_shell_flags(prev);
            let next_idle = if matches!(state, TargetBootState::Faulted) {
                false
            } else {
                was_idle
            };
            let next_flags = encode_rtt_status_flags(mode, state, next_idle, prev_epoch) as usize;
            down.flags.store(next_flags, Ordering::Release);
            (state, next_idle, prev_epoch)
        };
        let link = self.link_view();
        let _ = self.endpoint.send_control(
            &link,
            &WireControlOp::StatusSnapshot {
                boot_state,
                shell_idle,
                epoch,
            },
        );
    }

    fn set_shell_idle(&self, idle: bool) {
        let (boot_state, shell_idle, epoch) = unsafe {
            let down = &*(*self.wire_block).down_channel;
            let prev = down.flags.load(Ordering::Relaxed) as u32;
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
            down.flags.store(next_flags, Ordering::Release);
            (next_boot, idle, next_epoch)
        };
        let link = self.link_view();
        let _ = self.endpoint.send_control(
            &link,
            &WireControlOp::StatusSnapshot {
                boot_state,
                shell_idle,
                epoch,
            },
        );
    }

    fn negotiated_mtu(&self) -> u16 {
        self.endpoint.negotiated_mtu()
    }

    fn dropped_up_frames(&self) -> u32 {
        unsafe { (*self.wire_block).dropped_up_frames.load(Ordering::Acquire) }
    }
}

/// Instantiate `_SEGGER_RTT`, its Up/Down SRAM ring buffers, `_XER_WIRE`, and `register_board_swd_wire()`
/// ONLY for boards whose `board.toml` stream descriptors select `"swd"`.
#[macro_export]
macro_rules! declare_swd_rtt_transport {
    ($up_size:expr, $down_size:expr) => {
        #[cfg(all(target_arch = "arm", target_os = "none"))]
        static BOARD_RTT_TERMINAL_NAME: [u8; 9] = *b"Terminal\0";

        #[cfg(all(target_arch = "arm", target_os = "none"))]
        static mut BOARD_RTT_UP_BUFFER: [u8; $up_size] = [0u8; $up_size];

        #[cfg(all(target_arch = "arm", target_os = "none"))]
        static mut BOARD_RTT_DOWN_BUFFER: [u8; $down_size] = [0u8; $down_size];

        #[cfg(all(target_arch = "arm", target_os = "none"))]
        #[no_mangle]
        #[used]
        /// Standard SEGGER RTT control block wrapped in memory by [`_XER_WIRE`].
        pub static mut _SEGGER_RTT: ::wire::rtt::RttHeader = ::wire::rtt::RttHeader {
            id: *b"SEGGER RTT\0\0\0\0\0\0",
            max_up_channels: 1,
            max_down_channels: 1,
            up_channels: [::wire::rtt::Channel {
                name: BOARD_RTT_TERMINAL_NAME.as_ptr(),
                buffer: unsafe { BOARD_RTT_UP_BUFFER.as_mut_ptr() },
                size: $up_size,
                write: core::sync::atomic::AtomicUsize::new(0),
                read: core::sync::atomic::AtomicUsize::new(0),
                flags: core::sync::atomic::AtomicUsize::new(::wire::rtt::MODE_NON_BLOCKING_TRIM),
            }],
            down_channels: [::wire::rtt::Channel {
                name: BOARD_RTT_TERMINAL_NAME.as_ptr(),
                buffer: unsafe { BOARD_RTT_DOWN_BUFFER.as_mut_ptr() },
                size: $down_size,
                write: core::sync::atomic::AtomicUsize::new(0),
                read: core::sync::atomic::AtomicUsize::new(0),
                flags: core::sync::atomic::AtomicUsize::new(::wire::rtt::MODE_NON_BLOCKING_TRIM),
            }],
        };

        #[cfg(all(target_arch = "arm", target_os = "none"))]
        #[no_mangle]
        #[used]
        /// Global SRAM SWD wire descriptor (`_XER_WIRE`) wrapping `_SEGGER_RTT` Channel 0 Up & Down rings.
        pub static mut _XER_WIRE: ::wire::rtt::XerWireControlBlock =
            ::wire::rtt::XerWireControlBlock {
                magic: ::wire::XER_WIRE_MAGIC,
                header_version: ::wire::XER_WIRE_HEADER_VERSION,
                negotiated_mtu: core::sync::atomic::AtomicU16::new(
                    ::wire::DEFAULT_INITIAL_WIRE_MTU,
                ),
                dropped_up_frames: core::sync::atomic::AtomicU32::new(0),
                rtt_header: core::ptr::addr_of_mut!(_SEGGER_RTT),
                up_channel: unsafe { core::ptr::addr_of_mut!(_SEGGER_RTT.up_channels[0]) },
                down_channel: unsafe { core::ptr::addr_of_mut!(_SEGGER_RTT.down_channels[0]) },
            };

        #[cfg(all(target_arch = "arm", target_os = "none"))]
        static BOARD_SWD_WIRE_BACKEND: ::wire::rtt::SwdRttWireBackend<
            { cfg!(not(feature = "deferred-strings")) },
        > = ::wire::rtt::SwdRttWireBackend::new(core::ptr::addr_of_mut!(_XER_WIRE));
    };
}
