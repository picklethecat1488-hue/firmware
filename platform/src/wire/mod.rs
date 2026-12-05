//! Multi-transport multiplexed firmware wire protocol (`_XER_WIRE` over SWD RTT, UART, and BLE).

#![deny(missing_docs)]
#![allow(static_mut_refs)]

/// Portable `no_std` COBS + CRC-16-CCITT frame codec and control operations.
pub mod codec;
/// Target-side stream multiplexer, demultiplexer, and byte-link trait abstractions.
pub mod mux;

pub use crate::rtt::TargetBootState;
pub use codec::{
    crc16_ccitt_fast, crc16_ccitt_update, decode_cobs_wire_frame, encode_control_frame_cobs,
    encode_wire_frame_cobs, DecoderStep, WireCodecError, WireControlOp, WireFrameDecoder,
    WireFrameHeader, DEFAULT_INITIAL_WIRE_MTU, MAX_TARGET_COBS_FRAME_LEN, MAX_TARGET_RAW_FRAME_LEN,
    MAX_TARGET_WIRE_MTU, MIN_WIRE_MTU, WIRE_FLAG_CONTROL, WIRE_FLAG_MORE, WIRE_FRAME_CRC_LEN,
    WIRE_FRAME_HEADER_LEN, WIRE_STREAM_ID_CLI, WIRE_STREAM_ID_CONTROL, WIRE_STREAM_ID_DEFMT,
};
pub use mux::{
    BleWireLinkConfig, CliRxQueue, UartWireLinkConfig, WireByteLink, WireCliWriter,
    WireDefmtWriter, WireEndpoint, CLI_RX_QUEUE_SIZE,
};

#[cfg(all(target_arch = "arm", target_os = "none"))]
use core::sync::atomic::Ordering;
use core::sync::atomic::{AtomicU16, AtomicU32};

/// 12-byte magic signature (`"XER_WIRE\0\0\0\0"`) identifying `_XER_WIRE` in target SRAM.
pub const XER_WIRE_MAGIC: [u8; 12] = *b"XER_WIRE\0\0\0\0";

/// Layout version (`1`) of [`XerWireControlBlock`].
pub const XER_WIRE_HEADER_VERSION: u16 = 1;

/// Canonical ELF symbol name of the SWD wire control block wrapping `_SEGGER_RTT`.
pub const XER_WIRE_SYMBOL_NAME: &str = "_XER_WIRE";

/// Exact byte size of [`XerWireControlBlock`] on 32-bit ARM Cortex-M targets (`32` bytes).
pub const XER_WIRE_TARGET_BYTES: usize = 32;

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
    pub rtt_header: *mut crate::rtt::RttHeader,
    /// Pointer to `_SEGGER_RTT.up_channels[0]` carrying multiplexed target-to-host frames.
    pub up_channel: *mut crate::defmt_logger::Channel,
    /// Pointer to `_SEGGER_RTT.down_channels[0]` carrying host-to-target frames (and raw RTT CLI fallback).
    pub down_channel: *mut crate::defmt_logger::Channel,
}

unsafe impl Sync for XerWireControlBlock {}

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[no_mangle]
#[used]
/// Global SRAM SWD wire descriptor (`_XER_WIRE`) wrapping `_SEGGER_RTT` Channel 0 Up & Down rings.
pub static mut _XER_WIRE: XerWireControlBlock = XerWireControlBlock {
    magic: XER_WIRE_MAGIC,
    header_version: XER_WIRE_HEADER_VERSION,
    negotiated_mtu: AtomicU16::new(DEFAULT_INITIAL_WIRE_MTU),
    dropped_up_frames: AtomicU32::new(0),
    rtt_header: core::ptr::addr_of_mut!(crate::rtt::_SEGGER_RTT),
    up_channel: unsafe { core::ptr::addr_of_mut!(crate::rtt::_SEGGER_RTT.up_channels[0]) },
    down_channel: unsafe { core::ptr::addr_of_mut!(crate::rtt::_SEGGER_RTT.down_channels[0]) },
};

/// Enable raw unframed ASCII CLI passthrough on the SWD RTT down channel whenever
/// `deferred-strings` is disabled (`--no-default-features`), keeping SEGGER RTT clients interactive.
const RAW_RTT_CLI_FALLBACK: bool = cfg!(not(feature = "deferred-strings"));

/// Global target wire endpoint multiplexing streams over the active [`WireByteLink`].
static WIRE_ENDPOINT: WireEndpoint<RAW_RTT_CLI_FALLBACK> = WireEndpoint::new();

/// Default [`WireByteLink`] backed by `_XER_WIRE` / `_SEGGER_RTT` Channel 0 in target SRAM.
pub struct SwdRttWireLink;

impl WireByteLink for SwdRttWireLink {
    fn write_frame_atomic(&self, framed_bytes: &[u8]) -> bool {
        #[cfg(all(target_arch = "arm", target_os = "none"))]
        unsafe {
            let ok = (*_XER_WIRE.up_channel).try_write_frame_atomic(framed_bytes);
            if !ok {
                let prev = _XER_WIRE.dropped_up_frames.load(Ordering::Relaxed);
                _XER_WIRE
                    .dropped_up_frames
                    .store(prev.wrapping_add(1), Ordering::Relaxed);
            }
            ok
        }
        #[cfg(not(all(target_arch = "arm", target_os = "none")))]
        {
            let _ = framed_bytes;
            true
        }
    }

    fn read_rx_bytes(&self, out: &mut [u8]) -> usize {
        crate::rtt::read_rtt(out)
    }

    fn has_pending_rx(&self) -> bool {
        crate::rtt::rtt_has_input()
    }

    fn update_passive_status(&self, boot_state: TargetBootState, shell_idle: bool, epoch: u16) {
        let _ = (boot_state, shell_idle, epoch);
    }
}

/// Static instance of the SWD RTT [`WireByteLink`].
pub static SWD_RTT_WIRE_LINK: SwdRttWireLink = SwdRttWireLink;

/// Default [`WireDefmtWriter`] registered with `DefmtLogger::set_writer`.
pub static DEFAULT_WIRE_DEFMT_WRITER: WireDefmtWriter = WireDefmtWriter;

/// Global signal notifying the interactive shell loop that wire RX input has arrived.
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub static WIRE_RX_SIGNAL: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();

/// Enqueue `payload` onto `stream_id` over the active target wire link.
pub fn write_wire_stream(stream_id: u8, payload: &[u8]) {
    WIRE_ENDPOINT.send_stream(&SWD_RTT_WIRE_LINK, stream_id, payload);
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        _XER_WIRE
            .negotiated_mtu
            .store(WIRE_ENDPOINT.negotiated_mtu(), Ordering::Relaxed);
    }
}

/// Flush pending bytes in the underlying SWD RTT up-channel when blocking debugger mode is active.
pub fn flush_wire_up() {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        crate::rtt::flush_rtt_raw();
    }
}

/// Return `true` when either decoded CLI bytes or raw SWD down-channel bytes are waiting.
#[inline]
pub fn wire_has_pending_rx() -> bool {
    WIRE_ENDPOINT.has_pending_cli_or_rx(&SWD_RTT_WIRE_LINK)
}

/// Poll incoming wire frames (servicing control packets) and read up to `buf.len()` CLI input bytes.
pub fn read_wire_cli(buf: &mut [u8]) -> usize {
    let n = WIRE_ENDPOINT.read_cli(&SWD_RTT_WIRE_LINK, buf, crate::rtt::current_rtt_status);
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        _XER_WIRE
            .negotiated_mtu
            .store(WIRE_ENDPOINT.negotiated_mtu(), Ordering::Relaxed);
    }
    n
}

/// Service incoming wire control frames (`QueryStatus`, `NegotiateMtu`, `Ping`) on non-shell apps.
pub fn poll_wire_control() {
    let _ = WIRE_ENDPOINT.poll_rx(&SWD_RTT_WIRE_LINK, crate::rtt::current_rtt_status);
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    unsafe {
        _XER_WIRE
            .negotiated_mtu
            .store(WIRE_ENDPOINT.negotiated_mtu(), Ordering::Relaxed);
    }
}

/// Publish a [`TargetBootState`] transition to both `_SEGGER_RTT` passive status flags and the
/// in-band wire control stream.
pub fn set_boot_state(state: TargetBootState) {
    let (boot_state, shell_idle, epoch) = crate::rtt::set_rtt_boot_state(state);
    let _ = WIRE_ENDPOINT.send_control(
        &SWD_RTT_WIRE_LINK,
        &WireControlOp::StatusSnapshot {
            boot_state,
            shell_idle,
            epoch,
        },
    );
}

/// Publish an interactive shell-idle transition (`true` when parked waiting for input, `false` when
/// executing a command) to both `_SEGGER_RTT` passive flags and the in-band wire control stream.
pub fn set_shell_idle(idle: bool) {
    let (boot_state, shell_idle, epoch) = crate::rtt::set_rtt_shell_idle(idle);
    let _ = WIRE_ENDPOINT.send_control(
        &SWD_RTT_WIRE_LINK,
        &WireControlOp::StatusSnapshot {
            boot_state,
            shell_idle,
            epoch,
        },
    );
}

/// Execute the interactive CLI receive and async command dispatch loop over [`WireCliWriter`] and
/// [`read_wire_cli`], signaling prompt readiness via [`set_shell_idle`].
#[macro_export]
macro_rules! run_wire_shell_loop {
    ($cli:expr, $proc:expr, $cmd_type:ty, $prompt:expr) => {
        #[cfg(all(target_arch = "arm", target_os = "none"))]
        loop {
            if !$crate::wire::wire_has_pending_rx() {
                $crate::wire::set_shell_idle(true);
                $crate::wire::WIRE_RX_SIGNAL.wait().await;
            }
            $crate::wire::WIRE_RX_SIGNAL.reset();
            $crate::wire::set_shell_idle(false);

            let mut rx_byte = [0u8; 1];
            while $crate::wire::read_wire_cli(&mut rx_byte) > 0 {
                let _ = $cli.process_byte::<$cmd_type, _>(rx_byte[0], $proc);
            }
            if $proc.controller.has_pending_command() {
                let mut raw_writer = $crate::wire::WireCliWriter;
                let mut writer = ::embedded_cli::writer::Writer::new(&mut raw_writer);
                if let Err(err) = $proc.controller.execute_pending(&mut writer).await {
                    let _ = $cli.set_prompt($prompt);
                    let _ = $cli.write(|cli_writer| {
                        $crate::cli_writeln!(cli_writer, "Command failed: {}", err);
                        Ok::<(), core::convert::Infallible>(())
                    });
                } else {
                    let _ = $cli.set_prompt($prompt);
                }
            }
        }
        #[cfg(not(all(target_arch = "arm", target_os = "none")))]
        core::panic!("run_wire_shell_loop is not supported on host");
    };
}
