//! Target-side wire protocol multiplexer, demultiplexer, runtime MTU negotiation, and transport traits.

#![allow(static_mut_refs)]

use crate::defmt_logger::DefmtLogWriter;
use crate::rtt::TargetBootState;
use crate::wire::codec::{
    encode_control_frame_cobs, encode_wire_frame_cobs, DecoderStep, WireControlOp,
    WireFrameDecoder, DEFAULT_INITIAL_WIRE_MTU, MAX_TARGET_COBS_FRAME_LEN,
    MAX_TARGET_RAW_FRAME_LEN, MAX_TARGET_WIRE_MTU, MIN_WIRE_MTU, WIRE_FLAG_MORE,
    WIRE_STREAM_ID_CLI, WIRE_STREAM_ID_DEFMT,
};
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicUsize, Ordering};

/// Capacity of the decoded target CLI RX byte ring (`512` bytes).
pub const CLI_RX_QUEUE_SIZE: usize = 512;

/// Abstract byte-pipe link underlying [`WireEndpoint`] (`SwdRttWireLink` today; `UartWireLink` and
/// `BleWireLink` on future peripheral bringup).
pub trait WireByteLink: Sync + Send {
    /// Enqueue a complete COBS-framed packet atomically (`true` if written, `false` if dropped on full).
    fn write_frame_atomic(&self, framed_bytes: &[u8]) -> bool;

    /// Read up to `out.len()` raw incoming bytes from the physical receive pipe.
    fn read_rx_bytes(&self, out: &mut [u8]) -> usize;

    /// Return `true` when raw RX bytes are waiting in the physical receive pipe.
    fn has_pending_rx(&self) -> bool;

    /// Mirror `(boot_state, shell_idle, epoch)` into any passive transport status word (e.g. SWD RTT flags).
    fn update_passive_status(&self, _boot_state: TargetBootState, _shell_idle: bool, _epoch: u16) {}
}

/// Configuration scaffold for binding a hardware UART peripheral to [`WireMux`] in future bringup.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub struct UartWireLinkConfig {
    /// Operating baud rate in bits per second (e.g. `1_000_000`).
    pub baud_rate: u32,
    /// Initial payload MTU in bytes prior to runtime negotiation.
    pub initial_mtu: u16,
}

/// Configuration scaffold for binding a BLE GATT byte pipe (e.g. NINA-B312 NUS) to [`WireMux`].
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub struct BleWireLinkConfig {
    /// Initial ATT notification payload MTU in bytes (`244` with BLE Data Length Extension).
    pub initial_att_mtu: u16,
}

/// Lock-free SPSC queue holding decoded CLI input bytes for `embedded-cli`.
pub struct CliRxQueue {
    buf: core::cell::UnsafeCell<[u8; CLI_RX_QUEUE_SIZE]>,
    write: AtomicUsize,
    read: AtomicUsize,
}

unsafe impl Sync for CliRxQueue {}

impl Default for CliRxQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl CliRxQueue {
    /// Construct an empty [`CliRxQueue`].
    pub const fn new() -> Self {
        Self {
            buf: core::cell::UnsafeCell::new([0u8; CLI_RX_QUEUE_SIZE]),
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    /// Return `true` when unread CLI bytes are queued.
    #[inline]
    pub fn has_data(&self) -> bool {
        self.read.load(Ordering::Acquire) != self.write.load(Ordering::Acquire)
    }

    /// Push as many bytes from `data` as fit in the queue, returning the count pushed.
    pub fn push_slice(&self, data: &[u8]) -> usize {
        let mut pushed = 0usize;
        for &b in data {
            let w = self.write.load(Ordering::Relaxed);
            let r = self.read.load(Ordering::Acquire);
            let next_w = (w + 1) % CLI_RX_QUEUE_SIZE;
            if next_w == r {
                break;
            }
            unsafe {
                (*self.buf.get())[w] = b;
            }
            self.write.store(next_w, Ordering::Release);
            pushed += 1;
        }
        pushed
    }

    /// Pop up to `out.len()` bytes into `out`, returning the count read.
    pub fn pop_slice(&self, out: &mut [u8]) -> usize {
        let mut count = 0usize;
        for slot in out.iter_mut() {
            let r = self.read.load(Ordering::Relaxed);
            let w = self.write.load(Ordering::Acquire);
            if r == w {
                break;
            }
            *slot = unsafe { (*self.buf.get())[r] };
            self.read
                .store((r + 1) % CLI_RX_QUEUE_SIZE, Ordering::Release);
            count += 1;
        }
        count
    }
}

/// Execute `f` under a cross-core `critical_section` paired with `SeqCst` (`dmb sy`) memory barriers
/// so concurrent Core 0 (`cli`, `control`, `defmt`) and Core 1 (`defmt`) packet writes never interleave.
#[inline]
fn with_wire_tx_lock<R>(f: impl FnOnce() -> R) -> R {
    critical_section::with(|_| {
        core::sync::atomic::fence(Ordering::SeqCst);
        let res = f();
        core::sync::atomic::fence(Ordering::SeqCst);
        res
    })
}

/// Multiplexer state managing stream framing, runtime MTU negotiation, and RX demultiplexing over a [`WireByteLink`].
pub struct WireEndpoint<const ALLOW_RAW_CLI_FALLBACK: bool> {
    negotiated_mtu: AtomicU16,
    dropped_up_frames: AtomicU32,
    cli_rx: CliRxQueue,
    rx_decoder: core::cell::UnsafeCell<
        WireFrameDecoder<MAX_TARGET_COBS_FRAME_LEN, MAX_TARGET_RAW_FRAME_LEN>,
    >,
}

unsafe impl<const ALLOW_RAW_CLI_FALLBACK: bool> Sync for WireEndpoint<ALLOW_RAW_CLI_FALLBACK> {}

impl<const ALLOW_RAW_CLI_FALLBACK: bool> Default for WireEndpoint<ALLOW_RAW_CLI_FALLBACK> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const ALLOW_RAW_CLI_FALLBACK: bool> WireEndpoint<ALLOW_RAW_CLI_FALLBACK> {
    /// Construct a new [`WireEndpoint`] initialized to [`DEFAULT_INITIAL_WIRE_MTU`].
    pub const fn new() -> Self {
        Self {
            negotiated_mtu: AtomicU16::new(DEFAULT_INITIAL_WIRE_MTU),
            dropped_up_frames: AtomicU32::new(0),
            cli_rx: CliRxQueue::new(),
            rx_decoder: core::cell::UnsafeCell::new(WireFrameDecoder::new(ALLOW_RAW_CLI_FALLBACK)),
        }
    }

    /// Return the currently negotiated maximum payload bytes per wire frame.
    #[inline]
    pub fn negotiated_mtu(&self) -> u16 {
        self.negotiated_mtu.load(Ordering::Acquire)
    }

    /// Clamp and apply a runtime MTU update (`MIN_WIRE_MTU..=MAX_TARGET_WIRE_MTU`), returning the active MTU.
    pub fn set_negotiated_mtu(&self, requested: u16) -> u16 {
        let clamped = requested.clamp(MIN_WIRE_MTU, MAX_TARGET_WIRE_MTU);
        self.negotiated_mtu.store(clamped, Ordering::Release);
        clamped
    }

    /// Return the cumulative number of outbound wire frames dropped due to ring saturation.
    #[inline]
    pub fn dropped_up_frames(&self) -> u32 {
        self.dropped_up_frames.load(Ordering::Acquire)
    }

    /// Segment `payload` across one or more `negotiated_mtu`-sized COBS+CRC16 frames on `stream_id`
    /// and enqueue each atomically onto `link`.
    pub fn send_stream(&self, link: &dyn WireByteLink, stream_id: u8, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let chunk_cap = (self.negotiated_mtu() as usize)
            .clamp(MIN_WIRE_MTU as usize, MAX_TARGET_WIRE_MTU as usize);
        let mut offset = 0usize;
        while offset < payload.len() {
            let end = (offset + chunk_cap).min(payload.len());
            let flags = if end < payload.len() {
                WIRE_FLAG_MORE
            } else {
                0
            };
            let mut cobs_buf = [0u8; MAX_TARGET_COBS_FRAME_LEN];
            if let Ok(encoded_len) = encode_wire_frame_cobs(
                stream_id,
                flags,
                &payload[offset..end],
                false,
                &mut cobs_buf,
            ) {
                let wrote = with_wire_tx_lock(|| {
                    let ok = link.write_frame_atomic(&cobs_buf[..encoded_len]);
                    if !ok {
                        let prev = self.dropped_up_frames.load(Ordering::Relaxed);
                        self.dropped_up_frames
                            .store(prev.wrapping_add(1), Ordering::Relaxed);
                    }
                    ok
                });
                let _ = wrote;
            }
            offset = end;
        }
    }

    /// Encode and enqueue an in-band [`WireControlOp`] packet onto `link`.
    pub fn send_control(&self, link: &dyn WireByteLink, op: &WireControlOp) -> bool {
        let mut cobs_buf = [0u8; 32];
        let Ok(encoded_len) = encode_control_frame_cobs(op, false, &mut cobs_buf) else {
            return false;
        };
        with_wire_tx_lock(|| {
            let ok = link.write_frame_atomic(&cobs_buf[..encoded_len]);
            if !ok {
                let prev = self.dropped_up_frames.load(Ordering::Relaxed);
                self.dropped_up_frames
                    .store(prev.wrapping_add(1), Ordering::Relaxed);
            }
            ok
        })
    }

    /// Drain raw RX bytes from `link`, servicing incoming `WIRE_FLAG_CONTROL` requests (`QueryStatus`,
    /// `NegotiateMtu`, `Ping`) and routing `cli` payload bytes (plus raw SEGGER RTT fallback bytes
    /// when `ALLOW_RAW_CLI_FALLBACK == true`) into the CLI RX queue.
    pub fn poll_rx<F>(&self, link: &dyn WireByteLink, current_status: F) -> usize
    where
        F: Fn() -> (TargetBootState, bool, u16),
    {
        let mut raw_rx = [0u8; 64];
        let mut cli_bytes_queued = 0usize;

        loop {
            let n = link.read_rx_bytes(&mut raw_rx);
            if n == 0 {
                break;
            }
            for &byte in &raw_rx[..n] {
                let step_outcome = critical_section::with(|_| unsafe {
                    let dec = &mut *self.rx_decoder.get();
                    match dec.push_byte(byte) {
                        DecoderStep::NeedMoreBytes | DecoderStep::FrameDropped(_) => None,
                        DecoderStep::RawUnframedCliByte(raw_b) => {
                            cli_bytes_queued += self.cli_rx.push_slice(&[raw_b]);
                            None
                        }
                        DecoderStep::FrameReady(hdr) => {
                            let payload = dec.frame_payload();
                            if hdr.is_control() {
                                WireControlOp::decode(payload).ok()
                            } else {
                                if hdr.stream_id == WIRE_STREAM_ID_CLI {
                                    cli_bytes_queued += self.cli_rx.push_slice(payload);
                                }
                                None
                            }
                        }
                    }
                });

                if let Some(ctrl_op) = step_outcome {
                    match ctrl_op {
                        WireControlOp::QueryStatus => {
                            let (boot_state, shell_idle, epoch) = current_status();
                            let _ = self.send_control(
                                link,
                                &WireControlOp::StatusSnapshot {
                                    boot_state,
                                    shell_idle,
                                    epoch,
                                },
                            );
                        }
                        WireControlOp::NegotiateMtu { max_payload_len } => {
                            let active = self.set_negotiated_mtu(max_payload_len);
                            let _ = self.send_control(
                                link,
                                &WireControlOp::MtuAck {
                                    max_payload_len: active,
                                },
                            );
                        }
                        WireControlOp::Ping { seq } => {
                            let _ = self.send_control(link, &WireControlOp::PingAck { seq });
                        }
                        WireControlOp::StatusSnapshot { .. }
                        | WireControlOp::MtuAck { .. }
                        | WireControlOp::PingAck { .. } => {}
                    }
                }
            }
        }
        cli_bytes_queued
    }

    /// Return `true` when decoded CLI bytes or raw transport RX bytes are pending.
    #[inline]
    pub fn has_pending_cli_or_rx(&self, link: &dyn WireByteLink) -> bool {
        self.cli_rx.has_data() || link.has_pending_rx()
    }

    /// Poll `link` and read up to `out.len()` decoded CLI input bytes.
    pub fn read_cli<F>(&self, link: &dyn WireByteLink, out: &mut [u8], current_status: F) -> usize
    where
        F: Fn() -> (TargetBootState, bool, u16),
    {
        if !self.cli_rx.has_data() && link.has_pending_rx() {
            let _ = self.poll_rx(link, current_status);
        }
        self.cli_rx.pop_slice(out)
    }
}

/// [`DefmtLogWriter`] adapter multiplexing completed `defmt` frames onto [`WIRE_STREAM_ID_DEFMT`].
pub struct WireDefmtWriter;

impl DefmtLogWriter for WireDefmtWriter {
    fn write_all(&self, bytes: &[u8]) {
        crate::wire::write_wire_stream(WIRE_STREAM_ID_DEFMT, bytes);
    }

    fn flush(&self) {
        crate::wire::flush_wire_up();
    }
}

/// `embedded_io::Write` adapter multiplexing interactive CLI output onto [`WIRE_STREAM_ID_CLI`].
#[derive(Copy, Clone, Default)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct WireCliWriter;

impl embedded_io::ErrorType for WireCliWriter {
    type Error = core::convert::Infallible;
}

impl embedded_io::Write for WireCliWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        crate::wire::write_wire_stream(WIRE_STREAM_ID_CLI, buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        crate::wire::flush_wire_up();
        Ok(())
    }
}
