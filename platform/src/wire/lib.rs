//! Standalone multi-transport multiplexed firmware wire protocol crate (`::wire`).
//!
//! Defaults to a zero-SRAM [`DummyWireEndpoint`] (`DUMMY_WIRE_ENDPOINT`) whenever SWD RTT or
//! another physical transport is not enabled or registered, so builds without RTT consume
//! zero bytes of RTT header or ring-buffer SRAM.

#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_std)]
#![deny(missing_docs)]
#![allow(static_mut_refs)]

/// Portable `no_std` COBS + CRC-16-CCITT frame codec and control operations.
pub mod codec;
/// Target-side stream multiplexer, demultiplexer, and byte-link trait abstractions.
pub mod mux;
/// Transport-gated SWD Real-Time Transfer (`_SEGGER_RTT`) ring buffers wrapped by `_XER_WIRE`.
#[cfg(feature = "swd-rtt")]
pub mod rtt;
/// Zero-SRAM boot lifecycle (`TargetBootState`), `_XER_WIRE` constants, and status-flag codecs.
pub mod status;

pub use codec::{
    crc16_ccitt_fast, crc16_ccitt_update, decode_cobs_wire_frame, encode_control_frame_cobs,
    encode_wire_frame_cobs, DecoderStep, WireCodecError, WireControlOp, WireFrameDecoder,
    WireFrameHeader, DEFAULT_INITIAL_WIRE_MTU, MAX_TARGET_COBS_FRAME_LEN, MAX_TARGET_RAW_FRAME_LEN,
    MAX_TARGET_WIRE_MTU, MIN_WIRE_MTU, WIRE_FLAG_CONTROL, WIRE_FLAG_MORE, WIRE_FRAME_CRC_LEN,
    WIRE_FRAME_HEADER_LEN, WIRE_STREAM_ID_CLI, WIRE_STREAM_ID_CONTROL, WIRE_STREAM_ID_DEFMT,
};
pub use mux::{
    BleWireLinkConfig, CliRxQueue, UartWireLinkConfig, WireByteLink, WireCliWriter, WireEndpoint,
    CLI_RX_QUEUE_SIZE,
};
pub use status::{
    decode_rtt_boot_state, decode_rtt_shell_flags, encode_rtt_shell_flags, encode_rtt_status_flags,
    TargetBootState, RTT_BOOT_STATE_MASK, RTT_BOOT_STATE_SHIFT, RTT_CHANNEL_MODE_MASK,
    RTT_SHELL_EPOCH_SHIFT, RTT_SHELL_IDLE_FLAG, XER_WIRE_HEADER_VERSION, XER_WIRE_MAGIC,
    XER_WIRE_SYMBOL_NAME, XER_WIRE_TARGET_BYTES,
};

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

/// Runtime transport interface consumed by [`write_wire_stream`], [`run_control_loop`], and [`run_shell_loop!`].
pub trait WireRuntimeBackend: Sync + Send {
    /// Return `true` when this backend is the no-op [`DummyWireEndpoint`].
    fn is_dummy(&self) -> bool;

    /// Multiplex and transmit `payload` on `stream_id`.
    fn write_stream(&self, stream_id: u8, payload: &[u8]);

    /// Flush any blocking upstream buffer when a host debugger is attached.
    fn flush_up(&self);

    /// Return `true` when incoming CLI or control bytes are queued for processing.
    fn has_pending_rx(&self) -> bool;

    /// Poll incoming frames (servicing control ops) and read up to `buf.len()` CLI bytes.
    fn read_cli(&self, buf: &mut [u8]) -> usize;

    /// Poll and service incoming wire control frames (`QueryStatus`, `NegotiateMtu`, `Ping`).
    fn poll_control(&self);

    /// Publish a [`TargetBootState`] transition.
    fn set_boot_state(&self, state: TargetBootState);

    /// Publish an interactive shell-idle transition (`true` when parked waiting for input).
    fn set_shell_idle(&self, idle: bool);

    /// Return the active negotiated payload MTU in bytes.
    fn negotiated_mtu(&self) -> u16;

    /// Return the cumulative count of dropped upstream frames.
    fn dropped_up_frames(&self) -> u32;
}

/// Zero-SRAM no-op wire endpoint active by default whenever RTT (or another wire transport) is not enabled.
#[derive(Copy, Clone, Default)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct DummyWireEndpoint;

impl WireRuntimeBackend for DummyWireEndpoint {
    #[inline]
    fn is_dummy(&self) -> bool {
        true
    }

    #[inline]
    fn write_stream(&self, _stream_id: u8, _payload: &[u8]) {}

    #[inline]
    fn flush_up(&self) {}

    #[inline]
    fn has_pending_rx(&self) -> bool {
        false
    }

    #[inline]
    fn read_cli(&self, _buf: &mut [u8]) -> usize {
        0
    }

    #[inline]
    fn poll_control(&self) {}

    #[inline]
    fn set_boot_state(&self, _state: TargetBootState) {}

    #[inline]
    fn set_shell_idle(&self, _idle: bool) {}

    #[inline]
    fn negotiated_mtu(&self) -> u16 {
        DEFAULT_INITIAL_WIRE_MTU
    }

    #[inline]
    fn dropped_up_frames(&self) -> u32 {
        0
    }
}

/// Static zero-sized default [`DummyWireEndpoint`] used when no physical wire transport is active.
pub static DUMMY_WIRE_ENDPOINT: DummyWireEndpoint = DummyWireEndpoint;

struct ActiveBackendSlot {
    custom_registered: AtomicBool,
    backend: UnsafeCell<&'static dyn WireRuntimeBackend>,
}

unsafe impl Sync for ActiveBackendSlot {}

static ACTIVE_WIRE_BACKEND: ActiveBackendSlot = ActiveBackendSlot {
    custom_registered: AtomicBool::new(false),
    backend: UnsafeCell::new(&DUMMY_WIRE_ENDPOINT),
};

#[inline]
fn active_backend() -> &'static dyn WireRuntimeBackend {
    if ACTIVE_WIRE_BACKEND
        .custom_registered
        .load(Ordering::Acquire)
    {
        unsafe { *ACTIVE_WIRE_BACKEND.backend.get() }
    } else {
        &DUMMY_WIRE_ENDPOINT
    }
}

/// Register the active board wire transport backend, replacing the default [`DummyWireEndpoint`].
pub fn register_wire_backend(backend: &'static dyn WireRuntimeBackend) {
    critical_section::with(|_| unsafe {
        *ACTIVE_WIRE_BACKEND.backend.get() = backend;
        ACTIVE_WIRE_BACKEND
            .custom_registered
            .store(!backend.is_dummy(), Ordering::Release);
    });
}

/// Reset the active wire backend back to [`DUMMY_WIRE_ENDPOINT`].
pub fn reset_to_dummy_backend() {
    critical_section::with(|_| unsafe {
        ACTIVE_WIRE_BACKEND
            .custom_registered
            .store(false, Ordering::Release);
        *ACTIVE_WIRE_BACKEND.backend.get() = &DUMMY_WIRE_ENDPOINT;
    });
}

/// Return `true` when [`DUMMY_WIRE_ENDPOINT`] is currently the active wire backend.
#[inline]
pub fn is_dummy_backend_active() -> bool {
    active_backend().is_dummy()
}

/// Global signal waking [`run_control_loop`] or [`run_shell_loop!`] when wire RX input arrives.
pub static WIRE_RX_SIGNAL: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();

/// Enqueue `payload` onto `stream_id` over the active wire backend (no-op on [`DummyWireEndpoint`]).
#[inline]
pub fn write_wire_stream(stream_id: u8, payload: &[u8]) {
    active_backend().write_stream(stream_id, payload);
}

/// Flush pending upstream bytes on the active wire backend.
#[inline]
pub fn flush_wire_up() {
    active_backend().flush_up();
}

/// Return `true` when incoming CLI or control bytes are pending on the active wire backend.
#[inline]
pub fn wire_has_pending_rx() -> bool {
    active_backend().has_pending_rx()
}

/// Poll incoming wire frames and read up to `buf.len()` decoded CLI input bytes.
#[inline]
pub fn read_wire_cli(buf: &mut [u8]) -> usize {
    active_backend().read_cli(buf)
}

/// Service incoming wire control frames (`QueryStatus`, `NegotiateMtu`, `Ping`).
#[inline]
pub fn poll_wire_control() {
    active_backend().poll_control();
}

/// Publish a [`TargetBootState`] transition to the active wire backend.
#[inline]
pub fn set_boot_state(state: TargetBootState) {
    active_backend().set_boot_state(state);
}

/// Publish an interactive shell-idle transition (`true` when parked waiting for input).
#[inline]
pub fn set_shell_idle(idle: bool) {
    active_backend().set_shell_idle(idle);
}

/// Return the active negotiated payload MTU in bytes.
#[inline]
pub fn negotiated_mtu() -> u16 {
    active_backend().negotiated_mtu()
}

/// Return the cumulative count of dropped upstream frames on the active backend.
#[inline]
pub fn dropped_up_frames() -> u32 {
    active_backend().dropped_up_frames()
}

/// Transition boot state to [`TargetBootState::Ready`] and run the noreturn asynchronous
/// wire control-signal loop (`QueryStatus`, `NegotiateMtu`, `Ping`) forever (`-> !`).
pub async fn run_control_loop() -> ! {
    set_boot_state(TargetBootState::Ready);
    loop {
        WIRE_RX_SIGNAL.wait().await;
        WIRE_RX_SIGNAL.reset();
        poll_wire_control();
    }
}

/// Transition boot state to [`TargetBootState::Ready`] and execute the noreturn interactive CLI
/// receive & async command dispatch loop (`-> !`) over [`WireCliWriter`] and [`read_wire_cli`].
#[macro_export]
macro_rules! run_shell_loop {
    ($cli:expr, $proc:expr, $cmd_type:ty, $prompt:expr) => {{
        ::wire::set_boot_state(::wire::TargetBootState::Ready);
        #[cfg(all(target_arch = "arm", target_os = "none"))]
        loop {
            if !::wire::wire_has_pending_rx() {
                ::wire::set_shell_idle(true);
                ::wire::WIRE_RX_SIGNAL.wait().await;
            }
            ::wire::WIRE_RX_SIGNAL.reset();
            ::wire::set_shell_idle(false);

            let mut rx_byte = [0u8; 1];
            while ::wire::read_wire_cli(&mut rx_byte) > 0 {
                let _ = $cli.process_byte::<$cmd_type, _>(rx_byte[0], $proc);
            }
            if $proc.controller.has_pending_command() {
                let mut raw_writer = ::wire::WireCliWriter;
                let mut writer = ::embedded_cli::writer::Writer::new(&mut raw_writer);
                if let Err(err) = $proc.controller.execute_pending(&mut writer).await {
                    let _ = $cli.set_prompt($prompt);
                    let _ = $cli.write(|cli_writer| {
                        ::platform::cli_writeln!(cli_writer, "Command failed: {}", err);
                        Ok::<(), core::convert::Infallible>(())
                    });
                } else {
                    let _ = $cli.set_prompt($prompt);
                }
            }
        }
        #[cfg(not(all(target_arch = "arm", target_os = "none")))]
        loop {
            core::future::pending::<()>().await;
        }
    }};
}
