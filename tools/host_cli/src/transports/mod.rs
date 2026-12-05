//! Host-side physical wire transport trait and pure byte-pipe adapter (`BytePipeWireTransport`).

pub mod ble;
pub mod swd;
pub mod uart;

pub use ble::{BleTransportConfig, BleWireTransport, DEFAULT_BLE_ATT_MTU};
pub use swd::{
    dump_xer_wire_memory, inspect_swd_boot_status, parse_rtt_channels, parse_xer_wire_block,
    run_boot_status, ParsedXerWireBlock, RttChannel, SwdWireChannelPair, TargetAccess,
    RTT_CONTROL_BLOCK_MAGIC, RTT_RESET_WIPE_BYTES, XER_WIRE_RESET_WIPE_BYTES,
};
pub use uart::{UartTransportConfig, UartWireTransport, DEFAULT_WIRE_UART_BAUD};

use platform::types::WireTransportKind;
use std::io::{Read, Write};

/// Transport-independent host link abstraction consumed by [`crate::session::HostWireSession`].
pub trait WireHostTransport {
    /// Physical transport kind (`Swd`, `Uart`, `Ble`).
    fn kind(&self) -> WireTransportKind;

    /// Non-blocking or bounded-timeout read of raw target-to-host bytes into `buf`.
    fn poll_up(&mut self, buf: &mut [u8]) -> Result<usize, String>;

    /// Write raw host-to-target COBS-framed bytes onto the down pipe, returning bytes accepted.
    fn write_down(&mut self, framed_bytes: &[u8]) -> Result<usize, String>;

    /// Query `(up_pipe_empty, down_pipe_empty)` to gate post-drain `ShellIdle` emission.
    fn are_pipes_empty(&mut self) -> Result<(bool, bool), String>;

    /// Optionally sample a passive transport status word (`Some(flags)` on SWD `_SEGGER_RTT`,
    /// `None` on pure byte transports such as UART and BLE which rely on in-band control frames).
    fn read_passive_status_flags(&mut self) -> Result<Option<u32>, String> {
        Ok(None)
    }
}

/// Generic byte-stream [`WireHostTransport`] over any `(Read, Write)` pair.
///
/// Exercises the full COBS+CRC16 multiplexer, `QueryStatus`, and runtime `NegotiateMtu` over pure
/// byte pipes without SWD SRAM access (serving as the foundation for serial UART and BLE GATT NUS
/// byte streams as well as deterministic integration tests).
pub struct BytePipeWireTransport<R: Read, W: Write> {
    transport_kind: WireTransportKind,
    reader: R,
    writer: W,
}

impl<R: Read, W: Write> BytePipeWireTransport<R, W> {
    /// Wrap `(reader, writer)` as a [`WireHostTransport`] reporting `transport_kind`.
    pub fn new(transport_kind: WireTransportKind, reader: R, writer: W) -> Self {
        Self {
            transport_kind,
            reader,
            writer,
        }
    }

    /// Borrow the underlying reader and writer references.
    pub fn into_inner(self) -> (R, W) {
        (self.reader, self.writer)
    }
}

impl<R: Read, W: Write> WireHostTransport for BytePipeWireTransport<R, W> {
    fn kind(&self) -> WireTransportKind {
        self.transport_kind
    }

    fn poll_up(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        match self.reader.read(buf) {
            Ok(n) => Ok(n),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(0),
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => Ok(0),
            Err(err) => Err(format!("BytePipeWireTransport read failed: {}", err)),
        }
    }

    fn write_down(&mut self, framed_bytes: &[u8]) -> Result<usize, String> {
        let written = self
            .writer
            .write(framed_bytes)
            .map_err(|e| format!("BytePipeWireTransport write failed: {}", e))?;
        self.writer
            .flush()
            .map_err(|e| format!("BytePipeWireTransport flush failed: {}", e))?;
        Ok(written)
    }

    fn are_pipes_empty(&mut self) -> Result<(bool, bool), String> {
        Ok((true, true))
    }

    fn read_passive_status_flags(&mut self) -> Result<Option<u32>, String> {
        Ok(None)
    }
}
